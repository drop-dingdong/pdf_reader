use super::*;
use crate::history::History;
use pdfcore::annotation::{Annotation, AnnotationKind};

fn body(n: usize) -> AppEdit {
    AppEdit::SetBody {
        id: AnnotationId(1),
        page: PageIndex::FIRST,
        before: Some("a".repeat(n)),
        after: Some("b".repeat(n)),
    }
}

fn ink() -> Annotation {
    let points: Vec<_> = (0..256).map(|i| Point::new(i as f32, 1.0)).collect();
    let mut annotation = Annotation::new(
        PageIndex::FIRST,
        AnnotationKind::Ink {
            points: points.clone(),
            width: 2.0,
        },
    )
    .unwrap();
    annotation.extra_ink_strokes = vec![points; 7];
    annotation
}

fn preview() -> CustomPreview {
    CustomPreview {
        id: 1,
        page: PageIndex::FIRST,
        point: Point::new(1.0, 2.0),
        rect: Rect::new(1.0, 2.0, 3.0, 4.0),
        kind: CustomKind::Image,
        title: "图片".into(),
        text: None,
        fallback: None,
        body_size: egui::vec2(80.0, 90.0),
        scale: 1.0,
        image_id: "custom-001".into(),
        image_revision: 1,
    }
}

#[test]
#[ignore = "历史计费和裁剪开销测量"]
fn history_budget_profile() {
    for (name, make) in [
        ("short", (|| body(32)) as fn() -> AppEdit),
        ("long", || body(512 * 1024)),
        ("ink", || AppEdit::DeleteAnnotation { annotation: ink() }),
        ("move", || {
            let a = ink();
            let points = a.kind.ink().unwrap().0;
            AppEdit::MoveAnnotation {
                id: a.id,
                page: a.page,
                before: points.to_vec(),
                after: points.to_vec(),
            }
        }),
        ("image", || AppEdit::AddPreview {
            key: preview().key(),
            position: 0,
            preview: Arc::new(preview()),
        }),
    ] {
        let edit = make();
        let description = edit.describe();
        eprintln!("{name} weight={}", edit.weight(description.capacity()));
    }
    for limit in [256, 4096] {
        let mut h = History::new();
        h.set_cap(limit);
        let command = AppEdit::ResizePreview {
            key: preview().key(),
            before: egui::Vec2::ZERO,
            after: egui::vec2(100.0, 120.0),
        };
        for _ in 0..limit {
            h.push_tagged("resize", command.clone(), 1, false);
        }
        let start = std::time::Instant::now();
        for _ in 0..10000 {
            h.push_tagged("resize", command.clone(), 1, false);
        }
        let elapsed = start.elapsed();
        eprintln!("limit={limit} us={}", elapsed.as_micros());
        assert_eq!((h.len(), h.dropped()), (limit, 10000));
    }
}

#[test]
fn weight_counts_both_versions_geometry_and_reserved_buffers() {
    let slot = size_of::<crate::history::Entry<AppEdit>>();
    assert_eq!(body(512 * 1024).weight(64), slot + 64 + 1024 * 1024);
    let key = preview().key();
    let text = AppEdit::SetPreviewBody {
        key,
        before: None,
        after: Some(String::with_capacity(4096)),
    };
    assert_eq!(text.weight(0), slot + 4096);
    let title = AppEdit::SetPreviewTitle {
        key,
        before: "甲".into(),
        after: "乙乙".into(),
    };
    assert_eq!(title.weight(0), slot + 9);
    let mut a = ink();
    a.body = Some("text".into());
    a.author = Some("writer".into());
    let stroke_data = 8 * 256 * size_of::<Point>() + 7 * size_of::<Vec<Point>>() + 10;
    let edit = AppEdit::MoveAnnotation {
        id: a.id,
        page: a.page,
        before: Vec::with_capacity(150),
        after: Vec::with_capacity(200),
    };
    assert_eq!(edit.weight(0), slot + 350 * size_of::<Point>());
    assert_eq!(
        AppEdit::DeleteAnnotation { annotation: a }.weight(0),
        slot + stroke_data
    );
    let mut quads = Vec::with_capacity(500);
    quads.push(Rect::new(1.0, 1.0, 5.0, 5.0));
    let highlight = Annotation::new(key.page, AnnotationKind::Highlight { quads }).unwrap();
    let edit = AppEdit::AddAnnotation {
        annotation: highlight,
    };
    assert_eq!(edit.weight(0), slot + 500 * size_of::<Rect>());
}

#[test]
fn only_fallback_images_charge_pixel_bytes_to_history() {
    let mut p = preview();
    let weight = |p: CustomPreview| {
        AppEdit::AddPreview {
            key: p.key(),
            position: 0,
            preview: Arc::new(p),
        }
        .weight(0)
    };
    let original = weight(p.clone());
    assert!(original < 2048);
    let ctx = egui::Context::default();
    p.fallback = Some(ctx.load_texture(
        "retained",
        egui::ColorImage::filled([80, 90], Color32::WHITE),
        Default::default(),
    ));
    assert_eq!(weight(p), original + 80 * 90 * 4);
}

#[test]
fn mixed_edits_return_to_saved_boundary_after_eviction() {
    let mut app = test_support::reader();
    app.history.set_cap(1);
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    app.reset_save_point(false);
    let saved = app.history.current_pdf_revision();
    test_support::add_text_preview(&mut app, "memo");
    assert_eq!(app.history.dropped(), 1);
    assert_eq!(
        app.changes(),
        Changes {
            pdf: false,
            data: true
        }
    );
    app.undo_edit();
    assert!(!app.is_dirty());
    assert_eq!(app.history.current_pdf_revision(), saved);
    app.redo_edit();
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    assert_eq!(
        app.changes(),
        Changes {
            pdf: true,
            data: true
        }
    );
    app.undo_edit();
    assert_eq!(
        app.changes(),
        Changes {
            pdf: false,
            data: true
        }
    );
    let key = app.custom_previews[0].key();
    assert!(app.commit_body_edit(FloatOwner::Custom(key), &"x".repeat(256 * 1024)));
    assert!(app.history.estimated_bytes() > 256 * 1024);
    assert!(!app.history.can_redo());
    assert_eq!(app.history.current_pdf_revision(), saved);
    app.undo_edit();
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("memo"));
    assert_eq!(
        app.changes(),
        Changes {
            pdf: false,
            data: true
        }
    );
    assert!(!app.history.can_undo());
}

#[test]
fn data_save_breaks_resize_merge_even_within_one_second() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = test_support::Scratch::new();
    let mut app = PdfReaderApp::new_headless(
        crate::clock::Clock::manual(),
        crate::diag::diagnostics_for_tests(),
        None,
    );
    let path = replay::samples::Sample::A4.write(&dir.0).unwrap();
    app.open(&path, None);
    test_support::add_text_preview(&mut app, "memo");
    let key = app.custom_previews[0].key();
    let start = app.custom_previews[0].body_size;
    let saved = start + egui::vec2(20.0, 30.0);
    app.apply_preview_resize(key, start, saved);
    app.save_in_place_now().unwrap();
    assert!(!app.is_dirty());
    let bytes = app.history.estimated_bytes();
    let temp = saved * 1.1;
    let end = saved * 1.2;
    app.apply_preview_resize(key, saved, temp);
    let after = app.history.estimated_bytes();
    assert!(after > bytes);
    app.apply_preview_resize(key, temp, end);
    assert_eq!(app.history.estimated_bytes(), after);
    app.undo_edit();
    assert_eq!(app.custom_previews[0].body_size, saved);
    assert!(!app.is_dirty());
    app.redo_edit();
    assert_eq!(app.custom_previews[0].body_size, end);
    assert_eq!(
        app.changes(),
        Changes {
            pdf: false,
            data: true
        }
    );
}

#[test]
fn history_window_shows_all_redo_steps() {
    let mut app = test_support::reader();
    app.seed_ink_strokes(PageIndex::FIRST, 3, 2.0);
    app.undo_edit();
    app.undo_edit();
    let ctx = egui::Context::default();
    for _ in 0..3 {
        let output = ctx.run_ui(Default::default(), |ui| app.draw_history_window(ui.ctx()));
        let correct=output.shapes.iter().any(|item| matches!(&item.shape,egui::Shape::Text(t) if t.galley.text()=="可撤销 1 步 · 可重做 2 步"));
        output.drop_without_applying_deltas();
        if correct {
            return;
        }
    }
    panic!("历史窗口没有显示完整步数");
}
