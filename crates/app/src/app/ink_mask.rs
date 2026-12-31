//! 半透明墨迹先按完整笔画算覆盖率，交叉、折返和圆角只着色一次。
//! 按内容空间几何查找缓存；命中必须逐点相同，换色不影响覆盖率。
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

#[derive(Default)]
pub(super) struct InkMasks {
    entries: HashMap<u64, Entry>,
    used: usize,
    pixels: usize,
    points: usize,
}

struct Entry {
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

impl InkMasks {
    pub(super) fn finish_frame(&mut self) {
        self.entries
            .retain(|_, entry| std::mem::take(&mut entry.visible));
        self.used = 0;
        self.pixels = 0;
        self.points = 0;
    }

    /// 返回 false 时由调用方绘制原折线。短笔整笔缓存，长笔按可见区域裁剪。
    pub(super) fn paint(
        &mut self,
        painter: &Painter,
        points: &[Pos2],
        width: f32,
        color: Color32,
        offset: egui::Vec2,
    ) -> bool {
        let ppp = painter.pixels_per_point();
        let full = Rect::from_points(points).expand(width * 0.5 + 1. / ppp);
        let clipped = full.intersect(painter.clip_rect().translate(-offset));
        if !clipped.is_positive() || !full.is_finite() {
            return true;
        }
        let bounds = if full.size().max_elem() * ppp <= 128. {
            full
        } else {
            clipped
        };
        let min = (bounds.min * ppp).floor();
        let max = (bounds.max * ppp).ceil();
        let rect = Rect::from_min_max(min / ppp, max / ppp).translate(offset);
        let side = painter.ctx().input(|i| i.max_texture_side.min(2048));
        let scale = (side as f32 / (max - min).max_elem()).min(1.);
        let size = [(max.x - min.x), (max.y - min.y)].map(|n| (n * scale).ceil() as usize);
        let pixels = size[0] * size[1];
        if pixels == 0
            || self.used >= MAX_MASKS
            || self.pixels + pixels > PIXEL_BUDGET
            || self.points + points.len() > POINT_BUDGET
        {
            return false;
        }
        let local: Vec<_> = points
            .iter()
            .map(|p| ((*p * ppp - min) * scale).to_pos2())
            .collect();
        let width = width * ppp * scale;
        // 哈希只定位候选。即使冲突也要逐点核对，不能用错其他笔画的纹理。
        let mut hash = DefaultHasher::new();
        hash.write_u32(width.to_bits());
        for p in points {
            hash.write_u32(p.x.to_bits());
            hash.write_u32(p.y.to_bits());
        }
        let key = hash.finish();
        let texture = if let Some(entry) = self
            .entries
            .get_mut(&key)
            .filter(|e| e.width == width && e.texture.size() == size && e.points == local)
        {
            entry.visible = true;
            entry.texture.id()
        } else {
            let Some(mask) = coverage(&local, width, size) else {
                return false;
            };
            let pixels = mask
                .data()
                .iter()
                .copied()
                .map(Color32::from_white_alpha)
                .collect();
            let texture = painter.ctx().load_texture(
                "ink-coverage",
                egui::ColorImage::new(size, pixels),
                egui::TextureOptions::LINEAR,
            );
            let id = texture.id();
            self.entries.insert(
                key,
                Entry {
                    visible: true,
                    points: local,
                    width,
                    texture,
                },
            );
            id
        };
        // 缩小纹理后，末行或末列可能只有一部分落在可见区域。
        let uv_max = (max - min) * scale / egui::vec2(size[0] as f32, size[1] as f32);
        painter.image(
            texture,
            rect,
            Rect::from_min_max(Pos2::ZERO, uv_max.to_pos2()),
            color,
        );
        self.used += 1;
        self.pixels += pixels;
        self.points += points.len();
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::pos2;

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
                        egui::vec2(0., dy)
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
            assert!(masks.paint(ui.painter(), &points, 10., color, egui::Vec2::ZERO));
            assert_eq!(
                masks.entries.values().next().unwrap().texture.size()[0],
                1024
            );
            masks.pixels = PIXEL_BUDGET;
            assert!(!masks.paint(ui.painter(), &points, 10., color, egui::Vec2::ZERO));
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
                assert!(masks.paint(&painter, &points, width, color, egui::Vec2::ZERO));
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
