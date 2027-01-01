//! 页面纹理、可见页和绘制状态随文档会话一起释放。

use super::*;

use crate::view::{
    color_image, compose_region_snapshot, texture_pages, tile_view_rect, Desired, PageFacts,
    PageShape, PlanStamp,
};
use eframe::egui;
use std::collections::HashMap;
use std::sync::Arc;

pub(super) struct PreviewRegion {
    display_scale: f32,
    requested_scale: f32,
    render: Scale,
    grid: TileGrid,
    range: (u32, u32, u32, u32),
}

/// 页面渲染资源。纹理可保留相邻页，等待时间与绘制决策只属于连续可见的页。
pub(super) struct PageRenderState {
    pub(super) first_paint: Option<crate::operation::FirstPaint>,
    pub(super) ink_masks: ink_mask::InkMasks,
    pub(super) textures: KeyedStore<egui::TextureHandle>,
    pub(super) visible: Vec<PageIndex>,
    pub(super) last_plan: HashMap<PageIndex, PlanStamp>,
    pub(super) band_since: HashMap<PageIndex, (u32, std::time::Instant)>,
    pub(super) last_retain: Desired,
    budget_warned: bool,
    rotation: Rotation,
    max_side: u32,
}

impl PageRenderState {
    pub(super) fn new(bytes: u64) -> Self {
        let mut textures = KeyedStore::with_bytes(TEXTURE_CAPACITY, crate::view::texture_bytes);
        textures.set_max_bytes(bytes);
        Self {
            textures,
            first_paint: None,
            ink_masks: ink_mask::InkMasks::default(),
            visible: Vec::new(),
            last_plan: HashMap::new(),
            band_since: HashMap::new(),
            last_retain: Desired::default(),
            budget_warned: false,
            rotation: Rotation::None,
            max_side: 0,
        }
    }

    pub(super) fn set_budget(&mut self, bytes: u64) {
        self.textures.set_max_bytes(bytes);
        self.budget_warned = false;
    }

    pub(super) fn reset(&mut self) {
        *self = Self::new(self.textures.max_bytes());
    }

    fn begin_frame(&mut self, rotation: Rotation, max_side: u32) {
        // 单边限制改变时，相同的行列号可能对应不同的块边界。
        if self.max_side != max_side || self.rotation != rotation {
            self.max_side = max_side;
            self.rotation = rotation;
            self.textures.clear();
            self.last_plan.clear();
            self.band_since.clear();
        } else {
            self.last_plan.retain(|page, _| self.visible.contains(page));
            self.band_since
                .retain(|page, _| self.visible.contains(page));
        }
    }

    /// 返回"该页当前波段**第一块就绪**以来"的毫秒数（0 = 还没有任何块就绪）。
    ///
    /// 计时起点刻意选在"第一块就绪"而不是"波段变化"：
    /// * 慢手势（滚轮按住 1 秒以上）期间不断改波段，若从波段变化开始计时，
    ///   等渲染真正开始时早已超时 —— 第一块一到就触发兜底，白块又回来了；
    /// * 从"第一块"开始计时，语义正好是"用户已经看到半张图多久了"。
    ///
    /// 波段不变就不重置：同波段内滚动时新块本来就要现渲染，
    /// 等过 [`view::READY_TIMEOUT_MS`] 后应显示"已就绪 + 补白"，而不是一直糊着（D-96）。
    pub(super) fn note_band_wait(
        &mut self,
        page: PageIndex,
        scale_milli: u32,
        ready: usize,
        now: std::time::Instant,
    ) -> u64 {
        if ready == 0 {
            self.band_since.remove(&page);
            return 0;
        }
        match self.band_since.get(&page) {
            Some((milli, since)) if *milli == scale_milli => {
                now.saturating_duration_since(*since).as_millis() as u64
            }
            _ => {
                self.band_since.insert(page, (scale_milli, now));
                0
            }
        }
    }
}

impl PdfReaderApp {
    /// 让纹理层与"这一帧该有的纹理"（[`KeyedStore::retain_for_view`]）对账（D-112）。
    ///
    /// 三个步骤，顺序固定：
    /// 1. **算** `desired`：唯一决定"GPU 里该有哪些键"的地方（纯函数，每帧算，成本几微秒）；
    /// 2. **删**：`present - keep` 立刻删除（不留旧图过夜）；
    /// 3. **传**：`desired.upload` 里"位图已到"的那些传上去。
    ///
    /// 于是"上传集合 ⊆ 保留集合"由构造保证 —— 不会再出现"传上去、下一帧被裁、再传"的循环。
    /// `allow_upload = false`（拖动期间）只做 1、2：**只删不传**，把逐像素转换挪到松手之后。
    pub(super) fn ensure_textures(
        &mut self,
        ctx: &egui::Context,
        session: &mut DocumentSession,
        allow_upload: bool,
    ) -> usize {
        // 纹理单边上限来自后端（显卡能力）。告诉会话：单边超限的页会被强制分块（D-108）。
        let max_side = ctx.input(|input| input.max_texture_side as u32);
        if session.max_texture_side() != max_side {
            session.set_max_texture_side(max_side);
        }
        self.render.visible.clear();
        session.visible_pages(&mut self.render.visible);
        self.render
            .begin_frame(session.state().user_rotation, max_side);
        let targets = texture_pages(
            &self.render.visible,
            session.state().current_page,
            session.page_count(),
        );

        // 开场底料（D-110）：目标页如果**一张整页图都没有**（起步就在高倍、或刚跳到没去过的页），
        // 请会话渲一张低分辨率整页图。它只当底料用，不会被当成"当前档已经清楚"。
        for page in &targets {
            if !session.has_whole_page_image(*page) && session.thumbnail_key(*page).is_none() {
                session.request_thumbnail(*page);
            }
        }

        // ---- 1. 算 desired ----
        let facts: Vec<PageFacts> = targets
            .iter()
            .filter_map(|page| {
                let placement = session.placement(*page)?;
                let render_milli =
                    RenderKey::new(*page, session.render_scale(*page), placement.rotation)
                        .scale_milli;
                let shape = match session.tile_grid(*page) {
                    // 邻页只预取，整页图可作为底料，不能挤占当前画面的预算。
                    None if !self.render.visible.contains(page) => PageShape::TilesHidden,
                    None => PageShape::Whole,
                    Some(_) => match session.visible_tiles(*page) {
                        Some((col0, row0, col1, row1)) => PageShape::Tiles(col0, row0, col1, row1),
                        None => PageShape::TilesHidden,
                    },
                };
                Some(PageFacts {
                    page: *page,
                    rotation: placement.rotation,
                    render_milli,
                    shape,
                    whole_pages: session.whole_page_scales(*page),
                })
            })
            .collect();
        let page_sizes: Vec<(PageIndex, Rotation, Size)> = facts
            .iter()
            .filter_map(|fact| {
                let placement = session.placement(fact.page)?;
                Some((fact.page, fact.rotation, placement.page_size))
            })
            .collect();
        // ---- 2. 保留集合和上传列表共用一次预算计算 ----
        let desired = self.render.textures.retain_for_view(&facts, |key| {
            let Some((_, _, page_size)) = page_sizes
                .iter()
                .find(|(page, rotation, _)| *page == key.page && *rotation == key.rotation)
            else {
                return 0;
            };
            texture_key_bytes(*page_size, key.rotation, max_side, key)
        });

        // ---- 3. 传 ----
        let mut uploaded = 0usize;
        if allow_upload {
            for key in &desired.upload {
                if uploaded >= MAX_TEXTURE_UPLOADS_PER_FRAME {
                    break;
                }
                let Some(image) = session.image_for_key(key) else {
                    continue;
                };
                self.note_uploaded(session, key, &image);
                self.upload(ctx, *key, &image);
                uploaded += 1;
            }
        }

        // 软上限：当前视口自身就超预算时只报告一次（这台机器的显示需求超出预算）
        if desired.over_budget && !self.render.budget_warned {
            self.render.budget_warned = true;
            if self.runtime.diag.enabled() {
                self.runtime.diag.line(format!(
                    "[贴图] 纹理超出预算：当前视口需要 {:.1}MB > 预算 {:.0}MB（不淘汰当前视口，只提示）",
                    desired.must_bytes as f64 / (1024.0 * 1024.0),
                    self.render.textures.max_bytes() as f64 / (1024.0 * 1024.0)
                ));
            }
        }
        self.render.last_retain = desired;
        uploaded
    }

    /// `[贴图]` 诊断：记录"这一帧传了哪个键、多大"。
    ///
    /// 这条日志是 D-110 那次"每帧重传"被发现的唯一线索，所以对账循环里也必须保留。
    pub(super) fn note_uploaded(
        &mut self,
        session: &DocumentSession,
        key: &RenderKey,
        image: &Arc<RasterImage>,
    ) {
        if !self.runtime.diag.enabled() {
            return;
        }
        let Some(placement) = session.placement(key.page).copied() else {
            return;
        };
        let scroll = session.viewport().scroll;
        match key.tile {
            None => self.runtime.diag.line(format!(
                "[贴图] 页={} 整页图={}x{} 渲染比例={:.3} 键={}",
                key.page.display_number(),
                image.width,
                image.height,
                key.scale_milli as f32 / 1000.0,
                key.scale_milli
            )),
            Some(tile) => {
                let Some(grid) = session.tile_grid(key.page) else {
                    return;
                };
                let (page_width, page_height) = grid.render_px();
                let (x, y, width, height) = grid.tile_px(tile.col, tile.row);
                let screen = tile_view_rect(
                    &grid,
                    &placement,
                    tile.col,
                    tile.row,
                    session.render_scale(key.page).0,
                    scroll,
                );
                self.runtime.diag.line(format!(
                    "[贴图] 页={} col={} row={} 瓦片图={}x{} 页面px={}x{} 显示px={:.0}x{:.0} 瓦片px=({},{},{},{}) 屏幕=({:.1},{:.1},{:.0},{:.0}) scroll=({:.1},{:.1}) 渲染比例={:.3}",
                    key.page.get(), tile.col, tile.row, image.width, image.height,
                    page_width, page_height,
                    placement.rect.width, placement.rect.height,
                    x, y, width, height,
                    screen.x, screen.y, screen.width, screen.height,
                    scroll.x, scroll.y,
                    key.scale_milli as f32 / 1000.0
                ));
            }
        }
    }

    pub(super) fn upload(&mut self, ctx: &egui::Context, key: RenderKey, image: &Arc<RasterImage>) {
        if self.render.textures.contains(&key) {
            return;
        }
        // 全项目唯一的像素格式转换点：**一遍**完成（见 view::color_image 的说明）
        let started = std::time::Instant::now();
        let color = color_image(image.format, image.data(), image.width, image.height);
        self.runtime.last_convert_ms += started.elapsed().as_secs_f64() * 1000.0;

        let started = std::time::Instant::now();
        let texture = ctx.load_texture(
            format!("page-{}-{}-{:?}", key.page.get(), key.scale_milli, key.tile),
            color,
            egui::TextureOptions::LINEAR,
        );
        self.runtime.last_upload_ms += started.elapsed().as_secs_f64() * 1000.0;
        self.render.textures.insert(key, texture);
    }

    /// 截图进入可回收缓存与按需重建时，共用页面范围、像素尺寸和纹理上限检查。
    pub(super) fn preview_region(
        session: &DocumentSession,
        page: PageIndex,
        page_rect: Rect,
        scale: f32,
    ) -> Option<PreviewRegion> {
        let placement = session.placement(page)?;
        let display_scale = if scale > 0.0 && scale.is_finite() {
            scale
        } else {
            1.0
        };
        // 记录的比例可能让预览图超出纹理单边上限（大区域 + 高倍）：按超采样步长降档（D-108）
        let requested_scale = render_scale_for(display_scale, session.overscan());
        let render_value = crate::view::preview_render_scale(
            page_rect,
            placement.page_size,
            placement.rotation,
            requested_scale,
            session.max_texture_side(),
        );
        let render = Scale::from_zoom(render_value);
        let grid = TileGrid::new(placement.page_size.rotated(placement.rotation), render.0);
        let (w, h) = crate::view::region_pixel_size(
            page_rect,
            placement.page_size,
            placement.rotation,
            render_value,
        )?;
        if session.max_texture_side() != 0 && w.max(h) > session.max_texture_side() {
            return None;
        }
        let range = grid.tiles_for_page_rect(page_rect, placement.page_size, placement.rotation)?;
        Some(PreviewRegion {
            display_scale,
            requested_scale,
            render,
            grid,
            range,
        })
    }

    /// 按**记录的分辨率**取得某页某区域的预览图；缺像素就**提交渲染**并返回 `Ok(None)`（D-101）。
    ///
    /// 流程：
    /// 1. 记录的分辨率 `scale`（v2 存档字段，`1.0` = 100%）→ 吸到波段上
    ///    （`render_scale_for`），这样与主视图同波段时能直接命中已有缓存；
    /// 2. `region_tiles` 已全部就绪 → 在**渲染像素**里 1:1 拼图（输出尺寸 = 区域 × 渲染比例，
    ///    与当前缩放无关）；
    /// 3. 缺块 → `request_region` 提交覆盖该区域的块，本帧返回 `Ok(None)`（调用方下帧重试）。
    ///
    /// 这样"初次生成"不再依赖"用户是否在这个缩放下走过那块地方"。
    pub(super) fn preview_image(
        &mut self,
        session: &mut DocumentSession,
        page: PageIndex,
        page_rect: Rect,
        scale: f32,
        tag: &str,
    ) -> std::result::Result<Option<egui::ColorImage>, &'static str> {
        let placement = session.placement(page).copied().ok_or("预览页不可用")?;
        let Some(PreviewRegion {
            display_scale,
            requested_scale,
            render,
            grid,
            range,
        }) = Self::preview_region(session, page, page_rect, scale)
        else {
            if self.runtime.diag.enabled() {
                self.runtime.diag.line(format!(
                    "[预览] 初次生成失败：{tag} 页={} 区域 {page_rect:?} 无效或超出纹理限制",
                    page.display_number()
                ));
            }
            return Err("预览区域无效或过大");
        };
        let render_value = render.0;
        let Some(tiles) = session.region_tiles(page, page_rect, render) else {
            let (count, failed) = session.request_region_with_status(page, page_rect, render);
            if failed || count == 0 {
                return Err("预览图加载失败");
            }
            if self.runtime.diag.enabled() {
                self.runtime.diag.line(format!(
                    "[预览] 初次生成：{tag} 页={} 区域pt=({:.1},{:.1},{:.1},{:.1}) 记录分辨率={:.0}% 渲染比例={:.3} 可见块={:?} 提交渲染={} 块（等待就绪）",
                    page.display_number(),
                    page_rect.x,
                    page_rect.y,
                    page_rect.width,
                    page_rect.height,
                    display_scale * 100.0,
                    render.0,
                    range,
                    count
                ));
                // 显式说明"降档"：上面的数字里能推导出来（记录分辨率 vs 渲染比例），
                // 但这里把原因也写清楚（区域像素超过纹理单边上限）。每次请求只打一行。
                if render_value < requested_scale {
                    let (region_w, region_h) = crate::view::region_pixel_size(
                        page_rect,
                        placement.page_size,
                        placement.rotation,
                        requested_scale,
                    )
                    .unwrap_or((0, 0));
                    let steps = (requested_scale / render_value.max(f32::MIN_POSITIVE))
                        .log(crate::view::DEFAULT_PREVIEW_STEP)
                        .round();
                    self.runtime.diag.line(format!(
                        "[预览] 降档：{tag} 页={} 记录分辨率={:.0}% 原渲染比例={:.3} → 实际={:.3}（降 {:.0} 档：区域 {}x{} 超过 max_texture_side={}）",
                        page.display_number(),
                        display_scale * 100.0,
                        requested_scale,
                        render_value,
                        steps,
                        region_w,
                        region_h,
                        session.max_texture_side()
                    ));
                }
            }
            return Ok(None);
        };
        let borrowed: Vec<(TileSpec, &RasterImage)> = tiles
            .iter()
            .map(|(tile, image)| (*tile, image.as_ref()))
            .collect();
        let Some(image) = compose_region_snapshot(
            page_rect,
            placement.page_size,
            placement.rotation,
            render.0,
            &grid,
            &borrowed,
        ) else {
            if self.runtime.diag.enabled() {
                self.runtime.diag.line(format!(
                    "[预览] 初次生成失败：{tag} 页={} 区域 {page_rect:?} 的块都为空（块数 {}）",
                    page.display_number(),
                    borrowed.len()
                ));
            }
            return Err("预览图合成失败");
        };
        if self.runtime.diag.enabled() {
            self.runtime.diag.line(format!(
                "[预览] 初次生成完成：{tag} 页={} 区域pt=({:.1},{:.1},{:.1},{:.1}) 记录分辨率={:.0}% 渲染比例={:.3} 尺寸={}x{}",
                page.display_number(),
                page_rect.x,
                page_rect.y,
                page_rect.width,
                page_rect.height,
                display_scale * 100.0,
                render.0,
                image.size[0],
                image.size[1]
            ));
        }
        Ok(Some(image))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{PageDraw, Preview};
    use std::time::{Duration, Instant};

    #[test]
    fn page_history_only_survives_continuous_visibility() {
        let mut render = PageRenderState::new(1024);
        let start = Instant::now();
        for index in 0..1_000 {
            let page = PageIndex::new(index);
            render.visible = vec![page];
            render.begin_frame(Rotation::None, 4096);
            assert!(render.last_plan.is_empty() && render.band_since.is_empty());
            assert_eq!(render.note_band_wait(page, 4000, 1, start), 0);
            render.last_plan.insert(
                page,
                PlanStamp {
                    plan: PageDraw::Tiles,
                    band: 4000,
                    partial: false,
                    ready: 1,
                    total: 1,
                    waited_ms: 0,
                    preview: Preview::None,
                },
            );
            render.begin_frame(Rotation::None, 4096);
            assert_eq!(render.last_plan.len(), 1);
            assert_eq!(
                render.note_band_wait(page, 4000, 1, start + Duration::from_millis(450)),
                450
            );
        }
        render.begin_frame(Rotation::Clockwise90, 4096);
        assert!(render.last_plan.is_empty() && render.band_since.is_empty());
    }

    #[test]
    fn session_reset_releases_egui_textures_and_preserves_configured_budget() {
        let mut render = PageRenderState::new(1024);
        let ctx = egui::Context::default();
        render.begin_frame(Rotation::None, 4096);
        let key = RenderKey::new(PageIndex::FIRST, Scale::IDENTITY, Rotation::None);
        let texture = ctx.load_texture(
            "page",
            egui::ColorImage::filled([3, 4], egui::Color32::WHITE),
            egui::TextureOptions::LINEAR,
        );
        let id = texture.id();
        render.textures.insert(key, texture);
        render.visible.push(key.page);
        render.budget_warned = true;
        render.last_retain.keep.insert(key);
        assert_eq!(render.textures.bytes(), 48);
        assert!(ctx.tex_manager().read().meta(id).is_some());
        render.reset();
        assert_eq!(render.textures.max_bytes(), 1024);
        assert!(render.visible.is_empty() && render.last_retain.keep.is_empty());
        assert_eq!(render.textures.bytes(), 0);
        assert!(!render.budget_warned);
        assert!(ctx.tex_manager().read().meta(id).is_none());
    }
}
