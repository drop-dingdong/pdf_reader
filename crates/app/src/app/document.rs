//! 文档生命周期。候选会话完成校验后统一提交，区分切换文档和写回重开。
use super::*;
use crate::persist;
use std::path::Path;

mod annotations;
mod notes;
mod prepare;
mod reading;
mod relink;
pub(super) use relink::{SidecarPrompt, SidecarState};
mod source;
mod transition;
pub(super) use notes::parse_sidecar;
use prepare::{LoadRequest, PreparedDocument};
pub(super) use reading::ReadingPosition;
pub(super) use source::{matching_stamp, PdfSource};
use transition::Transition;

impl PdfReaderApp {
    pub(super) fn open(&mut self, path: &Path, password: Option<&str>) {
        if self.sidecar_prompt.is_some() {
            return;
        }
        // 延迟打开和密码重试时，输入可能已在排队后发生变化。
        if self.draft_save_blocker().is_some() {
            self.request_open(path.to_owned());
            return;
        }
        match PreparedDocument::read(
            path,
            self.session.as_mut(),
            &mut self.search,
            LoadRequest::Open { password },
        ) {
            Ok(document) if document.base.relinking() => {
                self.password_for = None;
                self.password_input.clear();
                self.error = None;
                self.sidecar_prompt = Some(SidecarPrompt::open(document));
            }
            Ok(document) => self.install_document(document, Vec::new()),
            // 加密文档：不是故障，弹密码框后重试
            Err(CoreError::PasswordRequired) => {
                self.password_for = Some(path.to_path_buf());
                self.password_input.clear();
            }
            Err(CoreError::IncorrectPassword) => {
                self.password_for = Some(path.to_path_buf());
                self.error = Some("密码错误，请重试".to_string());
            }
            Err(error) => {
                let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
                let reason = match std::fs::metadata(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => "文件不存在".to_string(),
                    Ok(meta) if meta.is_dir() => "路径指向目录，请选择 PDF 文件".to_string(),
                    _ => error.to_string(),
                };
                let message = format!("无法打开 {}：{reason}", absolute.display());
                eprintln!("[open] {message}");
                self.error = Some(message);
                if self.session.is_none() {
                    self.open_path_input = path.to_string_lossy().into_owned();
                }
            }
        }
    }

    /// 在保存事务中重开。若读回不完整，调用方回滚文件，原会话保留。
    pub(super) fn reopen_after_save(
        &mut self,
        path: &Path,
        plan: SavePlan,
        data: &str,
        expected: PdfSource,
    ) -> Result<()> {
        #[cfg(test)]
        crate::app::load_benchmark::mark("before_reopen");
        let request = LoadRequest::AfterSave {
            expected,
            plan,
            data,
            annotation_count: self.annotations.len(),
            owned_bodies: self
                .annotations
                .iter()
                .filter(|item| !self.annotation_pdf.external_ids.contains(&item.id))
                .map(|item| {
                    (
                        item.id.get(),
                        (item.page, item.body.as_deref().filter(|s| !s.is_empty())),
                    )
                })
                .collect(),
        };
        let document =
            PreparedDocument::read(path, self.session.as_mut(), &mut self.search, request)?;
        let ids = self.verify_external_annotations(&document)?;
        self.install_document(document, ids);
        Ok(())
    }

    /// 这里不再做会中断切换的操作。旧会话的阅读位置必须在替换 session 前读取。
    fn install_document(&mut self, document: PreparedDocument, external_ids: Vec<AnnotationId>) {
        #[cfg(test)]
        crate::app::load_benchmark::mark("identity");
        let PreparedDocument {
            path,
            source,
            mut session,
            version,
            readback,
            ref_pages,
            base,
            transition,
        } = document;
        let reopening = matches!(transition, Transition::AfterSave(_));
        let pending_data = self.apply_transition(transition, &path, &mut session, base);
        if self.horizontal_layout {
            session.set_layout(Box::new(pdfcore::layout::HorizontalLayout));
        }
        self.annotation_pdf = AnnotationPdfState {
            version,
            annotations_disabled: version.is_some_and(|version| version.below_annotation_support()),
            ..Default::default()
        };
        self.annotations.clear();
        let restored = self.merge_readback(&readback, &ref_pages, external_ids);
        if reopening {
            self.reconcile_history_refs();
        } else {
            let title = session.opened().document.info().to_string();
            self.describe_open(&title, restored, pending_data);
        }
        self.runtime.reset_for_session(&session);
        self.document_load_token = new_document_load_token();
        self.pdf_source = Some(source);
        self.document_path = Some(path);
        self.session = Some(session);
        self.reset_save_point(pending_data);
        #[cfg(test)]
        crate::app::load_benchmark::mark("install");
    }

    fn describe_open(&mut self, title: &str, restored: usize, sidecar_migrated: bool) {
        if self.sidecar_base.relinking() {
            self.message = format!("已打开：{title}（已加载旧笔记，请核对位置和截图。保存时将备份原数据文件并重新关联）");
        } else if self.sidecar_base.skipped() {
            self.message = format!("已打开：{title}（PDF 指纹不符，已跳过旧笔记。请另存为或在「文件」菜单重新建立数据文件）");
        } else if let Err(error) = self.sidecar_base.baseline() {
            self.message = format!("已打开：{title}（{error}，已保护原数据文件，请另存为）");
        } else if sidecar_migrated {
            // 旧版本存档被升级过：置脏，让"保存自定义数据"写回当前版本
            self.message = format!(
                "已打开：{title}（旧存档没有 PDF 指纹，请核对笔记。保存后将绑定当前 PDF 并升级到 v{}）",
                persist::CURRENT_VERSION
            );
        } else {
            self.message = format!("已打开：{title}");
        }
        if restored > 0 {
            self.message
                .push_str(&format!("（已从 PDF 恢复 {restored} 条标注）"));
        }
        if self.annotation_pdf.repair_needed {
            self.message
                .push_str("（检测到重复注释标记，保存后将重建）");
        }
        if let Some(error) = &self.annotation_pdf.index_error {
            self.message.push_str(&format!("（{error}，全部注释只读）"));
        } else if let Some(version) = self
            .annotation_pdf
            .version
            .filter(|_| self.annotation_pdf.annotations_disabled)
        {
            self.message.push_str(&format!(
                "（PDF {}：低于 1.5，注释功能不启用，文档仍可阅读）",
                version.label()
            ));
        } else {
            let partial = self
                .annotation_pdf
                .page_index
                .values()
                .filter(|complete| !**complete)
                .count();
            if partial > 0 {
                if partial == self.annotation_pdf.page_index.len() {
                    self.message
                        .push_str("（注释读取或索引不完整，全部注释只读）");
                } else {
                    self.message.push_str(&format!(
                        "（{partial} 页注释读取或索引不完整，这些页面只读，其他页面仍可标注）"
                    ));
                }
            } else if self.annotation_pdf.version.is_some_and(|v| v.major >= 2) {
                self.message.push_str("（PDF 2.0：注释按统一模型读取）");
            }
        }
    }
}

#[cfg(test)]
mod tests;
