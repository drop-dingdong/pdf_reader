//! 保存流程编排。写入范围由 save_plan 确定，文件提交与回滚由 transaction 负责。

use super::*;

use crate::persist;
use document::SidecarState;
use eframe::egui;
use std::path::PathBuf;

mod background;
mod check;
mod job;
mod originals;
pub(super) use background::{SaveOrigin, SaveTask};
mod pdf;
mod sidecar;
mod target;
mod transaction;
pub(super) use target::CopyVersion;
use transaction::{commit, StagedFile};

impl PdfReaderApp {
    /// 普通 PDF 的坏存档可以另存到新路径。加密 PDF 没有这条退路。
    pub(super) fn data_write_restriction(&self) -> Option<&'static str> {
        (self.annotation_pdf.encrypted && matches!(self.sidecar_base, SidecarState::Protected(_)))
            .then_some("自定义数据只读，请先检查同名 JSON 并重新打开 PDF")
    }

    fn plaintext_allowed(&self) -> bool {
        self.save_flow.plaintext_acknowledged || self.settings.save.skip_plaintext_warning
    }

    pub(super) fn needs_plaintext_warning(&self) -> bool {
        self.annotation_pdf.encrypted && !self.plaintext_allowed()
    }

    /// 跳过错配存档后，加密文档只能通过明确的备份重建操作保存新笔记。
    pub(super) fn confirmation_plan(&self) -> SavePlan {
        if self.annotation_pdf.encrypted && self.sidecar_base.skipped() {
            SavePlan::Rebuild
        } else {
            SavePlan::InPlace(self.in_place_writes())
        }
    }

    pub(super) fn pdf_conflict_message(&self) -> &'static str {
        self.pdf_source
            .as_ref()
            .map_or(PDF_CONFLICT_MESSAGE, |source| source.conflict_message)
    }

    /// 文件菜单、快捷键和重建入口共用。切换文档只需检查草稿。
    pub(super) fn save_blocker(&self) -> Option<&'static str> {
        self.data_write_restriction()
            .or_else(|| self.draft_save_blocker())
    }

    /// 有未保存改动（注释或自定义数据）。
    pub(super) fn changes(&self) -> Changes {
        self.save_point.changes(
            self.history.current_pdf_revision(),
            self.annotation_pdf.repair_needed,
        )
    }

    pub(super) fn is_dirty(&self) -> bool {
        self.changes().any()
    }

    pub(super) fn has_custom_data(&self) -> bool {
        self.changes().data
            || !self.custom_previews.is_empty()
            || matches!(self.sidecar_base.baseline(), Ok(Some(_)))
    }

    pub(super) fn reset_save_point(&mut self, pending_data: bool) {
        self.save_point = SavePoint::opened(
            self.history.current_pdf_revision(),
            self.data_fingerprint(),
            pending_data,
        );
    }

    pub(super) fn refresh_data_fingerprint(&mut self) {
        self.save_point.data_changed(self.data_fingerprint());
    }

    /// 请求打开另一个文件：脏就先弹提示，干净就直接延后打开。
    pub(super) fn request_open(&mut self, path: PathBuf) {
        if self.opening.is_some()
            || self.saving.is_some()
            || self.pending_open.is_some()
            || self.sidecar_prompt.is_some()
            || self.document_path.as_ref() == Some(&path)
        {
            return;
        }
        if !self.defer_document_action(PendingActionKind::Open(path.clone())) {
            self.pending_open = Some(path);
        }
    }

    /// 界面先看文件属性，属性变化时才复查内容。写入时另做完整比较。
    pub(super) fn pdf_conflict(&self) -> bool {
        self.document_path
            .as_deref()
            .zip(self.pdf_source.as_ref())
            .is_some_and(|(path, source)| source.conflict_hint(path))
    }

    /// 仅注释有改动时，已有存档也需要与 PDF 一起更新指纹。未建档的 PDF 仍只写 PDF。
    pub(super) fn in_place_writes(&self) -> Changes {
        let changes = self.changes();
        Changes {
            pdf: changes.pdf,
            data: changes.data
                || (changes.pdf && matches!(self.sidecar_base.baseline(), Ok(Some(_)))),
        }
    }

    pub(super) fn save_in_place_now(&mut self) -> std::result::Result<(), String> {
        let pdf = self.document_path.clone().ok_or("没有打开的文档")?;
        self.write_document(pdf, SavePlan::InPlace(self.in_place_writes()), false, None)
    }

    #[cfg(test)]
    pub(super) fn save_confirmed(&mut self, plan: SavePlan) -> std::result::Result<(), String> {
        let pdf = self.document_path.clone().ok_or("没有打开的文档")?;
        self.write_document(pdf, plan, true, None)
    }

    pub(super) fn start_in_place(
        &mut self,
        ctx: &egui::Context,
        origin: SaveOrigin,
        plan: SavePlan,
    ) {
        if let Some(pdf) = self.document_path.clone() {
            self.start_save(ctx, origin, plan, pdf);
        }
    }

    /// 副本可能只写了 PDF。笔记仍在内存时，必须保留关闭或切换请求，等待用户决定。
    pub(super) fn resume_after_save(&mut self, ctx: &egui::Context) {
        if self.save_flow.pending_action.is_none() {
            return;
        }
        if self.is_dirty() {
            self.save_flow.pending_action_error =
                Some("新文档仍有未保存数据，请保存或明确选择不保存".into());
            return;
        }
        self.continue_pending_action(ctx);
    }

    /// 仅在保存后无待保存改动，或用户明确选择“不保存”时执行。
    pub(super) fn continue_pending_action(&mut self, ctx: &egui::Context) {
        let Some(pending) = self.save_flow.pending_action.take() else {
            return;
        };
        self.save_flow.pending_action_error = None;
        match pending.kind {
            PendingActionKind::Quit => {
                self.save_flow.closing_after_decision = true;
                self.remember_document_view();
                self.flush_settings(Some(ctx));
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            PendingActionKind::Open(path) => self.pending_open = Some(path),
        }
    }

    pub(super) fn save_all(&mut self) {
        self.quick_save(None);
    }

    pub(super) fn quick_save(&mut self, ctx: Option<&egui::Context>) {
        if self.in_place_writes().data && self.save_blocker().is_none() {
            if matches!(self.confirmation_plan(), SavePlan::Rebuild) {
                self.request_rebuild();
                return;
            }
            if self.needs_plaintext_warning() {
                self.save_flow.pending_in_place = true;
                self.save_flow.in_place_error = None;
                return;
            }
        }
        if let Some(ctx) = ctx {
            self.start_in_place(
                ctx,
                SaveOrigin::Quick,
                SavePlan::InPlace(self.in_place_writes()),
            );
        } else if let Err(error) = self.save_in_place_now() {
            self.message = error;
        }
    }

    /// 导出注释摘要（Markdown）：同目录 `<stem>.annotations.md`，已存在则递增，不覆盖。
    pub(super) fn export_annotation_summary(&mut self) {
        let Some(pdf) = self.document_path.clone() else {
            self.message = "先打开一个 PDF 再导出".to_string();
            return;
        };
        let rows: Vec<crate::annotations_md::Row> = self
            .annotations
            .iter()
            .map(|annotation| {
                let (kind, _) = annotation_kind_label(&annotation.kind);
                let bounds = annotation.bounds();
                let external = self.annotation_pdf.external_ids.contains(&annotation.id);
                let access = self.annotation_access(annotation);
                crate::annotations_md::Row {
                    page: annotation.page.get(),
                    y: bounds.map(|rect| rect.y).unwrap_or(0.0),
                    x: bounds.map(|rect| rect.x).unwrap_or(0.0),
                    id: annotation.id.get(),
                    kind,
                    author: annotation.author.clone(),
                    created: annotation.created,
                    modified: annotation.modified,
                    body: match self.rich_preview(annotation.id) {
                        Some(RichPreview::Plain(text)) => {
                            Some(crate::annotations_md::literal_text(text))
                        }
                        Some(RichPreview::Unavailable) => Some("（无法读取富文本）".into()),
                        None => annotation.body.as_ref().map(|body| {
                            crate::image_store::materialize_markdown(body, &self.markdown.images)
                        }),
                    },
                    external,
                    readonly: access.readonly,
                    inline: access.inline,
                }
            })
            .collect();
        if rows.is_empty() {
            self.message = "没有可导出的注释".to_string();
            return;
        }
        let file_name = pdf
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_else(|| "文档".to_string());
        let text = crate::annotations_md::render(&file_name, &rows, unix_now());
        let target = annotation_summary_path(&pdf);
        match crate::private_file::write(&target, text.as_bytes()) {
            Ok(()) => {
                self.message = format!("已导出 {} 条注释摘要 → {}", rows.len(), target.display())
            }
            Err(error) => self.error = Some(format!("导出注释摘要失败：{error}")),
        }
    }

    /// 打开「另存为」对话框，默认同目录 `<stem>-另存为.pdf`。
    pub(super) fn open_save_as_dialog(&mut self) {
        if let Some(reason) = self.annotation_pdf.copy_restriction() {
            self.message = reason.into();
            return;
        }
        let Some(pdf) = self.document_path.as_ref() else {
            return;
        };
        let stem = pdf
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
            .unwrap_or_else(|| "document".to_string());
        let mut index = 1u32;
        loop {
            let suffix = if index == 1 {
                "另存为".to_string()
            } else {
                format!("另存为-{index}")
            };
            let candidate = pdf.with_file_name(format!("{stem}-{suffix}.pdf"));
            if !candidate.exists() {
                self.save_flow.save_as = Some(candidate.to_string_lossy().to_string());
                break;
            }
            index += 1;
        }
        self.save_flow.save_as_error = None;
        self.save_flow.copy_options = CopyOptions {
            write_original: !self.sidecar_base.relinking()
                && self
                    .pdf_source
                    .as_ref()
                    .is_some_and(|snapshot| snapshot.verify(pdf).is_ok())
                && self.sidecar_base.baseline().is_ok_and(|base| {
                    read_sidecar(&persist::sidecar_path(pdf))
                        .is_ok_and(|text| text.as_deref() == base)
                }),
            ..Default::default()
        };
    }

    #[cfg(test)]
    pub(super) fn save_as_to(
        &mut self,
        target: PathBuf,
        options: CopyOptions,
    ) -> std::result::Result<(), String> {
        let source = self.document_path.as_deref().ok_or("没有打开的文档")?;
        let plan = SavePlan::for_target(source, &target, self.in_place_writes(), options)?;
        self.write_document(target, plan, false, None)
    }
}

#[cfg(test)]
mod tests;
