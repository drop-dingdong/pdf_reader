//! 只测真实笔画绘制、遮罩生成和 egui 三角化。无窗口，不包含 GPU 执行或 PDF 页面渲染。
use super::InkMasks;
use crate::app::{canvas::CanvasPaint, paint::paint_ink};
use eframe::egui;
use pdfcore::prelude::*;
use std::time::Instant;

fn strokes(n: usize) -> Vec<Vec<Point>> {
    (0..n)
        .map(|i| {
            let x = 5. + (i % 40) as f32 * 46.;
            let y = 16. + (i / 40) as f32 * 36.;
            (0..16)
                .map(|k| {
                    let wave = ((k * 7 + i * 11) % 23) as f32 - 11.;
                    Point::new(x + k as f32 * 2.5, 1600. - y - wave)
                })
                .collect()
        })
        .collect()
}

#[test]
#[ignore = "手动运行密集笔画计时"]
fn dense_ink_frames() {
    for (n, alpha, ppp) in [
        (100, 89, 1.),
        (1000, 255, 1.),
        (1000, 89, 1.),
        (1000, 89, 2.),
    ] {
        let lines = strokes(n);
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(ppp);
        ctx.run_ui(Default::default(), |_| {})
            .drop_without_applying_deltas();
        let placement = PagePlacement::new(
            PageIndex::FIRST,
            Rect::new(0., 0., 1920., 1600.),
            Scale::from_zoom(1.),
            Rotation::None,
            Size::new(1920., 1600.),
        );
        let color = egui::Color32::from_rgba_unmultiplied(35, 125, 94, alpha);
        let mut masks = InkMasks::default();
        for mode in ["cold", "static", "scroll", "fractional"] {
            let mut measures = Vec::new();
            for frame in 0..7 {
                let scroll_y = match mode {
                    "cold" => {
                        masks = InkMasks::default();
                        0.
                    }
                    "static" => 0.,
                    "scroll" => (frame + 1) as f32 * 7.,
                    _ => 49. + (frame + 1) as f32 * 7.375,
                };
                let start = Instant::now();
                let mut out = ctx.run_ui(Default::default(), |ui| {
                    let paint = CanvasPaint {
                        painter: ui.painter().clone(),
                        canvas: egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(1920., 1080.),
                        ),
                        scroll: Vec2::new(0., scroll_y),
                    };
                    for line in &lines {
                        paint_ink(&paint, &mut masks, &placement, line, 2., color);
                    }
                    masks.finish_frame();
                });
                assert_eq!(out.pixels_per_point, ppp);
                if alpha < 255 && mode == "cold" {
                    assert!(masks.entries.len() >= n * 9 / 10);
                }
                let meshes = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
                let elapsed = start.elapsed().as_micros();
                let uploads: Vec<_> = out
                    .textures_delta
                    .set
                    .iter()
                    .filter(|(id, _)| **id != egui::TextureId::default())
                    .collect();
                let bytes: usize = uploads
                    .iter()
                    .flat_map(|(_, deltas)| deltas.iter())
                    .map(|d| d.image.size().iter().product::<usize>() * 4)
                    .sum();
                measures.push((
                    elapsed,
                    uploads.len(),
                    bytes,
                    masks.entries.len(),
                    meshes.len(),
                ));
                out.drop_without_applying_deltas();
            }
            measures.sort_unstable();
            let (us, uploads, bytes, masks, batches) = measures[3];
            println!("INK n={n} alpha={alpha} ppp={ppp} {mode} us={us} uploads={uploads} bytes={bytes} masks={masks} batches={batches}");
        }
    }
}

/// 预热后连续放大再缩回，最后一直绘制到恢复精确比例。
#[test]
#[ignore = "手动运行千笔连续缩放计时"]
fn dense_ink_zoom() {
    let lines = strokes(1000);
    for ppp in [1., 2.] {
        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(ppp);
        ctx.run_ui(Default::default(), |_| {})
            .drop_without_applying_deltas();
        let mut masks = InkMasks::default();
        let color = egui::Color32::from_rgba_unmultiplied(35, 125, 94, 89);
        let mut frame = |zoom: f32, preview: bool| {
            let placement = PagePlacement::new(
                PageIndex::FIRST,
                Rect::new(0., 0., 1920. * zoom, 1600. * zoom),
                Scale::from_zoom(zoom),
                Rotation::None,
                Size::new(1920., 1600.),
            );
            let start = Instant::now();
            let mut out = ctx.run_ui(Default::default(), |ui| {
                let paint = CanvasPaint {
                    painter: ui.painter().clone(),
                    canvas: egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1920., 1080.)),
                    scroll: Vec2::ZERO,
                };
                masks.set_previewing(preview);
                for line in &lines {
                    paint_ink(&paint, &mut masks, &placement, line, 2., color);
                }
                masks.finish_frame();
            });
            let meshes = ctx.tessellate(std::mem::take(&mut out.shapes), out.pixels_per_point);
            assert!(!meshes.is_empty());
            let us = start.elapsed().as_micros();
            let uploads = out
                .textures_delta
                .set
                .keys()
                .filter(|id| **id != egui::TextureId::default())
                .count();
            out.drop_without_applying_deltas();
            (us, uploads)
        };
        frame(1., false);
        let mut samples = Vec::new();
        for zoom in [
            1.05, 1.10, 1.15, 1.20, 1.25, 1.30, 1.25, 1.20, 1.15, 1.10, 1.05, 1.,
        ] {
            samples.push(frame(zoom, true));
        }
        frame(1.15, true);
        let mut settle = Vec::new();
        for _ in 0..100 {
            let (time, uploads) = frame(1.15, false);
            if uploads == 0 {
                break;
            }
            settle.push(time);
        }
        assert!(settle.len() < 100);
        samples.sort_unstable();
        let median = (samples[5].0 + samples[6].0) / 2;
        let uploads: usize = samples.iter().map(|s| s.1).sum();
        println!("INK_ZOOM ppp={ppp} median_us={median} max_us={} uploads={uploads} settle_frames={} settle_max_us={:?}",samples[11].0,settle.len(),settle.iter().max());
    }
}
