//! Markdown 内部图片的 PNG 字节缓存与 `pd-img` loader。
//!
//! 图片身份是 `(record_id, revision)`：record_id 来自 preview/被引用点记录，
//! revision 在像素变化时递增。这里只存 PNG 字节，不碰浮窗的 TextureHandle。

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use egui::load::{Bytes, BytesLoadResult, BytesLoader, BytesPoll, LoadError};
use egui::ColorImage;
use indexmap::IndexMap;
use pulldown_cmark::{Event, Options, Parser, Tag};

const MAX_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGES: usize = 32;
const MAX_TOTAL_BYTES: usize = 64 * 1024 * 1024;

/// 一个 Markdown 图片引用。
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ImageRef {
    /// 稳定图片记录 id
    pub record_id: String,
    /// 图片内容版本
    pub revision: u64,
}

/// 解析 `pd-img://<id>?rev=<n>`；其它 URI 返回 `None`。
pub fn parse_ref(uri: &str) -> Option<ImageRef> {
    let rest = uri.strip_prefix("pd-img://")?;
    let (id, query) = rest.split_once('?').unwrap_or((rest, ""));
    if id.is_empty() {
        return None;
    }
    let revision = query
        .split('&')
        .find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "rev").then_some(value)
        })
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    Some(ImageRef {
        record_id: id.to_string(),
        revision,
    })
}

/// 生成内部图片 URI（rev 必带，避免读取旧版本）。
pub fn image_uri(record_id: &str, revision: u64) -> String {
    format!("pd-img://{record_id}?rev={revision}")
}

/// 从 Markdown 源里取出内部图片引用（去重，保序）。
pub fn markdown_refs(text: &str) -> Vec<ImageRef> {
    let mut options = Options::empty();
    options.insert(Options::ENABLE_MATH);
    let mut refs = Vec::new();
    for event in Parser::new_ext(text, options) {
        if let Event::Start(Tag::Image { dest_url, .. }) = event {
            if let Some(reference) = parse_ref(&dest_url) {
                if !refs.contains(&reference) {
                    refs.push(reference);
                }
            }
        }
    }
    refs
}

#[derive(Default)]
struct Inner {
    map: IndexMap<ImageRef, Arc<[u8]>>,
    /// record_id → 当前 revision；URI 里的 rev 只是观察值，不作为主键。
    latest: HashMap<String, u64>,
    bytes: usize,
    // 解码缓存和纹理属于 egui，寿命可能长于 PNG 字节。跟踪实际请求过的 URI，
    // 包括旧版本别名，不能从有容量限制的 map 反推这些键。
    loaded: HashMap<String, HashSet<String>>,
    pending_forget: HashSet<String>,
}

impl Inner {
    // 至多 32 项。使用结构化键，记录 ID 中的 @ 等字符不参与分隔。
    fn latest_png(&self, record_id: &str) -> Option<(u64, Arc<[u8]>)> {
        self.map
            .iter()
            .filter(|(key, _)| key.record_id == record_id)
            .max_by_key(|(key, _)| key.revision)
            .map(|(key, png)| (key.revision, png.clone()))
    }

    fn invalidate(&mut self, record_id: &str) {
        if let Some(uris) = self.loaded.remove(record_id) {
            self.pending_forget.extend(uris);
        }
    }
}

/// 会话内 PNG 字节缓存；克隆共享同一份数据。
#[derive(Clone, Default)]
pub struct ImageStore {
    inner: Arc<Mutex<Inner>>,
}

impl ImageStore {
    /// 登记一张图片；超过单张/总量上限时忽略或淘汰最旧。
    pub fn insert(&self, reference: &ImageRef, png: Arc<[u8]>) {
        if png.is_empty() || png.len() > MAX_IMAGE_BYTES {
            return;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        inner.invalidate(&reference.record_id);
        if let Some(old) = inner.map.shift_remove(reference) {
            inner.bytes = inner.bytes.saturating_sub(old.len());
        }
        inner.bytes = inner.bytes.saturating_add(png.len());
        inner
            .latest
            .entry(reference.record_id.clone())
            .and_modify(|current| *current = (*current).max(reference.revision))
            .or_insert(reference.revision);
        inner.map.insert(reference.clone(), png);
        while inner.map.len() > MAX_IMAGES || inner.bytes > MAX_TOTAL_BYTES {
            let Some((_, old)) = inner.map.shift_remove_index(0) else {
                break;
            };
            inner.bytes = inner.bytes.saturating_sub(old.len());
        }
    }

    /// 取指定 revision 的 PNG 字节。
    pub fn get(&self, reference: &ImageRef) -> Option<Arc<[u8]>> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.map.get(reference).cloned())
    }

    /// 记录某个 record_id 的当前 revision（即使 PNG 已被淘汰）。
    pub fn set_revision(&self, record_id: &str, revision: u64) {
        if let Ok(mut inner) = self.inner.lock() {
            inner
                .latest
                .entry(record_id.to_string())
                .and_modify(|current| *current = (*current).max(revision))
                .or_insert(revision);
        }
    }

    /// 当前 revision（没有记录时 `None`）。
    pub fn latest_revision(&self, record_id: &str) -> Option<u64> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.latest.get(record_id).copied())
    }

    /// 按 record_id 取当前 revision 的 PNG；URI 里的 rev 不参与主键。
    ///
    /// 如果最新 revision 的字节已被淘汰、但同 record 的旧 revision 还有字节，
    /// 回退到“有字节的最新 revision”。字节是按当前来源渲染的，内容仍然正确。
    pub fn get_latest(&self, record_id: &str) -> Option<(u64, Arc<[u8]>)> {
        self.inner.lock().ok()?.latest_png(record_id)
    }

    /// 当前图片张数。
    pub fn len(&self) -> usize {
        self.inner.lock().map(|inner| inner.map.len()).unwrap_or(0)
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// 总字节数。
    pub fn bytes(&self) -> usize {
        self.inner.lock().map(|inner| inner.bytes).unwrap_or(0)
    }

    /// 删除某个记录的全部 revision，并返回被删掉的 revision（供 `forget_image`）。
    ///
    /// 用于“图片 preview 被删除后，仍打开的文字浮窗里还留着 pd-img 引用”：
    /// 下一次 owner 扫描必须重新判定不可获取，而不是继续用缓存里的旧图。
    pub fn remove_record(&self, record_id: &str) -> Vec<u64> {
        let Ok(mut inner) = self.inner.lock() else {
            return Vec::new();
        };
        inner.invalidate(record_id);
        let mut removed = Vec::new();
        let Inner { map, bytes, .. } = &mut *inner;
        map.retain(|key, png| {
            if key.record_id == record_id {
                *bytes -= png.len();
                removed.push(key.revision);
                false
            } else {
                true
            }
        });
        inner.latest.remove(record_id);
        removed
    }

    /// 当前版本的 PNG 可能已被淘汰，但仍在显示的纹理无需每帧重建。
    pub(crate) fn available(&self, reference: &ImageRef) -> bool {
        self.inner.lock().is_ok_and(|inner| {
            inner.map.contains_key(reference)
                || (inner.latest.get(&reference.record_id) == Some(&reference.revision)
                    && inner.loaded.contains_key(&reference.record_id))
        })
    }

    /// 最后一个显示该图片的浮窗关闭后，释放 egui 解码结果和纹理，仍保留有界 PNG 缓存。
    pub(crate) fn retain_displayed(&self, active: &HashSet<String>) {
        if let Ok(mut inner) = self.inner.lock() {
            let Inner {
                loaded,
                pending_forget,
                ..
            } = &mut *inner;
            loaded.retain(|record, uris| {
                if active.contains(record) {
                    true
                } else {
                    pending_forget.extend(uris.drain());
                    false
                }
            });
        }
    }

    /// 在下一次绘制前执行。forget_image 会回调 loader，不能持有图片库的锁。
    pub(crate) fn flush_invalidated(&self, ctx: &egui::Context) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let uris = std::mem::take(&mut inner.pending_forget);
        drop(inner);
        for uri in uris {
            ctx.forget_image(&uri);
        }
    }

    /// 清空（切换文档时调用）。
    pub fn clear(&self) {
        if let Ok(mut inner) = self.inner.lock() {
            let loaded = std::mem::take(&mut inner.loaded);
            inner.pending_forget.extend(loaded.into_values().flatten());
            inner.map.clear();
            inner.latest.clear();
            inner.bytes = 0;
        }
    }
}

/// `egui` 的 `pd-img` bytes loader；只认内部图片，不碰文件/网络。
pub struct InternalImageLoader {
    images: ImageStore,
}

impl InternalImageLoader {
    /// loader id
    pub const ID: &'static str = "pd-internal-image";

    /// 用共享图片库构造。
    pub fn new(images: ImageStore) -> Self {
        Self { images }
    }
}

impl BytesLoader for InternalImageLoader {
    fn id(&self) -> &str {
        Self::ID
    }

    fn load(&self, _ctx: &egui::Context, uri: &str) -> BytesLoadResult {
        let Some(reference) = parse_ref(uri) else {
            return Err(LoadError::NotSupported);
        };
        // 与图片库清空互斥，避免在换文档时漏记已经交给 egui 的 URI。
        let mut inner = self
            .images
            .inner
            .lock()
            .map_err(|_| LoadError::Loading("内部图片缓存不可用".into()))?;
        let Some((_, png)) = inner.latest_png(&reference.record_id) else {
            return Err(LoadError::Loading(format!(
                "内部图片尚未生成：{}@{}",
                reference.record_id, reference.revision
            )));
        };
        inner
            .loaded
            .entry(reference.record_id)
            .or_default()
            .insert(uri.to_owned());
        Ok(BytesPoll::Ready {
            size: None,
            bytes: Bytes::Shared(png),
            mime: Some("image/png".to_string()),
        })
    }

    fn forget(&self, uri: &str) {
        if let Some(reference) = parse_ref(uri) {
            if let Ok(mut inner) = self.images.inner.lock() {
                if let Some(uris) = inner.loaded.get_mut(&reference.record_id) {
                    uris.remove(uri);
                    if uris.is_empty() {
                        inner.loaded.remove(&reference.record_id);
                    }
                }
            }
        }
    }

    fn forget_all(&self) {
        if let Ok(mut inner) = self.images.inner.lock() {
            inner.loaded.clear();
            inner.pending_forget.clear();
        }
    }

    fn byte_size(&self) -> usize {
        self.images.bytes()
    }
}

/// 渲染前把 Markdown 里旧的 `rev` 规范化为 record 当前 revision。
///
/// 只改传给渲染器的文本，不改源正文；旧引用因此和新引用使用同一个 URI，
/// 不会出现同一 record 的旧 URI 一直 Loading。
pub fn canonicalize_markdown(text: &str, images: &ImageStore) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find("](pd-img://") {
        let start = position + 2;
        let Some(close) = rest[start..].find(')') else {
            break;
        };
        let close = start + close;
        let uri = &rest[start..close];
        let Some(reference) = parse_ref(uri) else {
            out.push_str(&rest[..close + 1]);
            rest = &rest[close + 1..];
            continue;
        };
        let Some(latest) = images.latest_revision(&reference.record_id) else {
            out.push_str(&rest[..close + 1]);
            rest = &rest[close + 1..];
            continue;
        };
        out.push_str(&rest[..start]);
        out.push_str(&image_uri(&reference.record_id, latest));
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}

/// 把 Markdown 里的 `pd-img` 图片 URI 替换成 `data:image/png;base64,...`。
///
/// 只用于**导出到外部**；内部注释/JSON 始终保留稳定的 `pd-img` 引用。
/// 缓存里暂时没有的图片保留原引用，不阻塞导出。
pub fn materialize_markdown(text: &str, images: &ImageStore) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(position) = rest.find("](pd-img://") {
        let start = position + 2;
        let Some(close) = rest[start..].find(')') else {
            break;
        };
        let close = start + close;
        let uri = &rest[start..close];
        let Some(reference) = parse_ref(uri) else {
            out.push_str(&rest[..close + 1]);
            rest = &rest[close + 1..];
            continue;
        };
        let Some((_revision, png)) = images.get_latest(&reference.record_id) else {
            out.push_str(&rest[..close + 1]);
            rest = &rest[close + 1..];
            continue;
        };
        out.push_str(&rest[..start]);
        out.push_str("data:image/png;base64,");
        out.push_str(&base64(&png));
        rest = &rest[close..];
    }
    out.push_str(rest);
    out
}

fn base64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let value = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((value >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((value >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((value >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(value & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// 把 egui 的 `ColorImage` 编码成 PNG。
pub fn encode_png(image: &ColorImage) -> Option<Arc<[u8]>> {
    let width = u32::try_from(image.size[0]).ok()?;
    let height = u32::try_from(image.size[1]).ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    let mut rgba = Vec::with_capacity(image.pixels.len().saturating_mul(4));
    for pixel in &image.pixels {
        rgba.extend_from_slice(&pixel.to_array());
    }
    let buffer = image::RgbaImage::from_raw(width, height, rgba)?;
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(buffer)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .ok()?;
    Some(Arc::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_pd_img_refs() {
        assert_eq!(
            parse_ref("pd-img://custom-1?rev=3"),
            Some(ImageRef {
                record_id: "custom-1".to_string(),
                revision: 3
            })
        );
        assert_eq!(parse_ref("https://example.com/a.png"), None);
        assert_eq!(
            parse_ref(&image_uri("custom-1", 7)),
            Some(ImageRef {
                record_id: "custom-1".to_string(),
                revision: 7
            })
        );
    }

    #[test]
    fn remove_record_drops_all_revisions() {
        let store = ImageStore::default();
        for revision in [1, 2] {
            store.insert(
                &ImageRef {
                    record_id: "custom-1".to_string(),
                    revision,
                },
                Arc::from(vec![revision as u8, 2, 3]),
            );
        }
        assert!(store
            .get(&ImageRef {
                record_id: "custom-1".to_string(),
                revision: 2
            })
            .is_some());
        let mut removed = store.remove_record("custom-1");
        removed.sort_unstable();
        assert_eq!(removed, vec![1, 2]);
        assert!(store.latest_revision("custom-1").is_none());
        assert_eq!(store.bytes(), 0);
    }

    #[test]
    fn removal_targets_exact_record_and_all_its_loaded_aliases() {
        let store = ImageStore::default();
        let loader = InternalImageLoader::new(store.clone());
        let ctx = egui::Context::default();
        for record_id in ["fig", "fig@detail"] {
            let image = ImageRef {
                record_id: record_id.into(),
                revision: 3,
            };
            store.insert(&image, Arc::from([1, 2, 3]));
            for revision in [1, 3] {
                loader.load(&ctx, &image_uri(record_id, revision)).unwrap();
            }
        }
        assert_eq!(store.remove_record("fig"), vec![3]);
        assert_eq!(store.bytes(), 3);
        assert!(store.get_latest("fig@detail").is_some());
        let inner = store.inner.lock().unwrap();
        assert_eq!(
            inner.pending_forget,
            HashSet::from([image_uri("fig", 1), image_uri("fig", 3)])
        );
        assert_eq!(inner.loaded["fig@detail"].len(), 2);
    }

    #[test]
    fn extracts_image_refs_from_markdown() {
        let refs = markdown_refs(
            "![old](pd-img://custom-1?rev=1)\n![new](pd-img://custom-1?rev=2)\n![x](https://x/y.png)",
        );
        assert_eq!(
            refs,
            vec![
                ImageRef {
                    record_id: "custom-1".to_string(),
                    revision: 1
                },
                ImageRef {
                    record_id: "custom-1".to_string(),
                    revision: 2
                }
            ]
        );
    }

    #[test]
    fn canonicalizes_old_revision_to_latest() {
        let store = ImageStore::default();
        store.set_revision("custom-1", 3);
        let text = "![old](pd-img://custom-1?rev=1)";
        assert_eq!(
            canonicalize_markdown(text, &store),
            "![old](pd-img://custom-1?rev=3)"
        );
    }

    #[test]
    fn old_and_new_refs_share_the_current_image_after_canonicalize() {
        let store = ImageStore::default();
        let image = ColorImage::new([2, 2], vec![egui::Color32::RED; 4]);
        let png = encode_png(&image).expect("PNG");
        store.insert(
            &ImageRef {
                record_id: "dest-1".to_string(),
                revision: 2,
            },
            png,
        );
        let markdown = "![old](pd-img://dest-1?rev=1)\n![new](pd-img://dest-1?rev=2)";
        let canonical = canonicalize_markdown(markdown, &store);
        let refs = markdown_refs(&canonical);
        assert_eq!(refs.len(), 1, "规范化后同一 record 只保留一个当前引用");
        assert_eq!(refs[0].revision, 2);
        let loader = InternalImageLoader::new(store);
        for reference in refs {
            assert!(matches!(
                loader.load(
                    &egui::Context::default(),
                    &image_uri(&reference.record_id, reference.revision)
                ),
                Ok(BytesPoll::Ready { .. })
            ));
        }
    }

    #[test]
    fn materializes_cached_images_as_base64() {
        let store = ImageStore::default();
        let image = ColorImage::new([2, 2], vec![egui::Color32::RED; 4]);
        let png = encode_png(&image).expect("PNG");
        store.insert(
            &ImageRef {
                record_id: "custom-1".to_string(),
                revision: 1,
            },
            png.clone(),
        );
        let markdown = "![a](pd-img://custom-1?rev=1)";
        let exported = materialize_markdown(markdown, &store);
        assert!(exported.starts_with("![a](data:image/png;base64,"));
        assert!(!exported.contains("pd-img"));
        assert_eq!(base64(b"hello"), "aGVsbG8=");
    }

    #[test]
    fn stores_and_serves_png() {
        let store = ImageStore::default();
        let image = ColorImage::new([2, 2], vec![egui::Color32::RED; 4]);
        let png = encode_png(&image).expect("PNG");
        let reference = ImageRef {
            record_id: "custom-1".to_string(),
            revision: 1,
        };
        store.insert(&reference, png);
        assert!(store.get(&reference).is_some());
        let loader = InternalImageLoader::new(store.clone());
        assert!(matches!(
            loader.load(&egui::Context::default(), "pd-img://custom-1?rev=1"),
            Ok(BytesPoll::Ready { .. })
        ));
        // URI 的 rev 只作观察值；loader 按 record_id 返回当前 revision。
        assert!(matches!(
            loader.load(&egui::Context::default(), "pd-img://custom-1?rev=2"),
            Ok(BytesPoll::Ready { .. })
        ));
        assert_eq!(store.latest_revision("custom-1"), Some(1));

        // 最新 revision 还没有字节时，回退到同 record 的已有字节。
        store.set_revision("custom-1", 2);
        let (revision, _) = store.get_latest("custom-1").expect("回退到已有字节");
        assert_eq!(revision, 1);
    }
}
