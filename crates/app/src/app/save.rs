//! 保存流程编排。写入范围由 save_plan 确定，文件提交与回滚由 transaction 负责。

use super::*;

use crate::persist;
use document::SidecarState;
use eframe::egui;
use std::path::PathBuf;

mod originals;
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

    /// `CHECK_PDF_FILE` 存在且 qpdf 可用时，检查即将替换目标文件的临时 PDF。
    ///
    /// qpdf 退出码：0 正常，3 有警告；两者放行并记录。其它错误拒绝替换，
    /// 避免把最新版本换成结构性损坏的文件。qpdf 不存在时只记录跳过，不阻断保存。
    fn check_staged_pdf(&mut self, bytes: &[u8], label: &str) -> std::result::Result<(), String> {
        if std::env::var_os("CHECK_PDF_FILE").is_none() {
            return Ok(());
        }
        // 旧流程直接对目标目录里的隐藏暂存名跑 qpdf，实测会 Permission denied；
        // 复制到系统临时目录后再检查即可通过。差别在 qpdf 打开的文件路径/文件系统
        // 语义。检查副本也必须按私有权限独占创建。
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let check_path = std::env::temp_dir().join(format!(
            "pdf-reader-qpdf-check-{}-{suffix}.pdf",
            std::process::id()
        ));
        if let Err(error) = crate::private_file::write(&check_path, bytes) {
            self.push_message_log(&format!(
                "qpdf 检查副本创建失败，跳过完整性检查：{label}（{error}）"
            ));
            return Ok(());
        }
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
        if self.sidecar_prompt.is_some() || self.document_path.as_ref() == Some(&path) {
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
        self.write_document(pdf, SavePlan::InPlace(self.in_place_writes()), false)
    }

    /// 仅由显示了明文说明的保存、关闭前保存或重建确认框调用。
    pub(super) fn save_confirmed(&mut self, plan: SavePlan) -> std::result::Result<(), String> {
        let pdf = self.document_path.clone().ok_or("没有打开的文档")?;
        let remember = std::mem::take(&mut self.save_flow.remember_plaintext);
        self.write_document(pdf, plan, true)?;
        if self.needs_plaintext_warning() && plan.writes_source_data() {
            self.save_flow.plaintext_acknowledged = true;
            if remember {
                self.settings.save.skip_plaintext_warning = true;
                self.settings_dirty = true;
            }
        }
        Ok(())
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

    pub(super) fn save_as_to(
        &mut self,
        target: PathBuf,
        options: CopyOptions,
    ) -> std::result::Result<(), String> {
        let source = self.document_path.as_deref().ok_or("没有打开的文档")?;
        let plan = SavePlan::for_target(source, &target, self.in_place_writes(), options)?;
        self.write_document(target, plan, false)
    }

    fn write_document(
        &mut self,
        target: PathBuf,
        plan: SavePlan,
        plaintext_confirmed: bool,
    ) -> std::result::Result<(), String> {
        let Some(source) = self.document_path.clone() else {
            return Err("没有打开的文档".to_string());
        };
        let opened = self.session.as_ref().ok_or("没有打开的文档")?.opened();
        if let Some(message) = self.draft_save_blocker() {
            return Err(message.into());
        }
        if self.sidecar_prompt.is_some() {
            return Err("请先完成数据文件的选择".into());
        }
        let in_place = !matches!(plan, SavePlan::Copy(_));
        if !plan.writes_pdf() && !plan.writes_source_data() {
            self.message = "无改动：没有需要写入的内容".to_string();
            return Ok(());
        }
        if matches!(plan.overwrite(), Overwrite::Unconfirmed) && target.exists() {
            return Err(format!("目标已存在，未覆盖：{}", target.display()));
        }
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() && !parent.is_dir() {
                return Err(format!("目标目录不存在：{}", parent.display()));
            }
        }
        if opened.document.info().has_signatures && self.changes().pdf {
            return Err("文档包含数字签名，不能写入 PDF 注释".to_string());
        }
        if self.annotation_pdf.annotations_disabled && self.changes().pdf {
            return Err(self.annotation_pdf.version_warning());
        }
        if self.annotation_pdf.index_error.is_some() && self.changes().pdf {
            return Err(
                "注释对象索引不完整，PDF 注释写回已禁用；请修复原文件或重新导出 PDF".to_string(),
            );
        }
        if opened.document.info().encrypted {
            // 密码只用来打开文档。数据文件使用当前会话和原始加密字节的指纹。
            if plan.writes_pdf() || !in_place || target != source || !plan.writes_source_data() {
                return Err("加密文档只允许保存独立数据文件，不能写入或另存 PDF".into());
            }
            if !plaintext_confirmed && !self.plaintext_allowed() {
                return Err("保存前请确认自定义数据将以明文写入 JSON".into());
            }
        }
        let write_source = plan.writes_source_data();
        let snapshot = self
            .pdf_source
            .as_ref()
            .ok_or("缺少打开时的 PDF 快照，已停止保存")?;
        if in_place || write_source {
            snapshot.verify(&source)?;
        }
        let snapshot = snapshot.clone();
        let source_guard = (in_place || write_source).then_some((source.as_path(), &snapshot));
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
        // PDF 与同名 JSON 共用一把锁。同步原件的另存需要两把锁，均只尝试一次，
        // 避免两个窗口交叉另存时互相等待。句柄一直持有到重开或回滚结束。
        let _target_lock = target::lock_document(&target)?;
        let _source_lock = (!in_place && write_source)
            .then(|| target::lock_document(&source))
            .transpose()?;
        if let Overwrite::Copy(version) = plan.overwrite() {
            version.verify(&target)?;
        }
        let keep_backup = in_place && self.backup_before_inplace;
        let rebuild = matches!(plan, SavePlan::Rebuild);
        let backup_original_notes = keep_backup || rebuild || self.sidecar_base.relinking();
        let mut files = Vec::new();
        let mut source_base = if rebuild {
            let SidecarState::Skipped(original) = &self.sidecar_base else {
                return Err("只能重新建立已明确跳过的数据文件".into());
            };
            Some(original.clone())
        } else if write_source {
            self.sidecar_base
                .baseline()
                .map(|text| text.map(str::to_owned))
                .map_err(|error| {
                    if opened.document.info().encrypted {
                        format!("{error}。已保护原数据文件。")
                    } else {
                        format!("{error}。已保护原数据文件，请另存为新路径并只写新数据文件。")
                    }
                })?
        } else {
            None
        };
        let notes = std::cell::LazyCell::new(|| self.custom_data());
        // 仅写笔记，或另存时同步原路径。原 PDF 的内容保持不变。
        if write_source && !(in_place && plan.writes_pdf()) {
            let data = sidecar::encode(&notes, opened, &snapshot)?;
            files.push(StagedFile::notes(
                &source_data,
                source_base.take(),
                &data,
                backup_original_notes,
            )?);
            if !plan.writes_pdf() {
                let backups = commit(files, source_guard, || snapshot.verify(&source))?;
                self.sidecar_base = SidecarState::Loaded(data);
                self.save_point.data_saved(self.data_fingerprint());
                // 后续一秒内的连续拖动不能覆盖已经保存的尺寸。
                self.last_preview_resize = None;
                self.last_dest_resize = None;
                let action = if rebuild {
                    "已重新建立数据文件"
                } else {
                    "已保存自定义数据"
                };
                self.message = format!(
                    "{action}：{}{}",
                    source_data.display(),
                    backup_note(&backups)
                );
                return Ok(());
            }
        }
        let mut pdf = StagedFile::pdf(&target, plan.overwrite(), keep_backup)?;
        // 已绑定的原存档必须同步刷新，不能让外部新建或受保护的 JSON 留给修改后的 PDF。
        if in_place
            && !write_source
            && (self.sidecar_base.baseline().is_err() || read_sidecar(&source_data)?.is_some())
        {
            return Err(
                "原数据文件受保护或已被外部新建，不能单独替换 PDF。请另存到新路径。".into(),
            );
        }
        let pages = opened.page_count();
        let (mut ref_updates, ref_deletes) = self.pdf_ref_changes();
        let removed = self.removed_after_save(&snapshot.bytes)?;
        let restored = self.restored_entries(&mut ref_updates)?;
        let (inline_updates, inline_deletes) = self.inline_changes();
        let inline = backend_pdfium::pdf_patch::InlineChanges {
            updates: inline_updates,
            deletes: inline_deletes,
        };
        let items = self.export_items()?;
        let new_count = items.len() + restored.len();
        let styles = self.style_changes();
        let updated = Self::update_count(&ref_updates, &styles) + inline.updates.len();
        let deleted = ref_deletes.len() + inline.deletes.len();
        // 即使原路径已经被替换，写回子进程和纯复制也只能使用本次打开的字节。
        let restored_bytes = (!restored.is_empty())
            .then(|| backend_pdfium::pdf_patch::restore_annotations(&snapshot.bytes, &restored))
            .transpose()?;
        let source_bytes = restored_bytes.as_deref().unwrap_or(&snapshot.bytes);
        pdf.write_pdf(source_bytes)?;
        let expected = if !in_place
            && restored.is_empty()
            && items.is_empty()
            && styles.is_empty()
            && ref_updates.is_empty()
            && ref_deletes.is_empty()
            && inline.is_empty()
        {
            snapshot.clone()
        } else {
            let output = crate::export::stage_with_styles(
                pdf.path(),
                &items,
                &ref_updates,
                &ref_deletes,
                &inline,
                &styles,
                pages,
            )?;
            pdf.use_temporary(output)?;
            let written = document::PdfSource::read(pdf.path())
                .map_err(|e| format!("无法读取暂存 PDF：{e}"))?;
            let reference =
                |r: pdfcore::annotation::PdfObjectRef| backend_pdfium::pdf_index::PdfObjectRef {
                    num: r.num,
                    gen: r.gen,
                };
            let base = if styles.is_empty() {
                &*snapshot.bytes
            } else {
                if restored_bytes.is_some() {
                    backend_pdfium::pdf_patch::verify_incremental(
                        &snapshot.bytes,
                        source_bytes,
                        &[],
                        &[],
                        &Default::default(),
                    )?;
                }
                backend_pdfium::pdf_patch::verify_style_prefix(
                    source_bytes,
                    &written.bytes,
                    &styles,
                )?
            };
            backend_pdfium::pdf_patch::verify_incremental(
                base,
                &written.bytes,
                &ref_updates
                    .iter()
                    .map(|u| reference(u.reference))
                    .collect::<Vec<_>>(),
                &ref_deletes
                    .iter()
                    .copied()
                    .map(reference)
                    .collect::<Vec<_>>(),
                &inline,
            )
            .map_err(|error| format!("PDF 增量校验失败，已停止保存（{error}）"))?;
            written
        };
        // 即使只改了注释，增量写回也会改变 PDF 指纹。最终字节确定后再生成配套 JSON。
        let data = if plan.writes_target_data() {
            let target_base = if in_place {
                source_base
            } else {
                sidecar::copy_base(
                    &target,
                    matches!(plan.overwrite(), Overwrite::Copy(_)),
                    opened,
                    &expected,
                )?
            };
            let text = sidecar::encode(&notes, opened, &expected)?;
            files.push(StagedFile::notes(
                &target_data,
                target_base,
                &text,
                in_place && backup_original_notes,
            )?);
            text
        } else {
            if !in_place {
                if let Some(text) = read_sidecar(&target_data)? {
                    let loaded = document::parse_sidecar(&text, opened, &expected)
                        .map_err(|e| format!("不能保留与副本不匹配的数据文件，请换新路径。{e}"))?;
                    if loaded.pdf_sha256.is_none() {
                        return Err(
                            "目标已有无指纹的旧存档，无法确认与副本配套，请换新路径。".into()
                        );
                    }
                }
            }
            String::new()
        };
        self.check_staged_pdf(
            &expected.bytes,
            if in_place {
                "原地写入"
            } else {
                "另存为"
            },
        )?;
        pdf.expect_bytes(expected.bytes.clone());
        files.push(pdf);
        let backups = commit(files, source_guard, || {
            if !in_place && write_source {
                snapshot.verify(&source)?;
            }
            self.reopen_after_save(&target, plan, &data, expected)
                .map_err(|e| format!("无法重开 {}：{e}", target.display()))
        })?;
        self.annotation_pdf.removed = removed;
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
            self.message = format!(
                "已另存为并切换到：{}（原 PDF 未改动）{}",
                target.display(),
                backup_note(&backups)
            );
        }
        Ok(())
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    // 源文件被移走后，仍须识别通过相对路径或目录别名指回原位置的“副本”。
    fn resolved(path: &std::path::Path) -> Option<PathBuf> {
        let full = std::path::absolute(path).ok()?;
        full.canonicalize()
            .ok()
            .or_else(|| Some(full.parent()?.canonicalize().ok()?.join(full.file_name()?)))
    }
    a == b || matches!((resolved(a),resolved(b)),(Some(x),Some(y)) if x == y)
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
