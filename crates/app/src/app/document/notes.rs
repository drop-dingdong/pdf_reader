//! 打开新文档时构建导航、引用点和预览，不改动当前会话。
use super::*;
use crate::view::{default_dest_rect, destination_points, find_dest_index, flatten_outline};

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
                if !entry.image_id.is_empty() {
                    mark.image_id = entry.image_id;
                }
                mark.image_revision = entry.image_revision;
            }
        }
    }

    fn restore_previews(&mut self, saved: persist::SavedData) {
        if saved.custom_previews.is_empty() {
            // v2 及更早的图片和文字分开存储，按原先显示顺序还原。
            for item in saved.custom_images {
                self.add_preview(CustomKind::Image, item);
            }
            for item in saved.custom_texts {
                self.add_preview(CustomKind::Text, item);
            }
        } else {
            for preview in saved.custom_previews {
                let kind = match preview.kind {
                    persist::SavedCustomKind::Image => CustomKind::Image,
                    persist::SavedCustomKind::Text => CustomKind::Text,
                };
                self.add_preview(kind, preview.item);
            }
        }
    }

    fn add_preview(&mut self, kind: CustomKind, item: persist::SavedCustom) {
        let image_id = if item.image_id.is_empty() {
            self.migrated = true;
            new_image_id(if kind == CustomKind::Image {
                "custom"
            } else {
                "preview"
            })
        } else {
            item.image_id
        };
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
            image_id,
            image_revision: item.image_revision,
        };
        self.custom_previews.insert(preview.key(), preview);
        *next += 1;
    }
}
