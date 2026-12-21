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
pub(super) use notes::parse_sidecar;
use notes::DocumentNotes;
use prepare::{LoadRequest, PreparedDocument, Transition};
pub(super) use reading::ReadingPosition;
pub(super) use source::{matching_stamp, PdfSource};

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
        // 原地写回通过身份、页码和正文核验后仍是同一份文档。替换渲染会话
        // 不影响浮窗所持有的注释 ID、预览键、引用点和独立截图纹理。
        let keep_floats = matches!(transition, Transition::AfterSave(SavePlan::InPlace(_)));
        let pending_data = match transition {
            Transition::Open(saved) => {
                let notes = DocumentNotes::restore(&session, saved.map(|notes| *notes));
                self.remember_document_view();
                self.restore_reading_position(&path, session.page_count());
                self.sidecar_base = base;
                self.history.clear();
                self.save_flow = SaveFlowState::default();
                self.pending_open = None;
                self.navigation = notes.navigation;
                self.outline_rows = notes.outline_rows;
                self.link_marks = notes.link_marks;
                self.dest_marks = notes.dest_marks;
                self.custom_previews = notes.custom_previews;
                self.next_preview_id = notes.next_preview_id;
                self.markdown.images.clear();
                self.search_input.clear();
                self.search_open = false;
                self.annotation_search.clear();
                self.collapsed_annotation_pages.clear();
                self.interaction = InteractionState::default();
                self.zoom_mode = ZoomMode::Custom;
                notes.migrated || self.sidecar_base.relinking()
            }
            Transition::AfterSave(plan) => {
                // 页数和注释身份已经核验。保留内存中的预览、引用点、链接和 ID，
                // 不从未合并的目标 JSON 重建，也不复制整份截图和撤销历史。
                if matches!(plan, SavePlan::Copy(_)) {
                    self.remember_document_view();
                }
                self.interaction.after_save();
                self.keep_reading_position(&mut session);
                let pending = matches!(plan, SavePlan::Copy(_))
                    && !plan.writes_target_data()
                    && self.has_custom_data();
                if plan.writes_target_data() {
                    self.sidecar_base = base;
                } else if matches!(plan, SavePlan::Copy(_)) {
                    self.sidecar_base = match base {
                        SidecarState::Missing => SidecarState::Missing,
                        _ => SidecarState::Protected("目标已有未合并的数据文件，不能覆盖".into()),
                    };
                }
                // 只写原 PDF 时保留旧 JSON 基线，不能接受外部修改为已合并版本。
                pending
            }
        };
        self.clear_session_interactions();
        if !keep_floats {
            self.snapshots = SnapshotCache::default();
            self.floats.clear();
            self.next_float_id = 1;
            self.markdown.clear_float_caches();
        }
        self.pending_layout = None;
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
    }

    /// 清除绑定旧渲染会话的命令、手势和临时提示。正式浮窗由文档切换策略处理。
    fn clear_session_interactions(&mut self) {
        self.commands.clear();
        self.events.clear();
        self.render.reset();
        self.note_dialog = None;
        self.custom_dialog = None;
        self.custom_hover = None;
        self.last_preview_resize = None;
        self.last_dest_resize = None;
        self.hovered_annotation = None;
        self.annotation_focus = None;
        self.context_annotation = None;
        self.context_menu_pos = None;
        self.pending_external_link = None;
        self.click_highlight = None;
        self.highlight_float = None;
        self.hover_tip = None;
        self.scroll_quiet_until = None;
        self.editing_title = None;
        self.editing_body = None;
        self.markdown.reset_hover();
        self.password_for = None;
        self.password_input.clear();
        self.open_path_input.clear();
        self.page_input.clear();
        self.page_edit = None;
        self.zoom_edit = None;
        self.focus_edit = None;
        self.focus_search = false;
        self.search = Default::default();
        self.error = None;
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
