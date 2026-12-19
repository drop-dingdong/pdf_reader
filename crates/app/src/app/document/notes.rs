//! 打开新文档时构建导航、引用点和预览，不改动当前会话。
use super::*;
use crate::view::{default_dest_rect, destination_points, find_dest_index, flatten_outline};

/// 打开、暂存新数据、覆盖已有目标都要通过相同的文件格式和文档关联检查。
pub(in crate::app) fn parse_sidecar(
    text: &str,
    opened: &OpenedDocument,
    source: &PdfSource,
) -> std::result::Result<persist::Loaded, String> {
    let loaded = validated_sidecar(text, opened)?;
    if mismatched(&loaded, source) {
        return Err("数据文件中的 PDF 指纹与当前文件不匹配，请核对 PDF 和数据文件是否配套".into());
    }
    Ok(loaded)
}

pub(super) fn mismatched(loaded: &persist::Loaded, source: &PdfSource) -> bool {
    loaded
        .pdf_sha256
        .as_ref()
        .is_some_and(|expected| expected != source.fingerprint())
}

/// 人工关联也必须完整验证格式、页面和引用点。
pub(super) fn validated_sidecar(
    text: &str,
    opened: &OpenedDocument,
) -> std::result::Result<persist::Loaded, String> {
    let loaded = persist::load(text).map_err(|e| format!("数据文件无法加载：{e}"))?;
    let data = &loaded.data;
    let pages = opened.page_count() as usize;
    for (index, preview) in data.custom_previews.iter().enumerate() {
        if preview.item.page.get() as usize >= pages {
            return Err(format!(
                "数据文件 custom_previews[{index}] 的页码超出 PDF 范围"
            ));
        }
    }
    // 旧存档可以只含预览。提供逐页数组时不能在恢复时静默丢弃多余页面。
    if data.links.is_empty() && data.dest_marks.is_empty() {
        return Ok(loaded);
    }
    let nav = opened
        .document
        .navigation()
        .map_err(|e| format!("无法核对数据文件中的链接：{e}"))?;
    let links = if data.links.is_empty() {
        &nav.links_by_page
    } else {
        if data.links.len() != pages || nav.links_by_page.len() != pages {
            return Err("数据文件 links 页数与 PDF 不符".into());
        }
        for (page, entries) in data.links.iter().enumerate() {
            for (index, link) in entries.iter().enumerate() {
                if matches!(link.destination, Destination::Page { page, .. } if page.get() as usize >= pages)
                {
                    return Err(format!(
                        "数据文件 links[{page}][{index}] 目标页码超出 PDF 范围"
                    ));
                }
            }
        }
        &data.links
    };
    if !data.dest_marks.is_empty() {
        if data.dest_marks.len() != pages {
            return Err("数据文件 dest_marks 页数与 PDF 不符".into());
        }
        // 恢复按页内顺序配对，必须与链接去重、量化后的引用点一致。
        let positions = destination_points(links, pages);
        for (page, (marks, expected)) in data.dest_marks.iter().zip(positions).enumerate() {
            if !marks.iter().map(|m| m.point).eq(expected) {
                return Err(format!(
                    "数据文件 dest_marks[{page}] 的引用点数量、位置或顺序与链接不符"
                ));
            }
        }
    }
    Ok(loaded)
}

#[derive(Default)]
pub(super) struct DocumentNotes {
    pub navigation: Option<Arc<NavigationIndex>>,
    pub outline_rows: Vec<crate::view::OutlineRow>,
    pub dest_marks: Vec<Vec<DestMark>>,
    pub link_marks: Vec<Vec<Option<(PageIndex, usize)>>>,
    pub custom_previews: PreviewList,
    pub next_preview_id: Vec<u64>,
    pub migrated: bool,
}

impl DocumentNotes {
    pub fn restore(session: &DocumentSession, saved: Option<persist::Loaded>) -> Self {
        let mut notes = Self {
            navigation: session.navigation().ok(),
            next_preview_id: vec![0; session.page_count() as usize],
            ..Default::default()
        };
        let mut data = if let Some(loaded) = saved {
            for note in &loaded.migration.notes {
                eprintln!("[存档] {note}");
            }
            notes.migrated = loaded.migration.changed;
            loaded.data
        } else {
            persist::SavedData::default()
        };
        // 会话持有原始导航。存档链接仅替换阅读器这一侧的索引。
        if let Some(nav) = &mut notes.navigation {
            if data.links.len() == nav.links_by_page.len() {
                Arc::make_mut(nav).links_by_page = std::mem::take(&mut data.links);
            }
        }
        notes.index_links();
        notes.restore_marks(std::mem::take(&mut data.dest_marks));
        notes.restore_previews(data);
        notes
    }

    fn index_links(&mut self) {
        let Some(nav) = &self.navigation else { return };
        self.outline_rows = flatten_outline(&nav.outline);
        let positions = destination_points(&nav.links_by_page, self.next_preview_id.len());
        self.link_marks = nav
            .links_by_page
            .iter()
            .map(|links| {
                links
                    .iter()
                    .map(|link| {
                        let Destination::Page {
                            page,
                            offset: Some(point),
                        } = &link.destination
                        else {
                            return None;
                        };
                        let marks = positions.get(page.get() as usize)?;
                        find_dest_index(marks, *point).map(|index| (*page, index))
                    })
                    .collect()
            })
            .collect();
        self.dest_marks = positions
            .into_iter()
            .map(|points| {
                points
                    .into_iter()
                    .map(|point| {
                        let rect = default_dest_rect(point);
                        DestMark {
                            point,
                            rect,
                            snapshot: None,
                            body_size: egui::vec2(rect.width, rect.height),
                            scale: 1.0,
                            image_id: new_image_id("dest"),
                            image_revision: 0,
                        }
                    })
                    .collect()
            })
            .collect();
    }

    fn restore_marks(&mut self, saved: Vec<Vec<persist::SavedMark>>) {
        for (page, entries) in self.dest_marks.iter_mut().zip(saved) {
            for (mark, entry) in page.iter_mut().zip(entries) {
                mark.rect = entry.rect;
                mark.body_size = egui::vec2(entry.body[0], entry.body[1]);
                mark.scale = entry.scale;
                mark.image_id = entry.image_id;
                mark.image_revision = entry.image_revision;
            }
        }
    }

    fn restore_previews(&mut self, saved: persist::SavedData) {
        // 旧版列表和缺失的稳定 ID 已在迁移阶段处理。
        for preview in saved.custom_previews {
            let kind = match preview.kind {
                persist::SavedCustomKind::Image => CustomKind::Image,
                persist::SavedCustomKind::Text => CustomKind::Text,
            };
            self.add_preview(kind, preview.item);
        }
    }

    fn add_preview(&mut self, kind: CustomKind, item: persist::SavedCustom) {
        // prepare 已校验页号。页内 ID 用于撤销栈，image_id 用于跨会话链接。
        let next = &mut self.next_preview_id[item.page.get() as usize];
        let preview = CustomPreview {
            id: *next,
            page: item.page,
            point: item.point,
            rect: item.rect,
            kind,
            title: item.title,
            text: item.text,
            snapshot: None,
            body_size: egui::vec2(item.body[0], item.body[1]),
            scale: item.scale,
            image_id: item.image_id,
            image_revision: item.image_revision,
        };
        self.custom_previews.insert(preview.key(), preview);
        *next += 1;
    }
}
