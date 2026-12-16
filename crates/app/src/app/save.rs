//! 保存流程编排。写入范围由 save_plan 确定，文件提交与回滚由 transaction 负责。

use super::*;

use crate::persist;
use eframe::egui;
use std::path::PathBuf;

mod transaction;
use transaction::{commit, StagedFile};

impl PdfReaderApp {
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
            || matches!(self.sidecar_base, Ok(Some(_)))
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

    /// `CHECK_PDF_FILE` 存在且 qpdf 可用时，检查即将替换目标文件的临时 PDF。
    ///
    /// qpdf 退出码：0 正常，3 有警告；两者放行并记录。其它错误拒绝替换，
    /// 避免把最新版本换成结构性损坏的文件。qpdf 不存在时只记录跳过，不阻断保存。
    fn check_staged_pdf(
        &mut self,
        path: &std::path::Path,
        label: &str,
    ) -> std::result::Result<(), String> {
        if std::env::var_os("CHECK_PDF_FILE").is_none() {
            return Ok(());
        }
        // 旧流程直接对目标目录里的隐藏暂存名跑 qpdf，实测会 Permission denied；
        // 复制到系统临时目录后再检查即可通过。差别在 qpdf 打开的文件路径/文件系统
        // 语义，不是 PDF 内容。副本保持 fs::copy 默认权限，不额外 chmod。
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let check_path = std::env::temp_dir().join(format!(
            "pdf-reader-qpdf-check-{}-{suffix}.pdf",
            std::process::id()
        ));
        if let Err(error) = std::fs::copy(path, &check_path) {
            self.push_message_log(&format!(
                "qpdf 检查副本创建失败，跳过完整性检查：{label}（{error}）"
            ));
            return Ok(());
        }
        // 不在这里 set_permissions；fs::copy 的默认权限已足够。副本不可读时只跳过。
        let output = match std::process::Command::new("qpdf")
            .arg("--check")
            .arg(&check_path)
            .output()
        {
            Ok(output) => output,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let _ = std::fs::remove_file(&check_path);
                self.push_message_log("CHECK_PDF_FILE 已设置，但 PATH 中没有 qpdf；跳过完整性检查");
                return Ok(());
            }
            Err(error) => {
                let _ = std::fs::remove_file(&check_path);
                return Err(format!("无法运行 qpdf：{error}"));
            }
        };
        let _ = std::fs::remove_file(&check_path);
        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        text.push_str(&String::from_utf8_lossy(&output.stderr));
        let text = text.trim();
        let code = output.status.code();
        match code {
            Some(0) => {
                self.push_message_log(&format!("qpdf 检查通过：{label}"));
                Ok(())
            }
            Some(3) => {
                self.push_message_log(&format!("qpdf 检查通过（有警告）：{label}"));
                Ok(())
            }
            _ => {
                let detail: String = text.chars().take(1200).collect();
                let lower = detail.to_ascii_lowercase();
                // qpdf 连副本都打不开：检查不可用，不是 PDF 损坏。
                if lower.contains("permission denied")
                    || lower.contains("access is denied")
                    || lower.contains("unable to open")
                {
                    self.push_message_log(&format!(
                        "qpdf 无法读取检查副本（权限/占用），跳过完整性检查：{label}"
                    ));
                    return Ok(());
                }
                self.push_message_log(&format!("qpdf 检查失败：{label}（exit {code:?}）{detail}"));
                Err(format!(
                    "qpdf 完整性检查失败（exit {code:?}），未替换目标文件：\n{detail}"
                ))
            }
        }
    }

    /// 请求打开另一个文件：脏就先弹提示，干净就直接延后打开。
    pub(super) fn request_open(&mut self, path: PathBuf) {
        if self.document_path.as_ref() == Some(&path) {
            return;
        }
        if self.body_edit_dirty() {
            self.save_flow.pending_edit_action = Some(EditDiscardAction::Open(path));
            return;
        }
        if self.is_dirty() {
            self.save_flow.pending_action = Some(PendingAction {
                kind: PendingActionKind::Open(path),
            });
            self.save_flow.pending_action_error = None;
        } else {
            self.pending_open = Some(path);
        }
    }

    /// 原 PDF 是否已被其他程序改过（决定提示里是否禁用原地保存）。
    pub(super) fn pdf_conflict(&self) -> bool {
        let Some(path) = self.document_path.as_ref() else {
            return false;
        };
        match self.pdf_file_stamp {
            Some(opened) => pdf_file_stamp(path)
                .map(|now| now != opened)
                .unwrap_or(true),
            None => false,
        }
    }

    /// 快捷键、文件菜单和关闭提示共用此入口。覆盖外部修改需经同路径另存为确认。
    pub(super) fn save_in_place_now(&mut self) -> std::result::Result<(), String> {
        let Some(pdf) = self.document_path.clone() else {
            return Err("没有打开的文档".to_string());
        };
        let changes = self.changes();
        self.write_document(
            pdf,
            SavePlan::InPlace {
                changes,
                allow_conflict: false,
            },
        )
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
        if let Err(error) = self.save_in_place_now() {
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
                crate::annotations_md::Row {
                    page: annotation.page.get(),
                    y: bounds.map(|rect| rect.y).unwrap_or(0.0),
                    x: bounds.map(|rect| rect.x).unwrap_or(0.0),
                    id: annotation.id.get(),
                    kind,
                    author: annotation.author.clone(),
                    created: annotation.created,
                    modified: annotation.modified,
                    body: annotation.body.as_ref().map(|body| {
                        crate::image_store::materialize_markdown(body, &self.markdown.images)
                    }),
                    external,
                    readonly: external && annotation.pdf_ref.is_none(),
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
        match std::fs::write(&target, text) {
            Ok(()) => {
                self.message = format!("已导出 {} 条注释摘要 → {}", rows.len(), target.display())
            }
            Err(error) => self.error = Some(format!("导出注释摘要失败：{error}")),
        }
    }

    /// 打开「另存为」对话框，默认同目录 `<stem>-另存为.pdf`。
    pub(super) fn open_save_as_dialog(&mut self) {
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
            write_original: self.sidecar_base.as_ref().is_ok_and(|base| {
                read_sidecar(&persist::sidecar_path(pdf)).is_ok_and(|text| text == *base)
            }),
            ..Default::default()
        };
    }

    /// 用指定目标打开「另存为」（覆盖保存时预填原路径，并默认勾选覆盖）。
    pub(super) fn open_save_as_dialog_at(&mut self, target: PathBuf) {
        self.save_flow.copy_options = CopyOptions {
            overwrite: target.exists(),
            ..Default::default()
        };
        self.save_flow.save_as = Some(target.to_string_lossy().to_string());
        self.save_flow.save_as_error = None;
    }

    pub(super) fn save_as_to(
        &mut self,
        target: PathBuf,
        options: CopyOptions,
    ) -> std::result::Result<(), String> {
        let source = self.document_path.as_deref().ok_or("没有打开的文档")?;
        let plan = SavePlan::for_target(source, &target, self.changes(), options)?;
        self.write_document(target, plan)
    }

    fn write_document(
        &mut self,
        target: PathBuf,
        plan: SavePlan,
    ) -> std::result::Result<(), String> {
        let Some(source) = self.document_path.clone() else {
            return Err("没有打开的文档".to_string());
        };
        if self.session.is_none() {
            return Err("没有打开的文档".into());
        }
        if self.body_edit_dirty() {
            return Err("正文仍有未提交的改动，请先用 Ctrl+Enter 保存正文".into());
        }
        let in_place = matches!(plan, SavePlan::InPlace { .. });
        if !plan.writes_pdf() && !plan.writes_source_data() {
            self.message = "无改动：没有需要写入的内容".to_string();
            return Ok(());
        }
        if !in_place && target.exists() && !plan.allow_overwrite() {
            return Err(format!("目标已存在，未覆盖：{}", target.display()));
        }
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() && !parent.is_dir() {
                return Err(format!("目标目录不存在：{}", parent.display()));
            }
        }
        if self.annotation_pdf.index_unavailable && self.changes().pdf {
            return Err(
                "注释对象索引不完整，PDF 注释写回已禁用；请修复原文件或重新导出 PDF".to_string(),
            );
        }
        if self
            .session
            .as_ref()
            .is_some_and(|session| session.opened().document.info().encrypted)
        {
            return Err("加密文档暂不支持写入".to_string());
        }
        let write_source = plan.writes_source_data();
        let source_data = persist::sidecar_path(&source);
        let target_data = persist::sidecar_path(&target);
        if !in_place
            && (same_file(&target, &source)
                || same_file(&target, &source_data)
                || same_file(&target_data, &source)
                || same_file(&target_data, &source_data))
        {
            return Err("另存为路径与原 PDF 或数据文件重叠，请换一个路径".into());
        }
        let keep_backup = in_place && self.backup_before_inplace;
        let mut files = Vec::new();
        let data = if write_source || plan.writes_target_data() {
            self.custom_data().to_json()
        } else {
            String::new()
        };
        if write_source {
            let base = self.sidecar_base.clone().map_err(|error| {
                format!("{error}。已保护原数据文件，请另存为新路径并取消写入原数据文件。")
            })?;
            files.push(StagedFile::notes(&source_data, base, &data, keep_backup)?);
        }
        if !in_place && plan.writes_target_data() {
            let old = read_sidecar(&target_data)?;
            if let Some(text) = &old {
                if !plan.allow_overwrite() {
                    return Err(format!(
                        "目标数据文件已存在，未覆盖：{}",
                        target_data.display()
                    ));
                }
                parse_sidecar(text)
                    .map_err(|e| format!("{e}，不能覆盖 {}", target_data.display()))?;
            }
            files.push(StagedFile::notes(&target_data, old, &data, false)?);
        }
        if !plan.writes_pdf() {
            let backups = commit(files, || Ok(()))?;
            self.sidecar_base = Ok(Some(data));
            self.save_point.data_saved(self.data_fingerprint());
            self.message = format!(
                "已保存自定义数据：{}{}",
                source_data.display(),
                backup_note(&backups)
            );
            return Ok(());
        }
        let mut pdf = StagedFile::pdf(&target, plan.allow_overwrite(), keep_backup)?;
        if plan.needs_pdf_conflict_check() && self.pdf_conflict() {
            return Err(PDF_CONFLICT_MESSAGE.to_string());
        }
        let Some((page, zoom, scroll, pages)) = self.session.as_ref().map(|session| {
            (
                session.state().current_page,
                session.state().zoom,
                session.viewport().scroll,
                session.page_count(),
            )
        }) else {
            return Err("没有打开的文档".to_string());
        };
        let (ref_updates, ref_deletes) = self.pdf_ref_changes();
        let (inline_updates, inline_deletes) = self.inline_changes();
        let inline = backend_pdfium::pdf_patch::InlineChanges {
            updates: inline_updates,
            deletes: inline_deletes,
        };
        let items = self.export_items();
        let new_count = items.len();
        let updated = ref_updates.len() + inline.updates.len();
        let deleted = ref_deletes.len() + inline.deletes.len();
        // 重开前保留内存中的预览和稳定 ID。
        let had_custom_data = self.has_custom_data();
        let saved_previews = self.custom_previews.clone();
        let saved_dest_marks = self.dest_marks.clone();
        let saved_next_preview_id = self.next_preview_id.clone();

        if in_place {
            pdf.use_temporary(crate::export::stage_in_place_with_refs_and_inline(
                &source,
                &items,
                &ref_updates,
                &ref_deletes,
                &inline,
                pages,
            )?);
        } else if items.is_empty()
            && ref_updates.is_empty()
            && ref_deletes.is_empty()
            && inline.is_empty()
        {
            pdf.copy_from(&source)?;
        } else {
            let report = crate::export::export_with_refs_and_inline(
                &source,
                pdf.path(),
                &items,
                &ref_updates,
                &ref_deletes,
                &inline,
                pages,
            )?;
            pdf.use_temporary(report.output);
        }
        self.check_staged_pdf(
            pdf.path(),
            if in_place {
                "原地写入"
            } else {
                "另存为"
            },
        )?;
        files.push(pdf);
        // 旧会话保留到重开成功。若目标文件被锁，替换失败后仍可继续编辑或另存。
        // 单独写 PDF 时，预览仍来自原会话，不能接受未合并的外部笔记为新基线。
        let prior_base = (in_place && !write_source).then(|| self.sidecar_base.clone());
        let backups = commit(files, || {
            self.load_document(
                &target,
                None,
                true,
                plan.writes_target_data().then_some(data.as_str()),
            )
            .map_err(|e| format!("无法重开 {}：{e}", target.display()))
        })?;
        self.custom_previews = saved_previews;
        self.dest_marks = saved_dest_marks;
        self.next_preview_id = saved_next_preview_id;
        if let Some(base) = prior_base {
            self.sidecar_base = base;
        } else if !in_place && !plan.writes_target_data() && !matches!(self.sidecar_base, Ok(None))
        {
            self.sidecar_base = Err("目标已有未合并的数据文件，不能覆盖".into());
        }
        self.annotation_pdf.repair_needed = false;
        self.reset_save_point(!in_place && !plan.writes_target_data() && had_custom_data);
        self.pending_view_restore = Some((page, zoom, Some(scroll), 2));
        if in_place {
            let backup_note = backup_note(&backups);
            if write_source {
                let sidecar = persist::sidecar_path(&target);
                self.message = format!(
                    "已保存：注释 → PDF（新增 {new_count}、更新 {updated}、删除 {deleted}；{backup_note}），自定义数据 → {}",
                    sidecar.display()
                );
            } else {
                self.message = format!(
                    "已写入 PDF：新增 {new_count}、更新 {updated}、删除 {deleted} 条注释：{}{backup_note}",
                    target.display()
                );
            }
        } else {
            self.message = format!("已另存为并切换到：{}（原 PDF 未改动）", target.display());
        }
        Ok(())
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    a == b || matches!((a.canonicalize(),b.canonicalize()),(Ok(x),Ok(y)) if x == y)
}

fn backup_note(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    format!(
        "（备份：{}）",
        paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("、")
    )
}

#[cfg(test)]
mod tests;
