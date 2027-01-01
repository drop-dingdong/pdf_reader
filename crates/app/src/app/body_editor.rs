//! 正文草稿始终绑定原记录。只有成功提交或明确放弃后才执行挂起操作。

use super::*;

use eframe::egui;
use egui::{Color32, Id};

pub(super) struct BodyDraft {
    // 回复草稿绑定上级，不预先向文档插入空便签。
    reply: bool,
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
        if matches!(owner, FloatOwner::Custom(_)) && !self.require_data_write() {
            return;
        }
        if self.editing_body.is_some() || self.body_source(owner).is_none() {
            return;
        }
        if let FloatOwner::Annotation(id) = owner {
            if let Some(reason) = self
                .annotations
                .get(id)
                .and_then(|a| self.annotation_access(a).body_error.map(|r| r.detail))
            {
                self.message = reason.into();
                return;
            }
        }
        self.start_body_draft(owner, text, cursor, false, ctx);
    }

    pub(super) fn open_reply_editor(&mut self, parent: AnnotationId, ctx: &egui::Context) {
        if let Some(reason) = self.reply_disabled(parent) {
            self.message = reason.into();
            return;
        }
        self.start_body_draft(
            FloatOwner::Annotation(parent),
            String::new(),
            None,
            true,
            ctx,
        );
    }

    pub(super) fn replying(&self) -> bool {
        self.editing_body.as_ref().is_some_and(|d| d.reply)
    }

    fn start_body_draft(
        &mut self,
        owner: FloatOwner,
        text: String,
        cursor: Option<usize>,
        reply: bool,
        ctx: &egui::Context,
    ) {
        self.body_edit_session = self.body_edit_session.wrapping_add(1).max(1);
        self.editing_body = Some(BodyDraft {
            reply,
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
    /// `ScrollArea`，编辑区独立于浮窗尺寸，更新正文走 `SetBody`/`SetPreviewBody`，回复走 `AddAnnotation`。
    pub(super) fn draw_body_editor(&mut self, ctx: &egui::Context) {
        let Some(draft) = self.editing_body.take() else {
            return;
        };
        let BodyDraft {
            reply,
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
            FloatOwner::Annotation(id) => self
                .annotations
                .get(id)
                .map(annotate::annotation_title)
                .unwrap_or_else(|| "来源不可用".into()),
            FloatOwner::None => "来源不可用".into(),
        };
        let mut open = true;
        let mut save = false;
        let mut cancel = false;
        let suspended = self.modal_owns_keyboard(ctx);
        let image_choices = self.image_choices();
        let session = self.body_edit_session;
        let text_edit_id = Id::unique(("edit-body-text", session));
        let action = if reply { "回复" } else { "编辑正文" };
        egui::Window::new(format!("{action} · {title}"))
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
                if reply {
                    if let FloatOwner::Annotation(id) = owner {
                        if let Some(a) = self.annotations.get(id) {
                            let author = a.author.as_deref().filter(|s| !s.trim().is_empty()).unwrap_or("未署名");
                            let preview = a.body.as_deref().and_then(|s| s.lines().next()).unwrap_or_default();
                            ui.add(egui::Label::new(format!("回复 {author} · {preview}")).truncate())
                                .on_hover_text(format!("注释 ID #{}", id.get()));
                        }
                    }
                    ui.label("Ctrl+Enter 添加到讨论串，Ctrl+S 保存到本地 PDF。");
                } else if matches!(owner, FloatOwner::Annotation(id) if self.annotation_pdf.rich_text.contains(&id)
                    || self.annotation_pdf.removed.get(&id).is_some_and(|r| r.rich_text)) {
                    ui.colored_label(ui.visuals().warn_fg_color, "此注释含富文本。修改正文并写回 PDF 后，仅保留下方文字，原富文本格式将丢失。");
                } else {
                    ui.label("原始 Markdown，保存后写回注释或预览。");
                }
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
                    if ui.button(if reply { "添加回复" } else { "保存" }).clicked() {
                        save = true;
                    }
                    if ui.button("取消").clicked() {
                        cancel = true;
                    }
                });
            });
        self.editing_body = Some(BodyDraft {
            reply,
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

    pub(super) fn save_body_draft(&mut self) -> bool {
        let Some(mut draft) = self.editing_body.take() else {
            return false;
        };
        let reply = draft.reply;
        let committed = if reply {
            match draft.owner {
                FloatOwner::Annotation(parent) => match self.commit_reply(parent, &draft.text) {
                    Ok(_) => true,
                    Err(message) => {
                        self.message = message;
                        false
                    }
                },
                _ => {
                    self.message = "回复目标无效".into();
                    false
                }
            }
        } else {
            self.commit_body_edit(draft.owner, &draft.text)
        };
        if !committed {
            draft.error = Some(self.message.clone());
            draft.focus = true;
            self.editing_body = Some(draft);
            return false;
        }
        self.markdown.math_recheck_pending = true;
        self.message = if reply {
            "已添加回复，Ctrl+S 保存到 PDF"
        } else {
            "已更新内容"
        }
        .into();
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
        self.editing_body.as_ref().is_some_and(|draft| {
            if draft.reply {
                !draft.text.is_empty()
            } else {
                self.body_source(draft.owner) != Some(draft.text.as_str())
            }
        })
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
        // 讨论串按条目处理双击，不能把回复的双击交给父项。
        if self.thread_owner(index).is_some()
            || matches!(self.floats[index].content, FloatContent::Rich(_))
        {
            return;
        }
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
        // 同一帧只允许一个确认框响应，避免取消确认的按键被下面的输入框再次消费。
        if self.save_flow.pending_edit_action.is_some() {
            self.draw_edit_discard_dialog(ctx);
            return;
        }
        if self.save_flow.pending_action.is_some() {
            return;
        }
        self.draw_note_dialog(ctx);
        self.draw_custom_dialog(ctx);
        self.draw_body_editor(ctx);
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
            if !cancel {
                self.editing_title = Some((key, text));
                if save {
                    self.commit_preview_title();
                }
            }
        }
    }

    pub(super) fn commit_preview_title(&mut self) -> bool {
        let Some((key, text)) = &self.editing_title else {
            return false;
        };
        let Some(preview) = self.custom_previews.get(key) else {
            self.message = "预览来源不可用，已保留标题草稿".into();
            return false;
        };
        if preview.title != *text
            && !self.apply_edit(
                AppEdit::SetPreviewTitle {
                    key: *key,
                    before: preview.title.clone(),
                    after: text.clone(),
                },
                true,
            )
        {
            return false;
        }
        self.editing_title = None;
        self.message = "已更新题目".into();
        true
    }
}

#[cfg(test)]
mod tests;
