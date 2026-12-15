//! `app::save`：从 `app.rs` 拆出的 egui 胶水（Phase 1 纯移动，无行为变化）。

use super::*;

use crate::persist;
use eframe::egui;
use pdfcore::annotation::AnnotationId;
use std::path::PathBuf;

mod transaction;
use transaction::{commit, StagedFile};

impl PdfReaderApp {
    /// 有未保存改动（注释或自定义数据）。
    pub(super) fn is_dirty(&self) -> bool {
        self.pdf_dirty || self.data_dirty || self.annotation_pdf.repair_needed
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

    /// 提示框里的"保存"：显式允许/不允许忽略外部修改。
    pub(super) fn save_in_place_now(
        &mut self,
        allow_conflict: bool,
    ) -> std::result::Result<(), String> {
        let Some(pdf) = self.document_path.clone() else {
            return Err("没有打开的文档".to_string());
        };
        let request = WriteRequest {
            target: pdf,
            allow_overwrite: true,
            allow_conflict,
            write_source_data: true,
            write_target_data: true,
        };
        self.write_document(request)
    }

    /// 保存/另存为成功之后，继续挂起的关闭或切换动作。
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

    pub(super) fn perform_in_place_writeback(&mut self) {
        let Some(pdf) = self.document_path.clone() else {
            self.message = "先打开一个 PDF 再写入".to_string();
            return;
        };
        if !self.pdf_dirty && !self.data_dirty && !self.annotation_pdf.repair_needed {
            self.message = "无改动：没有需要写入的内容".to_string();
            return;
        }
        let request = WriteRequest {
            target: pdf,
            allow_overwrite: true,
            allow_conflict: false,
            write_source_data: true,
            write_target_data: true,
        };
        if let Err(error) = self.write_document(request) {
            self.message = error;
        }
    }

    /// 导出带标注的 PDF（S5b-2）：overlay + 正文 → job → 子进程 → 校验 → 原子改名。
    ///
    /// 目标固定为同目录 `<stem>.annotated.pdf`，**不覆盖**已有文件；
    /// 真正的 FFI 写回在子进程里（见 `docs/writeback.md`），这里只做编排与冒烟校验。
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
        self.save_flow.save_as_write_original = self.sidecar_base.as_ref().is_ok_and(|base| {
            read_sidecar(&persist::sidecar_path(pdf)).is_ok_and(|text| text == *base)
        });
        self.save_flow.save_as_write_target = true;
        self.save_flow.save_as_overwrite = false;
    }

    /// 用指定目标打开「另存为」（覆盖保存时预填原路径，并默认勾选覆盖）。
    pub(super) fn open_save_as_dialog_at(&mut self, target: PathBuf) {
        self.save_flow.save_as_overwrite = target.exists();
        self.save_flow.save_as = Some(target.to_string_lossy().to_string());
        self.save_flow.save_as_error = None;
        self.save_flow.save_as_write_original = true;
        self.save_flow.save_as_write_target = true;
    }

    /// 把当前 PDF + 当前注释写到新文件；成功后切换文档。
    /// 把当前状态写到 `request.target`。保存/另存为/覆盖保存共用这一条路径，
    /// 差别只在目标地址与选项（是否写数据文件、是否允许覆盖/忽略外部修改）。
    pub(super) fn write_document(
        &mut self,
        request: WriteRequest,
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
        let target = request.target;
        let in_place = target == source;
        if !in_place && target.exists() && !request.allow_overwrite {
            return Err(format!("目标已存在，未覆盖：{}", target.display()));
        }
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() && !parent.is_dir() {
                return Err(format!("目标目录不存在：{}", parent.display()));
            }
        }
        if self.annotation_pdf.index_unavailable
            && (self.pdf_dirty || self.annotation_pdf.repair_needed)
        {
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
        let write_pdf = !in_place || self.pdf_dirty || self.annotation_pdf.repair_needed;
        let write_source = if in_place {
            self.data_dirty
        } else {
            request.write_source_data
        };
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
        let data = self.custom_data().to_json();
        if write_source {
            let base = self.sidecar_base.clone().map_err(|error| {
                format!("{error}。已保护原数据文件，请另存为新路径并取消写入原数据文件。")
            })?;
            files.push(StagedFile::notes(&source_data, base, &data, keep_backup)?);
        }
        if !in_place && request.write_target_data {
            let old = read_sidecar(&target_data)?;
            if let Some(text) = &old {
                if !request.allow_overwrite {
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
        if !write_pdf {
            let backups = commit(files, || Ok(()))?;
            if write_source {
                self.sidecar_base = Ok(Some(data));
                self.data_clean_hash = Some(self.data_fingerprint());
                self.refresh_dirty();
            }
            self.message = format!(
                "已保存自定义数据：{}{}",
                source_data.display(),
                backup_note(&backups)
            );
            return Ok(());
        }
        let mut pdf = StagedFile::pdf(&target, request.allow_overwrite, keep_backup)?;
        if in_place && !request.allow_conflict && self.pdf_conflict() {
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
        let items: Vec<crate::export::ExportItem> = self
            .annotations
            .iter()
            .filter(|annotation| {
                !self.annotation_pdf.external_ids.contains(&annotation.id)
                    && annotation.pdf_ref.is_none()
            })
            .map(|annotation| crate::export::ExportItem {
                id: Some(annotation.id.get()),
                page: annotation.page,
                origin: self
                    .session
                    .as_ref()
                    .and_then(|session| session.page_geometry(annotation.page))
                    .map(|geometry| geometry.origin)
                    .unwrap_or(Point::ORIGIN),
                kind: annotation.kind.clone(),
                color: annotation.color,
                opacity: annotation.opacity,
                body: annotation.body.clone().filter(|text| !text.is_empty()),
                author: annotation.author.clone(),
                created: annotation.created,
                modified: annotation.modified,
            })
            .collect();
        let new_count = items.len();
        let updated = ref_updates.len() + inline.updates.len();
        let deleted = ref_deletes.len() + inline.deletes.len();
        // 重开前保留内存中的预览和稳定 ID。
        let had_custom_data = self.data_dirty
            || !self.custom_previews.is_empty()
            || self.sidecar_migrated
            || matches!(self.sidecar_base, Ok(Some(_)));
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
        let wrote_target_data = if in_place {
            write_source
        } else {
            request.write_target_data
        };
        // 单独写 PDF 时，预览仍来自原会话，不能接受未合并的外部笔记为新基线。
        let prior_base = (in_place && !write_source).then(|| self.sidecar_base.clone());
        let backups = commit(files, || {
            self.load_document(
                &target,
                None,
                true,
                wrote_target_data.then_some(data.as_str()),
            )
            .map_err(|e| format!("无法重开 {}：{e}", target.display()))
        })?;
        self.custom_previews = saved_previews;
        self.dest_marks = saved_dest_marks;
        self.next_preview_id = saved_next_preview_id;
        if let Some(base) = prior_base {
            self.sidecar_base = base;
        } else if !in_place && !request.write_target_data && !matches!(self.sidecar_base, Ok(None))
        {
            self.sidecar_base = Err("目标已有未合并的数据文件，不能覆盖".into());
        }
        if in_place || request.write_target_data {
            self.data_dirty = false;
            self.data_clean_hash = Some(self.data_fingerprint());
        } else if had_custom_data {
            self.data_dirty = true;
            self.data_clean_hash = None;
        }
        self.mark_pdf_saved();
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
            self.message = format!("已另存为并切换到：{}（原文件未改动）", target.display());
        }
        Ok(())
    }

    /// 另存为 / 覆盖保存：统一走 `write_document`。
    pub(super) fn save_as_to(
        &mut self,
        target: PathBuf,
        write_original: bool,
        write_target: bool,
        overwrite: bool,
    ) -> std::result::Result<(), String> {
        let Some(source) = self.document_path.clone() else {
            return Err("没有打开的文档".to_string());
        };
        if target == source && !overwrite {
            return Err("目标与原文件相同；确认覆盖后才能写回原文件".to_string());
        }
        let request = WriteRequest {
            target,
            allow_overwrite: overwrite,
            allow_conflict: overwrite,
            write_source_data: write_original,
            write_target_data: write_target,
        };
        self.write_document(request)
    }

    pub(super) fn save_all(&mut self) {
        // 保存 = 写到当前文件的地址：PDF 脏就写回 PDF，数据脏就写 `.json`。
        self.perform_in_place_writeback();
    }

    /// 自定义数据保存点包含几何和引用身份，不能只比较标题与尺寸。
    pub(super) fn data_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for preview in &self.custom_previews {
            preview.page.get().hash(&mut hasher);
            preview.point.x.to_bits().hash(&mut hasher);
            preview.point.y.to_bits().hash(&mut hasher);
            preview.rect.x.to_bits().hash(&mut hasher);
            preview.rect.y.to_bits().hash(&mut hasher);
            preview.rect.width.to_bits().hash(&mut hasher);
            preview.rect.height.to_bits().hash(&mut hasher);
            preview.image_id.hash(&mut hasher);
            preview.image_revision.hash(&mut hasher);
            preview.title.hash(&mut hasher);
            preview.text.hash(&mut hasher);
            preview.body_size.x.to_bits().hash(&mut hasher);
            preview.body_size.y.to_bits().hash(&mut hasher);
            preview.scale.to_bits().hash(&mut hasher);
            std::mem::discriminant(&preview.kind).hash(&mut hasher);
        }
        for page in &self.dest_marks {
            page.len().hash(&mut hasher);
            for mark in page {
                mark.image_id.hash(&mut hasher);
                mark.image_revision.hash(&mut hasher);
                mark.point.x.to_bits().hash(&mut hasher);
                mark.point.y.to_bits().hash(&mut hasher);
                mark.rect.x.to_bits().hash(&mut hasher);
                mark.rect.y.to_bits().hash(&mut hasher);
                mark.rect.width.to_bits().hash(&mut hasher);
                mark.rect.height.to_bits().hash(&mut hasher);
                mark.body_size.x.to_bits().hash(&mut hasher);
                mark.body_size.y.to_bits().hash(&mut hasher);
                mark.scale.to_bits().hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// 按“当前状态 vs 上次保存状态”重算两个脏位；撤销回到保存点会自然清零。
    /// 打开/写回重开收尾：确定洁净基线再算脏位。
    ///
    /// 顺序很关键：先设置 `data_clean_hash`（迁移中则为 `None`）再 `refresh_dirty`；
    /// 反过来会在 clean hash 仍为 `None` 时把 `data_dirty` 置真，导致干净文件一打开就显示脏。
    pub(super) fn settle_dirty_after_open(&mut self) {
        self.saved_pdf_revision = self.history.current_pdf_revision();
        self.data_clean_hash = if self.data_dirty {
            None
        } else {
            Some(self.data_fingerprint())
        };
        self.refresh_dirty();
    }

    /// 保存成功后把当前修订号记成保存点。
    pub(super) fn mark_pdf_saved(&mut self) {
        self.saved_pdf_revision = self.history.current_pdf_revision();
        self.annotation_pdf.repair_needed = false;
        self.refresh_dirty();
    }

    pub(super) fn refresh_dirty(&mut self) {
        // 用保存点的修订号，而不是内容指纹：撤销/重做回到保存点就是干净，
        // 也不会因为写回后坐标被四舍五入而误报脏。
        self.pdf_dirty = self.history.current_pdf_revision() != self.saved_pdf_revision;
        if let Some(clean) = self.data_clean_hash {
            self.data_dirty = self.data_fingerprint() != clean;
        } else if self.document_path.is_some() || !self.history.is_empty() {
            self.data_dirty = true;
        }
    }

    /// 对象号级别的待写变更：外部正文更新 + 已从 PDF 删除的对象。
    pub(super) fn pdf_ref_changes(
        &self,
    ) -> (
        Vec<crate::export::RefUpdate>,
        Vec<pdfcore::annotation::PdfObjectRef>,
    ) {
        let current: std::collections::BTreeSet<pdfcore::annotation::PdfObjectRef> = self
            .annotations
            .iter()
            .filter_map(|annotation| annotation.pdf_ref)
            .collect();
        let deletes = self
            .annotation_pdf
            .opened_pdf_refs
            .iter()
            .filter(
                |reference| match self.annotation_pdf.opened_id_by_ref.get(reference) {
                    // 标记注释按 id 判断：撤销/重做后的快照可能暂时没有 pdf_ref，
                    // 但它仍在当前集合里，不能当“已删除”。
                    Some(id) => match self.annotations.get(*id) {
                        // 同一条注释换了对象（移动/重建后 pdf_ref = None）→ 旧对象要删。
                        Some(annotation) => annotation.pdf_ref != Some(**reference),
                        None => true,
                    },
                    None => !current.contains(reference),
                },
            )
            .cloned()
            .collect();
        let updates = self
            .annotations
            .iter()
            .filter_map(|annotation| {
                let reference = annotation.pdf_ref?;
                let before = self.annotation_pdf.opened_pdf_bodies.get(&reference)?;
                (before != &annotation.body).then(|| crate::export::RefUpdate {
                    reference,
                    body: annotation.body.clone(),
                    modified: annotation.modified,
                })
            })
            .collect();
        (updates, deletes)
    }

    /// 保存自定义数据到 `<pdf>.json`（不含任何图片像素）。
    /// 当前自定义数据的快照（不含截图像素）。
    pub(super) fn custom_data(&self) -> persist::SavedData {
        let links = self
            .navigation
            .as_ref()
            .map(|navigation| navigation.links_by_page.clone())
            .unwrap_or_default();
        let dest_marks = self
            .dest_marks
            .iter()
            .map(|marks| {
                marks
                    .iter()
                    .map(|mark| persist::SavedMark {
                        point: mark.point,
                        rect: mark.rect,
                        body: [mark.body_size.x, mark.body_size.y],
                        scale: mark.scale,
                        image_id: mark.image_id.clone(),
                        image_revision: mark.image_revision,
                    })
                    .collect()
            })
            .collect();
        let custom_previews = self
            .custom_previews
            .iter()
            .map(|preview| persist::SavedPreview {
                kind: match preview.kind {
                    CustomKind::Image => persist::SavedCustomKind::Image,
                    CustomKind::Text => persist::SavedCustomKind::Text,
                },
                item: persist::SavedCustom {
                    page: preview.page,
                    point: preview.point,
                    rect: preview.rect,
                    body: [preview.body_size.x, preview.body_size.y],
                    title: preview.title.clone(),
                    text: preview.text.clone(),
                    scale: preview.scale,
                    image_id: preview.image_id.clone(),
                    image_revision: preview.image_revision,
                },
            })
            .collect();
        persist::SavedData {
            version: persist::CURRENT_VERSION,
            links,
            dest_marks,
            custom_images: Vec::new(),
            custom_texts: Vec::new(),
            custom_previews,
        }
    }

    /// 内联外部注释的正文更新/删除（按页 + 可见支持注释位置）。
    pub(super) fn inline_changes(
        &self,
    ) -> (
        Vec<backend_pdfium::pdf_patch::InlineUpdate>,
        Vec<backend_pdfium::pdf_patch::InlineDelete>,
    ) {
        let current: std::collections::HashSet<AnnotationId> = self
            .annotations
            .iter()
            .map(|annotation| annotation.id)
            .collect();
        let mut updates = Vec::new();
        let mut deletes = Vec::new();
        for (id, (page, position)) in &self.annotation_pdf.inline_refs {
            if !current.contains(id) {
                deletes.push(backend_pdfium::pdf_patch::InlineDelete {
                    page: page.get(),
                    position: *position,
                });
                continue;
            }
            let Some(annotation) = self.annotations.get(*id) else {
                continue;
            };
            if self
                .annotation_pdf
                .opened_inline_bodies
                .get(&(*page, *position))
                .is_some_and(|before| before != &annotation.body)
            {
                updates.push(backend_pdfium::pdf_patch::InlineUpdate {
                    page: page.get(),
                    position: *position,
                    body: annotation.body.clone(),
                });
            }
        }
        (updates, deletes)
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
