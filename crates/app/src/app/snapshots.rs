//! 只缓存可从 PDF 区域重新生成的浮窗纹理。独立截图由窗口持有。
use super::*;
use std::collections::{HashMap, HashSet};

const IDLE_BYTES: u64 = 16 * 1024 * 1024;
const IDLE_COUNT: usize = 8;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum SnapshotKey {
    Custom(PreviewKey),
    Dest(PageIndex, usize),
}

#[derive(Default)]
pub(super) struct SnapshotCache {
    textures: HashMap<SnapshotKey, egui::TextureHandle>,
    failures: HashMap<SnapshotKey, &'static str>,
    // 仅记录从显示转为闲置的顺序。浮窗对同一纹理的克隆不再计费。
    idle: indexmap::IndexMap<SnapshotKey, u64>,
}

impl SnapshotCache {
    pub(super) fn failure(&self, key: SnapshotKey) -> Option<&'static str> {
        self.failures.get(&key).copied()
    }

    pub(super) fn get(&self, key: SnapshotKey) -> Option<&egui::TextureHandle> {
        self.textures.get(&key)
    }

    pub(super) fn insert(&mut self, key: SnapshotKey, texture: egui::TextureHandle) {
        self.failures.remove(&key);
        self.idle.shift_remove(&key);
        self.textures.insert(key, texture);
    }

    pub(super) fn remove(&mut self, key: SnapshotKey) {
        self.failures.remove(&key);
        self.idle.shift_remove(&key);
        self.textures.remove(&key);
    }

    fn trim(&mut self, visible: &HashSet<SnapshotKey>) {
        self.failures.retain(|key, _| visible.contains(key));
        self.idle.retain(|key, _| !visible.contains(key));
        for (&key, texture) in &self.textures {
            if !visible.contains(&key) {
                self.idle
                    .entry(key)
                    .or_insert_with(|| crate::view::texture_bytes(texture));
            }
        }
        let mut bytes: u64 = self.idle.values().sum();
        while bytes > IDLE_BYTES || self.idle.len() > IDLE_COUNT {
            let Some((key, size)) = self.idle.shift_remove_index(0) else {
                break;
            };
            bytes -= size;
            self.textures.remove(&key);
        }
    }
}

impl PdfReaderApp {
    pub(super) fn paint_snapshot_placeholder(
        &self,
        ui: &egui::Ui,
        area: egui::Rect,
        key: SnapshotKey,
    ) {
        let palette = float_palette(self.dark_mode);
        let (text, color) = match self.snapshots.failure(key) {
            Some(reason) => (reason, palette.warning),
            None => ("正在加载预览…", palette.muted),
        };
        ui.painter().with_clip_rect(area).text(
            area.center(),
            egui::Align2::CENTER_CENTER,
            text,
            egui::FontId::proportional(13.0),
            color,
        );
    }

    pub(super) fn custom_snapshot(&self, key: PreviewKey) -> Option<&egui::TextureHandle> {
        self.custom_previews
            .get(&key)?
            .fallback
            .as_ref()
            .or_else(|| self.snapshots.get(SnapshotKey::Custom(key)))
    }

    // 绘制后再判断，包括本帧从悬停转为固定、关闭或暂时被取点模式隐藏的窗口。
    pub(super) fn trim_snapshots(&mut self) {
        if self.snapshots.textures.is_empty() && self.snapshots.failures.is_empty() {
            return;
        }
        let mut visible = HashSet::new();
        for window in &self.floats {
            if let Some(key) = window.custom_key() {
                visible.insert(SnapshotKey::Custom(key));
            }
            if let Some((page, index)) = window.origin {
                visible.insert(SnapshotKey::Dest(page, index));
            }
        }
        if let Some((key, _)) = self.custom_hover {
            visible.insert(SnapshotKey::Custom(key));
        }
        if let Some(tip) = &self.hover_tip {
            visible.insert(SnapshotKey::Dest(tip.target.0, tip.target.1));
        }
        self.snapshots.trim(&visible);
    }

    /// Markdown 只请求 PNG。单独显示时才上传浮窗纹理，避免为一个引用创建两份纹理。
    pub(super) fn render_snapshot(
        &mut self,
        session: &mut DocumentSession,
        key: SnapshotKey,
        upload: Option<&egui::Context>,
    ) {
        let (page, rect, scale, tag, id, revision) = match key {
            SnapshotKey::Dest(page, index) => {
                let Some(mark) = self
                    .dest_marks
                    .get(page.get() as usize)
                    .and_then(|marks| marks.get(index))
                else {
                    return;
                };
                (
                    page,
                    mark.rect,
                    mark.scale,
                    "被引用点",
                    &mark.image_id,
                    mark.image_revision,
                )
            }
            SnapshotKey::Custom(key) => {
                let Some(p) = self
                    .custom_previews
                    .get(&key)
                    .filter(|p| p.kind == CustomKind::Image)
                else {
                    return;
                };
                (
                    key.page,
                    p.rect,
                    p.scale,
                    "自定义图片",
                    &p.image_id,
                    p.image_revision,
                )
            }
        };
        let reference = (!id.is_empty()).then(|| crate::image_store::ImageRef {
            record_id: id.clone(),
            revision,
        });
        let image = match self.preview_image(session, page, rect, scale, tag) {
            Ok(Some(image)) => image,
            Ok(None) => {
                self.snapshots.failures.remove(&key);
                return;
            }
            Err(reason) => {
                // Markdown 中的图片仍由行内加载器单独处理。
                if upload.is_some() {
                    self.snapshots.failures.insert(key, reason);
                }
                return;
            }
        };
        if let Some(reference) = reference {
            if !self.markdown.images.available(&reference) {
                if let Some(png) = crate::image_store::encode_png(&image) {
                    self.markdown.images.insert(&reference, png);
                }
            }
        }
        if let Some(ctx) = upload {
            let name = match key {
                SnapshotKey::Custom(key) => format!("custom-image-{}-{}", page.get(), key.id),
                SnapshotKey::Dest(_, index) => format!("dest-image-{}-{}", page.get(), index),
            };
            self.snapshots.insert(
                key,
                ctx.load_texture(name, image, egui::TextureOptions::LINEAR),
            );
        }
    }
}

#[cfg(test)]
mod tests;
