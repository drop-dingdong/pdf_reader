use super::*;

const PDF: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test_samples/annotation-permissions.pdf"
));

#[test]
fn permissions_survive_body_change_and_undo_across_saves() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("permissions.pdf");
    fs::write(&pdf, PDF).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert_eq!(app.annotations.len(), 5);
    let [readonly, locked, contents, both, rich] =
        [1, 2, 3, 4, 5].map(|i| AnnotationId(1_700_000_000_000_000 + i));
    for id in [readonly, locked, contents, both, rich] {
        let access = app.annotation_access(app.annotations.get(id).unwrap());
        assert_eq!(access.readonly, id == readonly || id == both);
        assert!(!access.restyle && !access.move_ink);
        assert!(!app.recolor_annotation(id, [0; 3]));
        if id != locked {
            let owner = FloatOwner::Annotation(id);
            app.open_body_editor(owner, String::new(), None, &egui::Context::default());
            assert!(app.editing_body.is_none());
            assert!(!app.commit_body_edit(owner, "blocked"));
        }
        if id != contents && id != rich {
            assert!(!app.delete_annotation(id));
        }
    }
    assert!(app.annotation_protection(rich).rich_only());
    assert!(!app.changes().pdf && !app.history.can_undo());
    assert!(app.commit_body_edit(FloatOwner::Annotation(locked), "新正文"));
    app.undo_edit();
    assert_eq!(
        app.annotations.get(locked).unwrap().body.as_deref(),
        Some("Original 02")
    );
    app.redo_edit();
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    assert!(app.delete_annotation(contents));
    assert!(app.delete_annotation(rich));
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.len(), 4);
    assert!(!app.delete_annotation(locked));
    app.undo_edit();
    app.undo_edit();
    assert!(app.annotation_protection(rich).rich_only());
    for id in [contents, rich] {
        assert!(!app.commit_body_edit(FloatOwner::Annotation(id), "blocked"));
    }
    app.save_in_place_now().unwrap();
    let mut reopened = reader();
    reopened.open(&pdf, None);
    assert_eq!(reopened.annotations.len(), 6);
    assert_eq!(
        reopened.annotations.get(locked).unwrap().body.as_deref(),
        Some("新正文")
    );
    assert!(!reopened.delete_annotation(locked));
    assert!(reopened.annotation_protection(rich).rich_only());
    assert!(!reopened.annotation_body_editable(contents));
    let index = backend_pdfium::pdf_index::page_annotations(&fs::read(&pdf).unwrap()).unwrap();
    for original in &backend_pdfium::pdf_index::page_annotations(PDF).unwrap()[0] {
        let current = index[0]
            .iter()
            .find(|e| e.reference == original.reference)
            .unwrap();
        assert_eq!(current.protection, original.protection);
        assert_eq!(current.rich_text, original.rich_text);
    }
}
