use super::*;
use crate::app::replay::samples::Sample;
use crate::app::test_support::{click, frame, reader, Scratch};
use egui::{Event, Key, Modifiers, RawInput};

pub(super) fn press(app: &mut PdfReaderApp, ctx: &egui::Context, key: Key, modifiers: Modifiers) {
    let event = |pressed| Event::Key {
        key,
        physical_key: None,
        pressed,
        repeat: false,
        modifiers,
    };
    frame(
        app,
        ctx,
        RawInput {
            events: vec![
                Event::ModifiersChanged(modifiers),
                event(true),
                event(false),
            ],
            ..Default::default()
        },
    );
}

pub(super) fn type_text(app: &mut PdfReaderApp, ctx: &egui::Context, text: &str) {
    frame(
        app,
        ctx,
        RawInput {
            events: vec![
                Event::ModifiersChanged(Modifiers::NONE),
                Event::Text(text.into()),
            ],
            ..Default::default()
        },
    );
}

fn finish(app: &mut PdfReaderApp, ctx: &egui::Context) {
    let start = std::time::Instant::now();
    while app.search.progress().is_some() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(1));
        frame(app, ctx, Default::default());
    }
}

#[test]
fn search_navigation_and_edits_share_the_current_results() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Search.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ctx = egui::Context::default();
    frame(
        &mut app,
        &ctx,
        RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280., 760.),
            )),
            ..Default::default()
        },
    );
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    press(&mut app, &ctx, Key::F, ctrl);
    assert!(app.search_open);
    type_text(&mut app, &ctx, "b");
    press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
    finish(&mut app, &ctx);
    let (hits, active) = app.visible_search_hits();
    assert_eq!(hits.len(), 2);
    assert_eq!(active, Some(0));
    assert_eq!(hits[0].range, TextRange::new(2, 3));
    assert_eq!(hits[1].range, TextRange::new(3, 4));
    assert_eq!(
        app.page_search_hits(PageIndex::FIRST).next().unwrap().1,
        HighlightKind::ActiveSearchMatch
    );
    assert_eq!(
        app.page_search_hits(PageIndex::new(1)).next().unwrap().1,
        HighlightKind::SearchMatch
    );
    assert_eq!(app.page_search_hits(PageIndex::new(2)).count(), 0);
    for (button, index) in [("上一个", 1), ("下一个", 0), ("下一个", 1)] {
        click(&mut app, &ctx, button);
        frame(&mut app, &ctx, Default::default());
        assert_eq!(app.visible_search_hits().1, Some(index));
        assert_eq!(
            app.page_search_hits(PageIndex::new(index as u32))
                .next()
                .unwrap()
                .1,
            HighlightKind::ActiveSearchMatch
        );
        assert_eq!(
            app.session.as_ref().unwrap().state().current_page.get(),
            index as u32
        );
    }
    press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
    assert!(!app.search_open && app.visible_search_hits().0.is_empty());
    press(&mut app, &ctx, Key::F, ctrl);
    assert_eq!(app.visible_search_hits().1, Some(1));
    press(&mut app, &ctx, Key::A, ctrl);
    press(&mut app, &ctx, Key::Backspace, Modifiers::NONE);
    assert!(app.search_input.is_empty());
    assert_eq!(app.visible_search_hits(), (&[][..], None));
    type_text(&mut app, &ctx, "a");
    press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
    finish(&mut app, &ctx);
    assert_eq!(app.visible_search_hits().0.len(), 2);
    click(&mut app, &ctx, "关闭");
    assert!(!app.search_open && app.visible_search_hits().0.is_empty());
    press(&mut app, &ctx, Key::F, ctrl);
    type_text(&mut app, &ctx, "z");
    assert!(matches!(app.search.results, SearchResults::Idle));
    assert_eq!(app.visible_search_hits(), (&[][..], None));
    click(&mut app, &ctx, "查找");
    finish(&mut app, &ctx);
    assert!(matches!(app.search.results, SearchResults::NotFound));
    app.open(&pdf, None);
    assert!(!app.search_open && app.search_input.is_empty());
    assert!(matches!(app.search.results, SearchResults::Idle));
}

#[test]
fn partial_hits_cancel_and_never_follow_a_new_query_or_document() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::SearchLong.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ctx = egui::Context::default();
    frame(
        &mut app,
        &ctx,
        RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280., 760.),
            )),
            ..Default::default()
        },
    );
    let ctrl = Modifiers::CTRL | Modifiers::COMMAND;
    press(&mut app, &ctx, Key::F, ctrl);
    type_text(&mut app, &ctx, "fox");
    press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
    let start = std::time::Instant::now();
    while app.visible_search_hits().0.is_empty() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::sleep(std::time::Duration::from_millis(2));
        frame(&mut app, &ctx, Default::default());
    }
    let (scanned, total) = app.search.progress().unwrap();
    assert_eq!(total, 500);
    assert_eq!(app.visible_search_hits().0.len(), scanned as usize * 40);
    click(&mut app, &ctx, "下一个");
    assert_eq!(app.visible_search_hits().1, Some(1));
    click(&mut app, &ctx, "取消");
    assert!(app.search.progress().is_none() && app.visible_search_hits().0.is_empty());
    assert_eq!(app.search_input, "fox");
    click(&mut app, &ctx, "查找");
    press(&mut app, &ctx, Key::Escape, Modifiers::NONE);
    assert!(app.search.progress().is_none() && !app.search_open);
    press(&mut app, &ctx, Key::F, ctrl);
    assert!(app.visible_search_hits().0.is_empty());
    press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
    assert!(app.search.progress().is_some());
    // 返回输入框并改词，未提交时也必须停止当前任务。
    ctx.memory_mut(|m| m.request_focus(egui::Id::unique("document-search")));
    type_text(&mut app, &ctx, "z");
    assert!(app.search.progress().is_none() && app.visible_search_hits().0.is_empty());
    press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
    assert!(app.search.progress().is_some());
    app.open(&Sample::Search.write(&dir.0).unwrap(), None);
    assert!(app.search.worker.is_none());
    assert!(app.search_input.is_empty() && app.commands.is_empty());
    press(&mut app, &ctx, Key::F, ctrl);
    type_text(&mut app, &ctx, "İ");
    press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
    finish(&mut app, &ctx);
    assert_eq!(app.visible_search_hits().0.len(), 3);
}

#[test]
fn pdf_writeback_stops_search_but_notes_keep_the_same_session() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let mut app = reader();
    app.open(&Sample::Many.write(&dir.0).unwrap(), None);
    app.search_input = "Page".into();
    app.search_open = true;
    app.search
        .start(app.session.as_ref().unwrap(), app.search_input.clone())
        .unwrap();
    crate::app::test_support::add_text_preview(&mut app, "笔记");
    app.save_in_place_now().unwrap();
    assert!(app.search.progress().is_some());
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    app.save_in_place_now().unwrap();
    assert!(app.search.worker.is_none());
    assert_eq!(app.search_input, "Page");
    assert!(app.visible_search_hits().0.is_empty());
}

#[test]
fn failed_query_cannot_leave_previous_highlights_or_jump_targets() {
    let mut app = reader();
    app.search_open = true;
    app.search.results = SearchResults::Matches {
        active: 0,
        hits: vec![SearchHit {
            page: PageIndex::FIRST,
            range: TextRange::new(1, 2),
            rects: vec![Rect::new(20., 40., 8., 12.)],
        }],
    };
    app.goto_hit(0);
    assert!(matches!(
        app.commands.last(),
        Some(ViewerCommand::CenterOnPagePoint { point, .. }) if *point == Point::new(24., 46.)
    ));
    app.commands.clear();
    let layer = pdfcore::testkit::MemoryTextLayer::new(Arc::new(vec![]));
    let mut worker = Worker::new(Arc::new(layer), 1).unwrap();
    worker.start("A".into()).unwrap();
    app.search.worker = Some(worker);
    let ctx = egui::Context::default();
    let start = std::time::Instant::now();
    while app.search.progress().is_some() {
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        std::thread::yield_now();
        app.poll_search(&ctx);
    }
    assert!(matches!(app.search.results, SearchResults::Failed(_)));
    assert_eq!(app.visible_search_hits(), (&[][..], None));
    app.goto_hit(0);
    assert!(app.commands.is_empty());
}
