//! 一个讨论串只持有一个浮窗。分条渲染以隔离 Markdown、富文本预览、菜单和编辑归属。
use super::*;
use egui::{Align, RichText};

impl PdfReaderApp {
    pub(in crate::app) fn thread_owner(&self, index: usize) -> Option<AnnotationId> {
        let FloatOwner::Annotation(root) = self.floats.get(index)?.owner else {
            return None;
        };
        self.threads.node(root).map(|n| n.root)
    }

    pub(super) fn draw_thread(
        &mut self,
        ui: &mut egui::Ui,
        root: AnnotationId,
        window: u64,
        rect: egui::Rect,
        wheel: bool,
    ) {
        let area = float_body_rect(rect).shrink2(egui::vec2(8., 7.));
        if !area.is_positive() {
            return;
        }
        let palette = float_palette(self.dark_mode);
        let frame = egui::UiBuilder::new()
            .max_rect(area)
            .id_salt(("thread", window));
        ui.scope_builder(frame, |ui| {
            ui.set_clip_rect(area);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Wrap);
            ui.visuals_mut().override_text_color = Some(palette.text);
            ui.visuals_mut().hyperlink_color = palette.link;
            let source = egui::scroll_area::ScrollSource {
                mouse_wheel: wheel,
                ..Default::default()
            };
            // 菜单可以删除当前回复，先快照展开的 ID，下一帧再排版新的层级。
            let ids: Vec<_> = self.threads.displayed(root).collect();
            let virtualize = ids.len() > 24;
            let target = self
                .threads
                .scroll_to
                .and_then(|id| ids.iter().position(|&i| i == id));
            egui::ScrollArea::vertical()
                .animated(!virtualize)
                .id_salt("posts")
                .auto_shrink([false, false])
                .scroll_source(source)
                .show_viewport(ui, |ui, viewport| {
                    // 长串只排版视口和跳转目标。高度计入间距及根分隔线，未知时
                    // 暂估一条短回复，进入视口即用真实的 Markdown/富文本高度修正。
                    // 跳转帧同时测量目标前一屏，避免抵达末尾时较长的上级把目标挤出视口。
                    let preceding = (viewport.height() / 48.).ceil() as usize;
                    let destination = target.map(|i| i.saturating_sub(preceding)..=i);
                    let top = ui.cursor().top();
                    let mut skipped = 0.;
                    for (index, id) in ids.into_iter().enumerate() {
                        if virtualize
                            && !destination
                                .as_ref()
                                .is_some_and(|range| range.contains(&index))
                        {
                            let y = ui.cursor().top() - top + skipped;
                            let height = self.threads.heights.get(&id).copied().unwrap_or(112.);
                            if y + height < viewport.top() || y > viewport.bottom() {
                                skipped += height;
                                // push_id 占一个自动 ID，根分隔线再占一个。
                                ui.skip_ahead_auto_ids(1 + usize::from(id == root));
                                continue;
                            }
                        }
                        if skipped > 0. {
                            ui.add_space(skipped);
                            skipped = 0.;
                        }
                        let start = ui.cursor().top();
                        let Some(node) = self.threads.node(id) else {
                            continue;
                        };
                        ui.push_id(id.get(), |ui| {
                            // 子控件可能撑宽父布局。每条都从同一个可视宽度开始。
                            ui.set_width(viewport.width().min(area.width()));
                            self.draw_post(ui, window, id, node, &palette)
                        });
                        if id == root {
                            ui.separator();
                        }
                        if virtualize && self.threads.node(id).is_some() {
                            self.threads.heights.insert(id, ui.cursor().top() - start);
                        }
                    }
                    if skipped > 0. {
                        ui.set_min_height(
                            ui.cursor().top() - top + skipped - ui.spacing().item_spacing.y,
                        );
                    }
                });
        });
    }

    fn draw_post(
        &mut self,
        ui: &mut egui::Ui,
        window: u64,
        id: AnnotationId,
        node: threads::Node,
        palette: &FloatPalette,
    ) {
        let now = self.runtime.clock.now();
        let active = self
            .threads
            .focus
            .is_some_and(|(target, until)| target == id && now < until);
        let fill = if active {
            ui.ctx().request_repaint();
            ui.visuals().selection.bg_fill.gamma_multiply(0.28)
        } else {
            Color32::TRANSPARENT
        };
        let width = ui.available_width();
        let indent = (node.depth.min(3) as f32 * 12.).min((width - 145.).max(0.));
        let margin = egui::Margin {
            left: indent as i8 + 5,
            right: 4,
            top: 4,
            bottom: 5,
        };
        let card = egui::Frame::NONE
            .inner_margin(margin)
            .fill(fill)
            .corner_radius(4)
            .show(ui, |ui| {
                ui.set_width((width - indent - 9.).max(1.));
                ui.spacing_mut().item_spacing = egui::vec2(4., 3.);
                let Some(a) = self.annotations.get(id) else {
                    return;
                };
                let author = a.author.clone().unwrap_or_default();
                let time = a.modified.or(a.created).map(crate::view::format_local_time);
                let status = self.annotation_status(a);
                let can_edit = self.annotation_body_editable(id) && self.editing_body.is_none();
                let content = self.annotation_float_content(a);
                let [r, g, b] = a.color;
                let (heading, _) =
                    ui.allocate_exact_size(egui::vec2(ui.available_width(), 19.), Sense::hover());
                let dot = heading.left_center() + egui::vec2(4.5, 0.);
                ui.painter().circle(
                    dot,
                    3.5,
                    Color32::from_rgb(r, g, b),
                    Stroke::new(0.6, palette.muted),
                );

                let mut author_rect = heading;
                author_rect.min.x += 13.;
                let edit = node.parent.is_some()
                    && self.reply_actions(ui, id, &mut author_rect, can_edit, palette);
                let author = if author.trim().is_empty() {
                    "未署名"
                } else {
                    &author
                };
                if author_rect.width() > 0. {
                    ui.new_child(
                        egui::UiBuilder::new()
                            .max_rect(author_rect)
                            .layout(egui::Layout::left_to_right(Align::Center)),
                    )
                    .add(egui::Label::new(RichText::new(author).strong().size(12.)).truncate())
                    .float_hint(format!("{author}\n注释 ID #{}", id.get()));
                }
                if self.threads.scroll_to == Some(id) {
                    ui.scroll_to_rect(heading, Some(Align::Center));
                    self.threads.scroll_to = None;
                }
                ui.horizontal_wrapped(|ui| {
                    if let Some(parent) = node.parent {
                        let name = self
                            .annotations
                            .get(parent)
                            .and_then(|a| a.author.as_deref())
                            .unwrap_or("未署名");
                        let short: String = name.chars().take(10).collect();
                        if ui
                            .link(RichText::new(format!("回复 {short}")).size(11.))
                            .float_hint("定位到上级注释")
                            .clicked()
                        {
                            self.threads.reveal(parent, now + ANNOTATION_FOCUS);
                        }
                    }
                    let reason = self.reply_disabled(id);
                    let reply = ui.add_enabled(
                        reason.is_none(),
                        egui::Button::new(RichText::new("回复").size(12.).color(palette.link))
                            .min_size(egui::vec2(34., 18.))
                            .frame(false),
                    );
                    if let Some(reason) = reason {
                        reply.float_hint(reason);
                    } else if reply.clicked() {
                        self.open_reply_editor(id, ui.ctx());
                    }
                    if let Some(time) = time {
                        ui.label(RichText::new(time).size(11.).color(palette.muted));
                    }
                    if let Some(status) = status {
                        ui.label(RichText::new(status.label).size(11.).color(palette.muted))
                            .float_hint(status.tooltip);
                    }
                });
                let body = ui
                    .scope(|ui| {
                        ui.set_width(heading.width());
                        self.draw_post_body(ui, window, content, palette)
                    })
                    .response;
                let double_click = body.contains_pointer()
                    && ui.input(|input| {
                        input
                            .pointer
                            .button_double_clicked(egui::PointerButton::Primary)
                    });
                if can_edit && (edit || double_click) {
                    let owner = FloatOwner::Annotation(id);
                    if let Some(text) = self.body_source(owner).map(str::to_owned) {
                        self.open_body_editor(owner, text, None, ui.ctx());
                    }
                }
                if node.descendants > 0 {
                    let arrow = if self.threads.folded.contains(&id) {
                        "▸"
                    } else {
                        "▾"
                    };
                    let label =
                        RichText::new(format!("{arrow} {} 条回复", node.descendants)).size(12.);
                    if ui.link(label).clicked() && !self.threads.folded.remove(&id) {
                        self.threads.folded.insert(id);
                    }
                }
            })
            .response
            .rect;
        if node.depth > 0 {
            let x = card.left() + indent - 1.;
            ui.painter().line_segment(
                [egui::pos2(x, card.top()), egui::pos2(x, card.bottom())],
                Stroke::new(1.5, palette.border),
            );
        }
    }

    fn reply_actions(
        &mut self,
        ui: &mut egui::Ui,
        id: AnnotationId,
        author_rect: &mut egui::Rect,
        can_edit: bool,
        palette: &FloatPalette,
    ) -> bool {
        // 从右侧依次分配三枚固定大小的图标。字号和按钮内边距都不影响正文宽度。
        let uri = self.annotation_link_uri(id);
        let editing = self.editing_body.is_some();
        let mut action = |icon, enabled: bool, hint: &str| {
            let center = author_rect.right_center() - egui::vec2(10., 0.);
            author_rect.max.x -= 21.;
            let rect = egui::Rect::from_center_size(center, EVec2::splat(18.));
            let sense = if enabled {
                Sense::click()
            } else {
                Sense::hover()
            };
            let response = ui.interact(rect, ui.make_persistent_id(icon), sense);
            let color = if !enabled {
                palette.muted
            } else if response.hovered() {
                palette.icon_hover
            } else {
                palette.icon
            };
            self.paint_icon(ui, icon, center, 13., color);
            response.float_hint(hint)
        };
        let menu = action(icons::Icon::More, true, "此条回复的其他操作");
        let copy = action(
            icons::Icon::Link,
            uri.is_some(),
            if uri.is_some() {
                "复制此条回复的引用链接"
            } else {
                "外部注释默认不可引用（可在 ? 中开启跨会话外部注释链接）"
            },
        );
        let edit = action(
            icons::Icon::Edit,
            can_edit,
            if can_edit {
                "编辑此条回复的正文"
            } else if editing {
                "请先结束当前编辑"
            } else {
                "此条回复的正文不可编辑"
            },
        )
        .clicked();
        if copy.clicked() {
            if let Some(uri) = uri {
                ui.ctx().copy_text(uri);
                self.message = "已复制回复引用链接，可粘到正文".into();
            }
        }
        egui::Popup::menu(&menu)
            .show(|ui| self.annotation_context_menu(ui, id, annotate::MenuOrigin::Thread));
        edit
    }

    fn draw_post_body(
        &mut self,
        ui: &mut egui::Ui,
        window: u64,
        content: FloatContent,
        palette: &FloatPalette,
    ) {
        match content {
            FloatContent::Rich(preview) => {
                let tint = if matches!(preview, RichPreview::Unavailable) {
                    palette.warning
                } else {
                    palette.text
                };
                ui.add(
                    egui::Label::new(RichText::new(preview.display()).color(tint))
                        .wrap()
                        .selectable(true),
                );
            }
            FloatContent::Text(text) if text.trim().is_empty() => {
                ui.weak("无正文");
            }
            FloatContent::Text(text) if self.markdown_floats => {
                let normalized = crate::markdown::normalize_display_math(
                    &crate::markdown::preserve_single_line_breaks(&text),
                );
                let source =
                    crate::image_store::canonicalize_markdown(&normalized, &self.markdown.images);
                let cache = self.markdown.caches.entry(window).or_default();
                let math = self.markdown.math_cache.clone();
                let color = palette.text;
                let render = move |ui: &mut egui::Ui, tex: &str, inline: bool| {
                    crate::math::paint(ui, &math, tex, inline, color)
                };
                self.markdown.rendered = true;
                ui.spacing_mut().item_spacing.x = 0.;
                egui_commonmark::CommonMarkViewer::new()
                    .render_math_fn(Some(&render))
                    .show(ui, cache, &source);
            }
            FloatContent::Text(text) => {
                ui.add(egui::Label::new(text).wrap().selectable(true));
            }
            _ => {}
        }
    }
}
