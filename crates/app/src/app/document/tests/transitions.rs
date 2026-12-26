//! 同一窗口内连续保存、切换、重开，验证各类状态的有效范围。
use super::*;

fn select_and_drag(app: &mut PdfReaderApp) {
    let session = app.session.as_mut().unwrap();
    session.handle(
        ViewerCommand::SelectBegin(TextPosition::new(PageIndex::FIRST, 0)),
        &mut app.events,
    );
    assert!(!session.selected_text().is_empty());
    app.interaction.drag = Some(Drag::Pan);
    app.context_menu_pos = Some(egui::pos2(350., 170.));
}

fn assert_session_replaced(app: &mut PdfReaderApp, token: u64) {
    assert_ne!(app.document_load_token, token);
    assert!(app.session.as_mut().unwrap().selected_text().is_empty());
    assert!(app.interaction.drag.is_none() && app.context_menu_pos.is_none());
    assert!(app.commands.is_empty() && app.events.is_empty());
    assert!(app.click_highlight.is_none());
    assert!(app.visible_search_hits().0.is_empty());
    assert!(!app.is_dirty());
}

#[test]
fn notes_pdf_copy_and_manual_open_keep_only_the_expected_state() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let copy = dir.0.join("copy.pdf");
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&pdf, None);
    let first = app.document_load_token;
    app.search_pages_for_test(&ctx);
    add_text_preview(&mut app, "A");
    let key = app.custom_previews[0].key();
    app.activate_custom_preview(key, None);
    let window = app.floats[0].id;
    select_and_drag(&mut app);
    app.save_in_place_now().unwrap();
    assert_eq!(app.document_load_token, first);
    assert_eq!(app.visible_search_hits().0.len(), 3);
    assert_eq!(app.visible_search_hits().1, Some(1));
    assert!(!app.session.as_mut().unwrap().selected_text().is_empty());
    assert!(app.interaction.drag.is_some() && app.click_highlight.is_some());
    assert_eq!(app.floats[0].id, window);
    assert!(app.history.can_undo() && !app.is_dirty());

    // 打开失败时，旧会话中的命中、选区和浮窗仍然有效。
    let bad = dir.0.join("bad.pdf");
    fs::write(&bad, "bad pdf").unwrap();
    app.open(&bad, None);
    assert!(app.error.is_some());
    assert_eq!(app.document_load_token, first);
    assert_eq!(app.visible_search_hits().1, Some(1));
    assert!(!app.session.as_mut().unwrap().selected_text().is_empty());
    assert!(app.interaction.drag.is_some() && app.history.can_undo());
    assert_eq!(app.floats[0].id, window);

    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    app.save_in_place_now().unwrap();
    assert_session_replaced(&mut app, first);
    assert!(app.search_open && app.search_input == "Page");
    assert_eq!(app.floats[0].id, window);
    assert_eq!(app.custom_previews[0].key(), key);
    assert_eq!(app.history.len(), 2);

    let second = app.document_load_token;
    app.search_pages_for_test(&ctx);
    select_and_drag(&mut app);
    app.save_as_to(copy.clone(), CopyOptions::default())
        .unwrap();
    assert_session_replaced(&mut app, second);
    assert_eq!(app.document_path.as_ref(), Some(&copy));
    assert!(app.search_open && app.search_input == "Page");
    assert!(app.floats.is_empty());
    assert_eq!(app.custom_previews[0].key(), key);
    app.undo_edit();
    assert!(app.annotations.is_empty() && app.changes().pdf);
    app.redo_edit();
    assert_eq!(app.annotations.len(), 1);
    assert!(!app.is_dirty());

    let third = app.document_load_token;
    app.search_pages_for_test(&ctx);
    app.activate_custom_preview(key, None);
    select_and_drag(&mut app);
    app.open(&pdf, None);
    assert_session_replaced(&mut app, third);
    assert!(!app.search_open && app.search_input.is_empty());
    assert!(app.floats.is_empty() && app.history.is_empty());
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("A"));
    assert_eq!(app.annotations.len(), 1);
}
