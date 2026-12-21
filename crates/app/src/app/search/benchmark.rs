//! 独立进程运行一次查询，避免跨次分配器和 PDFium 的缓存影响。
use super::tests::{press, type_text};
use super::*;
use crate::app::replay::samples::Sample;
use crate::app::test_support::{frame, reader, Scratch};
use egui::{Key, Modifiers, RawInput};
use std::time::{Duration, Instant};

fn memory(key: &str) -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status
        .lines()
        .find_map(|line| line.strip_prefix(key))?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

#[test]
#[ignore = "手动运行 500 页 PDFium 全文搜索计时"]
fn long_document_search() {
    let _guard = crate::pdfium_test_lock();
    backend_pdfium::pdfium().unwrap();
    let dir = Scratch::new();
    let pdf = Sample::SearchLong.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert_eq!(app.session.as_ref().unwrap().page_count(), 500);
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
    for _ in 0..10 {
        std::thread::sleep(Duration::from_millis(10));
        frame(&mut app, &ctx, Default::default());
    }
    press(&mut app, &ctx, Key::F, Modifiers::CTRL | Modifiers::COMMAND);
    let query = std::env::var("SEARCH_TERM").unwrap_or_else(|_| "Chapter".into());
    type_text(&mut app, &ctx, &query);
    assert!(app.search_open);
    assert_eq!(app.search_input, query);
    let rss = memory("VmRSS:");
    let start = Instant::now();
    press(&mut app, &ctx, Key::Enter, Modifiers::NONE);
    let submit = start.elapsed();
    if let SearchResults::Failed(error) = &app.search.results {
        panic!("{error}");
    }

    let mut longest = submit;
    let mut first = None;
    let mut frames = 1;
    loop {
        if !app.visible_search_hits().0.is_empty() {
            first.get_or_insert(start.elapsed());
        }
        if app.search.progress().is_none() {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(120));
        std::thread::sleep(Duration::from_millis(8));
        let tick = Instant::now();
        frame(&mut app, &ctx, Default::default());
        longest = longest.max(tick.elapsed());
        frames += 1;
    }
    let total = start.elapsed();
    assert!(matches!(
        app.search.results,
        SearchResults::Matches { .. } | SearchResults::NotFound
    ));
    let mut settled = Vec::new();
    for _ in 0..15 {
        let tick = Instant::now();
        frame(&mut app, &ctx, Default::default());
        settled.push(tick.elapsed());
    }
    settled.sort();
    let hits = app.visible_search_hits().0.len();
    eprintln!("SEARCH {query:?} count={hits} submit={submit:.2?} first={first:.2?} total={total:.2?} frames={frames} longest={longest:.2?} settled_median={:.2?} rss_kib={rss:?} end_kib={:?} peak_kib={:?}",settled[7],memory("VmRSS:"),memory("VmHWM:"));
    match query.as_str() {
        "Chapter" => assert_eq!(hits, 500),
        "Chapter 0500" => assert_eq!(hits, 1),
        "absent" => assert_eq!(hits, 0),
        "fox" => assert_eq!(hits, 20000),
        "e" => assert_eq!(hits, 120500),
        _ => {}
    }
}
