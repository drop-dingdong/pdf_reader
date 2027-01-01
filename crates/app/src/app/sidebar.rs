//! `app::sidebar`：从 `app.rs` 拆出的 egui 胶水（Phase 1 纯移动，无行为变化）。

use super::*;

use crate::view::{annotation_time_line, overflow_layout};
use eframe::egui;
use egui::{Align2, CornerRadius, Id, RichText, Sense, Vec2 as EVec2};
use pdfcore::annotation::{Annotation, AnnotationKind};

mod annotation_columns;

use std::collections::{BTreeMap, HashSet};

#[derive(PartialEq)]
struct Filters {
    view: AnnotationListView,
    query: String,
    kinds: [bool; 5],
    external: bool,
    readonly: bool,
}

/// 只保留上一种筛选的排序结果，不缓存正文、字体、实际行宽和菜单状态。
pub(super) struct AnnotationList {
    filters: Filters,
    expanded: HashSet<AnnotationId>,
    rows: Vec<AnnotationRow>,
    matches: HashSet<AnnotationId>,
    counts: BTreeMap<u32, usize>,
    total: usize,
    filtering: bool,
}

const ROW_INSET: f32 = 4.;
const THREAD_TOGGLE: f32 = 17.;

/// 只缓存与字体、宽度无关的文档信息。读回或增删注释（含撤销/重做）时失效。
#[derive(Default)]
pub(super) struct ColumnContent {
    labels: Vec<&'static str>,
    max_page: u32,
    has_threads: bool,
}

impl PdfReaderApp {
    pub(super) fn draw_sidebar(&mut self, ui: &mut egui::Ui, session: &mut DocumentSession) {
        if !self.show_outline {
            return;
        }
        let navigation = self.navigation.clone();
        let width = self
            .sidebar_width
            .clamp(SIDEBAR_MIN_WIDTH, SIDEBAR_MAX_WIDTH);
        // 尺寸由我们自己控制（`exact_size`），可拖拽的分隔条在画布左侧 —— 见 `draw_canvas`。
        //
        // 不用 egui 内建拖拽的原因：面板状态以 `parent_ui.scope_id().with_salt(id)` 为键持久化，
        // 而 eframe 每帧传入的是**新的根 `Ui`**，于是拖拽结果写进去、下一帧读不回来 ——
        // 第三、四轮验收两次反馈"空有动作没有结果"，根因就在这里。
        egui::Panel::left("outline")
            .resizable(false)
            .exact_size(width)
            .show(ui, |ui| {
                // 窄侧栏允许标签换行，避免最右侧的「注释」被裁掉。
                ui.horizontal_wrapped(|ui| {
                    if ui
                        .selectable_label(self.sidebar_tab == SidebarPane::Outline, "目录")
                        .clicked()
                    {
                        self.sidebar_tab = SidebarPane::Outline;
                    }
                    if ui
                        .selectable_label(self.sidebar_tab == SidebarPane::Pins, "自定义preview")
                        .clicked()
                    {
                        self.sidebar_tab = SidebarPane::Pins;
                    }
                    if ui
                        .selectable_label(self.sidebar_tab == SidebarPane::Annotations, "注释")
                        .clicked()
                    {
                        self.sidebar_tab = SidebarPane::Annotations;
                    }
                });
                ui.separator();
                if self.sidebar_tab == SidebarPane::Pins {
                    self.draw_pin_list(ui, session);
                    return;
                }
                if self.sidebar_tab == SidebarPane::Annotations {
                    self.draw_annotation_list(ui, session);
                    return;
                }
                let Some(navigation) = navigation else {
                    ui.label("（无目录）");
                    return;
                };
                if navigation.outline.is_empty() {
                    ui.label("（本文档没有书签）");
                    return;
                }
                // **虚拟化行**：只布局可见的那十几行。
                // 实测 1292 个节点时，每帧全量布局要花约 42ms（与缩放无关，纯 UI 开销）。
                let rows = &self.outline_rows;
                let row_height = OUTLINE_ROW_HEIGHT;
                egui::ScrollArea::vertical().show_rows(ui, row_height, rows.len(), |ui, range| {
                    for index in range {
                        let Some((depth, title, destination)) = rows.get(index) else {
                            continue;
                        };
                        ui.horizontal(|ui| {
                            ui.add_space(*depth as f32 * 12.0);
                            let clickable = destination.is_some();
                            let label = if clickable {
                                RichText::new(title).strong()
                            } else {
                                RichText::new(title)
                            };
                            if ui
                                .add_enabled(clickable, egui::Button::new(label).frame(false))
                                .clicked()
                            {
                                if let Some(Destination::Page { page, .. }) = destination {
                                    if page.get() < session.page_count() {
                                        self.commands.push(ViewerCommand::GoToPage(*page));
                                    }
                                }
                            }
                        });
                    }
                });
            });
    }

    // 搜索框占用剩余宽度。最窄侧栏把排序选项放进筛选菜单，保留输入空间。
    fn annotation_list_controls(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            let compact = ui.available_width() < 210.0;
            let order = |ui: &mut egui::Ui, view: &mut AnnotationListView| {
                for option in [AnnotationListView::ByPage, AnnotationListView::Recent] {
                    ui.selectable_value(view, option, option.label());
                }
            };
            if !compact {
                egui::ComboBox::from_id_salt("annotation-list-view")
                    .selected_text(self.annotation_view.label())
                    .width(88.0)
                    .show_ui(ui, |ui| order(ui, &mut self.annotation_view));
            }
            ui.menu_button("筛选", |ui| {
                if compact {
                    order(ui, &mut self.annotation_view);
                    ui.separator();
                }
                ui.checkbox(&mut self.annotation_show_highlight, "高亮");
                ui.checkbox(&mut self.annotation_show_underline, "下划线");
                ui.checkbox(&mut self.annotation_show_strike, "删除线");
                ui.checkbox(&mut self.annotation_show_ink, "墨迹");
                ui.checkbox(&mut self.annotation_show_note, "便签");
                ui.separator();
                ui.checkbox(&mut self.annotation_only_external, "仅外部");
                ui.checkbox(&mut self.annotation_only_readonly, "仅只读");
            });
            // 输入首字符时，下一帧再为清空按钮分配空间并显示它。
            let show_clear = !self.annotation_search.is_empty();
            let reserve = if show_clear {
                24.0 + ui.spacing().item_spacing.x
            } else {
                0.0
            };
            let width = (ui.available_width() - reserve).max(40.0);
            ui.add_sized(
                [width, ui.spacing().interact_size.y],
                egui::TextEdit::singleline(&mut self.annotation_search)
                    .id(egui::Id::unique("annotation-search"))
                    .hint_text(if width < 100.0 {
                        "搜索"
                    } else {
                        "搜索正文/作者"
                    }),
            )
            .on_hover_text("搜索正文/作者");
            if show_clear && ui.small_button("×").on_hover_text("清空搜索").clicked() {
                self.annotation_search.clear();
            }
        });
    }

    /// 侧栏「注释」标签页：按页分组、类型/正文摘要、筛选与定位。
    fn annotation_rows(&mut self) -> Arc<AnnotationList> {
        let filters = Filters {
            view: self.annotation_view,
            query: self.annotation_search.trim().to_lowercase(),
            kinds: [
                self.annotation_show_highlight,
                self.annotation_show_underline,
                self.annotation_show_strike,
                self.annotation_show_ink,
                self.annotation_show_note,
            ],
            external: self.annotation_only_external,
            readonly: self.annotation_only_readonly,
        };
        if let Some(list) = &self.annotation_list {
            if list.filters == filters && (list.filtering || list.expanded == self.threads.expanded)
            {
                return list.clone();
            }
        }
        let query = &filters.query;
        let mut rows: Vec<AnnotationRow> = Vec::new();
        let filtering = !query.is_empty()
            || filters.external
            || filters.readonly
            || filters.kinds.contains(&false);
        let mut matches = HashSet::new();
        // 借用已有遍历，在任何筛选、折叠之前统计整份文档。
        let mut collect = self
            .annotation_column_content
            .is_none()
            .then(ColumnContent::default);
        for annotation in self.annotations.iter() {
            let (label, visible) = annotation_kind_label(&annotation.kind);
            if !visible {
                continue;
            }
            if let Some(content) = &mut collect {
                content.max_page = content.max_page.max(annotation.page.display_number());
                content.has_threads |= self.threads.node(annotation.id).is_some();
                if let Some((label, _)) = self.sidebar_status(annotation) {
                    if !content.labels.contains(&label) {
                        content.labels.push(label);
                    }
                }
            }
            let enabled = match &annotation.kind {
                AnnotationKind::Highlight { .. } => self.annotation_show_highlight,
                AnnotationKind::Underline { .. } => self.annotation_show_underline,
                AnnotationKind::StrikeOut { .. } => self.annotation_show_strike,
                AnnotationKind::Ink { .. } => self.annotation_show_ink,
                AnnotationKind::Note { .. } => self.annotation_show_note,
            };
            if !enabled {
                continue;
            }
            let external = self.annotation_pdf.external_ids.contains(&annotation.id);
            if self.annotation_only_external && !external {
                continue;
            }
            if self.annotation_only_readonly && !self.annotation_access(annotation).readonly {
                continue;
            }
            if !query.is_empty() && self.annotation_matches_query(annotation, query) {
                matches.insert(annotation.id);
            }
            rows.push(AnnotationRow {
                page: annotation.page,
                id: annotation.id,
                label,
                modified: annotation.modified,
                bounds: annotation.bounds(),
            });
        }
        if let Some(content) = collect {
            self.annotation_column_content = Some(content);
        }
        if !query.is_empty() {
            let mut shown = matches.clone();
            for &id in &matches {
                let mut next = self.threads.node(id).and_then(|n| n.parent);
                while let Some(p) = next {
                    if !shown.insert(p) {
                        break;
                    }
                    next = self.threads.node(p).and_then(|n| n.parent);
                }
            }
            rows.retain(|row| shown.contains(&row.id));
        }
        match self.annotation_view {
            AnnotationListView::ByPage => rows.sort_by(by_page_order),
            AnnotationListView::Recent => rows.sort_by(recent_order),
        }
        let recent = self.annotation_view == AnnotationListView::Recent;
        let total = rows.len();
        let mut counts = BTreeMap::new();
        for row in &rows {
            *counts.entry(row.page.get()).or_default() += 1;
        }
        self.threads.arrange(&mut rows, recent, filtering);
        let list = Arc::new(AnnotationList {
            filters,
            expanded: if filtering {
                HashSet::new()
            } else {
                self.threads.expanded.clone()
            },
            rows,
            matches,
            counts,
            total,
            filtering,
        });
        self.annotation_list = Some(list.clone());
        list
    }

    pub(super) fn draw_annotation_list(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut DocumentSession,
    ) {
        // 清空按钮出现时，控件的最小宽度可能撑大 Ui。列表始终以原可用宽度为上限。
        let list_width = ui.available_width();
        self.annotation_list_controls(ui);
        ui.separator();

        let list = self.annotation_rows();
        let AnnotationList {
            rows,
            matches,
            counts,
            total,
            filtering,
            filters,
            ..
        } = list.as_ref();
        let filtering = *filtering;
        let query = &filters.query;
        let recent = filters.view == AnnotationListView::Recent;
        if rows.is_empty() {
            ui.label(if self.annotations.is_empty() {
                "（本文档还没有注释）"
            } else {
                "（没有匹配的注释）"
            });
            return;
        }
        ui.label(if !query.is_empty() {
            format!("匹配 {} 条", matches.len())
        } else if recent {
            format!("{total} 条 · 按修改时间")
        } else {
            format!("{total} 条")
        });
        let mut last_page: Option<PageIndex> = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // 行宽在整个列表里固定；否则行内容/光标变化会让右侧 ⋯ 逐行漂移。
                let row_width = ui.available_width().min(list_width);
                let columns = annotation_columns::Columns::new(
                    ui,
                    row_width,
                    recent,
                    self.annotation_column_content.as_ref().unwrap(),
                );
                for row in rows {
                    let AnnotationRow { page, id, .. } = *row;
                    if !recent && last_page != Some(page) {
                        if last_page.is_some() {
                            ui.add_space(6.0);
                        }
                        let collapsed = query.is_empty()
                            && self.collapsed_annotation_pages.contains(&page.get());
                        let count = counts.get(&page.get()).copied().unwrap_or(0);
                        let arrow = if collapsed { "▸" } else { "▾" };
                        let text = RichText::new(format!(
                            "{arrow} 第 {} 页（{count} 条）",
                            page.display_number()
                        ))
                        .strong()
                        .color(ui.visuals().weak_text_color());
                        if ui.selectable_label(false, text).clicked() && query.is_empty() {
                            if collapsed {
                                self.collapsed_annotation_pages.remove(&page.get());
                            } else {
                                self.collapsed_annotation_pages.insert(page.get());
                            }
                        }
                        last_page = Some(page);
                    }
                    if !recent
                        && query.is_empty()
                        && self.collapsed_annotation_pages.contains(&page.get())
                    {
                        continue;
                    }
                    // 与 preview 行一致：先按整行宽度占位，再在行内做交互；
                    // 不再嵌套 `ui.horizontal`，否则 available_width 会随文字宽度变化，
                    // 右侧 ⋯ 每行越挪越靠右。
                    let y = ui.cursor().top();
                    if y + OUTLINE_ROW_HEIGHT < ui.clip_rect().top() || y > ui.clip_rect().bottom()
                    {
                        ui.add_space(OUTLINE_ROW_HEIGHT + ui.spacing().item_spacing.y);
                        ui.skip_ahead_auto_ids(1);
                        continue;
                    }
                    let (row_rect, _) = ui.allocate_exact_size(
                        EVec2::new(row_width, OUTLINE_ROW_HEIGHT),
                        Sense::hover(),
                    );
                    if !ui.is_rect_visible(row_rect) {
                        continue;
                    }
                    let mut rect = egui::Rect::from_min_max(
                        row_rect.min + EVec2::new(ROW_INSET, 0.0),
                        row_rect.max,
                    );
                    if let Some(node) = self.threads.node(id) {
                        let shift = (node.depth.min(3) as f32 * 12.).min(columns.max_indent);
                        rect.min.x += shift;
                        let toggle = egui::Rect::from_min_size(
                            rect.min,
                            egui::vec2(THREAD_TOGGLE, rect.height()),
                        );
                        let arrow = if node.descendants == 0 {
                            "↳"
                        } else if filtering || self.threads.expanded.contains(&id) {
                            "▾"
                        } else {
                            "▸"
                        };
                        ui.painter().text(
                            toggle.center(),
                            Align2::CENTER_CENTER,
                            arrow,
                            egui::FontId::proportional(13.),
                            ui.visuals().weak_text_color(),
                        );
                        if node.descendants > 0 && !filtering {
                            let res = ui.interact(
                                toggle,
                                Id::unique(("thread-expand", id.get())),
                                Sense::click(),
                            );
                            if res
                                .on_hover_text(format!("展开或收起 {} 条回复", node.descendants))
                                .clicked()
                                && !self.threads.expanded.remove(&id)
                            {
                                self.threads.expanded.insert(id);
                            }
                        }
                        rect.min.x += THREAD_TOGGLE;
                    }
                    if !query.is_empty() && matches.contains(&id) {
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::same(2),
                            ui.visuals().selection.bg_fill.gamma_multiply(0.35),
                        );
                    }
                    let response = ui.interact(
                        rect,
                        Id::unique(("annotation-row", id.get())),
                        Sense::click(),
                    );
                    if response.hovered() {
                        ui.painter().rect_filled(
                            rect,
                            CornerRadius::ZERO,
                            ui.visuals().widgets.hovered.weak_bg_fill,
                        );
                    }
                    let menu_rect = egui::Rect::from_min_max(
                        egui::pos2(rect.right() - 24.0, rect.top()),
                        rect.max,
                    );
                    self.paint_annotation_columns(ui, row, rect, &columns);
                    let menu_response = ui.interact(
                        menu_rect,
                        Id::unique(("annotation-more", id.get())),
                        Sense::click(),
                    );
                    let color = if menu_response.hovered() {
                        ui.visuals().strong_text_color()
                    } else {
                        ui.visuals().weak_text_color()
                    };
                    self.paint_icon(ui, icons::Icon::More, menu_rect.center(), 16.0, color);
                    let menu_response = menu_response.on_hover_text("更多操作");
                    egui::Popup::menu(&menu_response).show(|ui| {
                        self.annotation_context_menu(ui, id, annotate::MenuOrigin::Sidebar);
                    });

                    let response = response.on_hover_ui(|ui| self.annotation_tooltip(ui, row));
                    response.context_menu(|ui| {
                        self.annotation_context_menu(ui, id, annotate::MenuOrigin::Sidebar);
                    });
                    if response.clicked() {
                        self.focus_annotation(id, session);
                    }
                }
            });
    }

    /// preview 行的 ⋯ / 右键菜单。
    fn preview_row_menu(&mut self, ui: &mut egui::Ui, key: PreviewKey) {
        let Some(preview) = self.custom_previews.get(&key) else {
            return;
        };
        let page = preview.page;
        let point = preview.point;
        let kind = preview.kind;
        let image_ref = (kind == CustomKind::Image && !preview.image_id.is_empty())
            .then(|| (preview.image_id.clone(), preview.image_revision));
        let title = preview.title.clone();
        if let Some(uri) = self.preview_link_uri(key) {
            if ui.button("复制引用链接").clicked() {
                ui.ctx().copy_text(uri);
                self.message = "已复制自定义preview引用链接，可粘到正文".to_string();
                ui.close();
            }
        }
        if ui.button("跳到位置").clicked() {
            self.commands.push(ViewerCommand::GoToPage(page));
            self.commands
                .push(ViewerCommand::CenterOnPagePoint { page, point });
            self.message = format!("已跳到第 {} 页", page.display_number());
            ui.close();
        }
        let restriction = self.annotation_pdf.data_write_restriction();
        let edit_button = |ui: &mut egui::Ui, label: &str| {
            let button = ui.add_enabled(restriction.is_none(), egui::Button::new(label));
            if let Some(reason) = restriction {
                button.on_disabled_hover_text(reason)
            } else {
                button
            }
        };
        if edit_button(ui, "编辑标题").clicked() {
            self.editing_title = Some((key, title));
            ui.close();
        }
        if let Some((record_id, revision)) = image_ref {
            if ui.button("复制图片引用").clicked() {
                ui.ctx()
                    .copy_text(crate::image_store::image_uri(&record_id, revision));
                self.message = "已复制图片引用，可粘到正文".to_string();
                ui.close();
            }
        }
        if edit_button(ui, "删除条目（可撤销）").clicked() {
            self.delete_custom_preview(key);
            ui.close();
        }
    }

    /// 侧栏的"自定义preview（Pin）"列表：
    /// 标题左对齐、页码右对齐、过长标题截断；双击跳转；悬浮显示临时浮窗；
    /// 单击生成/唤出持久浮窗（已有则高亮并置顶，一次性高亮有时限）。
    pub(super) fn draw_pin_list(&mut self, ui: &mut egui::Ui, session: &mut DocumentSession) {
        if self.custom_previews.is_empty() {
            ui.label("（还没有自定义preview）");
            return;
        }
        let row_height = OUTLINE_ROW_HEIGHT;
        let mut hovered: Option<(PreviewKey, egui::Rect)> = None;
        let count = self.custom_previews.len();
        egui::ScrollArea::vertical().show_rows(ui, row_height, count, |ui, range| {
            let row_width = ui.available_width();
            for index in range {
                let Some((&key, preview)) = self.custom_previews.get_index(index) else {
                    continue;
                };
                // 行首：类型符号 + 标题（长标题截断）+ 右侧页码
                let kind_icon = match preview.kind {
                    CustomKind::Text => icons::Icon::TextPreview,
                    CustomKind::Image => icons::Icon::ImagePreview,
                };
                let title = if preview.title.is_empty() {
                    "（无题）".to_string()
                } else {
                    preview.title.clone()
                };
                let page_label = format!("第 {} 页", preview.page.display_number());

                // 1) 先占位（整行宽度），2) 再画，3) 最后在该矩形上注册交互。
                // 顺序很重要：交互最后注册才会盖在内容之上、稳定收到点击。
                let (rect, _) =
                    ui.allocate_exact_size(EVec2::new(row_width, row_height), Sense::hover());
                let response = ui.interact(rect, Id::unique(("pin-row", key)), Sense::click());
                if response.hovered() {
                    ui.painter().rect_filled(
                        rect,
                        CornerRadius::ZERO,
                        ui.visuals().widgets.hovered.weak_bg_fill,
                    );
                    // 悬浮响应可整体关闭（用户要求）：关掉后既不出临时预览、也不点亮旧浮窗
                    if self.pin_hover_enabled {
                        // 该条目已有正式浮窗 → **只**高亮并置顶那个浮窗，不再显示临时预览；
                        // 没有正式浮窗时才显示临时预览浮窗。
                        if self.highlight_existing_custom_float(key).is_none() {
                            // 缺图（例如刚从存档恢复）→ 现在按当前缩放合成；未就绪则下帧自动重试
                            self.ensure_custom_snapshot(ui, session, key);
                            hovered = Some((key, rect));
                        }
                    }
                }
                let painter = ui.painter();
                let menu_width = 20.0;
                let page_width = 56.0;
                let icon_width = 22.0;
                let title_width =
                    (rect.width() - page_width - menu_width - icon_width - 8.0).max(24.0);
                self.paint_icon(
                    ui,
                    kind_icon,
                    egui::pos2(rect.min.x + 10.0, rect.center().y),
                    14.0,
                    ui.visuals().text_color(),
                );
                let job = overflow_layout(
                    &title,
                    egui::FontId::proportional(13.0),
                    ui.visuals().strong_text_color(),
                    title_width,
                    1,
                );
                let galley = painter.layout_job(job);
                painter.galley(
                    egui::pos2(
                        rect.min.x + icon_width,
                        rect.center().y - galley.size().y * 0.5,
                    ),
                    galley,
                    ui.visuals().strong_text_color(),
                );
                painter.text(
                    egui::pos2(rect.max.x - menu_width - 4.0, rect.center().y),
                    Align2::RIGHT_CENTER,
                    &page_label,
                    egui::FontId::proportional(11.0),
                    ui.visuals().weak_text_color(),
                );

                if response.clicked() {
                    // 单击立即生成/唤出浮窗；跳转/编辑/删除/复制链接都收进 ⋯ 菜单。
                    self.ensure_custom_snapshot(ui, session, key);
                    self.activate_custom_preview(key, Some(rect));
                }

                let menu_rect = egui::Rect::from_center_size(
                    egui::pos2(rect.max.x - 10.0, rect.center().y),
                    EVec2::new(menu_width, row_height),
                );
                let menu_response =
                    ui.interact(menu_rect, Id::unique(("preview-more", key)), Sense::click());
                let color = if menu_response.hovered() {
                    ui.visuals().strong_text_color()
                } else {
                    ui.visuals().weak_text_color()
                };
                self.paint_icon(ui, icons::Icon::More, menu_rect.center(), 16.0, color);
                let menu_response = menu_response.on_hover_text("更多操作");
                egui::Popup::menu(&menu_response).show(|ui| {
                    self.preview_row_menu(ui, key);
                });
                response.context_menu(|ui| {
                    self.preview_row_menu(ui, key);
                });
            }
        });
        // 悬浮条目 → 只显示临时浮窗（离开即关）；同时记录行矩形用于定位
        self.custom_hover = hovered;
    }
}

#[test]
fn narrow_sidebar_keeps_readonly_filter_clickable() {
    use crate::app::test_support::{click, reader, Scratch};
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = crate::app::replay::samples::Sample::Annotations
        .write(&dir.0)
        .unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    app.show_outline = true;
    app.sidebar_width = SIDEBAR_MIN_WIDTH;
    app.sidebar_tab = SidebarPane::Outline;
    app.annotation_search = "alpha".into();
    let ctx = egui::Context::default();
    click(&mut app, &ctx, "注释");
    assert!(app.sidebar_tab == SidebarPane::Annotations);
    click(&mut app, &ctx, "筛选");
    click(&mut app, &ctx, "仅只读");
    assert!(app.annotation_only_readonly);
    click(&mut app, &ctx, "筛选");
    click(&mut app, &ctx, "最近修改");
    assert_eq!(app.annotation_view, AnnotationListView::Recent);
}

#[test]
fn annotation_search_and_filter_share_one_row() {
    let mut app = crate::app::test_support::reader();
    app.annotation_view = AnnotationListView::Recent;
    let ctx = egui::Context::default();
    for width in [140.0, 210.0, 244.0, 500.0] {
        for query in ["", "a long annotation search query"] {
            app.annotation_search = query.into();
            let mut draw = |ui: &mut egui::Ui| {
                ui.set_width(width);
                app.annotation_list_controls(ui);
            };
            // read_response 读取上一帧的控件矩形。
            ctx.run_ui(Default::default(), &mut draw)
                .drop_without_applying_deltas();
            let output = ctx.run_ui(Default::default(), draw);
            let search = ctx
                .read_response(egui::Id::unique("annotation-search"))
                .unwrap()
                .rect;
            let position = |label: &str| {
                output.shapes.iter().find_map(|s| match &s.shape {
                    egui::Shape::Text(t) if t.galley.text() == label => {
                        Some(t.pos + t.galley.size() * 0.5)
                    }
                    _ => None,
                })
            };
            let filter = position("筛选").unwrap();
            assert!(filter.x < search.left() && search.y_range().contains(filter.y));
            assert!(search.right() <= width + 1.0, "{width} {search:?}");
            if !query.is_empty() {
                let clear = position("×").unwrap();
                assert!(
                    search.y_range().contains(clear.y) && clear.x <= width,
                    "{width} {clear:?}"
                );
            }
            output.drop_without_applying_deltas();
        }
    }
}
