//! 跨保存的删除撤销。只在同一增量 PDF 会话内复用原始条目。
use super::*;
use backend_pdfium::pdf_patch::{capture_removed_annotations, RemovedAnnotation};
use state::RemovedOriginal;
use std::collections::{HashMap, HashSet};

pub(super) struct RemovedSnapshot {
    removed: HashMap<AnnotationId, RemovedOriginal>,
    positions: Vec<(u32, usize)>,
    pending: Vec<(AnnotationId, RemovedMetadata)>,
}

struct RemovedMetadata {
    reference: Option<pdfcore::annotation::PdfObjectRef>,
    body: Option<Option<String>>,
    style: Option<state::SavedStyle>,
    external: bool,
    rich_text: bool,
    rich_preview: Option<RichPreview>,
}

impl RemovedSnapshot {
    pub(super) fn capture(
        self,
        bytes: &[u8],
    ) -> std::result::Result<HashMap<AnnotationId, RemovedOriginal>, String> {
        let mut removed = self.removed;
        let entries = capture_removed_annotations(bytes, &self.positions)?;
        for ((id, meta), entry) in self.pending.into_iter().zip(entries) {
            if entry.reference().map(|r| (r.num, r.gen)) != meta.reference.map(|r| (r.num, r.gen)) {
                return Err("待删除注释与原对象不一致".into());
            }
            removed.insert(
                id,
                RemovedOriginal {
                    style: meta.style,
                    entry,
                    body: meta.body.ok_or("缺少待删除注释的原始正文记录")?,
                    external: meta.external,
                    rich_text: meta.rich_text,
                    rich_preview: meta.rich_preview,
                },
            );
        }
        Ok(removed)
    }
}

impl PdfReaderApp {
    pub(super) fn removed_snapshot(&self) -> RemovedSnapshot {
        let state = &self.annotation_pdf;
        let current: HashSet<_> = self.annotations.iter().map(|a| a.id).collect();
        let undoable: HashSet<_> = self
            .history
            .commands()
            .filter_map(|command| match command {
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
        let removed: HashMap<_, _> = state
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

        let references: HashMap<_, _> = state
            .opened_id_by_ref
            .iter()
            .filter(|(_, id)| keep(id))
            .map(|(&r, &id)| (id, r))
            .collect();
        let pending = ids
            .into_iter()
            .zip(&positions)
            .map(|(id, &(page, position))| {
                let reference = references.get(&id).copied();
                let body = match reference {
                    Some(r) => state.opened_pdf_bodies.get(&r),
                    None => state
                        .opened_inline_bodies
                        .get(&(PageIndex::new(page), position)),
                }
                .cloned();
                (
                    id,
                    RemovedMetadata {
                        reference,
                        body,
                        style: state.styles.get(&id).copied(),
                        external: state.external_ids.contains(&id),
                        rich_text: state.rich_text.contains(&id),
                        rich_preview: state.rich_previews.get(&id).cloned(),
                    },
                )
            })
            .collect();
        RemovedSnapshot {
            removed,
            positions,
            pending,
        }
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
