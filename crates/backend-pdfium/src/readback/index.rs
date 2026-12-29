//! PDFium 的原始数组位置与页对象索引必须逐页对应，才能把注释交给写回路径。
use super::*;
use crate::pdf_index::{PageAnnot, PageAnnotations};
use std::collections::{HashMap, HashSet};

/// 整份失败与逐页失败分开保留。成功的页包含所有原始条目（包括链接、隐藏条目等）。
pub type CheckedIndex = Result<Vec<PageAnnotations>, String>;

impl ReadAnnotation {
    fn subtype(&self) -> u32 {
        match self.kind {
            AnnotationKind::Note { .. } => ANNOT_TEXT,
            AnnotationKind::Ink { .. } => ANNOT_INK,
            AnnotationKind::Highlight { .. } => ANNOT_HIGHLIGHT,
            AnnotationKind::Underline { .. } => ANNOT_UNDERLINE,
            AnnotationKind::StrikeOut { .. } => ANNOT_STRIKEOUT,
        }
    }
}

impl Readback {
    /// 外观流有时只调用嵌套 Form，PDFium 和顶层绘图指令都读不到颜色。
    /// 只在整页配对通过后按原始数组下标补色，不能让隐藏项或缺失项造成串色。
    pub fn with_checked_index(self, page_count: u32, index: CheckedIndex) -> (Self, CheckedIndex) {
        self.with_source_index(page_count, index, &[])
    }

    /// 字节必须来自构建索引的同一快照，供 UTF-8 的 XHTML 流使用。
    pub fn with_source_index(
        mut self,
        page_count: u32,
        index: CheckedIndex,
        source: &[u8],
    ) -> (Self, CheckedIndex) {
        let pages = self.check_index(page_count, index);
        if let Ok(pages) = &pages {
            for item in &mut self.annotations {
                let Ok(entries) = &pages[item.page.get() as usize] else {
                    continue;
                };
                let entry = &entries[item.array_index];
                // PDFium 按 PDFDocEncoding 解读没有 BOM 的 UTF-8 流，会把中文变成乱码。
                if let Some(start) = entry.rich_stream_start {
                    if !source.is_empty()
                        && item.body.as_deref().is_none_or(|s| s.trim().is_empty())
                    {
                        if let Some(text) = rich_text::from_stream(source, start) {
                            item.rich_preview = text.map(Into::into);
                        }
                    }
                }
                if let (AnnotationKind::Ink { width, .. }, Some(w)) =
                    (&mut item.kind, entry.ink_width)
                {
                    *width = w;
                }
                if let Some(color) = entry.color {
                    // 便签用本程序的图标绘制。外观流的末色可能是黑色符号或边框，
                    // 底色以已核对的 /C 为准。其他类型只补缺色或校正 GetColor 的截断误差。
                    if matches!(item.kind, AnnotationKind::Note { .. })
                        || item.color_is_default
                        || item
                            .color
                            .iter()
                            .zip(color)
                            .all(|(&x, y)| x.abs_diff(y) <= 1)
                    {
                        item.color = color;
                        item.color_is_default = false;
                    }
                }
            }
        }
        (self, pages)
    }

    /// 既核对空页，也核对读到注释的页。一个对象号出现在多个位置时，按引用更新或删除会影响其他位置。
    pub fn check_index(
        &self,
        page_count: u32,
        index: Result<Vec<PageAnnotations>, String>,
    ) -> CheckedIndex {
        let mut pages = index.map_err(|e| format!("注释索引解析失败：{e}"))?;
        if pages.len() != page_count as usize || self.page_counts.len() != pages.len() {
            return Err("注释读回、索引与文档的页数不一致".into());
        }
        let mut items = vec![Vec::new(); pages.len()];
        for item in &self.annotations {
            items
                .get_mut(item.page.get() as usize)
                .ok_or("注释读回页号越界")?
                .push(item);
        }
        let mut owners = HashMap::new();
        let mut ambiguous = HashSet::new();
        for (page, entries) in pages.iter().enumerate() {
            if let Ok(entries) = entries {
                for entry in entries {
                    if let Some(reference) = entry.reference {
                        if let Some(other) = owners.insert(reference, page) {
                            ambiguous.extend([other, page]);
                        }
                    }
                }
            }
        }
        for (page, entries) in pages.iter_mut().enumerate() {
            let Ok(raw) = entries else {
                continue;
            };
            if ambiguous.contains(&page) {
                *entries = Err("注释对象被重复引用".into());
            } else if let Err(e) = check_page(self.page_counts[page], raw, &items[page]) {
                *entries = Err(e.into());
            }
        }
        Ok(pages)
    }
}

fn check_page(
    count: Option<usize>,
    entries: &[PageAnnot],
    items: &[&ReadAnnotation],
) -> Result<(), &'static str> {
    if count.ok_or("注释读取不完整")? != entries.len() {
        return Err("注释数组长度不一致");
    }
    let mut visible = entries
        .iter()
        .enumerate()
        .filter(|(_, a)| a.visible_supported());
    for item in items {
        let (position, entry) = visible.next().ok_or("索引缺少可见注释")?;
        if item.array_index != position
            || Some(item.subtype()) != entry.subtype
            || item.id != entry.marker
        {
            return Err("注释的数组位置、类型或标识不一致");
        }
    }
    if visible.next().is_some() {
        return Err("读回缺少可见注释");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_index::PdfObjectRef;

    fn note(num: u32) -> PageAnnot {
        PageAnnot {
            reference: Some(PdfObjectRef { num, gen: 0 }),
            subtype: Some(ANNOT_TEXT),
            marker: None,
            popup: None,
            rich_text: false,
            rich_stream_start: None,
            protection: Default::default(),
            reply_to: None,
            ordinary_reply: false,
            ink_width: None,
            editable_style: false,
            color: None,
            hidden: false,
        }
    }

    #[test]
    fn empty_page_requires_both_successful_reads() {
        let data = Readback {
            page_counts: vec![None, Some(0), Some(1), Some(0)],
            ..Default::default()
        };
        let index = vec![
            Ok(vec![]),
            Ok(vec![]),
            Ok(vec![note(1)]),
            Err("missing array".into()),
        ];
        let checked = data.check_index(4, Ok(index.clone())).unwrap();
        assert_eq!(
            checked.iter().map(Result::is_ok).collect::<Vec<_>>(),
            [false, true, false, false]
        );
        assert!(data.check_index(3, Ok(index)).is_err());
        assert!(data.check_index(4, Err("bad tree".into())).is_err());
    }

    #[test]
    fn repeated_object_reference_protects_both_pages() {
        let data = Readback {
            page_counts: vec![Some(1); 2],
            ..Default::default()
        };
        let pages = data.check_index(2, Ok(vec![Ok(vec![note(3)]); 2])).unwrap();
        assert!(pages
            .iter()
            .all(|p| p.as_ref().unwrap_err().contains("重复引用")));
    }

    fn read_note() -> ReadAnnotation {
        ReadAnnotation {
            page: PageIndex::FIRST,
            array_index: 1,
            id: Some(42),
            kind: AnnotationKind::Note {
                rect: Rect::new(1., 1., 18., 18.),
            },
            color: [0; 3],
            color_is_default: false,
            rich_preview: None,
            opacity: 1.,
            body: None,
            author: None,
            created: None,
            modified: None,
            ink_strokes: Vec::new(),
        }
    }

    #[test]
    fn note_background_requires_a_verified_dictionary_color() {
        let data = Readback {
            page_counts: vec![Some(2)],
            annotations: vec![read_note()],
            ..Default::default()
        };
        let mut raw = vec![note(1), note(2)];
        raw[0].hidden = true;
        raw[0].color = Some([255, 0, 0]);
        raw[1].marker = Some(42);
        let color = |entries: &[PageAnnot]| {
            data.clone()
                .with_checked_index(1, Ok(vec![Ok(entries.to_vec())]))
                .0
                .annotations[0]
                .color
        };
        assert_eq!(color(&raw), [0; 3]);
        raw[1].color = Some([255, 183, 15]);
        assert_eq!(color(&raw), [255, 183, 15]);
        raw[1].marker = Some(43);
        assert_eq!(color(&raw), [0; 3]);
    }

    #[test]
    fn matching_counts_do_not_override_position_type_or_marker() {
        let mut item = read_note();
        let mut raw = [note(1), note(2)];
        raw[0].hidden = true;
        raw[1].marker = Some(42);
        assert!(check_page(Some(2), &raw, &[&item]).is_ok());
        item.array_index = 0;
        assert!(check_page(Some(2), &raw, &[&item]).is_err());
        item.array_index = 1;
        raw[1].subtype = Some(ANNOT_INK);
        assert!(check_page(Some(2), &raw, &[&item]).is_err());
        raw[1].subtype = Some(ANNOT_TEXT);
        raw[1].marker = Some(43);
        assert!(check_page(Some(2), &raw, &[&item]).is_err());
        assert!(check_page(Some(2), &[], &[&item]).is_err());
    }
}
