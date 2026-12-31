//! `app::edit`：从 `app.rs` 拆出的 egui 胶水（Phase 1 纯移动，无行为变化）。

use super::*;

use crate::view::{float_size_for_body, FLOAT_TITLE_HEIGHT};
use eframe::egui;
use pdfcore::annotation::AnnotationKind;

impl PdfReaderApp {
    /// 应用一条编辑（`record = true` 时同时记入历史）。
    ///
    /// 只有这一处修改"标注 + 配对正文"，撤销/重做因此共用同一条代码路径 ——
    /// 否则"删除标注忘了删正文"这类不对称会从两个方向各犯一次。
    pub(super) fn apply_edit(&mut self, edit: AppEdit, record: bool) -> bool {
        if self.annotation_pdf.annotations_disabled
            && matches!(
                edit,
                AppEdit::AddAnnotation { .. }
                    | AppEdit::DeleteAnnotation { .. }
                    | AppEdit::RestyleAnnotation { .. }
                    | AppEdit::MoveAnnotation { .. }
                    | AppEdit::SetBody { .. }
            )
        {
            self.message = self.annotation_pdf.version_warning();
            return false;
        }
        let allowed = match &edit {
            AppEdit::AddAnnotation { annotation } => {
                self.annotation_page_writable(annotation.page)
                    && self.annotations.get(annotation.id).is_none()
            }
            AppEdit::DeleteAnnotation { annotation } => self.annotation_deletable(annotation.id),
            AppEdit::RestyleAnnotation { id, page, .. } => self
                .annotations
                .get(*id)
                .is_some_and(|a| a.page == *page && self.annotation_access(a).restyle),
            AppEdit::MoveAnnotation { id, page, .. } => self
                .annotations
                .get(*id)
                .is_some_and(|a| a.page == *page && self.access_for_edit(a, !record).move_ink),
            AppEdit::SetBody { id, page, .. } => self
                .annotations
                .get(*id)
                .is_some_and(|a| a.page == *page && self.annotation_access(a).body_error.is_none()),
            _ => true,
        };
        if !allowed {
            let reason = match &edit {
                AppEdit::DeleteAnnotation { annotation } => self
                    .annotation_access(annotation)
                    .delete_error
                    .map(|r| r.detail),
                AppEdit::SetBody { id, .. } => self.annotation_protection(*id).check_body().err(),
                _ => None,
            };
            self.message = reason
                .unwrap_or("注释只读、标识不匹配或不支持此操作，未修改文档")
                .into();
            return false;
        }
        match &edit {
            AppEdit::AddAnnotation { annotation } => {
                let mut restored = annotation.clone();
                if let Some(original) = self.annotation_pdf.removed.get(&annotation.id) {
                    if original.external {
                        self.annotation_pdf.external_ids.insert(annotation.id);
                    }
                    restored.pdf_ref = None;
                } else if annotation
                    .pdf_ref
                    .is_some_and(|r| !self.annotation_pdf.opened_pdf_refs.contains(&r))
                {
                    if self.annotation_pdf.external_ids.contains(&annotation.id) {
                        self.message = "外部注释原件不可用，无法恢复".into();
                        return false;
                    }
                    restored.pdf_ref = None;
                }
                self.annotations.insert(restored);
            }
            AppEdit::DeleteAnnotation { annotation } => {
                self.annotations.remove(annotation.id);
                self.threads.heights.remove(&annotation.id);
                if self.interaction.armed() == Some(annotation.id) {
                    self.interaction.disarm();
                }
                if self.context_annotation == Some(annotation.id) {
                    self.context_menu_pos = None;
                    self.context_annotation = None;
                }
                // 关闭这条注释的正文浮窗（不会碰 CustomPreview）
                self.remove_owner_floats(FloatOwner::Annotation(annotation.id));
            }
            AppEdit::RestyleAnnotation { id, after, .. } => {
                let Some(current) = self.annotations.get_mut(*id) else {
                    return false;
                };
                current.color = after.color;
                current.opacity = after.opacity;
                current.modified = Some(unix_now());
                if let (AnnotationKind::Ink { width, .. }, Some(next)) =
                    (&mut current.kind, after.width)
                {
                    *width = next;
                }
            }
            AppEdit::MoveAnnotation { id, after, .. } => {
                let Some(current) = self.annotations.get_mut(*id) else {
                    return false;
                };
                let AnnotationKind::Ink { points, .. } = &mut current.kind else {
                    return false;
                };
                if points.len() != after.len()
                    || after.iter().any(|p| !p.x.is_finite() || !p.y.is_finite())
                {
                    return false;
                }
                points.copy_from_slice(after);
                current.modified = Some(unix_now());
            }
            AppEdit::SetBody { id, after, .. } => {
                if !self.annotations.set_body(*id, after.clone()) {
                    return false;
                }
                if let Some(annotation) = self.annotations.get_mut(*id) {
                    annotation.modified = Some(unix_now());
                }
                // 正文变化可能带来新的公式错误；让下一帧重新渲染/提示。
                self.markdown.math_cache.borrow_mut().clear();
            }
            AppEdit::DeletePreview { key, .. } => {
                self.snapshots.remove(SnapshotKey::Custom(*key));
                if let Some(preview) = self.custom_previews.shift_remove(key) {
                    if preview.kind == CustomKind::Image {
                        self.markdown.images.remove_record(&preview.image_id);
                    }
                }
                self.remove_owner_floats(FloatOwner::Custom(*key));
                if self.custom_hover.is_some_and(|(target, _)| target == *key) {
                    self.custom_hover = None;
                }
                if self
                    .interaction
                    .capture_mut()
                    .is_some_and(|state| state.target == CaptureTarget::Custom(*key))
                {
                    self.interaction.resume_reading();
                }
            }
            AppEdit::AddPreview {
                key,
                position,
                preview,
            } => {
                let at = (*position).min(self.custom_previews.len());
                debug_assert_eq!(*key, preview.key());
                self.custom_previews
                    .shift_insert(at, *key, (**preview).clone());
            }
            AppEdit::SetPreviewTitle { key, after, .. } => {
                if let Some(preview) = self.custom_previews.get_mut(key) {
                    preview.title = after.clone();
                }
            }
            AppEdit::SetPreviewBody { key, after, .. } => {
                if let Some(preview) = self.custom_previews.get_mut(key) {
                    preview.text = after.clone();
                }
                self.markdown.math_cache.borrow_mut().clear();
            }
            AppEdit::ResizePreview { key, after, .. } => {
                if let Some(preview) = self.custom_previews.get_mut(key) {
                    preview.body_size = *after;
                    for window in &mut self.floats {
                        if window.custom_key() == Some(*key) {
                            window.body = *after;
                            window.rect = egui::Rect::from_min_size(
                                window.rect.min,
                                float_size_for_body(*after, FLOAT_TITLE_HEIGHT),
                            );
                        }
                    }
                }
            }
            AppEdit::ReplacePreview { key, after, .. } => {
                if let Some(preview) = self.custom_previews.get_mut(key) {
                    self.snapshots.remove(SnapshotKey::Custom(*key));
                    self.markdown.images.remove_record(&preview.image_id);
                    debug_assert_eq!(*key, after.key());
                    *preview = (**after).clone();
                    if after.fallback.is_some()
                        || (after.rect.width > 0.0 && after.rect.height > 0.0)
                    {
                        for window in &mut self.floats {
                            if window.custom_key() == Some(*key) {
                                window.content = after
                                    .fallback
                                    .clone()
                                    .map(FloatContent::Image)
                                    .unwrap_or_else(|| match after.kind {
                                        CustomKind::Image => FloatContent::SnapshotPlaceholder(
                                            SnapshotKey::Custom(*key),
                                        ),
                                        CustomKind::Text => FloatContent::Text(
                                            after.text.clone().unwrap_or_default(),
                                        ),
                                    });
                                window.body = after.body_size;
                                window.rect = egui::Rect::from_min_size(
                                    window.rect.min,
                                    float_size_for_body(after.body_size, FLOAT_TITLE_HEIGHT),
                                );
                            }
                        }
                    } else {
                        self.remove_owner_floats(FloatOwner::Custom(*key));
                    }
                }
            }
            AppEdit::MovePreview { key, to, .. } => {
                if let Some(index) = self.custom_previews.get_index_of(key) {
                    let target = (*to).min(self.custom_previews.len() - 1);
                    self.custom_previews.move_index(index, target);
                }
            }
            AppEdit::EditDestMark {
                page, index, after, ..
            } => {
                if let Some(slot) = self
                    .dest_marks
                    .get_mut(page.get() as usize)
                    .and_then(|marks| marks.get_mut(*index))
                {
                    self.snapshots.remove(SnapshotKey::Dest(*page, *index));
                    self.markdown.images.remove_record(&slot.image_id);
                    *slot = (**after).clone();
                    for window in &mut self.floats {
                        if window.origin == Some((*page, *index)) {
                            window.content =
                                FloatContent::SnapshotPlaceholder(SnapshotKey::Dest(*page, *index));
                            window.body = after.body_size;
                            window.rect = egui::Rect::from_min_size(
                                window.rect.min,
                                float_size_for_body(after.body_size, FLOAT_TITLE_HEIGHT),
                            );
                        }
                    }
                }
            }
            AppEdit::ResizeDestMark {
                page, index, after, ..
            } => {
                if let Some(slot) = self
                    .dest_marks
                    .get_mut(page.get() as usize)
                    .and_then(|marks| marks.get_mut(*index))
                {
                    slot.body_size = *after;
                    for window in &mut self.floats {
                        if window.origin == Some((*page, *index)) {
                            window.body = *after;
                            window.rect = egui::Rect::from_min_size(
                                window.rect.min,
                                float_size_for_body(*after, FLOAT_TITLE_HEIGHT),
                            );
                        }
                    }
                }
            }
        }
        if let AppEdit::AddAnnotation { annotation } | AppEdit::DeleteAnnotation { annotation } =
            &edit
        {
            self.annotation_column_content = None;
            if self.threads.involved(annotation.id) {
                self.threads.rebuild(&self.annotations);
                // 恢复父项后，原先独立打开的回复重新并入父项浮窗。
                let mut seen = std::collections::HashSet::new();
                for window in &mut self.floats {
                    if let FloatOwner::Annotation(id) = window.owner {
                        window.owner = FloatOwner::Annotation(self.threads.root(id));
                    }
                }
                self.floats.retain(|window| {
                    if let FloatOwner::Annotation(id) = window.owner {
                        if !seen.insert(id) {
                            self.markdown.forget_float(window.id);
                            return false;
                        }
                    }
                    true
                });
            }
        }
        let affects_pdf = edit.affects_pdf();
        if affects_pdf {
            self.annotation_list = None;
        }
        if record {
            let description = edit.describe();
            let weight = edit.weight(description.capacity());
            let branching = self.history.can_redo();
            let dropped = self.history.dropped();
            self.history
                .push_tagged(description, edit, weight, affects_pdf);
            if branching || self.history.dropped() != dropped {
                self.threads.prune_history(&self.annotations, &self.history);
            }
        }
        if !affects_pdf {
            self.refresh_data_fingerprint();
        }
        true
    }

    /// 撤销一步（反向应用栈顶命令）。
    pub(super) fn undo_edit(&mut self) {
        if self.editing_body.is_some() {
            self.message = "请先保存或取消正文编辑，再操作文档历史".into();
            return;
        }
        self.interaction.cancel_drag_and_disarm();
        self.last_preview_resize = None;
        self.last_dest_resize = None;
        let Some(entry) = self.history.undo() else {
            self.message = "没有可撤销的编辑".to_string();
            return;
        };
        let inverse = match entry.command {
            AppEdit::AddAnnotation { annotation } => AppEdit::DeleteAnnotation { annotation },
            AppEdit::DeleteAnnotation { annotation } => AppEdit::AddAnnotation { annotation },
            AppEdit::RestyleAnnotation {
                id,
                page,
                before,
                after,
            } => AppEdit::RestyleAnnotation {
                id,
                page,
                before: after,
                after: before,
            },
            AppEdit::MoveAnnotation {
                id,
                page,
                before,
                after,
            } => AppEdit::MoveAnnotation {
                id,
                page,
                before: after,
                after: before,
            },
            AppEdit::SetBody {
                id,
                page,
                before,
                after,
            } => AppEdit::SetBody {
                id,
                page,
                before: after,
                after: before,
            },
            AppEdit::DeletePreview {
                key,
                position,
                preview,
            } => AppEdit::AddPreview {
                key,
                position,
                preview,
            },
            AppEdit::AddPreview {
                key,
                position,
                preview,
            } => AppEdit::DeletePreview {
                key,
                position,
                preview,
            },
            AppEdit::SetPreviewTitle { key, before, after } => AppEdit::SetPreviewTitle {
                key,
                before: after,
                after: before,
            },
            AppEdit::SetPreviewBody { key, before, after } => AppEdit::SetPreviewBody {
                key,
                before: after,
                after: before,
            },
            AppEdit::ResizePreview { key, before, after } => AppEdit::ResizePreview {
                key,
                before: after,
                after: before,
            },
            AppEdit::ReplacePreview { key, before, after } => AppEdit::ReplacePreview {
                key,
                before: after,
                after: before,
            },
            AppEdit::MovePreview { key, from, to } => AppEdit::MovePreview {
                key,
                from: to,
                to: from,
            },
            AppEdit::EditDestMark {
                page,
                index,
                before,
                after,
            } => AppEdit::EditDestMark {
                page,
                index,
                before: after,
                after: before,
            },
            AppEdit::ResizeDestMark {
                page,
                index,
                before,
                after,
            } => AppEdit::ResizeDestMark {
                page,
                index,
                before: after,
                after: before,
            },
        };
        if !self.apply_edit(inverse, false) {
            self.history.redo();
            return;
        }
        self.message = format!("已撤销：{}", entry.description);
        self.show_history = true;
    }

    /// 重做一步。
    pub(super) fn redo_edit(&mut self) {
        if self.editing_body.is_some() {
            self.message = "请先保存或取消正文编辑，再操作文档历史".into();
            return;
        }
        self.interaction.cancel_drag_and_disarm();
        self.last_preview_resize = None;
        self.last_dest_resize = None;
        let Some(entry) = self.history.redo() else {
            self.message = "没有可重做的编辑".to_string();
            return;
        };
        if !self.apply_edit(entry.command, false) {
            self.history.undo();
            return;
        }
        self.message = format!("已重做：{}", entry.description);
        self.show_history = true;
    }

    /// 把设置写到磁盘（`settings_path == None` 时什么也不做：回放/测试不碰用户配置）。
    pub(super) fn flush_settings(&mut self, ctx: Option<&egui::Context>) {
        if self.settings_path.is_none() {
            self.settings_dirty = false;
            return;
        }
        if let Some(ctx) = ctx {
            if let Some(rect) = ctx.input(|input| input.viewport().inner_rect) {
                if rect.width() > 1.0 && rect.height() > 1.0 {
                    self.settings.ui.window_size = [rect.width(), rect.height()];
                }
            }
        }
        self.settings.ui.sidebar_width = self.sidebar_width;
        if let Err(error) = self.settings.save() {
            eprintln!("[settings] 保存失败：{error}");
        }
        self.settings_dirty = false;
    }

    /// 首帧恢复上次的窗口尺寸（窗口创建时还不知道设置）。
    pub(super) fn apply_pending_window_size(&mut self, ctx: &egui::Context) {
        if let Some(size) = self.pending_window_size.take() {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                size[0], size[1],
            )));
        }
    }

    /// 样式菜单改动后同步到设置（变了才标记脏，避免每帧写盘）。
    pub(super) fn sync_style_settings(&mut self) {
        let current = crate::settings::AnnotationDefaults {
            markup_color: self.markup_color,
            highlight_opacity: self.markup_opacity,
            ink_color: self.ink_color,
            ink_width: self.ink_width,
        };
        if current != self.settings.annotation {
            self.settings.annotation = current;
            self.settings_dirty = true;
        }
        let ui = crate::settings::UiSettings {
            window_size: self.settings.ui.window_size,
            sidebar_width: self.settings.ui.sidebar_width,
            pin_hover_enabled: self.pin_hover_enabled,
            horizontal_scroll: self.horizontal_scroll,
            show_links: self.show_links,
            show_dest_points: self.show_dest_points,
            show_annotations: self.show_annotations,
            markdown_floats: self.markdown_floats,
            hover_preview_markdown: self.hover_preview_markdown,
            allow_external_annotation_links: self.allow_external_annotation_links,
            dark_mode: self.dark_mode,
        };
        if ui != self.settings.ui {
            self.settings.ui = ui;
            self.settings_dirty = true;
        }
        if self.settings.save.backup_in_place != self.backup_before_inplace {
            self.settings.save.backup_in_place = self.backup_before_inplace;
            self.settings_dirty = true;
        }
    }
}
