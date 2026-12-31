//! 半透明墨迹先按完整笔画算覆盖率，交叉、折返和圆角只着色一次。
//! 按旋转后的页内几何查找缓存；命中必须逐点相同，换色不影响覆盖率。
use eframe::egui::{self, Color32, Painter, Pos2, Rect};
use resvg::tiny_skia::{FillRule, LineCap, LineJoin, Mask, PathBuilder, Stroke, Transform};
use std::{
    collections::HashMap,
    hash::{DefaultHasher, Hasher},
};

// 避免放大或一页密集墨迹挤占页面纹理。超出预算的笔画仍可走矢量绘制。
const PIXEL_BUDGET: usize = 4 * 1024 * 1024;
const POINT_BUDGET: usize = 512 * 1024;
const MAX_MASKS: usize = 1024;
// 一帧达到其中一项后，其余已有预览的笔画延至下一帧细化。
const REFRESH_COUNT: usize = 32;
const REFRESH_PIXELS: usize = 64 * 1024;

#[derive(Default)]
pub(super) struct InkMasks {
    entries: HashMap<u64, Entry>,
    previewing: bool,
    pending: bool,
    refreshed: usize,
    refresh_pixels: usize,
    used: usize,
    pixels: usize,
    points: usize,
}

struct Entry {
    raster: Raster,
    visible: bool,
    points: Vec<Pos2>,
    width: f32,
    texture: egui::TextureHandle,
}

/// 短笔无需构造曲线轮廓。对每段只遍历包围盒，以像素中心到线段的
/// 距离近似边缘覆盖率。取最大值给出圆端、圆角，并避免重叠处反复混色。
fn short_stroke(points: &[Pos2], width: f32, w: usize, h: usize) -> Option<Mask> {
    let mut mask = Mask::new(w as u32, h as u32)?;
    let spread = 0.5 * (width + 1.);
    for pair in points.windows(2) {
        let [a, b] = [pair[0], pair[1]];
        let v = b - a;
        let length_sq = v.length_sq();
        let bounds = Rect::from_two_pos(a, b).expand(spread);
        let x0 = (bounds.min.x as usize).min(w);
        let x1 = (bounds.max.x.ceil() as usize).min(w);
        for y in bounds.min.y as usize..(bounds.max.y.ceil() as usize).min(h) {
            let row = &mut mask.data_mut()[y * w + x0..y * w + x1];
            let dy = (y as f32 + 0.5) - a.y;
            for (i, alpha) in row.iter_mut().enumerate() {
                let dx = ((x0 + i) as f32 + 0.5) - a.x;
                let t = if length_sq > 0. {
                    ((dx * v.x + dy * v.y) / length_sq).clamp(0., 1.)
                } else {
                    0.
                };
                let x = dx - t * v.x;
                let y = dy - t * v.y;
                let coverage = spread - (x * x + y * y).sqrt();
                *alpha = (*alpha).max((coverage * 255. + 0.5) as u8);
            }
        }
    }
    Some(mask)
}

fn coverage(points: &[Pos2], width: f32, [w, h]: [usize; 2]) -> Option<Mask> {
    let (start, rest) = points.split_first()?;
    // 限制逐像素遍历的工作量，超长线段和密集路径使用通用光栅器。
    if w.max(h) <= 128
        && points.len() <= 64
        && (1.0..=8.0).contains(&width)
        && points
            .windows(2)
            .all(|p| (p[0] - p[1]).abs().max_elem() <= 48.)
    {
        return short_stroke(points, width, w, h);
    }
    let mut path = PathBuilder::new();
    path.move_to(start.x, start.y);
    for p in rest {
        path.line_to(p.x, p.y);
    }
    let stroke = Stroke {
        width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        ..Stroke::default()
    };
    let outline = path.finish()?.stroke(&stroke, 1.)?;
    let mut mask = Mask::new(w as u32, h as u32)?;
    mask.fill_path(&outline, FillRule::Winding, true, Transform::identity());
    Some(mask)
}

/// 纹理记录在已旋转、未缩放的页内坐标系中。pixels 是在 density 下
/// 向外取整的物理像素范围，包含抗锯齿边缘，不能直接贴到笔画包围盒上。
#[derive(Clone, Copy, PartialEq)]
struct Raster {
    pixels: Rect,
    density: f32,
    width_px: f32,
    sample: f32,
    complete: bool,
}

impl Raster {
    fn size(self) -> [usize; 2] {
        let size = self.pixels.size() * self.sample;
        [size.x.ceil() as usize, size.y.ceil() as usize]
    }

    fn upload(self, painter: &Painter, points: &[Pos2]) -> Option<egui::TextureHandle> {
        let local: Vec<_> = points
            .iter()
            .map(|p| ((*p * self.density - self.pixels.min) * self.sample).to_pos2())
            .collect();
        let size = self.size();
        let mask = coverage(&local, self.width_px * self.sample, size)?;
        let pixels = mask
            .data()
            .iter()
            .copied()
            .map(Color32::from_white_alpha)
            .collect();
        Some(painter.ctx().load_texture(
            "ink-coverage",
            egui::ColorImage::new(size, pixels),
            egui::TextureOptions::LINEAR,
        ))
    }
}

impl Entry {
    fn draw(&self, painter: &Painter, zoom: f32, offset: egui::Vec2, color: Color32) {
        let r = self.raster;
        let rect = Rect::from_min_max(
            r.pixels.min / r.density * zoom,
            r.pixels.max / r.density * zoom,
        )
        .translate(offset);
        let [w, h] = self.texture.size();
        let uv_max = r.pixels.size() * r.sample / egui::vec2(w as f32, h as f32);
        painter.image(
            self.texture.id(),
            rect,
            Rect::from_min_max(Pos2::ZERO, uv_max.to_pos2()),
            color,
        );
    }
}

impl InkMasks {
    pub(super) fn set_previewing(&mut self, previewing: bool) {
        self.previewing = previewing;
    }

    /// 本帧仍有笔画待细化时，调用方只需请求一次重绘。
    pub(super) fn finish_frame(&mut self) -> bool {
        // 来回缩放时，暂时离开视口的笔画只能占用可见笔画剩下的预算。
        let keep = self.previewing && self.used > 0;
        self.entries.retain(|_, entry| {
            if std::mem::take(&mut entry.visible) {
                return true;
            }
            if !keep || !entry.raster.complete {
                return false;
            }
            let pixels = entry.texture.size().iter().product::<usize>();
            if self.used >= MAX_MASKS
                || self.pixels + pixels > PIXEL_BUDGET
                || self.points + entry.points.len() > POINT_BUDGET
            {
                return false;
            }
            self.used += 1;
            self.pixels += pixels;
            self.points += entry.points.len();
            true
        });
        self.used = 0;
        self.pixels = 0;
        self.points = 0;
        self.previewing = false;
        self.refreshed = 0;
        self.refresh_pixels = 0;
        std::mem::take(&mut self.pending)
    }

    /// points、width 使用未缩放的页内单位。返回 false 时由调用方绘制原折线。
    pub(super) fn paint(
        &mut self,
        painter: &Painter,
        points: &[Pos2],
        width: f32,
        color: Color32,
        offset: egui::Vec2,
        zoom: f32,
    ) -> bool {
        let ppp = painter.pixels_per_point();
        let density = zoom * ppp;
        let width_px = (width * zoom).max(1.) * ppp;
        let area = Rect::from_points(points);
        let full =
            Rect::from_min_max(area.min * density, area.max * density).expand(width_px * 0.5 + 1.);
        let clip = painter.clip_rect().translate(-offset);
        let clipped = full.intersect(Rect::from_min_max(clip.min * ppp, clip.max * ppp));
        if !clipped.is_positive() || !full.is_finite() {
            return true;
        }
        let bounds = if full.size().max_elem() <= 128. {
            full
        } else {
            clipped
        };
        let pixels = Rect::from_min_max(bounds.min.floor(), bounds.max.ceil());
        let side = painter.ctx().input(|i| i.max_texture_side.min(2048));
        let target = Raster {
            pixels,
            density,
            width_px,
            sample: (side as f32 / pixels.size().max_elem()).min(1.),
            complete: bounds == full,
        };
        let size = target.size();
        if size.contains(&0) || self.used >= MAX_MASKS || self.points + points.len() > POINT_BUDGET
        {
            return false;
        }

        // 哈希只定位候选。旋转或移动后的路径、不同线宽均须重新核对。
        let mut hash = DefaultHasher::new();
        hash.write_u32(width.to_bits());
        for p in points {
            hash.write_u32(p.x.to_bits());
            hash.write_u32(p.y.to_bits());
        }
        let key = hash.finish();
        let entry = self
            .entries
            .get_mut(&key)
            .filter(|e| e.width == width && e.points == points);
        let mut refresh = false;
        if let Some(entry) = entry {
            let old = entry.raster;
            let [w, h] = entry.texture.size();
            let exact = old == target;
            // 裁过的纹理不能代表完整路径。限制比例，避免极端放大或缩小后边缘严重失真。
            let reusable = old.complete
                && old.density != density
                && w.max(h) <= side
                && (0.5..=2.).contains(&(density / old.density));
            let defer = self.previewing
                || self.refreshed >= REFRESH_COUNT
                || self.refresh_pixels >= REFRESH_PIXELS;
            if (exact || (reusable && defer)) && self.pixels + w * h <= PIXEL_BUDGET {
                entry.visible = true;
                entry.draw(painter, zoom, offset, color);
                self.used += 1;
                self.points += points.len();
                self.pixels += w * h;
                if !exact && !self.previewing {
                    self.pending = true;
                }
                return true;
            }
            refresh = reusable;
        }
        let cost = size[0] * size[1];
        if self.pixels + cost > PIXEL_BUDGET {
            return false;
        }
        let Some(texture) = target.upload(painter, points) else {
            return false;
        };
        let entry = Entry {
            visible: true,
            points: points.to_vec(),
            width,
            raster: target,
            texture,
        };
        entry.draw(painter, zoom, offset, color);
        self.entries.insert(key, entry);
        self.used += 1;
        self.points += points.len();
        self.pixels += cost;
        if refresh {
            self.refreshed += 1;
            self.refresh_pixels += cost;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

    #[test]
    fn zoom_preview_keeps_page_alignment_and_rejects_stale_geometry() {
        let ctx = egui::Context::default();
        let mut masks = InkMasks::default();
        let mut frame = |zoom, offset, width, end, clip, preview| {
            let out = ctx.run_ui(Default::default(), |ui| {
                masks.set_previewing(preview);
                let painter = ui
                    .painter()
                    .with_clip_rect(Rect::from_min_max(Pos2::ZERO, pos2(clip, 500.)));
                assert!(masks.paint(
                    &painter,
                    &[pos2(20., 30.), end],
                    width,
                    Color32::from_white_alpha(89),
                    offset,
                    zoom
                ));
                assert!(!masks.finish_frame());
            });
            let mesh = out
                .shapes
                .iter()
                .find_map(|s| match &s.shape {
                    egui::Shape::Mesh(m) if m.texture_id != egui::TextureId::default() => Some(m),
                    _ => None,
                })
                .unwrap();
            let result = (mesh.texture_id, mesh.calc_bounds());
            out.drop_without_applying_deltas();
            result
        };
        let zero = egui::Vec2::ZERO;
        let end = pos2(40., 50.);
        let first = frame(1., zero, 2., end, 500., false);
        let shift = egui::vec2(4.5, 6.);
        let preview = frame(1.5, shift, 2., end, 500., true);
        assert_eq!(preview.0, first.0);
        assert_eq!(preview.1.min, first.1.min * 1.5 + shift);
        assert_eq!(preview.1.max, first.1.max * 1.5 + shift);
        let exact = frame(1.5, shift, 2., end, 500., false);
        assert_ne!(exact.0, preview.0);
        assert_eq!(frame(1.5, shift, 2., end, 500., false), exact);
        let thick = frame(1.25, zero, 4., end, 500., true);
        assert_ne!(thick.0, exact.0);
        let moved = frame(1., zero, 4., pos2(50., 40.), 500., true);
        assert_ne!(moved.0, thick.0);
        let long = pos2(300., 30.);
        let clipped = frame(1., zero, 4., long, 150., false);
        let expanded = frame(1.2, zero, 4., long, 500., true);
        assert_ne!(clipped.0, expanded.0);
        assert!(expanded.1.right() > 350.);
    }

    #[test]
    fn zoom_refinement_repaints_until_complete_and_releases_offscreen_entries() {
        let ctx = egui::Context::default();
        let mut masks = InkMasks::default();
        let count = REFRESH_COUNT * 2 + 1;
        let mut frame = |zoom, preview, visible| {
            let mut pending = false;
            let out = ctx.run_ui(Default::default(), |ui| {
                masks.set_previewing(preview);
                for i in 0..visible {
                    let y = 10. + i as f32 * 4.;
                    assert!(masks.paint(
                        ui.painter(),
                        &[pos2(2., y), pos2(18., y)],
                        2.,
                        Color32::from_white_alpha(90),
                        egui::Vec2::ZERO,
                        zoom
                    ));
                }
                pending = masks.finish_frame();
            });
            let uploads = out
                .textures_delta
                .set
                .keys()
                .filter(|id| **id != egui::TextureId::default())
                .count();
            out.drop_without_applying_deltas();
            (pending, uploads, masks.entries.len())
        };
        assert_eq!(frame(1., false, count), (false, count, count));
        assert_eq!(frame(1.5, true, 1), (false, 0, count));
        assert_eq!(frame(1.3, true, count), (false, 0, count));
        for _ in 0..2 {
            assert_eq!(frame(1.3, false, count), (true, REFRESH_COUNT, count));
        }
        assert_eq!(frame(1.3, false, count), (false, 1, count));
        assert_eq!(frame(1.3, false, count), (false, 0, count));
        assert_eq!(frame(1.3, false, 1), (false, 0, 1));
        assert_eq!(frame(1.3, true, 0), (false, 0, 0));
    }

    #[test]
    fn short_ink_retracing_preserves_coverage_and_round_caps() {
        let a = pos2(3.5, 15.5);
        let b = pos2(15.5, 3.5);
        let c = pos2(27.5, 15.5);
        let single = coverage(&[a, b, c], 4., [32, 20]).unwrap();
        let twice = coverage(&[a, b, c, c, b, a], 4., [32, 20]).unwrap();
        assert_eq!(single.data(), twice.data());
        let at = |x: usize, y: usize| single.data()[32 * y + x];
        assert_eq!(at(3, 15), 255);
        assert_eq!(at(15, 3), 255);
        assert_eq!(at(15, 1), 128);
        assert_eq!(at(15, 0), 0);
        assert_eq!(at(15, 15), 0);
    }

    #[test]
    fn fractional_scroll_reuses_the_remaining_visible_strokes() {
        let ctx = egui::Context::default();
        let mut masks = InkMasks::default();
        for (dy, count, uploads) in [(0., 3, 3), (-15.375, 2, 0), (-34.125, 1, 0), (0., 3, 2)] {
            let out = ctx.run_ui(Default::default(), |ui| {
                for y in [10., 30., 50.] {
                    let points = [pos2(5., y), pos2(30., y)];
                    assert!(masks.paint(
                        ui.painter(),
                        &points,
                        2.,
                        Color32::from_white_alpha(89),
                        egui::vec2(0., dy),
                        1.
                    ));
                }
                masks.finish_frame();
            });
            assert_eq!(masks.entries.len(), count);
            assert_eq!(
                out.textures_delta
                    .set
                    .keys()
                    .filter(|id| **id != egui::TextureId::default())
                    .count(),
                uploads
            );
            out.drop_without_applying_deltas();
        }
    }

    #[test]
    fn joins_crossings_and_retraced_lines_use_one_coverage() {
        let v = [pos2(10., 90.), pos2(50., 10.), pos2(90., 90.)];
        let mask = coverage(&v, 12., [100, 100]).unwrap();
        let at = |x: usize, y: usize| mask.data()[100 * y + x];
        assert_eq!(at(50, 10), 255);
        assert_eq!(at(30, 50), 255);
        assert_eq!(at(50, 2), 0);
        // 同一笔画的交叉、折返不能在接点留下孔洞。
        let points = [
            pos2(10., 10.),
            pos2(90., 90.),
            pos2(10., 90.),
            pos2(90., 10.),
            pos2(10., 90.),
        ];
        let mask = coverage(&points, 12., [100, 100]).unwrap();
        for (x, y) in [(50, 50), (25, 75), (90, 10)] {
            assert_eq!(mask.data()[100 * y + x], 255);
        }
    }

    #[test]
    fn large_ink_masks_respect_device_and_frame_limits() {
        let ctx = egui::Context::default();
        let mut masks = InkMasks::default();
        let input = egui::RawInput {
            max_texture_side: Some(1024),
            ..Default::default()
        };
        let out = ctx.run_ui(input, |ui| {
            let points = [pos2(10., 10.), pos2(1500., 200.)];
            let color = Color32::from_white_alpha(89);
            assert!(masks.paint(ui.painter(), &points, 10., color, egui::Vec2::ZERO, 1.));
            assert_eq!(
                masks.entries.values().next().unwrap().texture.size()[0],
                1024
            );
            masks.pixels = PIXEL_BUDGET;
            assert!(!masks.paint(ui.painter(), &points, 10., color, egui::Vec2::ZERO, 1.));
            masks.finish_frame();
        });
        out.drop_without_applying_deltas();
    }

    #[test]
    fn ink_masks_reuse_geometry_and_release_hidden_strokes() {
        let ctx = egui::Context::default();
        let mut masks = InkMasks::default();
        let mut frame = |x, alpha, clip, width| {
            let out = ctx.run_ui(Default::default(), |ui| {
                let painter = ui
                    .painter()
                    .with_clip_rect(Rect::from_min_max(Pos2::ZERO, pos2(clip, 120.)));
                let points = [pos2(10., 90.), pos2(x, 10.), pos2(90., 90.)];
                let color = Color32::from_rgba_unmultiplied(10, 100, 150, alpha);
                assert!(masks.paint(&painter, &points, width, color, egui::Vec2::ZERO, 1.));
                masks.finish_frame();
            });
            out.drop_without_applying_deltas();
            masks
                .entries
                .values()
                .next()
                .map(|e| (e.texture.id(), e.texture.size()))
        };
        let a = frame(50., 89, 120., 12.).unwrap();
        assert_eq!(frame(50., 180, 120., 12.), Some(a));
        let b = frame(60., 180, 120., 12.).unwrap();
        assert_ne!(a.0, b.0);
        let c = frame(60., 180, 120., 8.).unwrap();
        assert_ne!(b.0, c.0);
        assert_eq!(frame(60., 180, 50., 8.), Some(c));
        assert_eq!(frame(60., 180, 1., 8.), None);
    }
}

#[cfg(test)]
mod benchmark;
