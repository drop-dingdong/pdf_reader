//! 将 PDF 中的注释与应用记录及历史快照配对。
use super::*;
use pdfcore::annotation::{Annotation, AnnotationId};

impl PdfReaderApp {
    /// 读回注释的坐标也按 `MediaBox` 给出；PDF 渲染用的是 `MediaBox ∩ CropBox`。
    /// 文本/链接已在后端归一化，注释必须在进入模型前做同样处理，否则会整体偏移。
    pub(in crate::app) fn normalize_readback_geometry(
        readback: &mut backend_pdfium::readback::Readback,
        origins: &[Point],
    ) {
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
        readback: &backend_pdfium::readback::Readback,
        ref_pages: &[Vec<backend_pdfium::pdf_index::PageAnnot>],
    ) -> usize {
        self.annotation_pdf.external_ids.clear();
        self.annotation_pdf.opened_pdf_refs.clear();
        self.annotation_pdf.opened_pdf_bodies.clear();
        self.annotation_pdf.opened_id_by_ref.clear();
        self.annotation_pdf.inline_refs.clear();
        self.annotation_pdf.opened_inline_bodies.clear();
        self.annotation_pdf.index_unavailable = false;
        self.annotation_pdf.page_index.clear();
        // 先默认每页索引可用；下面发现 readback/ref 数不匹配时再降级。
        for page in 0..ref_pages.len() {
            self.annotation_pdf.page_index.insert(page as u32, true);
        }
        let mut by_page: std::collections::BTreeMap<
            u32,
            Vec<&backend_pdfium::readback::ReadAnnotation>,
        > = std::collections::BTreeMap::new();
        for item in &readback.annotations {
            by_page.entry(item.page.get()).or_default().push(item);
        }

        // 先把读回结果和对象号配对；**先导入带标记的注释，再给外部注释分配 id**，
        // 否则外部 id 可能先占用了后面 pd-fr 标记要用的 id，把注释覆盖掉。
        let mut entries: Vec<ReadAnnotationEntry<'_>> = Vec::new();
        for (page, items) in by_page {
            let page_entries: Vec<&backend_pdfium::pdf_index::PageAnnot> = ref_pages
                .get(page as usize)
                .map(|entries| {
                    entries
                        .iter()
                        .filter(|entry| {
                            !entry.hidden && matches!(entry.subtype, Some(1 | 9 | 10 | 12 | 15))
                        })
                        .collect()
                })
                .unwrap_or_default();
            let refs_ok = page_entries.len() == items.len();
            self.annotation_pdf.page_index.insert(page, refs_ok);
            for (position, item) in items.into_iter().enumerate() {
                // refs_ok=false 时 reference=None，但仍保留 item 进入 entries。
                let entry = refs_ok.then(|| page_entries.get(position)).flatten();
                let reference = entry.and_then(|entry| entry.reference).map(|reference| {
                    pdfcore::annotation::PdfObjectRef {
                        num: reference.num,
                        gen: reference.gen,
                    }
                });
                let inline = (refs_ok && reference.is_none() && entry.is_some())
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
                entries.push((item, reference, inline));
            }
        }

        self.annotation_pdf.index_unavailable =
            ref_pages.is_empty() && !readback.annotations.is_empty();
        let mut restored = 0;
        let mut seen_ids: std::collections::HashSet<u64> = std::collections::HashSet::new();
        // 第一遍：带 pd-fr 标记的注释（id 固定，先占住 id 空间）
        for (item, reference, _) in &entries {
            let Some(raw_id) = item.id else {
                continue;
            };
            let id = AnnotationId(raw_id);
            // 旧版本/异常写入可能给多条注释相同的 `pd-fr:<id>`。保留第一条，
            // 后续条目分配新 id 并强制重建对象，否则 merge 会覆盖/丢注释，
            // 保存时还会触发“期望数/实际数”不一致。
            if seen_ids.contains(&raw_id) {
                let Some(new_id) = self.insert_internal_annotation(item.page, item.kind.clone())
                else {
                    continue;
                };
                if let Some(annotation) = self.annotations.get_mut(new_id) {
                    annotation.color = item.color;
                    annotation.opacity = item.opacity;
                    annotation.body = item.body.clone();
                    annotation.author = item.author.clone();
                    annotation.created = item.created;
                    annotation.modified = item.modified;
                    // 旧对象仍带重复的 /NM；保存时要走“重建对象”路径。
                    annotation.pdf_ref = None;
                }
                if let Some(reference) = reference {
                    self.annotation_pdf
                        .opened_id_by_ref
                        .insert(*reference, new_id);
                    self.annotation_pdf.pdf_ref_ids.insert(*reference, new_id);
                }
                self.annotation_pdf.repair_needed = true;
                restored += 1;
                seen_ids.insert(new_id.get());
                continue;
            }
            if let Some(existing) = self.annotations.get_mut(id) {
                existing.pdf_ref = *reference;
            } else {
                let Some(mut annotation) = Annotation::new(item.page, item.kind.clone()) else {
                    continue;
                };
                annotation.id = id;
                annotation.color = item.color;
                annotation.opacity = item.opacity;
                annotation.body = item.body.clone();
                annotation.author = item.author.clone();
                annotation.created = item.created;
                annotation.modified = item.modified;
                annotation.pdf_ref = *reference;
                self.annotations.insert(annotation);
                restored += 1;
            }
            seen_ids.insert(raw_id);
        }
        // 第二遍：无标记的外部注释
        for (item, reference, inline) in &entries {
            if item.id.is_some() {
                continue;
            }
            let reused = reference
                .and_then(|reference| self.annotation_pdf.pdf_ref_ids.get(&reference).copied())
                .filter(|id| self.annotations.get(*id).is_none());
            let id = if let Some(id) = reused {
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
                annotation.color = item.color;
                annotation.opacity = item.opacity;
                annotation.body = item.body.clone();
                annotation.author = item.author.clone();
                annotation.created = item.created;
                annotation.modified = item.modified;
                annotation.pdf_ref = *reference;
            }
            if let Some(reference) = reference {
                self.annotation_pdf.pdf_ref_ids.insert(*reference, id);
            }
            if let Some(position) = inline {
                self.annotation_pdf.inline_refs.insert(id, *position);
            }
            self.annotation_pdf.external_ids.insert(id);
        }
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
                AppEdit::RestyleAnnotation { before, after }
                | AppEdit::MoveAnnotation { before, after } => {
                    // 样式/几何编辑写回时旧对象已删、对象号会变；两个快照都按"重建"处理，
                    // 撤销/重做才不会带着过期 ref 变成"什么都没写"（移动的墨迹会消失）。
                    before.pdf_ref = None;
                    after.pdf_ref = None;
                }
                _ => {}
            }
        }
    }
}
