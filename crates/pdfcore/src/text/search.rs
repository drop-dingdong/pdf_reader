//! 全文搜索。比较时允许 Unicode 小写展开，返回值始终用原始页面字符编号。
use super::{is_word_char, PageText, SearchHit, SearchQuery, TextLayer, TextRange};
use crate::error::Result;
use crate::ids::PageIndex;

impl SearchQuery {
    /// 按页序搜索文本层。命中允许重叠，单条命中不跨页，数量上限对整次查询生效。
    pub fn search_pages(&self, layer: &dyn TextLayer, page_count: usize) -> Result<Vec<SearchHit>> {
        let mut hits = Vec::new();
        if self.needle.is_empty() || self.limit == Some(0) {
            return Ok(hits);
        }
        let needle = comparable(&self.needle, self.case_sensitive);
        let first = self.start_page.unwrap_or(PageIndex::FIRST).get() as usize;
        for index in first..page_count {
            let page = layer.page_text(PageIndex::new(index as u32))?;
            let text = comparable(&page.text, self.case_sensitive);
            // 绝大多数页面仍然一一对应，只有展开时才需要建立反向索引。
            let origins = (text.len() != page.len()).then(|| {
                page.text
                    .chars()
                    .enumerate()
                    .flat_map(|(i, ch)| lowercase(ch).map(move |_| i))
                    .collect::<Vec<_>>()
            });
            let original = |i: usize| origins.as_ref().map_or(i, |map| map[i]);
            for (start, candidate) in text.windows(needle.len()).enumerate() {
                if candidate != needle {
                    continue;
                }
                // 首尾各自映射。即使命中只覆盖展开结果的一部分，也要高亮完整原字。
                let end = start + needle.len();
                let from = original(start);
                let to = original(end - 1) + 1;
                if self.whole_word && !whole_word(&page, from, to) {
                    continue;
                }
                let range = TextRange::new(from as u32, to as u32);
                hits.push(SearchHit {
                    page: page.page,
                    range,
                    rects: page.rects_for_range(range),
                });
                if self.limit == Some(hits.len()) {
                    return Ok(hits);
                }
            }
        }
        Ok(hits)
    }
}

fn comparable(text: &str, case_sensitive: bool) -> Vec<char> {
    if case_sensitive {
        return text.chars().collect();
    }
    text.chars().flat_map(lowercase).collect()
}

fn lowercase(ch: char) -> impl Iterator<Item = char> {
    // 希腊字母 sigma 的词尾形式与普通形式应能互相匹配。
    ch.to_lowercase().map(|ch| if ch == 'ς' { 'σ' } else { ch })
}

fn whole_word(page: &PageText, from: usize, to: usize) -> bool {
    (from == 0 || !is_word_char(page.chars[from - 1].ch))
        && (to == page.len() || !is_word_char(page.chars[to].ch))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::CoreError;
    use crate::geometry::{Rotation, Size};
    use crate::testkit::{MemoryPage, MemoryTextLayer};
    use std::sync::Arc;

    fn layer(pages: &[&str]) -> MemoryTextLayer {
        MemoryTextLayer::new(Arc::new(
            pages
                .iter()
                .map(|text| {
                    MemoryPage::new(
                        Size::new(600.0, 800.0),
                        Rotation::None,
                        text.split('\n').map(str::to_owned).collect(),
                    )
                })
                .collect(),
        ))
    }

    #[test]
    fn expanded_letters_map_both_ends_to_the_original_text() {
        let layer = layer(&["中İİAb文🦀"]);
        let page = layer.page_text(PageIndex::FIRST).unwrap();
        for (term, start, end, expected) in [
            ("İ", 1, 2, "İ"),
            ("i", 1, 2, "İ"),
            ("i\u{307}i\u{307}a", 1, 4, "İİA"),
            ("İab文", 2, 6, "İAb文"),
            ("ab", 3, 5, "Ab"),
            ("文🦀", 5, 7, "文🦀"),
        ] {
            let hits = layer.search(&SearchQuery::new(term)).unwrap();
            let hit = &hits[0];
            assert_eq!(hit.range, TextRange::new(start, end), "{term}");
            assert_eq!(page.text_for_range(hit.range), expected);
            assert_eq!(hit.rects, page.rects_for_range(TextRange::new(start, end)));
            assert!(!hit.rects.is_empty());
        }
        let hits = layer.search(&SearchQuery::new("İ")).unwrap();
        assert_eq!(hits.len(), 2);
        assert_eq!(hits[1].range, TextRange::new(2, 3));
    }

    #[test]
    fn whole_words_use_source_boundaries_and_exact_search_keeps_case() {
        let layer = layer(&["İA A_A 中A A! a"]);
        let mut query = SearchQuery {
            whole_word: true,
            ..SearchQuery::new("A")
        };
        let hits = layer.search(&query).unwrap();
        assert_eq!(
            hits.iter().map(|h| h.range).collect::<Vec<_>>(),
            [TextRange::new(10, 11), TextRange::new(13, 14)]
        );
        query.case_sensitive = true;
        let hits = layer.search(&query).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].range, TextRange::new(10, 11));
        query.needle = "İA".into();
        assert_eq!(layer.search(&query).unwrap()[0].range, TextRange::new(0, 2));
        query.needle = "i\u{307}a".into();
        assert!(layer.search(&query).unwrap().is_empty());
        query.case_sensitive = false;
        assert_eq!(layer.search(&query).unwrap()[0].range, TextRange::new(0, 2));
    }

    #[test]
    fn sigma_and_multiline_results_keep_the_original_geometry() {
        let layer = layer(&["İΟΣ\n中文"]);
        let page = layer.page_text(PageIndex::FIRST).unwrap();
        for term in ["ος\n中", "οσ\n中", "ΟΣ\n中"] {
            let hits = layer.search(&SearchQuery::new(term)).unwrap();
            assert_eq!(hits.len(), 1);
            assert_eq!(page.text_for_range(hits[0].range), "ΟΣ\n中");
            assert_eq!(hits[0].rects.len(), 2);
        }
    }

    #[test]
    fn page_order_overlaps_and_limits_are_independent_of_expansion() {
        let layer = layer(&["İaaa", "", "aaa", "aa"]);
        let mut query = SearchQuery::new("aa");
        query.limit = Some(3);
        let hits = layer.search(&query).unwrap();
        assert_eq!(
            hits.iter()
                .map(|h| (h.page.get(), h.range.start))
                .collect::<Vec<_>>(),
            [(0, 1), (0, 2), (2, 0)]
        );
        query.start_page = Some(PageIndex::new(2));
        let hits = layer.search(&query).unwrap();
        assert_eq!(
            hits.iter()
                .map(|h| (h.page.get(), h.range.start))
                .collect::<Vec<_>>(),
            [(2, 0), (2, 1), (3, 0)]
        );
        query.start_page = Some(PageIndex::new(4));
        assert!(layer.search(&query).unwrap().is_empty());
        assert!(layer.search(&SearchQuery::new("aaaa")).unwrap().is_empty());
    }

    #[test]
    fn empty_query_and_zero_limit_do_not_request_pages() {
        let layer = layer(&["İab"]);
        // 故意多报一页，检查提前停止和后端错误传播。
        let mut query = SearchQuery::new("");
        assert!(query.search_pages(&layer, 2).unwrap().is_empty());
        query.needle = "A".into();
        query.limit = Some(0);
        assert!(query.search_pages(&layer, 2).unwrap().is_empty());
        query.limit = Some(1);
        assert_eq!(query.search_pages(&layer, 2).unwrap().len(), 1);
        query.limit = None;
        assert!(matches!(
            query.search_pages(&layer, 2),
            Err(CoreError::PageOutOfRange { .. })
        ));
    }
}
