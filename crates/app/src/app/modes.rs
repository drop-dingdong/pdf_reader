//! 将自定义预览和便签的选点转换为输入草稿。

use super::*;

use pdfcore::annotation::AnnotationKind;

impl PdfReaderApp {
    /// 选点模式独占点击。点击页外时保留模式，等待在页面内重试。
    pub(super) fn finish_point_selection(&mut self, session: &DocumentSession, content: Point) {
        let Some((page, point)) = self.page_at_content(session, content) else {
            self.message = "请点击页面内部".into();
            return;
        };
        if let Some(kind) = self.interaction.pin() {
            self.custom_dialog = Some(CustomDialog {
                kind,
                page,
                point,
                title: String::new(),
                content: String::new(),
            });
        } else if self.interaction.note() {
            if !self.annotation_page_writable(page) {
                self.message = format!(
                    "第 {} 页注释只读，请在可编辑的页面添加便签",
                    page.display_number()
                );
                return;
            }
            let half = NOTE_ICON_SIZE * 0.5;
            self.note_dialog = Some(NoteDraft {
                page,
                rect: Rect::new(
                    point.x - half,
                    point.y - half,
                    NOTE_ICON_SIZE,
                    NOTE_ICON_SIZE,
                ),
                text: String::new(),
            });
        }
        self.interaction.resume_reading();
    }

    /// 新建一条便签（正文可空）。返回是否成功；整个创建是**一条**撤销记录。
    pub(super) fn add_note_annotation(&mut self, page: PageIndex, rect: Rect, text: &str) -> bool {
        let body = text.trim().to_string();
        let Some(id) = self.insert_internal_annotation(page, AnnotationKind::Note { rect }) else {
            return false;
        };
        if let Some(annotation) = self.annotations.get_mut(id) {
            annotation.body = (!body.is_empty()).then_some(body);
            annotation.author = backend_pdfium::pdf_patch::pdf_author();
            let now = unix_now();
            annotation.created = Some(now);
            annotation.modified = Some(now);
        }
        let Some(annotation) = self.annotations.get(id).cloned() else {
            self.annotations.remove(id);
            return false;
        };
        self.annotations.remove(id);
        self.apply_edit(AppEdit::AddAnnotation { annotation }, true)
    }
}
