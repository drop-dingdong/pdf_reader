//! 自定义预览的会话身份、链接与浮窗。侧栏顺序变化不影响已经持有的键。
use super::*;
use crate::view::{float_size_for_body, FLOAT_TITLE_HEIGHT};

impl PdfReaderApp {
    pub(super) fn require_data_write(&mut self) -> bool {
        if let Some(reason) = self.annotation_pdf.data_write_restriction() {
            self.message = reason.into();
            return false;
        }
        true
    }

    /// 预留的顺序调整接口：当前侧栏还没有拖拽 UI。
    #[allow(dead_code)]
    pub(super) fn move_custom_preview(&mut self, key: PreviewKey, to: usize) {
        if let Some(from) = self.custom_previews.get_index_of(&key) {
            self.apply_edit(AppEdit::MovePreview { key, from, to }, true);
        }
    }

    pub(super) fn spawn_custom_float(&mut self, key: PreviewKey, rect: egui::Rect) -> Option<u64> {
        let preview = self.custom_previews.get(&key)?;
        // 权威尺寸直接取记录值：与记录完全一致，天然不会误判"已修改"
        let body = preview.body_size;
        let id = self.next_float_id;
        self.next_float_id += 1;
        let content = match (preview.kind, self.custom_snapshot(key).cloned()) {
            (CustomKind::Image, Some(texture)) => FloatContent::Image(texture),
            (CustomKind::Image, None) => {
                FloatContent::SnapshotPlaceholder(SnapshotKey::Custom(key))
            }
            (CustomKind::Text, _) => FloatContent::Text(preview.text.clone().unwrap_or_default()),
        };
        let title = if preview.title.is_empty() {
            "自定义preview".to_string()
        } else {
            preview.title.clone()
        };
        self.floats.push(Float {
            id,
            title,
            content,
            rect,
            owner: FloatOwner::Custom(key),
            body,
            origin: None,
        });
        self.highlight_float = Some(id);
        Some(id)
    }

    /// 分配本页新的 preview id；删除不回收，保证会话内 `(page, id)` 唯一。
    pub(super) fn allocate_preview_id(&mut self, page: PageIndex) -> u64 {
        let index = page.get() as usize;
        if self.next_preview_id.len() <= index {
            self.next_preview_id.resize(index + 1, 0);
        }
        let id = self.next_preview_id[index];
        self.next_preview_id[index] += 1;
        id
    }

    /// 位置只供撤销时还原顺序。正文有草稿时先保留原记录。
    pub(super) fn delete_custom_preview(&mut self, key: PreviewKey) {
        if self.protect_body_draft(FloatOwner::Custom(key)) {
            return;
        }
        let Some((index, _, preview)) = self.custom_previews.get_full(&key) else {
            return;
        };
        let preview = preview.clone();
        if self.apply_edit(
            AppEdit::DeletePreview {
                key,
                position: index,
                preview: std::sync::Arc::new(preview),
            },
            true,
        ) {
            self.message = "已删除该自定义preview（Ctrl+Z 可撤销）".to_string();
        }
    }

    /// 若某个自定义 preview 已有**正式浮窗**，把它高亮并置顶（侧栏悬浮/点击共用）。
    pub(super) fn highlight_existing_custom_float(&mut self, key: PreviewKey) -> Option<u64> {
        let position = self
            .floats
            .iter()
            .position(|f| f.custom_key() == Some(key))?;
        let window = self.floats.remove(position);
        let id = window.id;
        self.floats.push(window);
        self.highlight_float = Some(id);
        Some(id)
    }

    /// 侧栏与链接共用置顶和创建逻辑，一次点击只分配一个浮窗 ID。
    pub(super) fn activate_custom_preview(&mut self, key: PreviewKey, row: Option<egui::Rect>) {
        let id = if let Some(id) = self.highlight_existing_custom_float(key) {
            self.message = "已唤出该自定义preview浮窗".into();
            id
        } else {
            let Some(preview) = self.custom_previews.get(&key) else {
                return;
            };
            let size = float_size_for_body(preview.body_size, FLOAT_TITLE_HEIGHT);
            let rect = match row {
                Some(row) => self.float_rect_at_row(row, size),
                None => egui::Rect::from_min_size(self.next_float_position(), size),
            };
            let Some(id) = self.spawn_custom_float(key, rect) else {
                return;
            };
            self.message = "已生成该自定义preview浮窗".into();
            id
        };
        self.click_highlight = Some((id, self.runtime.clock.now() + CLICK_HIGHLIGHT));
    }

    /// 自定义 preview 的 `pd-float://` URI。
    pub(super) fn preview_link_uri(&self, key: PreviewKey) -> Option<String> {
        let preview = self.custom_previews.get(&key)?;
        let record = if preview.image_id.is_empty() {
            // 极旧的运行时数据：退回页号 + 每页内序号（仅唯一时可用）。
            format!("{}/{}", preview.page.get(), preview.id)
        } else {
            preview.image_id.clone()
        };
        Some(format!("pd-float://preview/{record}"))
    }

    /// 新链接按存档记录 ID 查找。旧链接只有在页内编号没有歧义时才可跳转。
    pub(super) fn resolve_preview_record(
        &self,
        record: &str,
    ) -> std::result::Result<PreviewKey, String> {
        let mut matching = self
            .custom_previews
            .iter()
            .filter(|(_, preview)| preview.image_id == record);
        if let Some((&key, _)) = matching.next() {
            if matching.next().is_some() {
                return Err(format!("链接不明确：多条预览使用记录 id={record}"));
            }
            return Ok(key);
        }
        if let Ok(legacy) = record.parse::<u64>() {
            let mut keys = self.custom_previews.keys().filter(|key| key.id == legacy);
            if let Some(&key) = keys.next() {
                if keys.next().is_some() {
                    return Err(format!(
                        "链接不明确：id={legacy} 在多页都存在，请改用 pd-float://preview/<页>/<id>"
                    ));
                }
                return Ok(key);
            }
        }
        Err(format!("断链：没有记录 id={record} 的自定义preview"))
    }
}
