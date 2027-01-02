//! 只对归一化后的候选文档执行。失败时由保存事务回滚，当前会话不变。
use super::*;

// 自有注释可能经过任务和 PDF 两次小数舍入。只对数值留容差，逐段保留原顺序。
fn same_geometry(
    old: &pdfcore::annotation::AnnotationKind,
    new: &pdfcore::annotation::AnnotationKind,
) -> bool {
    use pdfcore::annotation::AnnotationKind::*;
    let near = |x: f32, y: f32| (x - y).abs() <= 0.02;
    let rect = |a: &Rect, b: &Rect| {
        near(a.x, b.x) && near(a.y, b.y) && near(a.width, b.width) && near(a.height, b.height)
    };
    match (old, new) {
        (Note { rect: a }, Note { rect: b }) => rect(a, b),
        (
            Ink {
                points: a,
                width: x,
            },
            Ink {
                points: b,
                width: y,
            },
        ) => {
            near(*x, *y)
                && a.len() == b.len()
                && a.iter()
                    .zip(b)
                    .all(|(p, q)| near(p.x, q.x) && near(p.y, q.y))
        }
        (Highlight { quads: a }, Highlight { quads: b })
        | (Underline { quads: a }, Underline { quads: b })
        | (StrikeOut { quads: a }, StrikeOut { quads: b }) => {
            a.len() == b.len() && a.iter().zip(b).all(|(x, y)| rect(x, y))
        }
        _ => false,
    }
}

// 只保留核对所需的原件和编辑意图。后台不借用窗口、编辑历史或线程树。
struct Expected {
    old: Annotation,
    new_object: bool,
    require_modified: bool,
    writable: bool,
    original_ref: Option<(u32, u16)>,
    parent: Option<AnnotationId>,
}

impl Expected {
    fn modified_matches(&self, item: &ReadAnnotation) -> bool {
        !self.require_modified || self.old.modified == item.modified
    }
}

pub(in crate::app) struct SaveIdentity {
    pages: Vec<u32>,
    annotations: Vec<Expected>,
    external: std::collections::HashSet<AnnotationId>,
    order: Vec<AnnotationId>,
}

impl PdfReaderApp {
    pub(in crate::app) fn save_identity(&self) -> SaveIdentity {
        let state = &self.annotation_pdf;
        let pages = state
            .page_index
            .iter()
            .filter_map(|(&page, &complete)| complete.then_some(page))
            .collect();
        let order = state
            .originals
            .values()
            .copied()
            .chain(
                self.annotations
                    .iter()
                    .filter(|a| state.removed.get(&a.id).is_some_and(|r| r.external))
                    .map(|a| a.id),
            )
            .collect();
        let annotations = self
            .annotations
            .iter()
            .map(|old| {
                let updated = self.style_update(old).is_some()
                    || old
                        .pdf_ref
                        .and_then(|r| state.opened_pdf_bodies.get(&r))
                        .is_some_and(|body| body != &old.body)
                    || state.removed.get(&old.id).is_some_and(|entry| {
                        entry.entry.reference().is_some() && entry.body != old.body
                    });

                let new_object = self.needs_new_pdf_object(old);
                Expected {
                    old: old.clone(),
                    new_object,
                    require_modified: old.modified.is_some() && (updated || new_object),
                    writable: self.annotation_page_writable(old.page),
                    original_ref: state
                        .removed
                        .get(&old.id)
                        .and_then(|r| r.entry.reference())
                        .map(|r| (r.num, r.gen))
                        .or_else(|| old.pdf_ref.map(|r| (r.num, r.gen))),
                    parent: self.threads.node(old.id).and_then(|n| n.parent),
                }
            })
            .collect();
        SaveIdentity {
            pages,
            annotations,
            external: state.external_ids.clone(),
            order,
        }
    }

    #[cfg(test)]
    pub(in crate::app::document) fn verify_saved_annotations(
        &self,
        document: &PreparedDocument,
    ) -> Result<Vec<AnnotationId>> {
        self.save_identity().verify(document)
    }
}

impl SaveIdentity {
    /// 增量写回保持幸存外部注释的相对次序，撤销恢复的原件追加在页尾。
    /// 位置只负责配对。替换当前会话之前逐项核对，失败交由保存事务回滚。
    pub(in crate::app::document) fn verify(
        &self,
        document: &PreparedDocument,
    ) -> Result<Vec<AnnotationId>> {
        // 空页也必须检查。写回不能让原本可靠的页面悄悄退化为只读。
        for &page in &self.pages {
            if checked_page(&document.ref_pages, page).is_none() {
                return Err(CoreError::CorruptDocument(format!(
                    "保存后第 {} 页注释索引无法核对，已中止提交",
                    page + 1
                )));
            }
        }
        let mut current: std::collections::HashMap<_, _> =
            self.annotations.iter().map(|a| (a.old.id, a)).collect();
        if current.len() != document.readback.annotations.len() {
            return Err(CoreError::CorruptDocument(
                "保存前后的注释数量或标识不一致，已中止提交".into(),
            ));
        }
        // 归一化页面原点后再核对几何。逐条移除已核对的标识，也能发现重复 /NM。
        for item in &document.readback.annotations {
            let Some(id) = item.id.map(AnnotationId) else {
                continue;
            };
            let mismatch = || {
                CoreError::CorruptDocument(format!(
                    "保存后注释 #{} 的标识、页码或正文不一致，已中止提交",
                    id.get()
                ))
            };
            let entry = current.remove(&id).ok_or_else(mismatch)?;
            let old = &entry.old;
            if self.external.contains(&id)
                || old.page != item.page
                || old.body.as_deref().filter(|s| !s.is_empty()) != item.body.as_deref()
            {
                return Err(mismatch());
            }
            if let Some(r) = old.pdf_ref {
                let actual = checked_page(&document.ref_pages, item.page.get())
                    .and_then(|entries| entries.get(item.array_index))
                    .and_then(|a| a.reference);
                if actual.map(|v| (v.num, v.gen)) != Some((r.num, r.gen)) {
                    return Err(mismatch());
                }
            }
            if !same_geometry(&old.kind, &item.kind)
                || old.extra_ink_strokes.as_slice() != item.ink_strokes.get(1..).unwrap_or_default()
                || old.color != item.color
                || (old.opacity - item.opacity).abs() > 0.00051
                || (old.author.is_some() && old.author != item.author)
                || (old.created.is_some() && old.created != item.created)
                || !entry.modified_matches(item)
            {
                return Err(CoreError::CorruptDocument(format!(
                    "保存后注释 #{} 的几何、样式、作者或时间不一致，已中止提交",
                    id.get()
                )));
            }
        }
        if current.keys().any(|id| !self.external.contains(id)) {
            return Err(CoreError::CorruptDocument(
                "保存后缺少原有注释标识，已中止提交".into(),
            ));
        }
        let mut expected: Vec<_> = self
            .order
            .iter()
            .filter_map(|id| current.get(id).copied())
            .collect();
        expected.sort_by_key(|a| a.old.page.get());
        let mut expected = expected.into_iter();
        let mut ids = Vec::new();
        let mismatch = || {
            CoreError::CorruptDocument(
                "外部注释位置、对象、几何、样式、作者、时间或正文不一致，已中止提交".into(),
            )
        };
        for (page, items) in by_page(&document.readback) {
            let refs = checked_page(&document.ref_pages, page);
            for item in items {
                if item.id.is_some() {
                    continue;
                }
                let entry = expected.next().ok_or_else(mismatch)?;
                let old = &entry.old;
                if old.page != item.page
                    || old.kind != item.kind
                    || old.color != item.color
                    || old.opacity != item.opacity
                    || old.author != item.author
                    || old.created != item.created
                    || !entry.modified_matches(item)
                    || old.body != item.body
                    || old.extra_ink_strokes.as_slice()
                        != item.ink_strokes.get(1..).unwrap_or_default()
                {
                    return Err(mismatch());
                }
                if entry.writable {
                    let reference = refs
                        .and_then(|r| r.get(item.array_index))
                        .ok_or_else(mismatch)?
                        .reference;
                    if reference.map(|r| (r.num, r.gen)) != entry.original_ref {
                        return Err(mismatch());
                    }
                }
                ids.push(old.id);
            }
        }
        if expected.next().is_some() {
            return Err(mismatch());
        }
        // 外部父项可能没有 /NM，同批新增父项在保存前也没有对象号。
        // 使用上面已核对的身份表，在候选文件中逐条验证直接引用（含 generation）。
        let mut external = ids.iter().copied();
        let mut entries = std::collections::HashMap::new();
        for (page, items) in by_page(&document.readback) {
            for item in items {
                let id = item
                    .id
                    .map(AnnotationId)
                    .or_else(|| external.next())
                    .ok_or_else(mismatch)?;
                if let Some(e) =
                    checked_page(&document.ref_pages, page).and_then(|p| p.get(item.array_index))
                {
                    entries.insert(id, e);
                }
            }
        }
        for entry in &self.annotations {
            let a = &entry.old;
            if let Some(parent) = entry.parent {
                let target = entries.get(&parent).and_then(|e| e.reference);
                if target.is_none()
                    || !entries
                        .get(&a.id)
                        .is_some_and(|e| e.ordinary_reply && e.reply_to == target)
                {
                    return Err(CoreError::CorruptDocument(format!(
                        "保存后注释 #{} 的回复关系不一致，已中止提交",
                        a.id.get()
                    )));
                }
            } else if entry.new_object && entries.get(&a.id).is_some_and(|e| e.reply_to.is_some()) {
                return Err(CoreError::CorruptDocument(
                    "新注释出现未经请求的回复关系".into(),
                ));
            }
        }
        Ok(ids)
    }
}
