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

#[test]
fn layout_choice_is_written_for_one_file_before_closing_and_survives_restart() {
    use crate::app::test_support::click;
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = dir.0.join("same-bytes.pdf");
    fs::copy(&a, &b).unwrap();
    let settings = dir.0.join("settings.json");
    let mut app = reader();
    app.settings_path = Some(settings.clone());
    app.open(&a, None);
    let ctx = egui::Context::default();
    click(&mut app, &ctx, "纵向");
    click(&mut app, &ctx, "横向");
    let assert_layout = |app: &PdfReaderApp, horizontal: bool| {
        let pages = &app.session.as_ref().unwrap().layout().placements;
        assert_eq!(pages[1].rect.x > pages[0].rect.x, horizontal);
        assert_eq!(app.horizontal_layout, horizontal);
        assert!(!app.is_dirty());
    };
    assert_layout(&app, true);
    assert!(!app.horizontal_scroll);
    click(&mut app, &ctx, "横向滚动");
    assert!(app.horizontal_scroll);
    let (saved, warning) = crate::settings::load_from(&settings);
    assert!(warning.is_none());
    assert!(saved.document(&settings_key(&a)).unwrap().horizontal);
    assert!(saved.document(&settings_key(&a)).unwrap().horizontal_scroll);
    app.open(&b, None);
    assert_layout(&app, false);
    assert!(!app.horizontal_scroll);
    click(&mut app, &ctx, "横向滚动");
    assert!(app.horizontal_scroll);
    assert_layout(&app, false);
    click(&mut app, &ctx, "横向滚动");
    app.open(&a, None);
    assert_layout(&app, true);
    drop(app);
    let mut fresh = reader();
    fresh.settings = saved;
    fresh.open(&a, None);
    assert_layout(&fresh, true);
    assert!(fresh.horizontal_scroll);
    fresh.open(&b, None);
    assert_layout(&fresh, false);
    assert!(!fresh.horizontal_scroll);
    assert!(!persist::sidecar_path(&a).exists());
}

#[test]
fn changing_layout_during_restore_discards_only_the_old_axes() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let path = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.settings
        .remember_document(crate::settings::DocumentState {
            path: settings_key(&path),
            page: 2,
            zoom: 1.75,
            horizontal: false,
            horizontal_scroll: false,
            anchor: Some([10., 3000.]),
            opened_at: 1,
        });
    app.open(&path, None);
    let mut session = app.session.take().unwrap();
    app.apply_document_layout(&mut session, true);
    app.session = Some(session);
    app.remember_document_view();
    let state = app.settings.document(&settings_key(&path)).unwrap();
    assert!(state.horizontal);
    assert_eq!((state.page, state.zoom, state.anchor), (2, 1.75, None));
}

#[test]
fn preparing_a_candidate_reports_stages_without_installing_it() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Rotated.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&a, None);
    let token = app.document_load_token;
    let (tx, rx) = std::sync::mpsc::channel();
    let mut op = Operation::new(DocumentAction::Open, Some(tx));
    let candidate = app
        .prepare_document(&b, LoadRequest::Open { password: None }, &mut op)
        .unwrap();
    assert_eq!(candidate.session.page_count(), 2);
    assert_eq!(app.document_load_token, token);
    assert_eq!(app.document_path.as_ref(), Some(&a));
    assert_eq!(
        rx.try_iter().collect::<Vec<_>>(),
        [
            Stage::Source,
            Stage::Pdfium,
            Stage::PageScan,
            Stage::Session,
            Stage::Index,
            Stage::Sidecar,
            Stage::SearchWait,
            Stage::RenderWait,
            Stage::Readback,
            Stage::MatchIndex,
            Stage::Validate,
            Stage::Verify
        ]
    );
}

#[test]
fn raw_counts_follow_the_installed_snapshot_through_saves_and_switches() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let path = dir.0.join("links.pdf");
    fs::write(&path, backend_pdfium::fixtures::two_page_pdf()).unwrap();
    let mut app = reader();
    app.open(&path, None);
    let counts = |app: &PdfReaderApp| {
        let source = app.pdf_source.as_ref().unwrap();
        let (hash, counts) = source.writeback_counts().unwrap();
        assert_eq!(hash, persist::PdfSha256::compute(&source.bytes).as_str());
        counts.to_vec()
    };
    assert!(app.annotations.is_empty());
    assert_eq!(counts(&app), [1, 0]); // 链接不出现在侧栏
    app.seed_ink_strokes(PageIndex::new(1), 1, 2.);
    assert_eq!(counts(&app), [1, 0]);
    app.save_in_place_now().unwrap();
    assert_eq!(counts(&app), [1, 1]);
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.);
    app.save_as_to(dir.0.join("copy.pdf"), CopyOptions::default())
        .unwrap();
    assert_eq!(counts(&app), [2, 1]);
    app.open(&dir.0.join("missing.pdf"), None);
    assert_eq!(counts(&app), [2, 1]);
    app.open(&path, None);
    assert_eq!(counts(&app), [1, 1]);

    let partial = dir.0.join("partial.pdf");
    fs::write(&partial, backend_pdfium::fixtures::annotation_index_pdf()).unwrap();
    app.open(&partial, None);
    assert_eq!(app.document_path.as_ref(), Some(&partial));
    assert!(app
        .pdf_source
        .as_ref()
        .unwrap()
        .writeback_counts()
        .is_none());
}
