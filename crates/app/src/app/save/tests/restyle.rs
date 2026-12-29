use super::*;

const SOURCE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test_samples/annotation-restyle-before.pdf"
));

fn id(n: u64) -> AnnotationId {
    AnnotationId(1_700_000_000_000_000 + n)
}

fn refs(data: &[u8]) -> Vec<backend_pdfium::pdf_index::PdfObjectRef> {
    backend_pdfium::pdf_index::page_annotations(data).unwrap()[0]
        .iter()
        .map(|a| a.reference.unwrap())
        .collect()
}

#[test]
fn style_and_body_share_identity_through_undo_restore_and_compact() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("styled.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    for n in [1, 5, 6] {
        assert!(!app.recolor_annotation(id(n), [0; 3]));
    }
    assert!(!app.is_dirty());
    let line = id(2);
    let initial = app.annotations.get(line).unwrap().clone();
    assert!(app.recolor_annotation(line, [255, 0, 255]));
    assert!(app.commit_body_edit(FloatOwner::Annotation(line), "修改正文"));
    assert_eq!(
        app.annotation_change_summary(),
        "注释：新增 0、更新 1、删除 0 条"
    );
    app.save_in_place_now().unwrap();
    assert_eq!(refs(&fs::read(&pdf).unwrap()), refs(SOURCE));
    assert!(!app.is_dirty());
    assert_eq!(app.annotations.get(line).unwrap().color, [255, 0, 255]);
    app.undo_edit();
    assert_eq!(app.annotations.get(line).unwrap().body, initial.body);
    app.undo_edit();
    assert_eq!(app.annotations.get(line).unwrap().color, initial.color);
    app.save_in_place_now().unwrap();
    app.redo_edit();
    app.redo_edit();
    app.save_in_place_now().unwrap();
    let saved = app.annotations.get(line).unwrap();
    assert_eq!(saved.pdf_ref, initial.pdf_ref);
    assert_eq!(saved.body.as_deref(), Some("修改正文"));
    assert_eq!(saved.color, [255, 0, 255]);
    assert_eq!(refs(&fs::read(&pdf).unwrap()), refs(SOURCE));
    // 删除前尚未保存的样式也必须能恢复。
    assert!(app.recolor_annotation(line, [1, 2, 3]));
    assert!(app.delete_annotation(line));
    app.save_in_place_now().unwrap();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(line).unwrap().pdf_ref, initial.pdf_ref);
    assert_eq!(app.annotations.get(line).unwrap().color, [1, 2, 3]);
    app.undo_edit();
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(line).unwrap().color, [255, 0, 255]);

    let bytes = fs::read(&pdf).unwrap();
    let compact = backend_pdfium::pdf_compact::compact(&bytes).unwrap();
    assert!(compact.bytes.len() < bytes.len());
    assert_eq!(refs(&compact.bytes), refs(&bytes));
    let copy = dir.0.join("compact.pdf");
    fs::write(&copy, &compact.bytes).unwrap();
    app.open(&copy, None);
    assert!(app.recolor_annotation(line, [5, 45, 150]));
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(line).unwrap().pdf_ref, initial.pdf_ref);
    assert_eq!(
        app.annotations.get(line).unwrap().body.as_deref(),
        Some("修改正文")
    );
    assert_eq!(app.annotations.get(id(6)).unwrap().color, initial.color);
}

#[test]
fn style_only_copy_preserves_source_and_highlight_opacity() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let source = dir.0.join("source.pdf");
    let copy = dir.0.join("copy.pdf");
    let bytes = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test_samples/annotation-roundtrip.pdf"
    ));
    fs::write(&source, bytes).unwrap();
    let mut app = reader();
    app.open(&source, None);
    let old = app.annotations.get(id(4)).unwrap().clone();
    assert!(app.restyle_annotation(id(1), None, Some(0.5), None));
    assert!(app.restyle_annotation(id(4), Some([25, 100, 150]), None, Some(6.)));
    app.save_as_to(copy.clone(), CopyOptions::default())
        .unwrap();
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert_eq!(refs(&fs::read(&copy).unwrap()), refs(bytes));
    assert_eq!(app.annotations.get(id(1)).unwrap().opacity, 0.5);
    assert_eq!(
        app.annotations.get(id(4)).unwrap().kind.ink().unwrap().1,
        6.
    );
    app.undo_edit();
    app.save_in_place_now().unwrap();
    let restored = app.annotations.get(id(4)).unwrap();
    assert_eq!(
        (restored.pdf_ref, restored.color, &restored.kind),
        (old.pdf_ref, old.color, &old.kind)
    );
    app.redo_edit();
    app.save_in_place_now().unwrap();
    assert_eq!(
        app.annotations.get(id(4)).unwrap().kind.ink().unwrap().1,
        6.
    );
}

#[test]
fn foreign_appearance_with_own_id_cannot_be_rebuilt() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("foreign.pdf");
    fs::write(
        &pdf,
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/roundtrip/mupdf.pdf"
        )),
    )
    .unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    for n in 1..=5 {
        assert!(app.annotations.get(id(n)).is_some());
        assert!(!app.recolor_annotation(id(n), [255, 0, 255]));
    }
    assert!(!app.is_dirty() && !app.history.can_undo());
}

#[test]
fn undo_deletion_of_moved_ink_keeps_the_new_geometry() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("moved.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let before = app.annotations.get(id(4)).unwrap().clone();
    let mut after = before.clone();
    let pdfcore::annotation::AnnotationKind::Ink { points, .. } = &mut after.kind else {
        panic!()
    };
    for point in points {
        point.x += 8.;
    }
    after.pdf_ref = None;
    let moved = after.kind.clone();
    assert!(app.apply_edit(AppEdit::MoveAnnotation { before, after }, true));
    assert!(app.delete_annotation(id(4)));
    app.save_in_place_now().unwrap();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    app.open(&pdf, None);
    assert_eq!(app.annotations.get(id(4)).unwrap().kind, moved);
}
