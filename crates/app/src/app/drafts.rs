//! 文档切换和退出共用两步检查。先逐项处理输入草稿，再处理文档中尚未落盘的改动。
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Draft {
    Note,
    TextPreview,
    ImageTitle,
    PreviewTitle,
    Body,
}

impl PdfReaderApp {
    /// 正文编辑窗口可以与一个模态输入框共存。先询问前台的输入，继续时重新检查。
    fn uncommitted_draft(&self) -> Option<Draft> {
        if self
            .note_dialog
            .as_ref()
            .is_some_and(|d| !d.text.is_empty())
        {
            return Some(Draft::Note);
        }
        if let Some(dialog) = &self.custom_dialog {
            if !dialog.title.is_empty() || !dialog.content.is_empty() {
                return Some(match dialog.kind {
                    CustomKind::Text => Draft::TextPreview,
                    CustomKind::Image => Draft::ImageTitle,
                });
            }
        }
        if let Some((key, text)) = &self.editing_title {
            if self
                .custom_previews
                .get(key)
                .is_none_or(|p| p.title != *text)
            {
                return Some(Draft::PreviewTitle);
            }
        }
        self.body_edit_dirty().then_some(Draft::Body)
    }

    pub(super) fn draft_save_blocker(&self) -> Option<&'static str> {
        self.uncommitted_draft().map(|draft| match draft {
            Draft::Body if self.replying() => "回复尚未提交，请先用 Ctrl+Enter 添加回复",
            Draft::Body => "正文仍有未提交的改动，请先用 Ctrl+Enter 保存正文",
            _ => "请先完成或取消当前输入，再保存文档",
        })
    }

    /// 已经挂起的目标不能被第二次拖放或关闭覆盖。
    pub(super) fn defer_document_action(&mut self, kind: PendingActionKind) -> bool {
        if self.save_flow.pending_edit_action.is_some() || self.save_flow.pending_action.is_some() {
            return true;
        }
        if self.uncommitted_draft().is_some() {
            self.save_flow.pending_edit_action = Some(match kind {
                PendingActionKind::Open(path) => EditDiscardAction::Open(path),
                PendingActionKind::Quit => EditDiscardAction::Quit,
            });
            return true;
        }
        if self.is_dirty() {
            self.save_flow.pending_action = Some(PendingAction { kind });
            self.save_flow.pending_action_error = None;
            return true;
        }
        false
    }

    fn draft_for(&self, action: &EditDiscardAction) -> Option<Draft> {
        match action {
            EditDiscardAction::Open(_) | EditDiscardAction::Quit => self.uncommitted_draft(),
            EditDiscardAction::CloseEditor | EditDiscardAction::CloseFloat(_) => {
                self.body_edit_dirty().then_some(Draft::Body)
            }
        }
    }

    pub(super) fn draw_edit_discard_dialog(&mut self, ctx: &egui::Context) {
        let Some(action) = self.save_flow.pending_edit_action.as_ref() else {
            return;
        };
        let Some(draft) = self.draft_for(action) else {
            self.save_flow.pending_edit_action = None;
            return;
        };
        let what = match draft {
            Draft::Note => "新建便签",
            Draft::TextPreview => "新建文字预览",
            Draft::ImageTitle => "新建图片预览",
            Draft::PreviewTitle => "预览标题",
            Draft::Body if self.replying() => "新回复",
            Draft::Body => match self.body_edit_owner() {
                Some(FloatOwner::Annotation(_)) => "注释正文",
                _ => "文字预览正文",
            },
        };
        let reason = match action {
            EditDiscardAction::CloseEditor => "关闭编辑窗口".into(),
            EditDiscardAction::CloseFloat(_) => "关闭浮窗".into(),
            EditDiscardAction::Open(path) => format!("打开 {}", path.display()),
            EditDiscardAction::Quit => "退出软件".into(),
        };
        let mut decision = None;
        let mut cancel = false;
        egui::Modal::new(egui::Id::unique("edit-discard")).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading(format!("{what}尚未提交"));
            ui.label(format!("即将{reason}。"));
            if draft == Draft::ImageTitle {
                ui.label("图片预览尚未截图。请继续编辑并完成截图，或放弃当前输入。");
            } else if matches!(
                action,
                EditDiscardAction::CloseEditor | EditDiscardAction::CloseFloat(_)
            ) {
                ui.label("提交后可用 Ctrl+S 将文档写入磁盘。");
            } else {
                ui.label("提交后会先更新当前文档，再询问是否保存到磁盘。");
            }
            ui.separator();
            ui.horizontal(|ui| {
                if draft != Draft::ImageTitle && ui.button("提交并继续").clicked() {
                    decision = Some(true);
                }
                if ui.button("放弃修改").clicked() {
                    decision = Some(false);
                }
                let back = if draft == Draft::ImageTitle {
                    "继续编辑"
                } else {
                    "取消"
                };
                cancel = ui.button(back).clicked();
            });
        });
        if cancel || ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            self.save_flow.pending_edit_action = None;
            ctx.request_repaint();
        } else if let Some(save) = decision {
            self.resolve_edit_action(save, ctx);
        }
    }

    pub(super) fn resolve_edit_action(&mut self, save: bool, ctx: &egui::Context) {
        let Some(action) = self.save_flow.pending_edit_action.take() else {
            return;
        };
        ctx.request_repaint();
        let Some(draft) = self.draft_for(&action) else {
            return;
        };
        if save {
            let committed = match draft {
                Draft::Note => self.commit_note_draft(),
                Draft::TextPreview => self.commit_new_preview(),
                Draft::PreviewTitle => self.commit_preview_title(),
                Draft::Body => self.save_body_draft(),
                Draft::ImageTitle => false,
            };
            if !committed {
                return;
            }
        } else {
            match draft {
                Draft::Note => self.note_dialog = None,
                Draft::TextPreview | Draft::ImageTitle => self.custom_dialog = None,
                Draft::PreviewTitle => self.editing_title = None,
                Draft::Body => self.editing_body = None,
            }
            self.message = "已放弃当前草稿".into();
        }
        match action {
            EditDiscardAction::CloseEditor => (),
            EditDiscardAction::CloseFloat(id) => self.close_float(id),
            EditDiscardAction::Open(path) => self.request_open(path),
            EditDiscardAction::Quit => {
                if !self.defer_document_action(PendingActionKind::Quit) {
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
