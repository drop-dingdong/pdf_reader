use super::*;
use crate::app::replay::samples::Sample;
use crate::app::test_support::{frame, reader, Scratch};
use std::time::{Duration, Instant};

// egui 的分配表每个纹理 ID 只有一项，包含历史等其它持有者，排除页面和字体。
fn allocated(ctx: &egui::Context) -> (usize, usize) {
    ctx.tex_manager()
        .read()
        .allocated()
        .filter(|(_, meta)| {
            ["custom-image-", "dest-image-", "dest-hover-"]
                .iter()
                .any(|prefix| meta.name.starts_with(prefix))
        })
        .fold((0, 0), |(n, bytes), (_, meta)| {
            (n + 1, bytes + meta.bytes_used())
        })
}

fn wait_for_image(
    app: &mut PdfReaderApp,
    ctx: &egui::Context,
    id: u64,
) -> (egui::TextureId, [usize; 2]) {
    let start = Instant::now();
    loop {
        frame(app, ctx, Default::default());
        let win = app.floats.iter().find(|f| f.id == id).unwrap();
        if let FloatContent::Image(texture) = &win.content {
            return (texture.id(), texture.size());
        }
        assert!(start.elapsed() < Duration::from_secs(8), "等待浮窗图像超时");
        std::thread::sleep(Duration::from_millis(3));
    }
}

#[test]
#[ignore = "测量图片预览和引用点的纹理占用，需要 PDFium"]
fn snapshot_residency() {
    let _guard = crate::pdfium_test_lock();
    backend_pdfium::pdfium().unwrap();
    let dir = Scratch::new();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&Sample::Preview.write(&dir.0).unwrap(), None);
    let sample = app.custom_previews[0].clone();
    let page = sample.page;
    let mut peak = (0, 0);
    for i in 0..16 {
        let mut p = sample.clone();
        p.rect.x += i as f32;
        let id = if i < 8 {
            p.id = app.allocate_preview_id(page);
            p.image_id = new_image_id("custom");
            let key = p.key();
            app.custom_previews.insert(key, p);
            app.activate_custom_preview(key, None);
            app.floats.last().unwrap().id
        } else {
            let marks = &mut app.dest_marks[0];
            let index = marks.len();
            marks.push(DestMark {
                point: p.point,
                rect: p.rect,
                body_size: p.body_size,
                scale: p.scale,
                image_id: new_image_id("dest"),
                image_revision: 1,
            });
            app.add_test_float();
            let window = app.floats.last_mut().unwrap();
            window.origin = Some((page, index));
            window.body = p.body_size;
            window.id
        };
        let (_, size) = wait_for_image(&mut app, &ctx, id);
        peak = peak.max(allocated(&ctx));
        app.close_float(id);
        frame(&mut app, &ctx, Default::default());
        let (count, bytes) = allocated(&ctx);
        assert!(bytes as u64 <= IDLE_BYTES && count <= IDLE_COUNT);
        eprintln!(
            "{} size={size:?} peak={peak:?} closed={:?}",
            i + 1,
            allocated(&ctx)
        );
    }
}

fn texture(ctx: &egui::Context, size: [usize; 2]) -> egui::TextureHandle {
    ctx.load_texture(
        "custom-image-test",
        egui::ColorImage::filled(size, Color32::WHITE),
        Default::default(),
    )
}

fn churn(app: &mut PdfReaderApp, ctx: &egui::Context) {
    for index in 100..=100 + IDLE_COUNT {
        app.snapshots.insert(
            SnapshotKey::Dest(PageIndex::FIRST, index),
            texture(ctx, [4, 4]),
        );
        app.trim_snapshots();
    }
}

#[test]
fn idle_limits_protect_hover_pinned_and_standalone_images() {
    let mut app = reader();
    let ctx = egui::Context::default();
    let page = PageIndex::FIRST;
    let key = PreviewKey { page, id: 5 };
    let custom = SnapshotKey::Custom(key);
    let dest = SnapshotKey::Dest(page, 0);
    app.custom_hover = Some((key, egui::Rect::ZERO));
    app.hover_tip = Some(HoverTip {
        target: (page, 0),
        anchor: egui::Pos2::ZERO,
        rect: None,
    });
    app.snapshots.insert(custom, texture(&ctx, [4, 4]));
    app.snapshots.insert(dest, texture(&ctx, [4, 4]));
    app.add_test_float();
    let plain = texture(&ctx, [4, 4]);
    let plain_id = plain.id();
    app.floats[0].content = FloatContent::Image(plain);
    churn(&mut app, &ctx);
    assert_eq!(allocated(&ctx).0, IDLE_COUNT + 3);
    app.custom_hover = None;
    app.hover_tip = None;
    app.add_test_float();
    let win = app.floats.last_mut().unwrap();
    win.origin = Some((page, 0));
    win.content = FloatContent::Image(app.snapshots.get(dest).unwrap().clone());
    let id = win.id;
    churn(&mut app, &ctx);
    assert!(app.snapshots.get(custom).is_none());
    assert!(app.snapshots.get(dest).is_some());
    assert_eq!(allocated(&ctx).0, IDLE_COUNT + 2);
    app.close_float(id);
    churn(&mut app, &ctx);
    assert!(app.snapshots.get(dest).is_none());
    assert!(ctx.tex_manager().read().meta(plain_id).is_some());
    app.close_float(app.floats[0].id);
    assert_eq!(allocated(&ctx).0, IDLE_COUNT);
}

#[test]
fn oversized_texture_leaves_only_after_last_window_closes() {
    let mut app = reader();
    let ctx = egui::Context::default();
    let key = PreviewKey {
        page: PageIndex::FIRST,
        id: 1,
    };
    ctx.run_ui(
        egui::RawInput {
            max_texture_side: Some(4096),
            ..Default::default()
        },
        |_| {},
    )
    .drop_without_applying_deltas();
    let texture = texture(&ctx, [2048, 2049]);
    let id = texture.id();
    app.snapshots.insert(SnapshotKey::Custom(key), texture);
    for _ in 0..2 {
        app.add_test_float();
        let win = app.floats.last_mut().unwrap();
        win.owner = FloatOwner::Custom(key);
        win.content =
            FloatContent::Image(app.snapshots.get(SnapshotKey::Custom(key)).unwrap().clone());
    }
    app.close_float(app.floats[0].id);
    app.trim_snapshots();
    assert!(app.snapshots.get(SnapshotKey::Custom(key)).is_some());
    assert_eq!(allocated(&ctx).0, 1);
    app.close_float(app.floats[0].id);
    app.trim_snapshots();
    assert!(ctx.tex_manager().read().meta(id).is_none());
}

#[test]
fn preview_history_rebuilds_images_without_pinning_old_textures() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&Sample::Preview.write(&dir.0).unwrap(), None);
    app.custom_previews[0].scale = 1.0;
    let preview = app.custom_previews[0].clone();
    let key = preview.key();
    let session = app.session.as_ref().unwrap();
    assert!(PdfReaderApp::preview_region(session, key.page, preview.rect, 1.0).is_some());
    assert!(
        PdfReaderApp::preview_region(session, key.page, Rect::new(0.0, 0.0, 0.0, 4.0), 1.0)
            .is_none()
    );
    app.activate_custom_preview(key, None);
    let id = app.floats[0].id;
    let (old, size) = wait_for_image(&mut app, &ctx, id);
    let mut after = preview.clone();
    after.rect.width *= 0.5;
    after.image_revision += 1;
    app.apply_edit(
        AppEdit::ReplacePreview {
            key,
            before: Arc::new(preview),
            after: Arc::new(after),
        },
        true,
    );
    assert!(ctx.tex_manager().read().meta(old).is_none());
    let (smaller, small) = wait_for_image(&mut app, &ctx, id);
    assert!(small[0] < size[0]);
    app.undo_edit();
    assert!(ctx.tex_manager().read().meta(smaller).is_none());
    assert_eq!(wait_for_image(&mut app, &ctx, id).1, size);
    app.redo_edit();
    assert_eq!(wait_for_image(&mut app, &ctx, id).1, small);
    app.delete_custom_preview(key);
    assert_eq!(allocated(&ctx).0, 0);
    app.undo_edit();
    app.activate_custom_preview(key, None);
    let id = app.floats[0].id;
    let (new, restored) = wait_for_image(&mut app, &ctx, id);
    assert_eq!(restored, small);
    app.close_float(id);
    app.trim_snapshots();
    churn(&mut app, &ctx);
    assert!(ctx.tex_manager().read().meta(new).is_none());
    app.activate_custom_preview(key, None);
    let id = app.floats[0].id;
    assert_eq!(wait_for_image(&mut app, &ctx, id).1, small);
    app.open(&Sample::A4.write(&dir.0).unwrap(), None);
    assert_eq!(allocated(&ctx).0, 0);
}

#[test]
fn non_rebuildable_capture_survives_eviction_delete_and_undo() {
    let mut app = reader();
    let ctx = egui::Context::default();
    crate::app::test_support::add_text_preview(&mut app, "");
    let preview = &mut app.custom_previews[0];
    preview.kind = CustomKind::Image;
    let key = preview.key();
    let original = texture(&ctx, [1, 2]);
    let id = original.id();
    preview.fallback = Some(original);
    app.delete_custom_preview(key);
    churn(&mut app, &ctx);
    app.undo_edit();
    assert_eq!(app.custom_snapshot(key).unwrap().id(), id);
    app.activate_custom_preview(key, None);
    assert!(matches!(&app.floats[0].content,FloatContent::Image(t) if t.id()==id));
}

#[test]
fn markdown_only_does_not_upload_a_second_preview_texture() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&Sample::Preview.write(&dir.0).unwrap(), None);
    app.markdown_floats = true;
    app.custom_previews[0].scale = 1.0;
    let p = &app.custom_previews[0];
    let reference = crate::image_store::ImageRef {
        record_id: p.image_id.clone(),
        revision: p.image_revision,
    };
    let uri = crate::image_store::image_uri(&reference.record_id, reference.revision);
    crate::app::test_support::add_text_preview(&mut app, &format!("![test]({uri})"));
    app.activate_custom_preview(app.custom_previews[1].key(), None);
    let start = Instant::now();
    while app.markdown.images.get(&reference).is_none() {
        frame(&mut app, &ctx, Default::default());
        assert!(
            start.elapsed() < Duration::from_secs(8),
            "Markdown 缺少 PNG"
        );
        std::thread::sleep(Duration::from_millis(3));
    }
    assert_eq!(allocated(&ctx).0, 0);
    assert!(app.snapshots.textures.is_empty());
}

#[test]
fn dest_reselection_and_undo_refresh_the_same_window() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&Sample::Preview.write(&dir.0).unwrap(), None);
    let p = &app.custom_previews[0];
    let page = p.page;
    let before = DestMark {
        point: p.point,
        rect: p.rect,
        body_size: p.body_size,
        scale: 1.0,
        image_id: new_image_id("dest"),
        image_revision: 1,
    };
    let index = app.dest_marks[0].len();
    app.dest_marks[0].push(before.clone());
    app.add_test_float();
    app.floats[0].origin = Some((page, index));
    let id = app.floats[0].id;
    let (old, size) = wait_for_image(&mut app, &ctx, id);
    let mut after = before.clone();
    after.rect.height *= 0.5;
    after.image_revision += 1;
    app.apply_edit(
        AppEdit::EditDestMark {
            page,
            index,
            before: Arc::new(before),
            after: Arc::new(after),
        },
        true,
    );
    assert!(ctx.tex_manager().read().meta(old).is_none());
    let (edited, new_size) = wait_for_image(&mut app, &ctx, id);
    assert!(new_size[1] < size[1]);
    app.undo_edit();
    assert!(ctx.tex_manager().read().meta(edited).is_none());
    assert_eq!(wait_for_image(&mut app, &ctx, id).1, size);
}

#[test]
fn six_page_sample_reloads_the_first_preview_after_eviction() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&Sample::Snapshots.write(&dir.0).unwrap(), None);
    assert_eq!(app.custom_previews.len(), 6);
    // 降低测试的 PNG 编码成本。用条目上限触发回收，手工样本仍用 800%。
    for p in app.custom_previews.values_mut() {
        p.scale = 1.0;
    }
    let mut first = None;
    for i in [0, 1, 2, 3, 4, 5, 0] {
        let p = &app.custom_previews[i];
        assert_eq!(p.page.get() as usize, i);
        let reference = crate::image_store::ImageRef {
            record_id: p.image_id.clone(),
            revision: p.image_revision,
        };
        app.activate_custom_preview(p.key(), None);
        let id = app.floats[0].id;
        let (texture, _) = wait_for_image(&mut app, &ctx, id);
        let png = app.markdown.images.get(&reference).unwrap();
        app.close_float(id);
        app.trim_snapshots();
        if let Some((original, ref pixels)) = first {
            if i == 0 {
                assert_ne!(texture, original);
                assert_eq!(&png, pixels);
            } else {
                assert_ne!(&png, pixels);
            }
        } else {
            first = Some((texture, png));
            app.markdown.images.remove_record(&reference.record_id);
            churn(&mut app, &ctx);
        }
    }
}

#[test]
fn snapshot_waiting_is_quiet_and_failures_clear_on_retry() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&Sample::Preview.write(&dir.0).unwrap(), None);
    let mut session = app.session.take().unwrap();
    let preview = app.custom_previews[0].clone();
    let key = preview.key();
    let custom = SnapshotKey::Custom(key);
    let page = key.page;
    let index = app.dest_marks[page.get() as usize].len();
    app.dest_marks[page.get() as usize].push(DestMark {
        point: preview.point,
        rect: preview.rect,
        body_size: preview.body_size,
        scale: preview.scale,
        image_id: new_image_id("dest"),
        image_revision: 1,
    });
    let dest = SnapshotKey::Dest(page, index);
    app.hover_tip = Some(HoverTip {
        target: (page, index),
        anchor: egui::pos2(350.0, 230.0),
        rect: None,
    });
    let rect = egui::Rect::from_min_size(egui::pos2(30.0, 40.0), egui::vec2(260.0, 140.0));
    let canvas = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850.0, 600.0));
    let id = app.spawn_custom_float(key, rect).unwrap();
    app.message = "已复制引用链接".into();
    let draw = |app: &mut PdfReaderApp| {
        let out = ctx.run_ui(Default::default(), |ui| {
            app.draw_floats(ui, canvas);
            app.draw_hover_preview(ui, canvas);
        });
        let texts = out
            .shapes
            .iter()
            .filter_map(|s| match &s.shape {
                egui::Shape::Text(t) => Some(t.galley.text().to_owned()),
                _ => None,
            })
            .collect::<Vec<_>>();
        out.drop_without_applying_deltas();
        texts
    };
    let texts = draw(&mut app);
    assert!(texts.iter().any(|t| t == "正在加载预览…"));
    assert_eq!(app.message, "已复制引用链接");
    // 无效区域是确定失败。修正后，块尚未完成时必须清除旧警告。
    for area in [Rect::new(0.0, 0.0, 0.0, 0.0), preview.rect] {
        app.custom_previews[0].rect = area;
        app.dest_marks[page.get() as usize][index].rect = area;
        for target in [custom, dest] {
            app.render_snapshot(&mut session, target, Some(&ctx));
            assert_eq!(app.snapshots.failure(target).is_some(), area.width == 0.0);
        }
        let texts = draw(&mut app);
        assert_eq!(
            texts.iter().filter(|t| t.contains("预览区域无效")).count(),
            if area.width == 0.0 { 2 } else { 0 }
        );
    }
    app.session = Some(session);
    wait_for_image(&mut app, &ctx, id);
    assert!(app.snapshots.failure(custom).is_none());
}
