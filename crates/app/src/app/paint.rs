//! `app::paint`：从 `app.rs` 拆出的 egui 胶水（Phase 1 纯移动，无行为变化）。

use super::*;

use crate::view::{overflow_layout, tile_view_rect_scaled, view_to_content, KeyedStore, Preview};
use eframe::egui;
use egui::{Color32, CornerRadius, Stroke, StrokeKind, Vec2 as EVec2};

/// 把浮窗正文上的双击位置映射成源码字符下标。
///
/// 纯文本用与绘制相同的 `overflow_layout`，命中精确；Markdown 的渲染结果与
/// 源码行结构不同，只能按纵向比例估算（打开后仍可继续用滚动条精确定位）。
pub(super) fn body_cursor_from_pointer(
    ctx: &egui::Context,
    text: &str,
    body: egui::Rect,
    pointer: egui::Pos2,
    markdown: bool,
    scroll: egui::Vec2,
    content_size: Option<egui::Vec2>,
) -> usize {
    if text.is_empty() || body.width() <= 0.0 || body.height() <= 0.0 {
        return 0;
    }
    let font = egui::FontId::proportional(13.0);
    let color = Color32::from_gray(225);
    let local = pointer - body.min;
    let galley = if markdown {
        ctx.fonts_mut(|fonts| fonts.layout(text.to_owned(), font, color, body.width()))
    } else {
        let row_height = 13.0 * 1.3;
        let rows = ((body.height() / row_height).floor() as usize).max(1);
        let job = overflow_layout(text, font, color, body.width(), rows);
        ctx.fonts_mut(|fonts| fonts.layout_job(job))
    };
    let position = if markdown {
        let content_height = content_size
            .map(|size| size.y)
            .filter(|height| *height > 0.0)
            .unwrap_or(body.height());
        let content_y = (scroll.y + local.y).max(0.0);
        let y_ratio = (content_y / content_height).clamp(0.0, 1.0);
        let content_x = (scroll.x + local.x).max(0.0);
        egui::vec2(content_x, y_ratio * galley.size().y)
    } else {
        egui::vec2(local.x.max(0.0), local.y.max(0.0))
    };
    let index: usize = galley.cursor_from_pos(position).index.into();
    index.min(text.chars().count())
}

/// 画一张纹理（UV 取满）。
pub(super) fn paint_image(
    painter: &egui::Painter,
    texture: &egui::TextureHandle,
    rect: egui::Rect,
) {
    painter.image(
        texture.id(),
        rect,
        egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)),
        Color32::WHITE,
    );
}

/// 在旋转、缩放之后计算便签的显示范围，靠近页边时把扩展部分留在页内。
pub(super) fn note_icon_rect(placement: &PagePlacement, rect: Rect) -> egui::Rect {
    let area = placement.rect_to_content(rect);
    let page = placement.rect;
    if !area.intersects(page) {
        return egui::Rect::NOTHING;
    }
    let w = area.width.max(10.);
    let h = area.height.max(10.);
    let x = area.x.min((page.right() - w).max(area.right() - w));
    let y = area.y.min((page.bottom() - h).max(area.bottom() - h));
    egui::Rect::from_min_size(egui::pos2(x, y), egui::vec2(w, h))
}

fn note_fold(rect: egui::Rect) -> f32 {
    rect.width().min(rect.height()) / 3.
}

/// 点击和悬停使用同一轮廓。右上切角的空白不遮挡下方注释。
pub(super) fn note_hit(rect: egui::Rect, point: egui::Pos2) -> bool {
    const SLOP: f32 = 2.;
    rect.expand(SLOP).contains(point)
        && rect.right() - point.x + point.y - rect.top() + SLOP * std::f32::consts::SQRT_2
            >= note_fold(rect)
}

/// 折角、纸面和描边共用顶点，避免半透明图标的边缘重复着色。
fn note_icon(rect: egui::Rect, color: Color32) -> egui::Mesh {
    let w = rect.width();
    let h = rect.height();
    let short = w.min(h);
    let f = note_fold(rect);
    let x = w - f;
    let b = (short / 20.).max(1.);
    let edge = Color32::from_rgba_unmultiplied(55, 60, 65, color.a());
    let fold = Color32::from_white_alpha(color.a());
    let mut mesh = egui::Mesh::default();
    let mut polygon = |fill, points: &[(f32, f32)]| {
        let start = mesh.vertices.len() as u32;
        for &(x, y) in points {
            mesh.colored_vertex(rect.min + egui::vec2(x, y), fill);
        }
        for i in 2..points.len() as u32 {
            mesh.add_triangle(start, start + i - 1, start + i);
        }
    };
    // 外轮廓与内轮廓之间的五条边。
    let outer = [(0., 0.), (x, 0.), (w, f), (w, h), (0., h)];
    let inner = [(b, b), (x, b), (w - b, f), (w - b, h - b), (b, h - b)];
    for i in 0..5 {
        let j = (i + 1) % 5;
        polygon(edge, &[outer[i], outer[j], inner[j], inner[i]]);
    }
    // 沿纸面左下角到折角的对角线分区，每块只覆盖一次。
    let corner = (x - b, f + b);
    polygon(color, &[inner[0], (x - b, b), corner, inner[4]]);
    polygon(color, &[inner[4], corner, (w - b, f + b), inner[3]]);
    polygon(edge, &[(x - b, b), inner[1], (x, f), corner]);
    polygon(edge, &[corner, (x, f), inner[2], (w - b, f + b)]);
    polygon(fold, &[inner[1], inner[2], (x, f)]);
    mesh
}

pub(super) fn paint_note_icon(painter: &egui::Painter, rect: egui::Rect, color: Color32) {
    painter.add(egui::Shape::mesh(note_icon(rect, color)));
}

#[test]
fn note_fold_scales_and_faces_cover_the_paper_once() {
    for (w, h) in [(12., 12.), (24., 36.), (240., 360.), (640., 320.)] {
        let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, h));
        let color = Color32::from_rgba_unmultiplied(255, 220, 0, 89);
        let mesh = note_icon(rect, color);
        let f = w.min(h) / 3.;
        assert!(mesh.vertices.iter().all(|v| v.color.a() == color.a()
            && rect.contains(v.pos)
            && w - v.pos.x + v.pos.y >= f - 0.001));
        let mut area = 0.;
        for tri in mesh.indices.as_chunks::<3>().0 {
            let at = |i: usize| mesh.vertices[tri[i] as usize].pos;
            let u = at(1) - at(0);
            let v = at(2) - at(0);
            let cross = u.x * v.y - u.y * v.x;
            assert!(cross > 0.);
            area += cross * 0.5;
        }
        assert!((area - (w * h - f * f * 0.5)).abs() < 0.00001 * w * h);
    }
}

pub(super) fn paint_placeholder(painter: &egui::Painter, rect: egui::Rect) {
    painter.rect_filled(rect, CornerRadius::ZERO, Color32::WHITE);
    painter.rect_stroke(
        rect,
        CornerRadius::ZERO,
        Stroke::new(1.0, Color32::from_gray(180)),
        StrokeKind::Inside,
    );
}

/// 画"旧内容"（整页拉伸 / 旧波段的块拼），返回实际画了几张。用两个地方：
/// 整屏预览（`PageDraw::Stretch`/`TilePreview`）与缺块处的**底料**（D-98）。
///
/// * [`Preview::Whole`]：把该波段的整页图拉伸到整页矩形；
/// * [`Preview::Tiles`]：把该波段的块按占比拼回整页；
/// * [`Preview::None`]：什么都不画（露出纸张）。
///
/// `preview` 里的比例来自同一份 `KeyedStore`，正常不会落空；万一同帧被裁剪，
/// 只是少画一层，不 panic。
// 8 个参数：画笔 + 画布原点 + 纹理层 + 页面放置 + 两个比例 + 是否标记 + 诊断开关
#[allow(clippy::too_many_arguments)]
pub(super) fn paint_preview(
    painter: &egui::Painter,
    canvas_min: egui::Pos2,
    textures: &KeyedStore<egui::TextureHandle>,
    page: PageIndex,
    placement: &PagePlacement,
    page_rect: Rect,
    screen: egui::Rect,
    preview: Preview,
) -> u32 {
    match preview {
        Preview::None => 0,
        Preview::Whole(scale_milli) => {
            let Some(texture) = textures.page_texture_at(page, placement.rotation, scale_milli)
            else {
                return 0;
            };
            paint_image(painter, texture, screen);
            1
        }
        Preview::Tiles(scale_milli) => {
            // 先按它自己的渲染比例重建网格，再"按占比"映射到当前页面矩形
            // （与显示比例无关，因此不需要旧的显示比例）。
            let grid = TileGrid::new(
                placement.page_size.rotated(placement.rotation),
                scale_milli as f32 / 1000.0,
            );
            let (old_width, old_height) = grid.render_px();
            let old_page = Size::new(old_width as f32, old_height as f32);
            let new_page = page_rect.size();
            let mut count = 0u32;
            for (tile, texture) in textures.tiles_at(page, placement.rotation, scale_milli) {
                let (x, y, width, height) = grid.tile_px(tile.col, tile.row);
                // 兜底：`scale_milli` 是四舍五入值，理论上可能与真实比例差一点
                // （若正好落在层级边界上，块数会不同）。越界的块直接跳过。
                if width == 0 || height == 0 {
                    continue;
                }
                let pixels = Rect::new(x as f32, y as f32, width as f32, height as f32);
                let rect = tile_view_rect_scaled(page_rect, pixels, old_page, new_page);
                let tile_screen = egui::Rect::from_min_size(
                    canvas_min + EVec2::new(rect.x, rect.y),
                    EVec2::new(rect.width, rect.height),
                );
                paint_image(painter, texture, tile_screen);
                count += 1;
            }
            count
        }
    }
}

/// 画一块高亮：PDF 页面空间 → 内容空间 → 视图空间。
pub(super) fn paint_highlight(
    painter: &egui::Painter,
    session: &DocumentSession,
    page: PageIndex,
    kind: HighlightKind,
    rects: &[Rect],
    scroll: Vec2,
    canvas_min: egui::Pos2,
) {
    let Some(placement) = session.placement(page).copied() else {
        return;
    };
    let color = match kind {
        HighlightKind::Selection => Color32::from_rgba_unmultiplied(0, 120, 255, 90),
        HighlightKind::SearchMatch => Color32::from_rgba_unmultiplied(255, 220, 0, 80),
        HighlightKind::ActiveSearchMatch => Color32::from_rgba_unmultiplied(255, 140, 0, 110),
    };
    for rect in rects {
        // 坐标系换算链：PDF 页面空间 → 内容空间 → 视图空间
        let content = placement.rect_to_content(*rect);
        let screen = egui::Rect::from_min_size(
            canvas_min + EVec2::new(content.x - scroll.x, content.y - scroll.y),
            EVec2::new(content.width, content.height),
        );
        painter.rect_filled(screen, CornerRadius::ZERO, color);
    }
}

/// 画布坐标 → 内容坐标。
pub(super) fn canvas_to_content(
    canvas: egui::Rect,
    screen_position: egui::Pos2,
    scroll: Vec2,
) -> Point {
    view_to_content(
        Point::new(
            screen_position.x - canvas.min.x,
            screen_position.y - canvas.min.y,
        ),
        scroll,
    )
}

/// 跨页拖动时按起笔页裁剪。半透明笔画一次着色，不透明笔画直接补圆角。
pub(super) fn paint_ink(
    ctx: &canvas::CanvasPaint,
    masks: &mut ink_mask::InkMasks,
    placement: &PagePlacement,
    points: &[Point],
    width: f32,
    color: Color32,
) {
    let canvas = ctx.canvas;
    let scroll = ctx.scroll;
    if points.is_empty() || color.a() == 0 {
        return;
    }
    let page_screen = egui::Rect::from_min_max(
        egui::pos2(
            canvas.min.x + placement.rect.x - scroll.x,
            canvas.min.y + placement.rect.y - scroll.y,
        ),
        egui::pos2(
            canvas.min.x + placement.rect.x + placement.rect.width - scroll.x,
            canvas.min.y + placement.rect.y + placement.rect.height - scroll.y,
        ),
    );
    let painter = ctx.painter.with_clip_rect(page_screen.intersect(canvas));
    let mut screen_points: Vec<_> = points
        .iter()
        .map(|point| {
            let p = placement.rotation.map_point(*point, placement.page_size);
            egui::pos2(p.x, p.y)
        })
        .collect();
    let offset = page_screen.min.to_vec2();
    let zoom = placement.scale.0;
    // 在页内坐标系中匹配笔画，滚动和视图重排只平移贴图。
    if color.a() < 255
        && points.len() > 1
        && masks.paint(&painter, &screen_points, width, color, offset, zoom)
    {
        return;
    }
    for p in &mut screen_points {
        *p = *p * zoom + offset;
    }
    let width = (width * zoom).max(1.0);
    let radius = (width * 0.5).max(0.5);
    if let [only] = screen_points.as_slice() {
        painter.circle_filled(*only, radius, color);
        return;
    }
    painter.add(egui::Shape::line(
        screen_points.clone(),
        Stroke::new(width, color),
    ));
    for joint in &screen_points[1..screen_points.len() - 1] {
        painter.circle_filled(*joint, radius, color);
    }
}

/// 自绘浮窗/临时预览的颜色。深色保持原有配色，浅色用低对比的纸面灰。
pub(super) struct FloatPalette {
    pub(super) warning: Color32,
    pub(super) bg: Color32,
    pub(super) title: Color32,
    pub(super) border: Color32,
    pub(super) text: Color32,
    pub(super) title_text: Color32,
    pub(super) muted: Color32,
    pub(super) icon: Color32,
    pub(super) icon_hover: Color32,
    pub(super) handle: Color32,
    pub(super) link: Color32,
}

pub(super) fn float_palette(dark: bool) -> FloatPalette {
    if dark {
        FloatPalette {
            warning: Color32::from_rgb(255, 142, 115),
            bg: Color32::from_rgb(30, 32, 36),
            title: Color32::from_rgb(54, 58, 66),
            border: Color32::from_gray(130),
            text: Color32::from_gray(225),
            title_text: Color32::WHITE,
            muted: Color32::from_gray(150),
            icon: Color32::from_gray(190),
            icon_hover: Color32::from_gray(235),
            handle: Color32::from_gray(120),
            link: Color32::from_rgb(120, 180, 255),
        }
    } else {
        FloatPalette {
            warning: Color32::from_rgb(181, 54, 28),
            bg: Color32::from_rgb(248, 248, 250),
            title: Color32::from_rgb(226, 229, 235),
            border: Color32::from_rgb(175, 180, 188),
            text: Color32::from_rgb(30, 32, 38),
            title_text: Color32::from_rgb(20, 22, 28),
            muted: Color32::from_rgb(95, 100, 108),
            icon: Color32::from_rgb(75, 80, 88),
            icon_hover: Color32::from_rgb(20, 22, 28),
            handle: Color32::from_rgb(150, 155, 162),
            link: Color32::from_rgb(30, 95, 200),
        }
    }
}
