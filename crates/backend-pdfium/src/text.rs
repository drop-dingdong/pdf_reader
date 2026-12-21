//! 文本层适配：字符级提取与搜索。
//!
//! ## 关于不变量
//! pdfcore 要求 `PageText::text.chars().count() == PageText::chars.len()`。
//! PDFium 的 `PdfPageTextChar::unicode_char()` 对无法映射到单个 `char` 的字符返回 `None`，
//! 这里用 `U+FFFD` 占位以保证"一一对应"—— 宁可替换字符，也不能让选区整体错位。
//!
//! 全文匹配与字符范围映射由 [`pdfcore::text::SearchQuery::search_pages`] 统一处理。

use std::sync::Arc;

use pdfcore::prelude::*;

use crate::document::{to_rect, SharedDocument};
use crate::error::to_core_error;

/// [`TextLayer`] 的 PDFium 实现。
pub struct PdfiumTextLayer(pub(crate) Arc<SharedDocument>);

impl TextLayer for PdfiumTextLayer {
    fn page_text(&self, page: PageIndex) -> Result<Arc<PageText>> {
        let pdf_page = self.0.page(page)?;
        let text = pdf_page.text().map_err(to_core_error)?;

        let mut buffer = String::new();
        let mut chars = Vec::with_capacity(text.len().max(0) as usize);
        // 渲染盒原点：文本坐标按 MediaBox 给出，而渲染按 MediaBox ∩ CropBox。
        // 原点不为 0 的 PDF 上必须减去它，否则选取/搜索高亮会相对渲染图整体偏移。
        let origin = self
            .0
            .geometries
            .get(page.get() as usize)
            .map(|geometry| geometry.origin)
            .unwrap_or(Point::ORIGIN);
        for character in text.chars().iter() {
            let ch = character.unicode_char().unwrap_or('\u{FFFD}');
            // 包围盒在 PDF 页面空间（左下原点）—— 与 pdfcore 的约定一致，不做任何翻转
            let raw = character.tight_bounds().map(to_rect).unwrap_or(Rect::ZERO);
            let bbox = Rect::new(raw.x - origin.x, raw.y - origin.y, raw.width, raw.height);
            buffer.push(ch);
            chars.push(TextChar {
                ch,
                bbox,
                origin: Point::new(bbox.x, bbox.y),
                span: 0,
            });
        }

        let spans = single_span(chars.len());
        Ok(Arc::new(PageText {
            page,
            text: buffer,
            chars,
            spans,
        }))
    }

    fn search(&self, query: &SearchQuery) -> Result<Vec<SearchHit>> {
        query.search_pages(self, self.0.geometries.len())
    }
}

/// 目前只给一个覆盖全页的段。
///
/// 字号与逐段样式尚未提取（留待 M4）：`TextSpan` 只是给 UI 的样式提示，
/// 而字符包围盒才是选中与高亮所依赖的数据。
fn single_span(total: usize) -> Vec<TextSpan> {
    if total == 0 {
        Vec::new()
    } else {
        vec![TextSpan {
            range: TextRange::new(0, total as u32),
            font_size: 0.0,
        }]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn span_covers_all_chars() {
        assert!(single_span(0).is_empty());
        let spans = single_span(5);
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].range, TextRange::new(0, 5));
    }
}
