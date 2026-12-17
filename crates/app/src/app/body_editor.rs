//! 正文草稿始终绑定原记录。只有成功提交或明确放弃后才执行挂起操作。

use super::*;

use eframe::egui;
use egui::{Color32, Id};

pub(super) struct BodyDraft {
    owner: FloatOwner,
    text: String,
    focus: bool,
    initial_cursor: Option<usize>,
    error: Option<String>,
}

impl PdfReaderApp {
    /// 打开正文编辑窗口；每次换一个会话号，使编辑区滚动位置从顶部开始。
    pub(super) fn open_body_editor(
        &mut self,
        owner: FloatOwner,
        text: String,
        cursor: Option<usize>,
        ctx: &egui::Context,
    ) {
        if self.editing_body.is_some() || self.body_source(owner).is_none() {
            return;
        }
        self.body_edit_session = self.body_edit_session.wrapping_add(1).max(1);
        self.editing_body = Some(BodyDraft {
            owner,
            text,
            focus: true,
            initial_cursor: Some(cursor.unwrap_or(0)),
            error: None,
        });
        ctx.request_repaint();
    }

    /// 浮窗正文的正式编辑窗口：双击/✎ 打开，显式保存或取消。
    ///
    /// 不再使用 `ui.put(TextEdit)` 塞进浮窗 body：body 尺寸由用户决定，
    /// 长文本会被截断且无法滚动。这里用可调整大小的 `Window` + 内部
    /// `ScrollArea`，编辑区独立于浮窗尺寸；保存仍走 `SetBody`/`SetPreviewBody`。
    pub(super) fn draw_body_editor(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.editing_body.take() else {
            return;
        };
        let BodyDraft {
            owner,
            mut text,
            mut focus,
            mut initial_cursor,
            error,
        } = draft;
        let title = match owner {
            FloatOwner::Custom(key) => self
                .custom_previews
                .get(&key)
                .map(|p| p.title.as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("自定义preview")
                .to_owned(),
            FloatOwner::Annotation(id) => format!("标注 #{}", id.get()),
            FloatOwner::None => "来源不可用".into(),
        };
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        let suspended = self.modal_owns_keyboard(ctx);
        let image_choices = self.image_choices();
        let session = self.body_edit_session;
        let text_edit_id = Id::unique(("edit-body-text", session));
        egui::Window::new(format!("编辑正文 · {title}"))
            .id(Id::unique("edit-body"))
            .resizable(true)
            .collapsible(false)
            .default_width(560.0)
            .default_height(420.0)
            .min_width(360.0)
            .min_height(240.0)
            .open(&mut open)
            .show(ctx, |ui| {
                if suspended {
                    ui.disable();
                }
                if let Some(message) = &error {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                }
                ui.label("原始 Markdown；保存后按现有路径写回注释或 preview。");
                ui.collapsing("插入内部图片", |ui| {
                    if image_choices.is_empty() {
                        ui.label("还没有可引用的图片 preview 或引用点。");
                    } else {
                        for (label, uri) in &image_choices {
                            if ui
                                .small_button(label)
                                .on_hover_text("插入到当前光标位置")
                                .clicked()
                            {
                                let alt: String = label
                                    .chars()
                                    .map(|ch| match ch {
                                        '[' | ']' | '\n' | '\r' => ' ',
                                        _ => ch,
                                    })
                                    .collect();
                                insert_at_text_cursor(
                                    ui.ctx(),
                                    text_edit_id,
                                    &mut text,
                                    &format!("\n![{alt}]({uri})\n"),
                                );
                                focus = true;
                            }
                        }
                    }
                });
                // 编辑区跟随窗口：按剩余高度算行数，窗口拉大/拉小都填满，
                // 单行短文本也不会出现无意义的滚动条。
                // TextEdit 的实际行高就是字体行高；不要再加 item_spacing，
                // 否则窗口越大，算出的行数越少，底部空白越明显。
                let line_height = ui.text_style_height(&egui::TextStyle::Monospace).max(10.0);
                let editor_height = (ui.available_height() - 46.0).max(60.0);
                let rows = (((editor_height - 8.0) / line_height).floor() as usize).max(1);
                egui::ScrollArea::vertical()
                    .id_salt(("edit-body-scroll", session))
                    .auto_shrink([false, false])
                    .max_height(editor_height)
                    .show(ui, |ui| {
                        let response = ui.add(
                            egui::TextEdit::multiline(&mut text)
                                .id(text_edit_id)
                                .cursor_at_end(false)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(rows),
                        );
                        if focus {
                            response.request_focus();
                            focus = false;
                        }
                        // 在控件绘制之后再写入光标状态：TextEdit 本帧先按旧状态
                        // 绘制，下一帧会加载这里写入的 cursor，并保持滚动可见。
                        if let Some(index) = initial_cursor.take() {
                            let mut state =
                                egui::text_edit::TextEditState::load(ui.ctx(), text_edit_id)
                                    .unwrap_or_default();
                            state
                                .cursor
                                .set_char_range(Some(egui::text::CCursorRange::one(
                                    egui::text::CCursor::new(index),
                                )));
                            state.store(ui.ctx(), text_edit_id);
                            response.request_focus();
                            let galley = ui.ctx().fonts_mut(|fonts| {
                                fonts.layout(
                                    text.clone(),
                                    egui::FontId::monospace(13.0),
                                    Color32::from_gray(225),
                                    ui.available_width(),
                                )
                            });
                            let cursor_rect =
                                galley.pos_from_cursor(egui::text::CCursor::new(index));
                            ui.scroll_to_rect(cursor_rect, Some(egui::Align::Center));
                        }
                    });
                if !suspended && ui.input(|input| input.key_pressed(egui::Key::Escape)) {
                    cancel = true;
                }
                if !suspended
                    && ui.input(|input| {
                        (input.modifiers.command || input.modifiers.ctrl)
                            && input.key_pressed(egui::Key::Enter)
                    })
                {
                    save = true;
                }
                ui.separator();
                ui.horizontal(|ui| {
                    if ui.button("保存").clicked() {
                        save = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
            });
        self.editing_body = Some(BodyDraft {
            owner,
            text,
            focus,
            initial_cursor,
            error,
        });
        if suspended {
            return;
        }
        if save {
            self.save_body_draft();
        } else if !open && self.body_edit_dirty() {
            self.save_flow.pending_edit_action = Some(EditDiscardAction::CloseEditor);
        } else if cancel || !open {
            self.editing_body = None;
            self.message = "已取消编辑".to_string();
        }
    }

    /// 缺失来源与空正文不同。图片加载期间可能显示空文本占位，不能当作文字预览编辑。
    pub(super) fn body_source(&self, owner: FloatOwner) -> Option<&str> {
        match owner {
            FloatOwner::Custom(key) => self
                .custom_previews
                .get(&key)
                .filter(|preview| preview.kind == CustomKind::Text)
                .map(|preview| preview.text.as_deref().unwrap_or_default()),
            FloatOwner::Annotation(id) => self
                .annotations
                .get(id)
                .map(|annotation| annotation.body.as_deref().unwrap_or_default()),
            FloatOwner::None => None,
        }
    }

    fn save_body_draft(&mut self) -> bool {
        let Some(mut draft) = self.editing_body.take() else {
            return false;
        };
        if !self.commit_body_edit(draft.owner, &draft.text) {
            draft.error = Some(self.message.clone());
            draft.focus = true;
            self.editing_body = Some(draft);
            return false;
        }
        self.markdown.math_recheck_pending = true;
        self.message = "已更新内容".into();
        true
    }

    pub(super) fn commit_body_edit(&mut self, owner: FloatOwner, text: &str) -> bool {
        let Some(current) = self.body_source(owner) else {
            self.message = "正文来源不可用，未提交。请复制草稿后再关闭编辑器".into();
            return false;
        };
        if current == text {
            return true;
        }
        let edit = match owner {
            FloatOwner::Custom(key) => AppEdit::SetPreviewBody {
                key,
                before: self.custom_previews[&key].text.clone(),
                after: Some(text.to_owned()),
            },
            FloatOwner::Annotation(id) => {
                let Some(annotation) = self.annotations.get(id) else {
                    return false;
                };
                AppEdit::SetBody {
                    id,
                    page: annotation.page,
                    before: annotation.body.clone(),
                    after: (!text.is_empty()).then(|| text.to_owned()),
                }
            }
            FloatOwner::None => return false,
        };
        self.apply_edit(edit, true)
    }

    pub(super) fn body_edit_owner(&self) -> Option<FloatOwner> {
        self.editing_body.as_ref().map(|draft| draft.owner)
    }

    pub(super) fn body_edit_dirty(&self) -> bool {
        self.editing_body
            .as_ref()
            .is_some_and(|draft| self.body_source(draft.owner) != Some(draft.text.as_str()))
    }

    /// 侧栏和画布菜单均可在非模态编辑器打开时删除来源。
    pub(super) fn protect_body_draft(&mut self, owner: FloatOwner) -> bool {
        if self.body_edit_owner() != Some(owner) || !self.body_edit_dirty() {
            return false;
        }
        self.message = "正文尚未提交，请先保存或取消编辑，再删除该条目".into();
        if let Some(draft) = &mut self.editing_body {
            draft.error = Some(self.message.clone());
        }
        true
    }

    /// 正文草稿未保存时，关闭浮窗/切换文件前的确认框。
    pub(super) fn draw_edit_discard_dialog(&mut self, ctx: &egui::Context) {
        let Some(action) = self.save_flow.pending_edit_action.clone() else {
            return;
        };
        let what = match self.body_edit_owner() {
            Some(FloatOwner::Annotation(_)) => "注释正文",
            Some(FloatOwner::Custom(_)) => "文字 preview 正文",
            _ => "正文",
        };
        let reason = match &action {
            EditDiscardAction::CloseEditor => "关闭编辑窗口前",
            EditDiscardAction::CloseFloat(_) => "关闭浮窗或切换文件前",
            EditDiscardAction::Open(_) => "关闭浮窗或切换文件前",
            EditDiscardAction::Quit => "关闭软件前",
        };
        let mut save = false;
        let mut discard = false;
        let mut cancel = false;
        egui::Modal::new(Id::unique("edit-discard")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(format!("{what}尚未保存"));
            ui.label(format!("{reason}，是否保存当前{what}？"));
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("保存并继续").clicked() {
                    save = true;
                }
                if ui.button("放弃修改").clicked() {
                    discard = true;
                }
                if ui.button("取消").clicked() {
                    cancel = true;
                }
            });
        });
        if cancel || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.save_flow.pending_edit_action = None;
            return;
        }
        if save || discard {
            self.resolve_edit_action(save, ctx);
        }
    }

    fn resolve_edit_action(&mut self, save: bool, ctx: &egui::Context) {
        let Some(action) = self.save_flow.pending_edit_action.take() else {
            return;
        };
        if save {
            if !self.save_body_draft() {
                return;
            }
        } else {
            self.editing_body = None;
            self.message = "已放弃正文修改".into();
        }
        self.run_edit_action(action, ctx);
    }

    /// 双击浮窗正文 → 进入原位编辑（自定义文字 preview 或注释正文）。
    pub(super) fn detect_body_double_click(&mut self, ui: &mut egui::Ui) {
        if self.editing_body.is_some() || self.interaction.capturing() {
            return;
        }
        // 只认最上层浮窗的**正文区**：标题栏/按钮/手柄不在这里处理。
        // 用原始双击事件 + 纯 hit-test，而不是再注册一层 `float-body-edit`；
        // 后者会注册在 ✎/✕ 之后，抢走高浮窗标题栏上的双击（打开低浮窗编辑器）。
        if !ui.input(|input| {
            input
                .pointer
                .button_double_clicked(egui::PointerButton::Primary)
        }) {
            return;
        }
        if ui.ctx().egui_is_using_pointer() {
            return;
        }
        let Some(position) = ui.ctx().pointer_interact_pos() else {
            return;
        };
        if crate::app::floats::pointer_over_overlay(ui.ctx(), self.canvas_layer, position) {
            return;
        }
        let Some(index) = self.topmost_float_at(position) else {
            return;
        };
        let rect = self.floats[index].rect;
        if !crate::app::floats::float_body_rect(rect).contains(position) {
            return;
        }
        // Markdown 非空正文由 `draw_floats` 的 body 响应当场处理（链接/滚动控件）。
        if self.markdown_floats
            && matches!(&self.floats[index].content, FloatContent::Text(text) if !text.is_empty())
        {
            return;
        }
        let owner = self.floats[index].owner;
        let Some(text) = self.body_source(owner).map(str::to_owned) else {
            return;
        };
        let body_rect = crate::app::floats::float_body_rect(rect);
        let cursor = Some(body_cursor_from_pointer(
            ui.ctx(),
            &text,
            body_rect,
            position,
            false,
            egui::Vec2::ZERO,
            None,
        ));
        self.open_body_editor(owner, text, cursor, ui.ctx());
    }

    /// 编辑题目 / 正文的对话框（✎ 按钮与"固定浮窗内双击文字"共用）。
    pub(super) fn draw_edit_dialogs(&mut self, ctx: &egui::Context) {
        // ---- 正文编辑（正式窗口）----
        self.draw_body_editor(ctx);
        self.draw_edit_discard_dialog(ctx);
        self.draw_math_help(ctx);

        // ---- 题目 ----
        if let Some((key, mut text)) = self.editing_title.take() {
            let mut save = false;
            let mut cancel = false;
            egui::Modal::new(Id::unique("edit-title")).show(ctx, |ui| {
                ui.set_width(360.0);
                ui.heading("修改题目");
                ui.add(egui::TextEdit::singleline(&mut text).desired_width(f32::INFINITY));
                ui.separator();
                ui.horizontal(|ui| {
                    save = ui.button("save").clicked() || ui.button("关闭").clicked();
                    cancel = ui.button("cancel").clicked();
                });
            });
            if save {
                if let Some(preview) = self.custom_previews.get(&key) {
                    if preview.title != text {
                        self.apply_edit(
                            AppEdit::SetPreviewTitle {
                                key,
                                before: preview.title.clone(),
                                after: text,
                            },
                            true,
                        );
                    }
                    self.message = "已更新题目".into();
                }
            } else if !cancel {
                self.editing_title = Some((key, text));
            }
        }
    }
    pub(super) fn run_edit_action(&mut self, action: EditDiscardAction, ctx: &egui::Context) {
        match action {
            EditDiscardAction::CloseEditor => self.editing_body = None,
            EditDiscardAction::CloseFloat(id) => self.close_float(id),
            EditDiscardAction::Open(path) => self.request_open(path),
            EditDiscardAction::Quit => {
                if self.is_dirty() {
                    // 正文保存后可能让文档变脏；交给已有的未保存文档提示。
                    self.save_flow.pending_action = Some(PendingAction {
                        kind: PendingActionKind::Quit,
                    });
                } else {
                    self.save_flow.closing_after_decision = true;
                    self.remember_document_view();
                    self.flush_settings(Some(ctx));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
