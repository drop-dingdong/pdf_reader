//! 从当前会话提取注释和自定义数据，供保存提示和实际写回使用。
use super::*;
use crate::persist;
use pdfcore::annotation::{Annotation, AnnotationId};

impl PdfReaderApp {
    pub(super) fn annotation_change_summary(&self) -> String {
        let (updates, deletes) = self.pdf_ref_changes();
        let (inline_updates, inline_deletes) = self.inline_changes();
        format!(
            "注释：新增 {}、更新 {}、删除 {} 条",
            self.new_pdf_annotations().count()
                + self
                    .annotations
                    .iter()
                    .filter(|a| self.annotation_pdf.removed.contains_key(&a.id))
                    .count(),
            Self::update_count(&updates, &self.style_changes()) + inline_updates.len(),
            deletes.len() + inline_deletes.len()
        )
    }

    pub(super) fn needs_new_pdf_object(&self, annotation: &Annotation) -> bool {
        // 未配对的只读原件也没有 pdf_ref，不能按新增注释导出。
        self.annotation_page_writable(annotation.page)
            && !self.annotation_pdf.external_ids.contains(&annotation.id)
            && !self.annotation_pdf.removed.contains_key(&annotation.id)
            && !self.annotation_pdf.inline_refs.contains_key(&annotation.id)
            && annotation.pdf_ref.is_none()
    }

    fn new_pdf_annotations(&self) -> impl Iterator<Item = &Annotation> {
        self.annotations
            .iter()
            .filter(|a| self.needs_new_pdf_object(a))
    }

    pub(super) fn export_items(
        &self,
    ) -> std::result::Result<Vec<crate::export::ExportItem>, String> {
        // 新建任务只表达单笔。异常的重复标记等情况也不能把多笔原件截成首笔。
        if self
            .new_pdf_annotations()
            .any(|a| !a.extra_ink_strokes.is_empty())
        {
            return Err("无法无损重建多段墨迹，已停止保存".into());
        }
        if self
            .new_pdf_annotations()
            .any(|a| !self.annotation_protection(a.id).can_rebuild())
        {
            return Err("无法重建受保护的注释，已停止保存".into());
        }
        if self.new_pdf_annotations().any(|a| {
            self.annotation_pdf.linked_ids.contains(&a.id)
                || self.annotation_pdf.rich_text.contains(&a.id)
        }) {
            return Err("无法无损重建带关联或富文本的注释，已停止保存".into());
        }
        self.new_pdf_annotations()
            .map(|annotation| {
                let reply_to = self
                    .threads
                    .parent(annotation.id)
                    .map(|parent| {
                        if self.threads.node(annotation.id).and_then(|n| n.parent) != Some(parent) {
                            return Err("回复的上级缺失或跨页，已中止保存");
                        }
                        self.reply_target(parent)
                    })
                    .transpose()?;
                Ok(crate::export::ExportItem {
                    reply_to,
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
            })
            .collect()
    }

    /// 自定义数据保存点包含几何和引用身份，不能只比较标题与尺寸。
    pub(super) fn data_fingerprint(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for preview in self.custom_previews.values() {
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

    pub(super) fn update_count(
        updates: &[crate::export::RefUpdate],
        styles: &[backend_pdfium::pdf_patch::StyleUpdate],
    ) -> usize {
        updates
            .iter()
            .map(|u| (u.reference.num, u.reference.gen))
            .chain(styles.iter().map(|s| (s.reference.num, s.reference.gen)))
            .collect::<std::collections::HashSet<_>>()
            .len()
    }

    pub(super) fn style_update(
        &self,
        a: &Annotation,
    ) -> Option<backend_pdfium::pdf_patch::StyleUpdate> {
        let state = &self.annotation_pdf;
        let (reference, old) = if let Some(r) = a.pdf_ref {
            (
                backend_pdfium::pdf_index::PdfObjectRef {
                    num: r.num,
                    gen: r.gen,
                },
                *state.styles.get(&a.id)?,
            )
        } else {
            let original = state.removed.get(&a.id)?;
            (original.entry.reference()?, original.style?)
        };
        let now = state::SavedStyle::of(a);
        // 页内相对位移等于 PDF 原始坐标位移，不能再加一次页面原点。
        let ink_delta = now
            .ink_anchor
            .zip(old.ink_anchor)
            .map(|(to, from)| [(to.x - from.x), (to.y - from.y)].map(|v| (v * 100.).round() as i32))
            .filter(|d| *d != [0, 0]);
        (now.color != old.color
            || now.opacity != old.opacity
            || now.width != old.width
            || ink_delta.is_some())
        .then(|| backend_pdfium::pdf_patch::StyleUpdate {
            ink_delta,
            reference,
            id: a.id.get(),
            page: a.page.get(),
            color: (now.color != old.color).then_some(now.color),
            opacity: (now.opacity != old.opacity).then_some(now.opacity),
            width: now.width.filter(|_| now.width != old.width),
            modified: a.modified.unwrap_or_else(unix_now),
        })
    }

    pub(super) fn style_changes(&self) -> Vec<backend_pdfium::pdf_patch::StyleUpdate> {
        self.annotations
            .iter()
            .filter_map(|a| self.style_update(a))
            .collect()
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
                    // 已配对注释按 id 判断：撤销/重做后的快照可能暂时没有 pdf_ref，
                    // 但它仍在当前集合里，不能当“已删除”。
                    Some(id) => match self.annotations.get(*id) {
                        // 修复重复标识时可能重建对象。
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
            .values()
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
