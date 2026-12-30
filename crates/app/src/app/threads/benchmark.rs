//! 独立进程运行，计时不包括生成和打开样本。无 GPU。
use super::*;
use crate::app::test_support::{reader, Scratch};

const ROOT: AnnotationId = AnnotationId(1_700_000_000_000_000);
const LAST: AnnotationId = AnnotationId(ROOT.0 + 1000);

fn fixture() -> (Scratch, PdfReaderApp) {
    let dir = Scratch::new();
    let path = dir.0.join("long-thread.pdf");
    std::fs::write(&path, backend_pdfium::fixtures::long_thread_pdf()).unwrap();
    let mut app = reader();
    app.open(&path, None);
    assert!(app.error.is_none(), "{:?}", app.error);
    assert_eq!(app.threads.group(ROOT).len(), 1001);
    assert_eq!(app.threads.node(LAST).unwrap().depth, 20);
    app.markdown_floats = true;
    (dir, app)
}

fn measure(label: &str, n: usize, mut op: impl FnMut()) {
    let mut micros = Vec::new();
    for _ in 0..n {
        let start = Instant::now();
        op();
        micros.push(start.elapsed().as_micros());
    }
    micros.sort_unstable();
    println!("THREAD {label} us={} n={n}", micros[n / 2]);
}

fn draw(
    app: &mut PdfReaderApp,
    ctx: &egui::Context,
    sidebar: bool,
    scroll: bool,
) -> egui::FullOutput {
    let mut input = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(850., 600.),
        )),
        ..Default::default()
    };
    if scroll {
        input
            .events
            .push(egui::Event::PointerMoved(egui::pos2(150., 180.)));
        input.events.push(egui::Event::MouseWheel {
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Trackpad,
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0., -90.),
            modifiers: Default::default(),
        });
    }
    ctx.run_ui(input, |ui| {
        let mut session = app.session.take().unwrap();
        if sidebar {
            ui.set_width(350.);
            app.draw_annotation_list(ui, &mut session);
        } else {
            app.canvas_layer = ui.layer_id();
            app.ensure_markdown_image_owners(ui, &mut session);
            app.draw_floats(ui, ui.max_rect());
        }
        app.session = Some(session);
    })
}

fn frame(app: &mut PdfReaderApp, ctx: &egui::Context, sidebar: bool, scroll: bool) {
    draw(app, ctx, sidebar, scroll).drop_without_applying_deltas();
}

#[test]
fn scrolling_moves_the_visible_rows_in_both_lists() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let (_dir, mut app) = fixture();
    app.threads
        .expanded
        .extend(app.threads.group(ROOT).to_vec());
    app.open_annotation_note(ROOT, egui::pos2(10., 10.));
    for sidebar in [true, false] {
        let ctx = egui::Context::default();
        for _ in 0..3 {
            frame(&mut app, &ctx, sidebar, false);
        }
        let mut first = |scroll| {
            let out = draw(&mut app, &ctx, sidebar, scroll);
            let visible = out
                .shapes
                .iter()
                .filter_map(|s| {
                    let egui::Shape::Text(t) = &s.shape else {
                        return None;
                    };
                    if !s.clip_rect.contains(t.pos + t.galley.size() * 0.5) {
                        return None;
                    }
                    t.galley
                        .text()
                        .split_once("Post-")?
                        .1
                        .get(..4)?
                        .parse::<usize>()
                        .ok()
                })
                .min();
            out.drop_without_applying_deltas();
            visible
        };
        assert_eq!(first(false), Some(0), "sidebar={sidebar}");
        for _ in 0..9 {
            first(true);
        }
        assert!(first(false).is_some_and(|id| id > 0), "sidebar={sidebar}");
    }
}

#[test]
#[ignore = "长讨论串的独立性能测量，需 PDFium"]
fn long_thread_costs() {
    let _guard = crate::pdfium_test_lock();
    let (_dir, mut app) = fixture();
    let side = egui::Context::default();
    let float = egui::Context::default();
    measure("lookup", 9, || {
        for &id in app.threads.group(ROOT) {
            std::hint::black_box(app.annotations.get(id).unwrap());
        }
    });
    measure("sidebar_first", 1, || frame(&mut app, &side, true, false));
    measure("sidebar_closed", 9, || frame(&mut app, &side, true, false));
    app.threads
        .expanded
        .extend(app.threads.group(ROOT).to_vec());
    frame(&mut app, &side, true, false);
    measure("sidebar_scroll", 11, || frame(&mut app, &side, true, true));
    app.annotation_search = "Post-1000".into();
    measure("filter_first", 1, || frame(&mut app, &side, true, false));
    measure("filter_repeat", 9, || frame(&mut app, &side, true, false));
    app.annotation_search.clear();
    app.open_annotation_note(ROOT, egui::pos2(10., 10.));
    app.threads
        .folded
        .extend((1..=1000).step_by(20).map(|n| AnnotationId(ROOT.0 + n)));
    assert_eq!(app.threads.displayed(ROOT).count(), 51);
    frame(&mut app, &float, false, false);
    measure("float_folded", 7, || frame(&mut app, &float, false, false));
    app.threads.folded.clear();
    measure("float_expand", 1, || frame(&mut app, &float, false, false));
    measure("float_scroll", 9, || frame(&mut app, &float, false, true));
    measure("jump_frame", 1, || {
        app.open_annotation_note(LAST, egui::pos2(10., 10.));
        frame(&mut app, &float, false, false);
    });
    assert!(app.threads.scroll_to.is_none());
    measure("add_refresh", 1, || {
        app.commit_reply(LAST, "added").unwrap();
        frame(&mut app, &side, true, false);
    });
    measure("delete_refresh", 1, || {
        let id = *app.threads.group(ROOT).last().unwrap();
        assert!(app.delete_annotation(id));
        frame(&mut app, &side, true, false);
    });
    for _ in 0..5 {
        app.commit_reply(ROOT, "demo").unwrap();
    }
    measure("undo", 5, || app.undo_edit());
    assert_eq!(app.annotations.len(), 1001);
    let mut small = reader();
    small.seed_ink_strokes(PageIndex::FIRST, 1, 2.);
    let root = small.annotations.iter().next().unwrap().id;
    small.history.set_cap(4096);
    for _ in 0..200 {
        let id = small.commit_reply(root, "temp").unwrap();
        assert!(small.delete_annotation(id));
    }
    println!(
        "HISTORY active={} edges={} capacity={} entries={} bytes={} dropped={}",
        small.annotations.len(),
        small.threads.parents.len(),
        small.threads.parents.capacity(),
        small.history.len(),
        small.history.estimated_bytes(),
        small.history.dropped()
    );
}
