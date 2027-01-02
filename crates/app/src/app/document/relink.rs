//! 指纹不符时保留候选会话，等待明确选择。只有写入原存档成功才解除保护。
use super::*;

#[derive(Clone)]
pub(in crate::app) enum SidecarState {
    Missing,
    Loaded(String),
    Protected(String),
    /// 仅在本次打开时允许使用旧笔记，尚未写入新的指纹。
    Relinking(String),
    /// 不导入旧笔记。原文只可用于显式重建时的冲突检查与备份。
    Skipped(String),
}

impl SidecarState {
    pub(in crate::app) fn baseline(&self) -> std::result::Result<Option<&str>, &str> {
        match self {
            Self::Missing => Ok(None),
            Self::Loaded(text) | Self::Relinking(text) => Ok(Some(text)),
            Self::Protected(reason) => Err(reason),
            Self::Skipped(_) => {
                Err("PDF 指纹不匹配，未加载旧笔记。可在「文件」菜单重新建立数据文件")
            }
        }
    }

    pub(in crate::app) fn relinking(&self) -> bool {
        matches!(self, Self::Relinking(_))
    }

    pub(in crate::app) fn skipped(&self) -> bool {
        matches!(self, Self::Skipped(_))
    }
}

pub(in crate::app) struct SidecarPrompt {
    kind: PromptKind,
    focus_default: bool,
}

enum PromptKind {
    Open(Box<PreparedDocument>),
    Rebuild,
}

impl SidecarPrompt {
    pub(super) fn open(document: PreparedDocument) -> Self {
        Self {
            kind: PromptKind::Open(Box::new(document)),
            focus_default: true,
        }
    }
}

#[derive(Clone, Copy)]
enum Decision {
    Load,
    Skip,
    Cancel,
    Rebuild,
}

impl PdfReaderApp {
    pub(in crate::app) fn request_rebuild(&mut self) {
        if self.sidecar_base.skipped()
            && self.sidecar_prompt.is_none()
            && self.save_blocker().is_none()
        {
            self.sidecar_prompt = Some(SidecarPrompt {
                kind: PromptKind::Rebuild,
                focus_default: true,
            });
        }
    }

    /// 非交互回放没有用户授权，始终保留旧存档。
    pub(in crate::app) fn skip_sidecar(&mut self) {
        self.resolve_sidecar(Decision::Skip);
    }

    fn resolve_sidecar(&mut self, decision: Decision) {
        let Some(prompt) = self.sidecar_prompt.take() else {
            return;
        };
        match (prompt.kind, decision) {
            (PromptKind::Open(mut document), Decision::Load | Decision::Skip) => {
                let SidecarState::Relinking(original) = document.base else {
                    return;
                };
                // 用户可能在对话框停留期间换掉任一文件。两个选择都不能接管过期的快照。
                if document.source.verify(&document.path).is_err()
                    || read_sidecar(&persist::sidecar_path(&document.path))
                        .as_ref()
                        .map(Option::as_deref)
                        != Ok(Some(original.as_str()))
                {
                    self.error =
                        Some("确认期间 PDF 或数据文件已变化或无法核验，请重新打开。".into());
                    return;
                }
                if matches!(decision, Decision::Skip) {
                    document.base = SidecarState::Skipped(original);
                    document.transition = Transition::Open(None);
                } else {
                    document.base = SidecarState::Relinking(original);
                }
                self.install_document(*document, Vec::new());
            }
            (PromptKind::Rebuild, _) => self.save_flow.remember_plaintext = false,
            _ => {}
        }
    }

    /// 等待决定时暂停其余帧操作，防止拖放、保存或快捷键作用到原文档。
    pub(in crate::app) fn draw_sidecar_prompt(&mut self, ctx: &egui::Context) -> bool {
        let warn = self.needs_plaintext_warning();
        let Some(prompt) = self.sidecar_prompt.as_mut() else {
            return false;
        };
        let mut decision = None;
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            decision = Some(Decision::Cancel);
        } else if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            decision = Some(Decision::Cancel);
        } else {
            let focus = std::mem::take(&mut prompt.focus_default);
            egui::Modal::new(egui::Id::unique("sidecar-decision")).show(ctx, |ui| {
                ui.set_width(510.0_f32.min((ctx.content_rect().width() - 48.0).max(200.0)));
                match &prompt.kind {
                    PromptKind::Open(doc) => {
                        ui.heading("PDF 与已有数据文件的指纹不匹配");
                        egui::ScrollArea::vertical().max_height(90.0).show(ui, |ui| {
                            ui.label(doc.path.display().to_string());
                            ui.label(persist::sidecar_path(&doc.path).display().to_string());
                        });
                        if let Transition::Open(Some(saved)) = &doc.transition {
                            let data = &saved.data;
                            ui.strong(format!("文字预览 {} 个，图片预览 {} 个，引用点 {} 个",
                                data.custom_texts.len(), data.custom_images.len(),
                                data.dest_marks.iter().map(Vec::len).sum::<usize>()));
                        }
                        ui.label("外部添加注释、填写表单或替换 PDF 都可能改变指纹。请核对是否为同一文档，页码、预览位置和截图可能已过时。");
                        ui.label("加载后可先检查。首次保存到原数据文件时会自动备份旧文件并更新关联。跳过后原数据文件受保护。");
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            let skip = ui.button("不加载，继续阅读");
                            if focus { skip.request_focus(); }
                            if skip.clicked() { decision = Some(Decision::Skip); }
                            if ui.button("加载已有数据").clicked() { decision = Some(Decision::Load); }
                            if ui.button("取消打开").clicked() { decision = Some(Decision::Cancel); }
                        });
                    }
                    PromptKind::Rebuild => {
                        ui.heading("重新建立数据文件？");
                        if let Some(pdf) = &self.document_path {
                            egui::ScrollArea::vertical().max_height(90.0).show(ui, |ui| {
                                ui.label(persist::sidecar_path(pdf).display().to_string());
                            });
                        }
                        ui.label("将先备份旧数据文件，再用当前会话的预览和引用点替换它。已跳过的旧笔记只保留在备份中。PDF 和待保存的注释不变。");
                        if warn {
                            dialogs::plaintext_notice(ui, &mut self.save_flow.remember_plaintext);
                        }
                        ui.separator();
                        ui.horizontal_wrapped(|ui| {
                            let cancel = ui.button("取消");
                            if focus { cancel.request_focus(); }
                            if cancel.clicked() { decision = Some(Decision::Cancel); }
                            if ui.button("备份并重新建立").clicked() { decision = Some(Decision::Rebuild); }
                        });
                    }
                }
            });
        }
        if let Some(choice) = decision {
            if matches!(choice, Decision::Rebuild) {
                self.sidecar_prompt = None;
                self.start_in_place(ctx, save::SaveOrigin::Rebuild, SavePlan::Rebuild);
            } else {
                self.resolve_sidecar(choice);
            }
            ctx.request_repaint();
        }
        true
    }
}

#[cfg(test)]
mod tests;
