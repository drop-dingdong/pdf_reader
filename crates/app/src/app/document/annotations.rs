//! 将 PDF 中的注释与应用记录及历史快照配对。
use super::*;
use backend_pdfium::{
    pdf_index::PageAnnot,
    readback::{CheckedIndex, ReadAnnotation, Readback},
};
use pdfcore::annotation::{Annotation, AnnotationId};
use std::collections::BTreeMap;

fn by_page(readback: &Readback) -> BTreeMap<u32, Vec<&ReadAnnotation>> {
    let mut pages = BTreeMap::new();
    for item in &readback.annotations {
        pages
            .entry(item.page.get())
            .or_insert_with(Vec::new)
            .push(item);
    }
    pages
}

fn checked_page(index: &CheckedIndex, page: u32) -> Option<&[PageAnnot]> {
    index.as_ref().ok()?.get(page as usize)?.as_deref().ok()
}

fn restore_properties(annotation: &mut Annotation, item: &ReadAnnotation) {
    annotation.extra_ink_strokes = item.ink_strokes.get(1..).unwrap_or_default().to_vec();
    annotation.color = item.color;
    annotation.opacity = item.opacity;
    annotation.body = item.body.clone();
    annotation.author = item.author.clone();
    annotation.created = item.created;
    annotation.modified = item.modified;
}

mod verify;

impl PdfReaderApp {
    fn remember_rich_preview(&mut self, id: AnnotationId, item: &ReadAnnotation) {
        let preview = if let Some(text) = &item.rich_preview {
            RichPreview::Plain(text.clone())
        } else if self.annotation_pdf.rich_text.contains(&id)
            && item.body.as_deref().is_none_or(|s| s.trim().is_empty())
        {
            RichPreview::Unavailable
        } else {
            return;
        };
        self.annotation_pdf.rich_previews.insert(id, preview);
    }

    /// 读回注释的坐标也按 `MediaBox` 给出；PDF 渲染用的是 `MediaBox ∩ CropBox`。
    /// 文本/链接已在后端归一化，注释必须在进入模型前做同样处理，否则会整体偏移。
    pub(in crate::app) fn normalize_readback_geometry(readback: &mut Readback, origins: &[Point]) {
        use pdfcore::annotation::AnnotationKind;
        let shift_rect = |rect: &mut Rect, origin: Point| {
            rect.x -= origin.x;
            rect.y -= origin.y;
        };
        for annotation in &mut readback.annotations {
            let origin = origins
                .get(annotation.page.get() as usize)
                .copied()
                .unwrap_or(Point::ORIGIN);
            match &mut annotation.kind {
                AnnotationKind::Highlight { quads }
                | AnnotationKind::Underline { quads }
                | AnnotationKind::StrikeOut { quads } => {
                    for quad in quads {
                        shift_rect(quad, origin);
                    }
                }
                AnnotationKind::Ink { points, .. } => {
                    for point in points {
                        point.x -= origin.x;
                        point.y -= origin.y;
                    }
                }
                AnnotationKind::Note { rect } => shift_rect(rect, origin),
            }
            for stroke in &mut annotation.ink_strokes {
                for point in stroke {
                    point.x -= origin.x;
                    point.y -= origin.y;
                }
            }
        }
    }

    /// 把 PDF 读回的注释并进内存集合，并把对象号配对好。
    pub(in crate::app) fn merge_readback(
        &mut self,
        readback: &Readback,
        ref_pages: &CheckedIndex,
        external_ids: Vec<AnnotationId>,
    ) -> usize {
        self.annotation_list = None;
        self.annotation_column_content = None;
        let mut external_ids = external_ids.into_iter();
        self.annotation_pdf.originals.clear();
        self.annotation_pdf.rich_text.clear();
        self.annotation_pdf.rich_previews.clear();
        self.annotation_pdf.protections.clear();
        let reply_parents: std::collections::HashSet<_> = ref_pages
            .iter()
            .flatten()
            .filter_map(|page| page.as_ref().ok())
            .flatten()
            .filter_map(|entry| entry.reply_to)
            .collect();
        self.annotation_pdf.external_ids.clear();
        self.annotation_pdf.opened_pdf_refs.clear();
        self.annotation_pdf.opened_pdf_bodies.clear();
        self.annotation_pdf.styles.clear();
        self.annotation_pdf.opened_id_by_ref.clear();
        self.annotation_pdf.inline_refs.clear();
        self.annotation_pdf.opened_inline_bodies.clear();
        self.annotation_pdf.index_error = ref_pages.as_ref().err().cloned();
        self.annotation_pdf.page_index.clear();
        if let Ok(pages) = ref_pages {
            for (p, entries) in pages.iter().enumerate() {
                self.annotation_pdf
                    .page_index
                    .insert(p as u32, entries.is_ok());
                if let Err(error) = entries {
                    eprintln!("[注释] 第 {} 页只读：{error}", p + 1);
                }
            }
        }
        // 先把读回结果和对象号配对；**先导入带标记的注释，再给外部注释分配 id**，
        // 否则外部 id 可能先占用了后面 pd-fr 标记要用的 id，把注释覆盖掉。
        let mut entries: Vec<ReadAnnotationEntry<'_>> = Vec::new();
        for (page, items) in by_page(readback) {
            let page_entries = checked_page(ref_pages, page);
            for (position, item) in items.into_iter().enumerate() {
                // 不完整页仍保留可读内容，但不生成可供写回的引用或内联位置。
                let entry = page_entries.and_then(|entries| entries.get(item.array_index));
                let reference = entry.and_then(|entry| entry.reference).map(|reference| {
                    pdfcore::annotation::PdfObjectRef {
                        num: reference.num,
                        gen: reference.gen,
                    }
                });
                let inline = (reference.is_none() && entry.is_some())
                    .then_some((PageIndex::new(page), position));
                if let Some(inline) = inline {
                    self.annotation_pdf
                        .opened_inline_bodies
                        .insert(inline, item.body.clone());
                }
                if let Some(reference) = reference {
                    self.annotation_pdf.opened_pdf_refs.insert(reference);
                    self.annotation_pdf
                        .opened_pdf_bodies
                        .insert(reference, item.body.clone());
                    if let Some(raw_id) = item.id {
                        self.annotation_pdf
                            .opened_id_by_ref
                            .insert(reference, AnnotationId(raw_id));
                    }
                }
                entries.push((item, reference, inline, position));
            }
        }

        let mut restored = 0;
        let mut seen_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();
        // 第一遍：带 pd-fr 标记的注释（id 固定，先占住 id 空间）
        for (item, reference, inline, position) in &entries {
            let Some(raw_id) = item.id else {
                continue;
            };
            let id = AnnotationId(raw_id);
            let entry = checked_page(ref_pages, item.page.get())
                .and_then(|page| page.get(item.array_index));
            let linked = entry.is_some_and(|a| {
                a.popup.is_some()
                    || a.reply_to.is_some()
                    || a.reference.is_some_and(|r| reply_parents.contains(&r))
            });
            let rich = entry.is_some_and(|a| a.rich_text);
            let protection = entry
                .map(|e| e.protection.with_readback(rich, item.body.as_deref()))
                .unwrap_or_default();
            // 旧版本/异常写入可能给多条注释相同的 `pd-fr:<id>`。保留第一条，
            // 后续条目分配新 id 并强制重建对象，否则 merge 会覆盖/丢注释，
            // 保存时还会触发“期望数/实际数”不一致。
            if seen_ids.contains(&raw_id) {
                let Some(new_id) = self.insert_internal_annotation(item.page, item.kind.clone())
                else {
                    continue;
                };
                if !protection.can_rebuild() {
                    self.annotation_pdf.protections.insert(new_id, protection);
                }
                if linked {
                    self.annotation_pdf.linked_ids.insert(new_id);
                }
                if rich {
                    self.annotation_pdf.rich_text.insert(new_id);
                }
                self.remember_rich_preview(new_id, item);
                if let Some(annotation) = self.annotations.get_mut(new_id) {
                    restore_properties(annotation, item);
                    // 旧对象仍带重复的 /NM；保存时要走“重建对象”路径。
                    annotation.pdf_ref = None;
                }
                if let Some(reference) = reference {
                    self.annotation_pdf
                        .opened_id_by_ref
                        .insert(*reference, new_id);
                }
                self.annotation_pdf.repair_needed = true;
                restored += 1;
                seen_ids.insert(new_id.get());
                continue;
            }
            if rich {
                self.annotation_pdf.rich_text.insert(id);
            }
            if linked {
                self.annotation_pdf.linked_ids.insert(id);
            }
            if !protection.can_rebuild() {
                self.annotation_pdf.protections.insert(id, protection);
            }
            self.remember_rich_preview(id, item);
            // 删除保存后撤销也必须保留自有注释原件，不能丢失扩展字段。
            if entry.is_some() {
                self.annotation_pdf
                    .originals
                    .insert((item.page.get(), *position), id);
            }
            if let Some(location) = inline {
                self.annotation_pdf.inline_refs.insert(id, *location);
            }
            if let Some(existing) = self.annotations.get_mut(id) {
                existing.pdf_ref = *reference;
            } else {
                let Some(mut annotation) = Annotation::new(item.page, item.kind.clone()) else {
                    continue;
                };
                annotation.id = id;
                restore_properties(&mut annotation, item);
                annotation.pdf_ref = *reference;
                self.annotations.insert(annotation);
                restored += 1;
            }
            if entry.is_some_and(|e| e.editable_style && e.marker == Some(raw_id))
                && protection.can_rebuild()
                && item.ink_strokes.len() <= 1
            {
                if let Some(annotation) = self.annotations.get(id) {
                    self.annotation_pdf
                        .styles
                        .insert(id, state::SavedStyle::of(annotation));
                }
            }
            seen_ids.insert(raw_id);
        }
        if self.annotation_pdf.repair_needed {
            // 先修复重复编号，再以重开后的真实引用为准。
            self.annotation_pdf.styles.clear();
        }
        // 第二遍：无标记的外部注释
        for (item, reference, inline, position) in &entries {
            if item.id.is_some() {
                continue;
            }
            let id = if let Some(id) = external_ids.next() {
                id
            } else {
                let Some(id) = self.annotations.add(item.page, item.kind.clone()) else {
                    continue;
                };
                id
            };
            if self.annotations.get(id).is_none() {
                let Some(mut annotation) = Annotation::new(item.page, item.kind.clone()) else {
                    continue;
                };
                annotation.id = id;
                self.annotations.insert(annotation);
            }
            if let Some(annotation) = self.annotations.get_mut(id) {
                restore_properties(annotation, item);
                annotation.pdf_ref = *reference;
            }
            if let Some(reference) = reference {
                self.annotation_pdf.opened_id_by_ref.insert(*reference, id);
            }
            if let Some(position) = inline {
                self.annotation_pdf.inline_refs.insert(id, *position);
            }
            self.annotation_pdf
                .originals
                .insert((item.page.get(), *position), id);
            if let Some(entry) =
                checked_page(ref_pages, item.page.get()).and_then(|page| page.get(item.array_index))
            {
                if entry.rich_text {
                    self.annotation_pdf.rich_text.insert(id);
                }
                let protection = entry
                    .protection
                    .with_readback(entry.rich_text, item.body.as_deref());
                if !protection.can_rebuild() {
                    self.annotation_pdf.protections.insert(id, protection);
                }
            }
            self.remember_rich_preview(id, item);
            self.annotation_pdf.external_ids.insert(id);
        }
        self.threads.bind(ref_pages, &self.annotations);
        restored
    }

    /// 写回重开后，把撤销栈里注释快照的 `pdf_ref` 重新绑到新 PDF 对象号。
    pub(in crate::app) fn reconcile_history_refs(&mut self) {
        let refs: std::collections::HashMap<AnnotationId, pdfcore::annotation::PdfObjectRef> = self
            .annotation_pdf
            .opened_id_by_ref
            .iter()
            .map(|(reference, id)| (*id, *reference))
            .collect();
        for command in self.history.commands_mut() {
            match command {
                AppEdit::AddAnnotation { annotation }
                | AppEdit::DeleteAnnotation { annotation } => {
                    // 写回重开后 id → 新对象号；不在文件里的（例如刚删掉的）清空，
                    // 撤销恢复时才会按"新注释"重建，而不是拿着过期对象号什么都不写。
                    annotation.pdf_ref = refs.get(&annotation.id).copied();
                }
                // 样式历史只恢复样式值，保留当前几何、正文和对象号。
                AppEdit::RestyleAnnotation { .. } => {}
                AppEdit::MoveAnnotation { before, after } => {
                    // 移动写回时旧对象已删、对象号会变；两个快照都按"重建"处理，
                    // 撤销/重做才不会带着过期 ref 变成"什么都没写"（移动的墨迹会消失）。
                    before.pdf_ref = None;
                    after.pdf_ref = None;
                }
                _ => {}
            }
        }
    }
}
