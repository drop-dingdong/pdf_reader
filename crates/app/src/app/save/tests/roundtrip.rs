use super::*;
use pdfcore::annotation::{Annotation, AnnotationKind};

fn check_saved(app: &PdfReaderApp, expected: &[Annotation]) {
    assert_eq!(app.annotations.len(), expected.len());
    let mut references = std::collections::BTreeSet::new();
    for old in expected {
        let saved = app.annotations.get(old.id).unwrap();
        assert!(references.insert(saved.pdf_ref.unwrap()));
        assert_eq!(saved.page, old.page);
        assert_eq!(saved.kind, old.kind);
        assert_eq!(saved.color, old.color, "{:?}", old.kind);
        assert!(
            (saved.opacity - old.opacity).abs() < 0.00051,
            "{:?} opacity {} -> {}",
            old.kind,
            old.opacity,
            saved.opacity
        );
        assert_eq!(saved.body, old.body);
        assert_eq!(saved.author, old.author);
        assert_eq!(saved.created, old.created);
        assert_eq!(saved.modified, old.modified);
    }
}

#[test]
fn five_kinds_keep_properties_across_save_edit_and_reopen() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    for (name, bytes, page) in [
        ("rotated", Sample::Rotated.pdf_bytes(), PageIndex::new(1)),
        (
            "offset",
            backend_pdfium::fixtures::offset_media_box_pdf(),
            PageIndex::FIRST,
        ),
    ] {
        let pdf = dir.0.join(format!("{name}.pdf"));
        fs::write(&pdf, bytes).unwrap();
        let mut app = reader();
        app.open(&pdf, None);
        let quads = vec![
            Rect::new(10.25, 30.5, 65.5, 12.),
            Rect::new(10., 12., 22., 12.),
        ];
        let kinds = [
            AnnotationKind::Highlight {
                quads: quads.clone(),
            },
            AnnotationKind::Underline {
                quads: quads.clone(),
            },
            AnnotationKind::StrikeOut { quads },
            AnnotationKind::Ink {
                points: vec![
                    Point::new(18., 51.),
                    Point::new(23.5, 61.25),
                    Point::new(45., 52.),
                ],
                width: 3.25,
            },
            AnnotationKind::Note {
                rect: Rect::new(78.25, 60., 18., 18.),
            },
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            assert!(app.add_annotation_styled(page, kind, [37, 125, 179], 0.675));
            let id = app
                .annotations
                .iter()
                .map(|a| a.id)
                .max_by_key(|i| i.get())
                .unwrap();
            assert!(app.commit_body_edit(
                FloatOwner::Annotation(id),
                &format!("第{index}条\n中文 🖋 (a)")
            ));
            let a = app.annotations.get_mut(id).unwrap();
            a.author = Some("作者 (甲)".into());
            a.created = Some(1_700_000_000 + index as i64);
            a.modified = Some(1_700_000_300 + index as i64);
        }
        let initial: Vec<_> = app.annotations.iter().cloned().collect();
        app.save_in_place_now().unwrap();
        check_saved(&app, &initial);
        app.open(&pdf, None);
        check_saved(&app, &initial);
        for old in &initial {
            assert!(app.commit_body_edit(FloatOwner::Annotation(old.id), "修改后"));
        }
        let edited: Vec<_> = app.annotations.iter().cloned().collect();
        app.save_in_place_now().unwrap();
        check_saved(&app, &edited);
        for old in &edited {
            assert_eq!(app.annotations.get(old.id).unwrap().pdf_ref, old.pdf_ref);
            assert!(app.recolor_annotation(old.id, [234, 84, 17]));
        }
        let styled: Vec<_> = app.annotations.iter().cloned().collect();
        let copy = dir.0.join(format!("{name}-copy.pdf"));
        app.save_as_to(copy.clone(), CopyOptions::default())
            .unwrap();
        app.open(&copy, None);
        check_saved(&app, &styled);
    }
}

#[test]
fn external_ink_uses_border_style_width() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Annotations.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ink = app
        .annotations
        .iter()
        .find(|a| a.kind.ink().is_some())
        .unwrap();
    assert!(
        matches!(ink.kind, AnnotationKind::Ink { width: 4.0, .. }),
        "{:?}",
        ink.kind
    );
}

#[test]
fn unchanged_body_and_id_cannot_hide_missing_style_or_geometry_updates() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    add_text_preview(&mut app, "副本");
    app.save_in_place_now().unwrap();
    let old = app.annotations.iter().next().unwrap().clone();
    let notes = persist::sidecar_path(&pdf);
    let initial = (fs::read(&pdf).unwrap(), fs::read(&notes).unwrap());
    assert!(app.restyle_annotation(old.id, Some([25, 100, 150]), Some(0.75), Some(3.0)));
    // 模拟差分错误地保留原对象号，导致新样式未导出。另一条新增注释使读回照常执行。
    app.annotations.get_mut(old.id).unwrap().pdf_ref = old.pdf_ref;
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    let error = app.save_in_place_now().unwrap_err();
    assert!(error.contains("几何、样式"), "{error}");
    assert_eq!(
        (fs::read(&pdf).unwrap(), fs::read(&notes).unwrap()),
        initial
    );
    assert!(app.is_dirty());
    app.annotations.get_mut(old.id).unwrap().pdf_ref = None;
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(old.id).unwrap().color, [25, 100, 150]);
}

#[test]
fn body_edits_preserve_linked_objects_and_retire_only_edited_rich_text() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("linked.pdf");
    fs::write(&pdf, backend_pdfium::fixtures::linked_annotations_pdf()).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let parent = AnnotationId(42);
    let reply = AnnotationId(43);
    let inline = app
        .annotations
        .iter()
        .find(|a| a.body.as_deref() == Some("inline"))
        .unwrap()
        .id;
    let entries = || {
        backend_pdfium::pdf_index::page_annotations(&fs::read(&pdf).unwrap())
            .unwrap()
            .remove(0)
    };
    let before = entries();
    assert!(before[0].rich_text && before[3].rich_text);
    assert_eq!(before[0].popup, before[1].reference);
    assert_eq!(before[2].reply_to, before[0].reference);
    assert!(!app.recolor_annotation(parent, [5, 6, 7]));
    assert!(!app.recolor_annotation(reply, [5, 6, 7]));
    assert!(app.commit_body_edit(FloatOwner::Annotation(parent), "新正文"));
    app.save_in_place_now().unwrap();
    let after = entries();
    assert!(!after[0].rich_text && after[3].rich_text);
    assert_eq!(after[0].reference, before[0].reference);
    assert_eq!(after[0].popup, before[1].reference);
    assert_eq!(after[2].reply_to, before[0].reference);
    assert!(app.commit_body_edit(FloatOwner::Annotation(inline), ""));
    app.save_in_place_now().unwrap();
    assert!(!entries()[3].rich_text);
    let saved = fs::read(&pdf).unwrap();
    assert!(app.delete_annotation(parent));
    assert!(app.save_in_place_now().is_err());
    assert_eq!(saved, fs::read(&pdf).unwrap());
    assert!(app.delete_annotation(reply));
    app.save_in_place_now().unwrap();
    assert_eq!(entries().len(), 1);
    app.undo_edit();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    let restored = entries();
    assert_eq!(restored.len(), 4);
    assert!(restored
        .iter()
        .any(|a| a.reference == before[0].reference && a.popup == before[1].reference));
    assert!(restored
        .iter()
        .any(|a| a.reference == before[2].reference && a.reply_to == before[0].reference));
}

#[test]
fn edit_real_reader_samples_preserves_identity_author_and_creation_date() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    for file in ["adobe.pdf", "foxit.pdf", "okular.pdf"] {
        let path = dir.0.join(file);
        let mut bytes = fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../backend-pdfium/tests/fixtures/s6b")
                .join(file),
        )
        .unwrap();
        // Foxit 和 Okular 样本是 1.4，应用按版本策略只读。只调整测试副本的等长头部，
        // 保留对象、交叉引用和页内链接，以便走真实 GUI 保存流程。
        if bytes.starts_with(b"%PDF-1.4") {
            bytes[7] = b'5';
        }
        fs::write(&path, bytes).unwrap();
        let mut app = reader();
        app.open(&path, None);
        let old = app
            .annotations
            .iter()
            .find(|a| matches!(a.kind, AnnotationKind::Highlight { .. }))
            .unwrap()
            .clone();
        assert_eq!(
            app.annotation_pdf.rich_text.contains(&old.id),
            file != "okular.pdf"
        );
        assert!(
            app.commit_body_edit(FloatOwner::Annotation(old.id), "修改后 (A) 🖋"),
            "{file} {}",
            app.message
        );
        let modified = app.annotations.get(old.id).unwrap().modified;
        app.save_in_place_now().unwrap();
        app.open(&path, None);
        let new = app
            .annotations
            .iter()
            .find(|a| a.pdf_ref == old.pdf_ref)
            .unwrap();
        assert_eq!(new.modified, modified);
        assert_eq!(new.created, old.created);
        assert_eq!(new.author, old.author);
        assert_eq!(new.body.as_deref(), Some("修改后 (A) 🖋"));
        assert!(!app.annotation_pdf.rich_text.contains(&new.id));
    }
}
