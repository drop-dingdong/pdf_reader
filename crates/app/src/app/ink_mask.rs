//! 半透明墨迹先按完整笔画算覆盖率，交叉、折返和圆角只着色一次。
//! 缓存按可见笔画的绘制顺序复用；命中必须逐点相同，换色不影响覆盖率。
use eframe::egui::{self, Color32, Painter, Pos2, Rect};
use resvg::tiny_skia::{FillRule, LineCap, LineJoin, Mask, PathBuilder, Stroke, Transform};

// 避免放大或一页密集墨迹挤占页面纹理。超出预算的笔画仍可走矢量绘制。
const PIXEL_BUDGET: usize = 4 * 1024 * 1024;
const POINT_BUDGET: usize = 512 * 1024;
const MAX_MASKS: usize = 1024;

#[derive(Default)]
pub(super) struct InkMasks {
    entries: Vec<Entry>,
    used: usize,
    pixels: usize,
    points: usize,
}

struct Entry {
    points: Vec<Pos2>,
    width: f32,
    texture: egui::TextureHandle,
}

fn coverage(points: &[Pos2], width: f32, [w, h]: [usize; 2]) -> Option<Mask> {
    let (start, rest) = points.split_first()?;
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
        self.entries.truncate(self.used);
        self.used = 0;
        self.pixels = 0;
        self.points = 0;
    }

    /// 返回 false 时由调用方绘制原折线。仅对页面和视口交集内的部分分配纹理。
    pub(super) fn paint(
        &mut self,
        painter: &Painter,
        points: &[Pos2],
        width: f32,
        color: Color32,
    ) -> bool {
        let ppp = painter.pixels_per_point();
        let bounds = Rect::from_points(points)
            .expand(width * 0.5 + 1. / ppp)
            .intersect(painter.clip_rect());
        if !bounds.is_positive() || !bounds.is_finite() {
            return true;
        }
        let min = (bounds.min * ppp).floor();
        let max = (bounds.max * ppp).ceil();
        let rect = Rect::from_min_max(min / ppp, max / ppp);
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
        if !self
            .entries
            .get(self.used)
            .is_some_and(|e| e.width == width && e.texture.size() == size && e.points == local)
        {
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
            let entry = Entry {
                points: local,
                width,
                texture,
            };
            if self.used == self.entries.len() {
                self.entries.push(entry);
            } else {
                self.entries[self.used] = entry;
            }
        }
        // 缩小纹理后，末行或末列可能只有一部分落在可见区域。
        let uv_max = (max - min) * scale / egui::vec2(size[0] as f32, size[1] as f32);
        painter.image(
            self.entries[self.used].texture.id(),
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
            assert!(masks.paint(ui.painter(), &points, 10., color));
            assert_eq!(masks.entries[0].texture.size()[0], 1024);
            masks.pixels = PIXEL_BUDGET;
            assert!(!masks.paint(ui.painter(), &points, 10., color));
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
                assert!(masks.paint(&painter, &points, width, color));
                masks.finish_frame();
            });
            out.drop_without_applying_deltas();
            masks
                .entries
                .first()
                .map(|e| (e.texture.id(), e.texture.size()))
        };
        let a = frame(50., 89, 120., 12.).unwrap();
        assert_eq!(frame(50., 180, 120., 12.), Some(a));
        let b = frame(60., 180, 120., 12.).unwrap();
        assert_ne!(a.0, b.0);
        let c = frame(60., 180, 120., 8.).unwrap();
        assert_ne!(b.0, c.0);
        let d = frame(60., 180, 50., 8.).unwrap();
        assert!(d.1[0] <= 50);
        assert_ne!(c.0, d.0);
        assert_eq!(frame(60., 180, 1., 8.), None);
    }
}
