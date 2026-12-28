use std::path::PathBuf;
use std::sync::Mutex;

use backend_pdfium::pdf_index::{page_annotations, PdfObjectRef};
use backend_pdfium::pdf_patch::append_content_updates;

static LOCK: Mutex<()> = Mutex::new(());

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/s6b")
        .join(name)
}

fn supported_refs(pdf: &[u8]) -> Vec<PdfObjectRef> {
    page_annotations(pdf)
        .expect("索引")
        .iter()
        .flatten()
        .filter(|entry| !entry.hidden && matches!(entry.subtype, Some(9 | 10 | 12 | 15)))
        .filter_map(|entry| entry.reference)
        .collect()
}

fn read_bytes(bytes: &[u8]) -> backend_pdfium::readback::Readback {
    let path = std::env::temp_dir().join(format!(
        "pdf-patch-{}-{}.pdf",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::write(&path, bytes).expect("写临时 PDF");
    let result = backend_pdfium::readback::read(&path, None).expect("readback");
    let _ = std::fs::remove_file(path);
    result
}

#[test]
fn appends_same_generation_update_for_okular_highlight() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = std::fs::read(fixture("okular.pdf")).expect("读样本");
    let refs = supported_refs(&source);
    let reference = *refs
        .iter()
        .find(|reference| reference.num == 11 && reference.gen == 1)
        .expect("Okular highlight 11 1");
    let output = append_content_updates(
        &source,
        &[(reference, Some("P4A 正文".to_string()))],
        &Default::default(),
    )
    .expect("patch");
    assert!(output.len() < source.len() + 1200, "只应追加少量字节");
    assert!(
        output.windows(4).any(|window| window == b"/M ("),
        "正文更新应刷新 /M"
    );
    assert_eq!(
        page_annotations(&output)
            .expect("重索引")
            .iter()
            .flatten()
            .filter(|e| matches!(e.subtype, Some(9 | 10 | 12 | 15)))
            .count(),
        refs.len(),
        "注释数不变"
    );
    let read = read_bytes(&output);
    assert!(
        read.annotations
            .iter()
            .any(|annotation| annotation.body.as_deref() == Some("P4A 正文")),
        "读回新正文"
    );
}

#[test]
fn appends_same_generation_update_for_adobe_object_stream_ref() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = std::fs::read(fixture("adobe.pdf")).expect("读样本");
    let reference = supported_refs(&source)[0];
    let output = append_content_updates(
        &source,
        &[(reference, Some("P4A Adobe".to_string()))],
        &Default::default(),
    )
    .expect("patch");
    assert!(
        output.windows(7).any(|window| window == b"/ObjStm"),
        "ObjStm 应保留"
    );
    let before = page_annotations(&source).unwrap();
    let after = page_annotations(&output).unwrap();
    assert!(before
        .iter()
        .flatten()
        .any(|a| a.reference == Some(reference) && a.rich_text));
    assert_eq!(
        before.iter().map(Vec::len).collect::<Vec<_>>(),
        after.iter().map(Vec::len).collect::<Vec<_>>()
    );
    for (old, new) in before.iter().flatten().zip(after.iter().flatten()) {
        assert_eq!(old.reference, new.reference);
        assert_eq!(old.popup, new.popup);
        assert_eq!(
            new.rich_text,
            old.rich_text && old.reference != Some(reference)
        );
    }
    backend_pdfium::pdf_patch::verify_incremental(
        &source,
        &output,
        &[reference],
        &[],
        &Default::default(),
    )
    .unwrap();
    let read = read_bytes(&output);
    assert!(
        read.annotations
            .iter()
            .any(|annotation| annotation.body.as_deref() == Some("P4A Adobe")),
        "ObjStm 对象也要能读回"
    );
}

#[test]
fn same_annotation_can_be_patched_twice() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = std::fs::read(fixture("okular.pdf")).expect("读样本");
    let reference = *supported_refs(&source)
        .iter()
        .find(|reference| reference.num == 11 && reference.gen == 1)
        .expect("11 1");
    let once = append_content_updates(
        &source,
        &[(reference, Some("第一次".to_string()))],
        &Default::default(),
    )
    .expect("第一次 patch");
    let twice = append_content_updates(
        &once,
        &[(reference, Some("第二次".to_string()))],
        &Default::default(),
    )
    .expect("第二次 patch");
    let read = read_bytes(&twice);
    assert!(
        read.annotations
            .iter()
            .any(|annotation| annotation.body.as_deref() == Some("第二次")),
        "连续 patch 后应读到最新正文"
    );
}

#[test]
fn appends_page_object_delete_for_okular_annotation() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = std::fs::read(fixture("okular.pdf")).expect("读样本");
    let before = supported_refs(&source).len();
    let reference = supported_refs(&source)[0];
    let output =
        backend_pdfium::pdf_patch::append_deletes(&source, &[reference]).expect("delete patch");
    let read = read_bytes(&output);
    assert_eq!(read.annotations.len(), before - 1, "只删一条");
    assert!(
        output.len() < source.len() + 1200,
        "删除只应追加页对象 + xref"
    );
}

#[test]
fn appends_page_object_delete_with_popup() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = std::fs::read(fixture("foxit.pdf")).expect("读样本");
    let pages = page_annotations(&source).expect("索引");
    let before: usize = pages.iter().map(Vec::len).sum();
    let reference = pages
        .iter()
        .flatten()
        .find(|entry| entry.popup.is_some() && matches!(entry.subtype, Some(9 | 10 | 12 | 15)))
        .and_then(|entry| entry.reference)
        .expect("带 Popup 的父注释");
    let output =
        backend_pdfium::pdf_patch::append_deletes(&source, &[reference]).expect("delete patch");
    let after_pages = page_annotations(&output).expect("重索引");
    let after: usize = after_pages.iter().map(Vec::len).sum();
    assert_eq!(after, before - 2, "父注释与 Popup 都应删除");
    assert!(
        output.len() < source.len() + 2_000,
        "删除只应追加页对象，不应整份重写"
    );
}

#[test]
fn appends_page_object_delete_for_indirect_annots_array() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = std::fs::read(fixture("okular.pdf")).expect("读样本");
    let pages = page_annotations(&source).expect("索引");
    let before = read_bytes(&source).annotations.len();
    let reference = pages[1]
        .iter()
        .find(|entry| matches!(entry.subtype, Some(9 | 10 | 12 | 15)))
        .and_then(|entry| entry.reference)
        .expect("第 2 页的注释");
    let output =
        backend_pdfium::pdf_patch::append_deletes(&source, &[reference]).expect("delete patch");
    let read = read_bytes(&output);
    assert_eq!(read.annotations.len(), before - 1);
}

fn inline_pdf(fields: &str) -> Vec<u8> {
    let content = "BT /F1 12 Tf 20 100 Td (Inline) Tj ET\n";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] \
         /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R \
         /Annots [<< /Type /Annot /Subtype /Highlight /Rect [50 100 150 114] \
         /QuadPoints [50 114 150 114 50 100 150 100] /C [1 1 0] /CA 0.35 \
         FIELDS >>] >>"
            .replace("FIELDS", fields),
        format!(
            "<< /Length {} >>\nstream\n{}endstream",
            content.len(),
            content
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut out = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    for (index, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{}\nendobj\n", index + 1, body));
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n", objects.len() + 1));
    out.push_str("0000000000 65535 f \n");
    for offset in offsets {
        out.push_str(&format!("{offset:010} 00000 n \n"));
    }
    out.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    out.into_bytes()
}

#[test]
fn inline_annotation_body_update_and_delete() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = inline_pdf("/Contents (OLD)");
    let updated = backend_pdfium::pdf_patch::append_inline_changes(
        &source,
        &backend_pdfium::pdf_patch::InlineChanges {
            updates: vec![backend_pdfium::pdf_patch::InlineUpdate {
                page: 0,
                position: 0,
                body: Some("NEW".to_string()),
            }],
            deletes: Vec::new(),
        },
    )
    .expect("inline update");
    // readback 需要路径；先写临时文件
    std::fs::write("/tmp/pdf-inline-test.pdf", &updated).expect("write");
    let read = backend_pdfium::readback::read(&PathBuf::from("/tmp/pdf-inline-test.pdf"), None)
        .expect("read");
    assert_eq!(read.annotations.len(), 1);
    assert_eq!(read.annotations[0].body.as_deref(), Some("NEW"));

    let deleted = backend_pdfium::pdf_patch::append_inline_changes(
        &updated,
        &backend_pdfium::pdf_patch::InlineChanges {
            updates: Vec::new(),
            deletes: vec![backend_pdfium::pdf_patch::InlineDelete {
                page: 0,
                position: 0,
            }],
        },
    )
    .expect("inline delete");
    assert!(page_annotations(&deleted).expect("index")[0].is_empty());
    let _ = std::fs::remove_file("/tmp/pdf-inline-test.pdf");
}

#[test]
fn multi_quad_highlight_keeps_quad_separators() {
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let source = std::fs::read(fixture("okular.pdf")).expect("读样本");
    let quads = vec![
        pdfcore::prelude::Rect::new(100.0, 700.0, 200.0, 12.0),
        pdfcore::prelude::Rect::new(100.0, 680.0, 180.0, 12.0),
    ];
    let rect = quads
        .iter()
        .copied()
        .reduce(|a, b| a.union(b))
        .expect("quads");
    let output = backend_pdfium::pdf_patch::append_new_markups(
        &source,
        &[backend_pdfium::pdf_patch::NewMarkup {
            page: 0,
            id: Some(123),
            rect,
            quads: quads.clone(),
            kind: backend_pdfium::pdf_patch::MarkupKind::Highlight,
            color: [255, 214, 0],
            opacity: 0.35,
            body: None,
        }],
    )
    .expect("写多 quad 高亮");
    let read = read_bytes(&output);
    let annotation = read
        .annotations
        .iter()
        .find(|annotation| annotation.id == Some(123))
        .expect("读回新注释");
    let pdfcore::annotation::AnnotationKind::Highlight { quads: read_quads } = &annotation.kind
    else {
        panic!("应为高亮");
    };
    assert_eq!(read_quads.len(), 2, "两个 quad 不能粘成一个坏 token");
    for (actual, expected) in read_quads.iter().zip(&quads) {
        assert!((actual.x - expected.x).abs() < 0.02);
        assert!((actual.y - expected.y).abs() < 0.02);
        assert!((actual.width - expected.width).abs() < 0.02);
        assert!((actual.height - expected.height).abs() < 0.02);
    }
}

#[test]
fn linearized_adobe_keeps_existing_objects_across_repeated_saves() {
    use backend_pdfium::pdf_patch::{append_deletes, append_new_annotations, NewInk};
    use pdfcore::prelude::{Point, Rect};
    let _guard = LOCK.lock().unwrap_or_else(|poison| poison.into_inner());
    let source = std::fs::read(fixture("adobe.pdf")).unwrap();
    // 首段 xref 流覆盖 22..46，物理文件末尾的 /Size 只覆盖 0..22。
    let original = supported_refs(&source);
    let mut pdf = source.clone();
    for i in 0..6 {
        let y = 400.0 - 20.0 * i as f32;
        let ink = NewInk {
            page: 0,
            id: Some(i + 1),
            rect: Rect::new(50.0, y, 100.0, 10.0),
            points: vec![Point::new(50.0, y), Point::new(150.0, y + 10.0)],
            width: 2.0,
            color: [0, 0, 255],
            opacity: 1.0,
            body: None,
        };
        let next = append_new_annotations(&pdf, &[], &[ink], &[], &Default::default()).unwrap();
        assert!(next.starts_with(&pdf));
        let entries = page_annotations(&next).unwrap();
        let added = entries[0].last().unwrap().reference.unwrap();
        assert_eq!(
            added.num,
            46 + 2 * i as u32,
            "不得占用原有外观、对象流和正文"
        );
        let current = supported_refs(&next);
        assert!(original.iter().all(|r| current.contains(r)));
        backend_pdfium::pdf_patch::verify_incremental(&pdf, &next, &[], &[], &Default::default())
            .unwrap();
        pdf = append_content_updates(
            &next,
            &[(added, Some("修改正文".into()))],
            &Default::default(),
        )
        .unwrap();
        if i % 2 == 1 {
            pdf = append_deletes(&pdf, &[added]).unwrap();
        }
        if backend_pdfium::pdfium().is_ok() {
            let read = read_bytes(&pdf);
            assert_eq!(read.skipped, 0);
            assert_eq!(read.annotations.len(), original.len() + 1 + i as usize / 2);
        }
    }
}

fn add_one_note(pdf: &[u8]) -> Result<Vec<u8>, String> {
    use backend_pdfium::pdf_patch::{append_new_annotations, NewNote};
    let note = NewNote {
        page: 0,
        id: Some(1),
        rect: pdfcore::prelude::Rect::new(50., 50., 18., 18.),
        color: [255, 255, 0],
        opacity: 1.0,
        body: Some("测试".into()),
    };
    append_new_annotations(pdf, &[], &[], &[note], &Default::default())
}

#[test]
fn allocation_respects_sparse_history_and_rejects_broken_chains() {
    let source = String::from_utf8(backend_pdfium::fixtures::two_page_pdf()).unwrap();
    let xref = source.find("xref\n").unwrap();
    let base = source.replace("/Size 11", "/Size 90");
    let offset = base.len();
    let revision=format!("{base}xref\n0 1\n0000000000 65535 f \ntrailer\n<< /Size 3 /Root 1 0 R /Prev {xref} /Other ( /Size 2 /Root 77 0 R ) >>\nstartxref\n{offset}\n%%EOF\n");
    let next = add_one_note(revision.as_bytes()).unwrap();
    let entries = page_annotations(&next).unwrap();
    assert_eq!(entries[0][1].reference.unwrap().num, 90);
    assert!(String::from_utf8_lossy(&next[revision.len()..]).contains("/Size 91 "));
    for broken in [
        revision.replace(&format!("/Prev {xref}"), &format!("/Prev {offset}")),
        revision.replace("/Size 3 ", "/Size 4294967295 "),
        revision.replace("/Size 3 ", "/Size 3 /Siz#65 1 "),
        revision.replace("/Size 3 ", "/Size 4294967296 "),
        revision.replace(&format!("/Prev {xref}"), "/Prev 9999999"),
    ] {
        assert!(add_one_note(broken.as_bytes()).is_err());
    }
    let short = source.replace("/Size 11", "/Size 2");
    let next = add_one_note(short.as_bytes()).unwrap();
    assert_eq!(
        page_annotations(&next).unwrap()[0][1]
            .reference
            .unwrap()
            .num,
        11
    );
}

#[test]
fn staged_revision_cannot_shadow_original_objects_or_change_page_content() {
    use backend_pdfium::pdf_patch::verify_incremental;
    let source = backend_pdfium::fixtures::two_page_pdf();
    let next = add_one_note(&source).unwrap();
    let verify =
        |candidate: &[u8]| verify_incremental(&source, candidate, &[], &[], &Default::default());
    verify(&next).unwrap();
    let suffix = std::str::from_utf8(&next[source.len()..]).unwrap();
    for (from, to) in [
        ("/Contents 4 0 R", "/Contents 6 0 R"),
        ("/F1 7 0 R", "/F1 6 0 R"),
        ("[9 0 R ", "[8 0 R "),
        ("/Size 12 ", "/Size 11 "),
        ("/Prev ", "/Fake "),
    ] {
        assert!(suffix.contains(from));
        let bad = [source.as_slice(), suffix.replace(from, to).as_bytes()].concat();
        assert!(verify(&bad).is_err(), "{from}");
    }
    // 保持字节数、前缀、xref 偏移、/Size 和页数，模拟把新增注释写到原有对象号。
    for old in [1, 4, 7, 9, 10] {
        let header = format!("{old:02} 0 obj");
        let bad = suffix
            .replace("11 0 obj", &header)
            .replace("\n11 1\n", &format!("\n{old:02} 1\n"));
        assert!(verify(&[source.as_slice(), bad.as_bytes()].concat()).is_err());
        let target = PdfObjectRef { num: old, gen: 0 };
        assert!(append_content_updates(&source, &[(target, None)], &Default::default()).is_err());
    }
}

#[test]
fn conflicting_updates_cannot_silently_drop_a_body() {
    let source = backend_pdfium::fixtures::batch_notes_pdf();
    let r = page_annotations(&source).unwrap()[0][0].reference.unwrap();
    let updates = [(r, Some("甲".into())), (r, Some("乙".into()))];
    assert!(append_content_updates(&source, &updates, &Default::default()).is_err());
}

#[test]
fn hybrid_xref_reserves_supplemental_stream_and_rejects_duplicate_entries() {
    // 传统表只登记 0..10，混合引用的附加流为稀疏编号保留更大的空间。
    let original = String::from_utf8(backend_pdfium::fixtures::two_page_pdf()).unwrap();
    let (body, table) = original.split_once("xref\n").unwrap();
    let (table, _) = table.split_once("trailer\n").unwrap();
    let mut bytes = body.as_bytes().to_vec();
    let stream = bytes.len();
    bytes.extend_from_slice(b"21 0 obj\n<</Type/XRef/Size 81/Index[80 1]/W[1 1 1]/Length 3>>stream\n\0\0\0\nendstream\nendobj\n");
    let offset = bytes.len();
    let trailer = format!(
        "trailer\n<< /Size 11 /Root 1 0 R /XRefStm {stream} >>\nstartxref\n{offset}\n%%EOF\n"
    );
    let pdf = [
        bytes.as_slice(),
        format!("xref\n{table}{trailer}").as_bytes(),
    ]
    .concat();
    let next = add_one_note(&pdf).unwrap();
    assert_eq!(
        page_annotations(&next).unwrap()[0][1]
            .reference
            .unwrap()
            .num,
        81
    );
    let broken = [
        bytes.as_slice(),
        format!("xref\n{table}3 1\n0000000000 00000 f \n{trailer}").as_bytes(),
    ]
    .concat();
    assert!(add_one_note(&broken).is_err());
}

#[test]
fn trailer_preserves_document_info_and_only_refreshes_revision_id() {
    use backend_pdfium::pdf_patch::verify_incremental;
    let original = std::fs::read(fixture("adobe.pdf")).unwrap();
    let next = add_one_note(&original).unwrap();
    let suffix = std::str::from_utf8(&next[original.len()..]).unwrap();
    let permanent = "FF3CDE6A9E4FC4488391C04820B15453";
    assert!(suffix.contains("/Info 21 0 R"));
    assert!(suffix.contains(&format!("/ID [<{permanent}> <")));
    assert_eq!(suffix.matches(permanent).count(), 1);
    for changed in [
        suffix.replace("/Info 21", "/Info 22"),
        suffix.replace(permanent, &"0".repeat(32)),
    ] {
        let bad = [original.as_slice(), changed.as_bytes()].concat();
        assert!(verify_incremental(&original, &bad, &[], &[], &Default::default()).is_err());
    }
}

#[test]
fn inline_permissions_apply_to_patches_and_removed_entries() {
    use backend_pdfium::pdf_patch::{
        append_inline_changes, capture_removed_annotations, InlineChanges, InlineDelete,
        InlineUpdate,
    };
    let update = InlineChanges {
        updates: vec![InlineUpdate {
            page: 0,
            position: 0,
            body: None,
        }],
        deletes: vec![],
    };
    let delete = InlineChanges {
        deletes: vec![InlineDelete {
            page: 0,
            position: 0,
        }],
        updates: vec![],
    };
    for (fields, can_edit, can_delete) in [
        ("/#46 132 /Contents (OLD)", true, false),
        ("/F 516 /Contents (OLD)", false, true),
        ("/F 68 /Contents (OLD)", false, false),
        ("/F 644 /Contents (OLD)", false, false),
        ("/R#43 (<p>rich</p>) /Contents <FEFF>", false, true),
        ("/RC (<p>rich</p>)", false, true),
        ("/RC (<p>rich</p>) /Contents (OLD)", true, true),
        ("/RC null /Contents ()", true, true),
        ("/BS << /F 64 /RC (nested) >>", true, true),
    ] {
        let source = inline_pdf(fields);
        assert_eq!(
            append_inline_changes(&source, &update).is_ok(),
            can_edit,
            "{fields}"
        );
        assert_eq!(
            append_inline_changes(&source, &delete).is_ok(),
            can_delete,
            "{fields}"
        );
        if can_delete {
            let mut entries = capture_removed_annotations(&source, &[(0, 0)]).unwrap();
            assert_eq!(
                entries[0].set_inline_body(Some("NEW")).is_ok(),
                can_edit,
                "{fields}"
            );
        }
    }
}
