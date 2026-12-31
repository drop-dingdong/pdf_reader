//! 新回复只创建独立的文字注释。父项和已有的正文、外观、富文本均不改写。
use super::*;
use crate::app::annotate::Restriction;
use backend_pdfium::pdf_patch::ReplyTarget;
use pdfcore::annotation::Annotation;

impl PdfReaderApp {
    pub(in crate::app) fn reply_target(
        &self,
        id: AnnotationId,
    ) -> std::result::Result<ReplyTarget, &'static str> {
        self.checked_reply_target(id).map_err(|r| r.detail)
    }

    fn checked_reply_target(
        &self,
        id: AnnotationId,
    ) -> std::result::Result<ReplyTarget, Restriction> {
        let parent = self
            .annotations
            .get(id)
            .ok_or(Restriction::new("上级缺失", "回复的上级已不存在"))?;
        if let Some(reason) = self.annotation_pdf.write_restriction() {
            return Err(Restriction::new("只读", reason));
        }
        if !self.annotation_page_writable(parent.page) {
            return Err(Restriction::new("只读", "该页注释只读"));
        }
        if self.annotation_pdf.repair_needed {
            return Err(Restriction::new(
                "标识待修复",
                "请先保存并核验重复的注释标识",
            ));
        }
        self.annotation_protection(id)
            .check_reply()
            .map_err(|why| Restriction::new("只读或锁定", why))?;
        if self.threads.blocked.contains(&id)
            || self.threads.blocked.contains(&self.threads.root(id))
            || (self.threads.parent(id).is_some() && self.threads.node(id).is_none())
        {
            return Err(Restriction::new(
                "关联受限",
                "分组、跨页或无法核验的关系暂不支持回复",
            ));
        }
        if let Some(r) = parent.pdf_ref {
            return Ok(ReplyTarget::Existing(
                backend_pdfium::pdf_index::PdfObjectRef {
                    num: r.num,
                    gen: r.gen,
                },
            ));
        }
        if let Some(r) = self
            .annotation_pdf
            .removed
            .get(&id)
            .and_then(|r| r.entry.reference())
        {
            return Ok(ReplyTarget::Existing(r));
        }
        if self.needs_new_pdf_object(parent) {
            return Ok(ReplyTarget::New(id.get()));
        }
        Err(Restriction::new(
            "内联注释",
            "内联注释没有可引用的独立 PDF 对象",
        ))
    }

    pub(in crate::app) fn reply_restriction(&self, id: AnnotationId) -> Option<Restriction> {
        if self.editing_body.is_some() {
            Some(Restriction::new("编辑中", "请先结束当前编辑"))
        } else {
            self.checked_reply_target(id).err()
        }
    }

    pub(in crate::app) fn reply_disabled(&self, id: AnnotationId) -> Option<&'static str> {
        self.reply_restriction(id).map(|r| r.detail)
    }

    pub(in crate::app) fn commit_reply(
        &mut self,
        parent: AnnotationId,
        text: &str,
    ) -> std::result::Result<AnnotationId, String> {
        if text.trim().is_empty() {
            return Err("请输入回复正文".into());
        }
        self.reply_target(parent)?;
        let a = self.annotations.get(parent).ok_or("回复目标已不存在")?;
        let page = a.page;
        let bounds = a.bounds().ok_or("无法定位回复目标")?;
        // 靠近直接父项，避免分支越深便签就越偏离原标记。
        let mut rect = Rect::new(bounds.x, bounds.y, NOTE_ICON_SIZE, NOTE_ICON_SIZE);
        if let Some(g) = self.session.as_ref().and_then(|s| s.page_geometry(page)) {
            rect.x = rect.x.clamp(0., (g.size.width - rect.width).max(0.));
            rect.y = rect.y.clamp(0., (g.size.height - rect.height).max(0.));
        }
        let mut annotation =
            Annotation::new(page, AnnotationKind::Note { rect }).ok_or("回复位置无效")?;
        let id = AnnotationId(self.next_internal_annotation_id());
        if id.get() >= 1 << 53 {
            return Err("无法分配安全的回复标识，已保留草稿".into());
        }
        annotation.id = id;
        annotation.body = Some(text.to_owned());
        annotation.author = backend_pdfium::pdf_patch::pdf_author();
        let now = unix_now();
        annotation.created = Some(now);
        annotation.modified = Some(now);
        self.threads.parents.insert(id, parent);
        if !self.apply_edit(AppEdit::AddAnnotation { annotation }, true) {
            self.threads.parents.remove(&id);
            return Err(self.message.clone());
        }
        self.open_annotation_note(id, self.next_float_position());
        Ok(id)
    }
}
