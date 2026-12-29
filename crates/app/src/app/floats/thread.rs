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
            egui::ScrollArea::vertical()
                .id_salt("posts")
                .auto_shrink([false, false])
                .scroll_source(source)
                .show(ui, |ui| {
                    // 菜单可以删除当前回复，先快照可见 ID，下一帧再排版新的层级。
                    let ids: Vec<_> = self.threads.displayed(root).collect();
                    for id in ids {
                        let Some(node) = self.threads.node(id) else {
                            continue;
                        };
                        ui.push_id(id.get(), |ui| {
                            self.draw_post(ui, window, id, node, &palette)
                        });
                        if id == root {
                            ui.separator();
                        }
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
                let mut edit = false;
                let heading = ui
                    .horizontal(|ui| {
                        let (dot, _) = ui.allocate_exact_size(egui::vec2(9., 14.), Sense::hover());
                        ui.painter().circle(
                            dot.center(),
                            3.5,
                            Color32::from_rgb(r, g, b),
                            Stroke::new(0.6, palette.muted),
                        );
                        let author = if author.trim().is_empty() {
                            "未署名"
                        } else {
                            &author
                        };
                        let author_width = (ui.available_width()
                            - if node.parent.is_none() { 0. } else { 65. })
                        .max(20.);
                        let label = egui::Label::new(RichText::new(author).strong().size(12.))
                            .truncate()
                            .halign(Align::Min);
                        ui.add_sized([author_width, 17.], label)
                            .on_hover_text(format!("{author}\n注释 ID #{}", id.get()));
                        if node.parent.is_some() {
                            edit = ui
                                .add_enabled(can_edit, egui::Button::new("编辑").small())
                                .on_hover_text("编辑此条回复的正文")
                                .clicked();
                            ui.menu_button("⋯", |ui| self.annotation_context_menu(ui, id));
                        }
                    })
                    .response
                    .rect;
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
                            .on_hover_text("定位到上级注释")
                            .clicked()
                        {
                            self.threads.reveal(parent, now + ANNOTATION_FOCUS);
                        }
                    }
                    if let Some(time) = time {
                        ui.label(RichText::new(time).size(11.).color(palette.muted));
                    }
                    if let Some(status) = status {
                        ui.label(RichText::new(status.label).size(11.).color(palette.muted))
                            .on_hover_text(status.tooltip);
                    }
                });
                let body = ui
                    .scope(|ui| self.draw_post_body(ui, window, content, palette))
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
