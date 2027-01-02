//! 文档生命周期。候选会话完成校验后统一提交，区分切换文档和写回重开。
use super::*;
use crate::persist;
use std::path::Path;

mod annotations;
pub(super) use annotations::SaveIdentity;
mod background;
mod cache;
#[cfg(test)]
pub(super) use annotations::normalize_readback_geometry;
pub(super) use background::OpenTask;
pub(super) use cache::DocumentCache;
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
    fn can_start_open(&mut self, path: &Path) -> bool {
        if self.opening.is_some() || self.saving.is_some() || self.sidecar_prompt.is_some() {
            return false;
        }
        // 延迟打开和密码重试时，输入可能已在排队后发生变化。
        if self.draft_save_blocker().is_some() {
            self.request_open(path.to_owned());
            return false;
        }
        true
    }

    /// 无窗口回放、基准和直接调用的测试同步执行。窗口入口使用 start_open。
    pub(super) fn open(&mut self, path: &Path, password: Option<&str>) {
        if !self.can_start_open(path) {
            return;
        }
        let mut op = Operation::new(DocumentAction::Open, None);
        let result = self.prepare_document(path, LoadRequest::Open { password }, &mut op);
        self.finish_open(path, result, op);
    }

    fn finish_open(&mut self, path: &Path, result: Result<PreparedDocument>, mut op: Operation) {
        let outcome = match &result {
            Ok(document) if document.base.relinking() => Outcome::Relink,
            Ok(_) => Outcome::Ok,
            Err(CoreError::PasswordRequired | CoreError::IncorrectPassword) => Outcome::Password,
            Err(_) => Outcome::Failed,
        };
        match result {
            Ok(document) if document.base.relinking() => {
                self.password_for = None;
                self.password_input.clear();
                self.error = None;
                self.sidecar_prompt = Some(SidecarPrompt::open(document));
            }
            Ok(document) => {
                op.enter(Stage::Install);
                self.install_document(document, Vec::new());
                self.render.first_paint = op.first_paint();
            }
            // 加密文档：不是故障，弹密码框后重试
            Err(CoreError::PasswordRequired) => {
                self.password_for = Some(path.to_path_buf());
                self.password_input.clear();
                self.error = None;
            }
            Err(CoreError::IncorrectPassword) => {
                self.password_for = Some(path.to_path_buf());
                self.error = Some("密码错误，请重试".to_string());
            }
            Err(error) => {
                let absolute = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
                let message = format!("无法打开 {}：{error}", absolute.display());
                eprintln!("[open] {message}");
                self.error = Some(message);
                if self.session.is_none() {
                    self.open_path_input = path.to_string_lossy().into_owned();
                }
            }
        }
        op.finish(outcome);
    }

    /// 无窗口打开同步等待旧任务退出。
    fn prepare_document(
        &mut self,
        path: &Path,
        request: LoadRequest<'_>,
        op: &mut Operation,
    ) -> Result<PreparedDocument> {
        let cache = self.document_cache.clone();
        PreparedDocument::read(
            path,
            request,
            op,
            &Default::default(),
            cache.as_ref(),
            |op| {
                op.enter(Stage::SearchWait);
                self.search.pause_for_readback();
                op.enter(Stage::RenderWait);
                if let Some(old) = &mut self.session {
                    old.cancel_and_wait_for_renders();
                }
            },
        )
    }

    /// 在保存事务中重开。若读回不完整，调用方回滚文件，原会话保留。
    #[cfg(test)]
    pub(super) fn reopen_after_save(
        &mut self,
        path: &Path,
        plan: SavePlan,
        data: &str,
        expected: PdfSource,
    ) -> Result<()> {
        let mut op = Operation::new(DocumentAction::Save, None);
        let original_pages = self
            .session
            .as_ref()
            .ok_or_else(|| CoreError::Backend("缺少原文档会话".into()))?
            .opened()
            .document
            .page_geometries()?;
        let request = LoadRequest::AfterSave {
            original_pages,
            expected,
            plan,
            data,
        };
        let document = self.prepare_document(path, request, &mut op)?;
        op.enter(Stage::Identity);
        let ids = self.verify_saved_annotations(&document)?;
        op.enter(Stage::Install);
        self.install_document(document, ids);
        self.render.first_paint = op.first_paint();
        Ok(())
    }

    /// 这里不再做会中断切换的操作。旧会话的阅读位置必须在替换 session 前读取。
    fn install_document(&mut self, document: PreparedDocument, external_ids: Vec<AnnotationId>) {
        let PreparedDocument {
            path,
            source,
            mut session,
            version,
            readback,
            ref_pages,
            base,
            transition,
            cacheable: _,
        } = document;
        let reopening = matches!(transition, Transition::AfterSave(_));
        let copy = matches!(transition, Transition::AfterSave(SavePlan::Copy(_)));
        let pending_data = self.apply_transition(transition, &path, &mut session, base);
        if self.horizontal_layout {
            session.set_layout(Box::new(pdfcore::layout::HorizontalLayout));
        }
        // 删掉最后一条回复后，历史仍可恢复它，期间不能重建父对象。
        let linked_ids = if reopening {
            std::mem::take(&mut self.annotation_pdf.linked_ids)
        } else {
            Default::default()
        };
        self.annotation_pdf = AnnotationPdfState {
            encrypted: session.opened().document.info().encrypted,
            has_signatures: session.opened().document.info().has_signatures,
            linked_ids,
            version,
            annotations_disabled: prepare::version_read_only(version),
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
        if copy {
            self.remember_document_view();
        }
    }

    fn describe_open(&mut self, title: &str, restored: usize, sidecar_migrated: bool) {
        self.message = format!("已打开：{title}");
        match &self.sidecar_base {
            SidecarState::Relinking(_) => self
                .message
                .push_str("（已加载旧笔记，请核对位置和截图。保存时将备份原数据文件并重新关联）"),
            SidecarState::Skipped(_) => self.message.push_str(if self.annotation_pdf.encrypted {
                "（PDF 指纹不符，已跳过旧笔记。可在「文件」菜单重新建立数据文件）"
            } else {
                "（PDF 指纹不符，已跳过旧笔记。请另存为或在「文件」菜单重新建立数据文件）"
            }),
            SidecarState::Protected(error) => {
                let hint = self.data_write_restriction().unwrap_or("请另存为");
                self.message
                    .push_str(&format!("（{error}，已保护原数据文件，{hint}）"));
            }
            _ if sidecar_migrated => self.message.push_str(&format!(
                "（旧存档没有 PDF 指纹，请核对笔记。保存后将绑定当前 PDF 并升级到 v{}）",
                persist::CURRENT_VERSION
            )),
            _ => {}
        }
        if restored > 0 {
            self.message
                .push_str(&format!("（已从 PDF 恢复 {restored} 条标注）"));
        }
        if let Some(reason) = self.annotation_pdf.write_restriction() {
            self.message.push_str(&format!("（{reason}）"));
            return;
        }
        if self.annotation_pdf.repair_needed {
            self.message
                .push_str("（检测到重复注释标记，保存后将重建）");
        }
        if let Some(error) = &self.annotation_pdf.index_error {
            self.message.push_str(&format!("（{error}，全部注释只读）"));
        } else if self.annotation_pdf.annotations_disabled {
            self.message
                .push_str(&format!("（{}）", self.annotation_pdf.version_warning()));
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

/// 只有在事务内通过了重开和身份校验的会话才能交回窗口。
pub(super) struct VerifiedSave(PreparedDocument, Vec<AnnotationId>);

pub(super) struct Reopen {
    pub identity: SaveIdentity,
    pub wait: Box<dyn FnOnce(&mut Operation) + Send>,
}

impl Reopen {
    pub(super) fn read(
        self,
        path: &Path,
        plan: SavePlan,
        data: &str,
        expected: PdfSource,
        original_pages: Arc<[PageGeometry]>,
        op: &mut Operation,
    ) -> Result<VerifiedSave> {
        let request = LoadRequest::AfterSave {
            original_pages,
            expected,
            plan,
            data,
        };
        let document =
            PreparedDocument::read(path, request, op, &Default::default(), None, self.wait)?;
        op.enter(Stage::Identity);
        let ids = self.identity.verify(&document)?;
        Ok(VerifiedSave(document, ids))
    }
}

impl VerifiedSave {
    pub(super) fn publish_cache(
        &self,
        cache: &DocumentCache,
        previous: Option<&PdfSource>,
        op: &mut Operation,
    ) {
        if self.0.cacheable {
            op.enter(Stage::CacheWrite);
            let _ = cache.store(&self.0, previous);
        }
    }

    pub(super) fn install(self, app: &mut PdfReaderApp) {
        app.install_document(self.0, self.1);
    }
}
