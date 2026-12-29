//! 跨保存的删除撤销。只在同一增量 PDF 会话内复用原始条目。
use super::*;
use backend_pdfium::pdf_patch::{capture_removed_annotations, RemovedAnnotation};
use state::RemovedOriginal;
use std::collections::{HashMap, HashSet};

impl PdfReaderApp {
    /// 仅在提交成功后接管此集合。失败时当前会话仍以旧 PDF 为准。
    pub(super) fn removed_after_save(
        &self,
        bytes: &[u8],
    ) -> std::result::Result<HashMap<AnnotationId, RemovedOriginal>, String> {
        let state = &self.annotation_pdf;
        let current: HashSet<_> = self.annotations.iter().map(|a| a.id).collect();
        let undoable: HashSet<_> = self
            .history
            .commands()
            .filter_map(|command| match command {
                // 移动后的墨迹已脱离旧对象，撤销删除须使用移动后的几何。
                AppEdit::DeleteAnnotation { annotation }
                    if annotation.pdf_ref.is_none()
                        && annotation.kind.ink().is_some()
                        && state.styles.contains_key(&annotation.id) =>
                {
                    None
                }
                AppEdit::DeleteAnnotation { annotation } => Some(annotation.id),
                // 已写回的新增回复被撤销后，重做需要恢复原对象及其 /IRT，也包括同批父项。
                AppEdit::AddAnnotation { annotation }
                    if state.linked_ids.contains(&annotation.id) =>
                {
                    Some(annotation.id)
                }
                _ => None,
            })
            .collect();
        let keep = |id: &AnnotationId| !current.contains(id) && undoable.contains(id);
        let mut removed: HashMap<_, _> = state
            .removed
            .iter()
            .filter(|(id, _)| keep(id))
            .map(|(&id, original)| (id, original.clone()))
            .collect();
        let (positions, ids): (Vec<_>, Vec<_>) = state
            .originals
            .iter()
            .filter(|(_, id)| keep(id))
            .map(|(&position, &id)| (position, id))
            .unzip();
        let entries = capture_removed_annotations(bytes, &positions)?;
        for ((id, (page, position)), entry) in ids.into_iter().zip(positions).zip(entries) {
            let body = if let Some(r) = entry.reference() {
                let reference = pdfcore::annotation::PdfObjectRef {
                    num: r.num,
                    gen: r.gen,
                };
                if state.opened_id_by_ref.get(&reference) != Some(&id) {
                    return Err("待删除注释与原对象不一致".into());
                }
                state.opened_pdf_bodies.get(&reference)
            } else {
                state
                    .opened_inline_bodies
                    .get(&(PageIndex::new(page), position))
            }
            .ok_or("缺少待删除注释的原始正文记录")?
            .clone();
            removed.insert(
                id,
                RemovedOriginal {
                    style: state.styles.get(&id).copied(),
                    entry,
                    body,
                    external: state.external_ids.contains(&id),
                    rich_text: state.rich_text.contains(&id),
                    rich_preview: state.rich_previews.get(&id).cloned(),
                },
            );
        }
        Ok(removed)
    }

    /// 恢复条目的顺序与 verify_saved_annotations 一致。删除前后对正文的修改仍须写回。
    pub(super) fn restored_entries(
        &self,
        updates: &mut Vec<crate::export::RefUpdate>,
    ) -> std::result::Result<Vec<RemovedAnnotation>, String> {
        let mut entries = Vec::new();
        for annotation in self.annotations.iter() {
            let Some(original) = self.annotation_pdf.removed.get(&annotation.id) else {
                continue;
            };
            let mut entry = original.entry.clone();
            if annotation.body != original.body {
                self.annotation_protection(annotation.id).check_body()?;
                if let Some(r) = entry.reference() {
                    updates.push(crate::export::RefUpdate {
                        reference: pdfcore::annotation::PdfObjectRef {
                            num: r.num,
                            gen: r.gen,
                        },
                        body: annotation.body.clone(),
                        modified: annotation.modified,
                    });
                } else {
                    entry.set_inline_body(annotation.body.as_deref())?;
                }
            }
            entries.push(entry);
        }
        Ok(entries)
    }
}
