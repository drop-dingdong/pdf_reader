use super::*;
use crate::app::replay::samples::Sample;
use crate::app::test_support::{add_text_preview, reader, Scratch};
use backend_pdfium::fixtures;
use std::time::Instant;

fn load(path: &Path, cache: Option<&DocumentCache>) -> (PreparedDocument, Option<usize>) {
    let mut op = Operation::new(DocumentAction::Open, None);
    let doc = PreparedDocument::read(
        path,
        LoadRequest::Open { password: None },
        &mut op,
        &Default::default(),
        cache,
        |_| {},
    )
    .unwrap();
    let skipped = op.skipped_pages();
    op.finish(Outcome::Ok);
    (doc, skipped)
}

fn identical(a: &PreparedDocument, b: &PreparedDocument) {
    let a_doc = &a.session.opened().document;
    let b_doc = &b.session.opened().document;
    assert_eq!(
        a_doc.page_geometries().unwrap(),
        b_doc.page_geometries().unwrap()
    );
    assert_eq!(a_doc.navigation().unwrap(), b_doc.navigation().unwrap());
    assert_eq!(a.readback, b.readback);
    assert_eq!(a.ref_pages, b.ref_pages);
}

#[test]
fn hit_reuses_only_verified_navigation_and_rereads_mixed_pages() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let cache = DocumentCache(dir.0.join("cache"));
    let pdf = dir.0.join("file.pdf");
    for (bytes, expected) in [
        (fixtures::linked_pages_pdf(8), 8),
        (fixtures::mixed_links_pdf(), 1),
        (fixtures::nested_outline_pdf(), 2),
    ] {
        fs::write(&pdf, &bytes).unwrap();
        let (cold, skipped) = load(&pdf, Some(&cache));
        assert_eq!(skipped, Some(0));
        let renamed = dir.0.join("other.pdf");
        fs::copy(&pdf, &renamed).unwrap();
        let (warm, skipped) = load(&renamed, Some(&cache));
        assert_eq!(skipped, Some(expected));
        identical(&cold, &warm);
        assert_eq!(fs::read(&pdf).unwrap(), bytes);
        assert!(!persist::sidecar_path(&pdf).exists());
    }
}

#[test]
fn corrupted_stale_or_busy_cache_is_disposable() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let cache = DocumentCache(dir.0.join("cache"));
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let (cold, _) = load(&pdf, Some(&cache));
    let entry = cache.path(&cold.source);
    let expected = fs::read(&entry).unwrap();
    let mut damaged = expected.clone();
    let i = damaged.len() / 2;
    damaged[i] ^= 1;
    for invalid in [&damaged[..], &expected[..16], &[]] {
        fs::write(&entry, invalid).unwrap();
        let (doc, skipped) = load(&pdf, Some(&cache));
        assert_eq!(skipped, Some(0));
        identical(&cold, &doc);
        assert_eq!(fs::read(&entry).unwrap(), expected);
    }
    let guard = cache.lock().unwrap();
    let (doc, skipped) = load(&pdf, Some(&cache));
    assert_eq!(skipped, Some(0));
    identical(&cold, &doc);
    assert!(cache.clear().is_err());
    drop(guard);
    let mut changed = fs::read(&pdf).unwrap();
    changed.extend_from_slice(b"\n% revision\n");
    fs::write(&pdf, &changed).unwrap();
    let other = PdfSource::read(&pdf).unwrap();
    fs::copy(&entry, cache.path(&other)).unwrap();
    assert_eq!(load(&pdf, Some(&cache)).1, Some(0));
    assert_eq!(load(&pdf, Some(&cache)).1, Some(3));
    fs::write(persist::sidecar_path(&pdf), "broken").unwrap();
    let (doc, skipped) = load(&pdf, Some(&cache));
    assert_eq!(skipped, Some(3));
    assert!(matches!(doc.base, SidecarState::Protected(_)));
    assert_eq!(cache.clear().unwrap(), 2);
    assert_eq!(fs::read(&pdf).unwrap(), changed);
    assert_eq!(
        fs::read_to_string(persist::sidecar_path(&pdf)).unwrap(),
        "broken"
    );
}

#[test]
fn encrypted_and_incomplete_documents_never_publish_a_table() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let cache = DocumentCache(dir.0.join("cache"));
    let encrypted =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test_samples/annotation-encrypted.pdf");
    let mut app = reader();
    app.document_cache = Some(cache.clone());
    app.open(&encrypted, Some("reader"));
    assert!(app.annotation_pdf.encrypted);
    assert!(!cache.0.exists());
    let all_notes = Sample::BatchNotes.write(&dir.0).unwrap();
    let (all, _) = load(&all_notes, Some(&cache));
    assert!(!cache.path(&all.source).exists());
    let partial = Sample::AnnotationIndex.write(&dir.0).unwrap();
    let (doc, _) = load(&partial, Some(&cache));
    assert!(!doc.cacheable);
    assert_eq!(cache.clear().unwrap(), 0);
}

#[test]
fn successful_save_refreshes_navigation_but_always_verifies_all_pages() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let cache = DocumentCache(dir.0.join("cache"));
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.document_cache = Some(cache.clone());
    app.open(&pdf, None);
    let original = cache.path(app.pdf_source.as_ref().unwrap());
    assert!(original.exists());
    app.open(&pdf, None);
    add_text_preview(&mut app, "独立自定义数据");
    app.save_in_place_now().unwrap();
    assert!(original.exists());
    for i in 1..=2 {
        app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
        app.save_in_place_now().unwrap();
        assert!(!original.exists());
        let (warm, skipped) = load(&pdf, Some(&cache));
        assert_eq!(skipped, Some(2));
        assert_eq!(warm.readback.annotations.len(), i);
        identical(&warm, &load(&pdf, None).0);
    }
    let copy = dir.0.join("copy.pdf");
    app.seed_ink_strokes(PageIndex::new(1), 1, 2.0);
    app.save_as_to(copy.clone(), CopyOptions::default())
        .unwrap();
    assert_eq!(load(&copy, Some(&cache)).1, Some(1));
    assert_eq!(load(&pdf, Some(&cache)).1, Some(2));
    assert_eq!(cache.clear().unwrap(), 2);
}

#[test]
fn expiration_size_count_and_clear_only_affect_owned_regular_files() {
    let dir = Scratch::new();
    let cache = DocumentCache(dir.0.join("cache"));
    let lock = cache.lock().unwrap();
    let now = SystemTime::now();
    let entry = |n: usize| cache.0.join(format!("{n:064x}.nav"));
    for n in 0..5 {
        let file = crate::private_file::create(&entry(n)).unwrap();
        file.set_len(10).unwrap();
        let age = if n == 4 {
            MAX_AGE + Duration::from_secs(2)
        } else {
            Duration::from_secs(n as u64 * 5)
        };
        file.set_modified(now - age).unwrap();
    }
    fs::write(cache.0.join("keep.nav"), b"keep").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(cache.0.join("keep.nav"), entry(5)).unwrap();
    assert_eq!(cache.prune(5, 100, now).unwrap(), 1);
    assert!(!entry(4).exists());
    assert_eq!(cache.prune(3, 100, now).unwrap(), 1);
    assert!(!entry(3).exists());
    assert_eq!(cache.prune(3, 20, now).unwrap(), 1);
    assert!(!entry(2).exists() && entry(0).exists());
    fs::write(cache.0.join(".writing"), "partial").unwrap();
    drop(lock);
    assert_eq!(cache.clear().unwrap(), 2);
    assert!(!cache.0.join(".writing").exists());
    assert!(cache.0.join("keep.nav").exists());
    #[cfg(unix)]
    assert!(entry(5).is_symlink());
}

#[test]
#[ignore = "独立页表缓存对照，同一份 PDF 分别禁用、首次写入、命中"]
fn navigation_cache_benchmark() {
    let _guard = crate::pdfium_test_lock();
    backend_pdfium::pdfium().unwrap();
    for (name, bytes, expected) in [
        ("links2000", Sample::LinkedPages.pdf_bytes(), 2000),
        ("sparse741", fixtures::linked_pages_pdf(741), 725),
        ("text500", Sample::SearchLong.pdf_bytes(), 500),
        ("notes100", Sample::BatchNotes.pdf_bytes(), 0),
        ("small", Sample::A4.pdf_bytes(), 3),
    ] {
        let dir = Scratch::new();
        let cache = DocumentCache(dir.0.join("cache"));
        let path = dir.0.join("source.pdf");
        fs::write(&path, bytes).unwrap();
        if name == "sparse741" {
            assert!(std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some());
            let mut app = reader();
            app.open(&path, None);
            for i in 0..16 {
                app.seed_ink_strokes(PageIndex::new(i * 48), 1, 2.0);
            }
            app.save_in_place_now().unwrap();
        }
        let (reference, _) = load(&path, None);
        for round in 0..6 {
            cache.clear().unwrap();
            let order = if round % 2 == 0 { [0, 1, 2] } else { [1, 2, 0] };
            let mut times = [0; 3];
            let mut skipped = 0;
            for mode in order {
                let t = Instant::now();
                let (doc, hit) = load(&path, (mode != 0).then_some(&cache));
                times[mode] = t.elapsed().as_micros();
                identical(&reference, &doc);
                skipped += hit.unwrap_or(0);
            }
            assert_eq!(skipped, expected);
            println!(
                "CACHE {} {round} {} {} {} {skipped} {}",
                name,
                times[0],
                times[1],
                times[2],
                fs::metadata(cache.path(&reference.source)).map_or(0, |m| m.len())
            );
        }
    }
}

#[test]
fn codec_bounds_and_versions_are_checked_even_with_matching_checksum() {
    use sha2::{Digest, Sha256};
    let mut nav = NavigationIndex {
        links_by_page: vec![Vec::new()],
        ..Default::default()
    };
    let page = PageGeometry::new(Size::new(612., 792.), Rotation::Clockwise90);
    let valid = codec::encode(b"version", &[page], &nav).unwrap();
    assert!(codec::decode(&valid, b"changed", 1).is_none());
    assert!(codec::decode(&valid, b"version", 2).is_none());
    let mut bad = valid[..valid.len() - 32].to_vec();
    let end = bad.len();
    bad[end - 4..].copy_from_slice(&u32::MAX.to_le_bytes());
    bad.extend_from_slice(&Sha256::digest(&bad));
    assert!(codec::decode(&bad, b"version", 1).is_none());
    nav.links_by_page[0].push(Link {
        rect: Rect::ZERO,
        destination: Destination::Uri("https://example.org".into()),
    });
    assert!(codec::encode(b"version", &[page], &nav).is_none());
    nav.links_by_page[0][0].destination = Destination::Page {
        page: PageIndex::new(1),
        offset: None,
    };
    assert!(codec::encode(b"version", &[page], &nav).is_none());
}
