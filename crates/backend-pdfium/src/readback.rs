//! S6a：读回 PDF 注释（主进程、串行调用）。
//!
//! 可在读回 `/Annots` 时采集页几何和链接。调用方必须保证**没有**并发的 PDFium 调用
//! （主进程里 pdfium-render 的全局锁不覆盖这张裸 FFI 表，见 S6 评估 §3.3）。
//!
//! 读回是**增强**：单条坏注释跳过并计数，不影响打开文档。

mod index;
mod pages;
pub(crate) use pages::PageData;
mod rich_text;
pub use index::CheckedIndex;

use std::ffi::{c_uint, c_ulong, c_void, CString};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use pdfcore::annotation::{Annotation, AnnotationKind};
use pdfcore::prelude::{PageIndex, Point, Rect};

use crate::writeback::{
    read_marker, Ffi, FsPointF, FsQuadPointsF, FsRectF, ANNOT_HIGHLIGHT, ANNOT_INK,
    ANNOT_STRIKEOUT, ANNOT_TEXT, ANNOT_UNDERLINE,
};

/// 一条从 PDF 读回的注释（与模型解耦：id 可能缺失，由调用方决定合并策略）。
#[derive(Debug, Clone, PartialEq)]
pub struct ReadAnnotation {
    /// 原始 /Annots 数组下标，包括隐藏条目和其他类型。
    pub array_index: usize,
    /// 所在页。
    pub page: PageIndex,
    /// `/NM = pd-fr:<id>` 里的 id；外部注释为 `None`。
    pub id: Option<u64>,
    /// 种类与几何（未旋转页面空间）。
    pub kind: AnnotationKind,
    /// 颜色。
    pub color: [u8; 3],
    /// PDFium 和普通外观流均未给出颜色，目前使用种类默认色。
    pub color_is_default: bool,
    /// 透明度（`/CA`；缺省用种类默认值）。
    pub opacity: f32,
    /// `/Contents`（空串视为无正文）。
    pub body: Option<String>,
    /// 无普通正文时从 /RC 提取的只读文字，绝不能作为 /Contents 写回。
    pub rich_preview: Option<std::sync::Arc<str>>,
    /// `/T` 作者（外部注释可能有）。
    pub author: Option<String>,
    /// `/CreationDate`（Unix 秒，UTC）；解析失败为 `None`。
    pub created: Option<i64>,
    /// `/M`（Unix 秒，UTC）。
    pub modified: Option<i64>,
    /// 墨迹的**全部** path（S6b：外部注释可能多条 path；`kind` 里只放第一条）。
    pub ink_strokes: Vec<Vec<Point>>,
}

/// 一次读回的结果。
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Readback {
    /// 每页原始条目数。None 表示加载、计数或读取条目失败，Some(0) 才是空数组。
    pub page_counts: Vec<Option<usize>>,
    /// 读到的注释。
    pub annotations: Vec<ReadAnnotation>,
    /// 加载失败的页、无法读取或几何读取不完整的注释数。
    pub skipped: usize,
    /// 外部多笔迹注释里的额外 path 总数（信息性；S6b 会把所有 path 都读进 `ink_strokes`）。
    pub extra_ink_strokes: usize,
}

/// 单次打开任务的取消标记和当前扫描页。进度不持有任何 PDFium 句柄。
#[derive(Default)]
pub struct ScanControl {
    cancelled: AtomicBool,
    page: AtomicU32,
    total: AtomicU32,
}

impl ScanControl {
    /// 当前页完成后退出。取消不可撤销。
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    /// 是否应丢弃本次候选结果。
    pub fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    /// 从 1 开始的当前页和总页数，尚未开始时返回 None。
    pub fn progress(&self) -> Option<(u32, u32)> {
        let page = self.page.load(Ordering::Acquire);
        (page != 0).then(|| (page, self.total.load(Ordering::Relaxed)))
    }
}

/// 打开 `path`，逐页读回五种注释；`password` 用于加密文档。
pub fn read(path: &Path, password: Option<&str>) -> Result<Readback, String> {
    read_source(
        pdfcore::prelude::Source::Path(path),
        password,
        None,
        None,
        &[],
    )
}

/// 从会话快照读回注释，避免路径在解析索引后指向另一份文件。
pub fn read_bytes(bytes: &[u8], password: Option<&str>) -> Result<Readback, String> {
    read_source(
        pdfcore::prelude::Source::Bytes(bytes),
        password,
        None,
        None,
        &[],
    )
}

pub(crate) fn read_with_pages(
    bytes: &[u8],
    password: Option<&str>,
    pages: &mut PageData,
    control: &ScanControl,
) -> Result<Readback, String> {
    read_source(
        pdfcore::prelude::Source::Bytes(bytes),
        password,
        Some(pages),
        Some(control),
        &[],
    )
}

/// 仅普通打开可用。跳过项来自当前对象索引与已验证的原生导航配对。
pub(crate) fn read_selected(
    bytes: &[u8],
    control: &ScanControl,
    navigation_counts: &[Option<usize>],
) -> Result<Readback, String> {
    read_source(
        pdfcore::prelude::Source::Bytes(bytes),
        None,
        None,
        Some(control),
        navigation_counts,
    )
}

fn read_source(
    source: pdfcore::prelude::Source<'_>,
    password: Option<&str>,
    pages: Option<&mut PageData>,
    control: Option<&ScanControl>,
    navigation_counts: &[Option<usize>],
) -> Result<Readback, String> {
    use pdfcore::prelude::Source;
    crate::library::pdfium().map_err(|error| error.to_string())?;
    let ffi = Ffi::load().map_err(|error| error.to_string())?;
    let c_password = match password {
        Some(password) => Some(CString::new(password).map_err(|_| "密码含 NUL 字节".to_string())?),
        None => None,
    };
    unsafe {
        let password = c_password.as_ref().map_or(std::ptr::null(), |p| p.as_ptr());
        let document = match source {
            Source::Path(path) => {
                let path = CString::new(path.to_string_lossy().as_ref())
                    .map_err(|_| "路径含 NUL 字节".to_string())?;
                (ffi.load_document)(path.as_ptr(), password)
            }
            // bytes 的借用覆盖整个同步读回，直到下方 close_document 释放句柄。
            Source::Bytes(bytes) => {
                (ffi.load_mem_document)(bytes.as_ptr().cast(), bytes.len(), password)
            }
        };
        if document.is_null() {
            return Err("打不开 PDF（密码错误或文件损坏）".into());
        }
        let collector = pages.and_then(|out| pages::Collector::new(&ffi._library, out));
        let result = read_document(&ffi, document, collector, control, navigation_counts);
        (ffi.close_document)(document);
        result
    }
}

unsafe fn read_document(
    ffi: &Ffi,
    document: *mut c_void,
    mut collector: Option<pages::Collector<'_>>,
    control: Option<&ScanControl>,
    navigation_counts: &[Option<usize>],
) -> Result<Readback, String> {
    let page_count = (ffi.page_count)(document);
    if page_count <= 0 {
        return Err("注释读回无法取得有效页数".into());
    }
    let mut out = Readback::default();
    if let Some(control) = control {
        control.total.store(page_count as u32, Ordering::Relaxed);
    }
    for page_index in 0..page_count {
        if let Some(control) = control {
            // 上一页的全部句柄已经归还。read_source 仍负责关闭文档。
            if control.cancelled() {
                return Err("已取消页面扫描".into());
            }
            control.page.store(page_index as u32 + 1, Ordering::Release);
        }
        if let Some(&Some(count)) = navigation_counts.get(page_index as usize) {
            out.page_counts.push(Some(count));
            continue;
        }
        let skipped = out.skipped;
        let page = (ffi.load_page)(document, page_index);
        if page.is_null() {
            out.page_counts.push(None);
            out.skipped += 1;
            continue;
        }
        if let Some(collector) = &mut collector {
            collector.collect(document, page);
        }
        let count = (ffi.annot_count)(page);
        if count < 0 {
            out.skipped += 1;
        }
        for annot_index in 0..count {
            let annot = (ffi.get_annot)(page, annot_index);
            if annot.is_null() {
                out.skipped += 1;
                continue;
            }
            if let Some(annotation) = read_annotation(
                ffi,
                annot,
                PageIndex::new(page_index as u32),
                annot_index as usize,
                &mut out,
            ) {
                out.annotations.push(annotation);
            }
            (ffi.close_annot)(annot);
        }
        out.page_counts
            .push((out.skipped == skipped).then_some(count as usize));
        (ffi.close_page)(page);
    }
    Ok(out)
}

unsafe fn read_annotation(
    ffi: &Ffi,
    annot: *mut c_void,
    page: PageIndex,
    array_index: usize,
    out: &mut Readback,
) -> Option<ReadAnnotation> {
    // 隐藏 / 不显示的不读（位 2 = Hidden，位 6 = NoView）
    let flags = (ffi.get_flags)(annot);
    if flags & 0b10 != 0 || flags & 0b100000 != 0 {
        return None;
    }
    let subtype = (ffi.get_subtype)(annot) as c_uint;
    if !matches!(
        subtype,
        ANNOT_HIGHLIGHT | ANNOT_UNDERLINE | ANNOT_STRIKEOUT | ANNOT_INK | ANNOT_TEXT
    ) {
        return None; // 链接、Widget、Popup、Squiggly 等：不读
    }

    let mut ink_strokes: Vec<Vec<Point>> = Vec::new();
    let kind = match subtype {
        ANNOT_HIGHLIGHT | ANNOT_UNDERLINE | ANNOT_STRIKEOUT => {
            let (quads, complete) = read_quads(ffi, annot);
            if !complete {
                out.skipped += 1;
            }
            if quads.is_empty() {
                return None;
            }
            match subtype {
                ANNOT_HIGHLIGHT => AnnotationKind::Highlight { quads },
                ANNOT_UNDERLINE => AnnotationKind::Underline { quads },
                _ => AnnotationKind::StrikeOut { quads },
            }
        }
        ANNOT_TEXT => {
            let mut rect = FsRectF::default();
            if (ffi.get_rect)(annot, &mut rect) == 0 {
                out.skipped += 1;
                return None;
            }
            let left = rect.left.min(rect.right);
            let right = rect.left.max(rect.right);
            let bottom = rect.bottom.min(rect.top);
            let top = rect.bottom.max(rect.top);
            if !(right > left && top > bottom) {
                out.skipped += 1;
                return None;
            }
            AnnotationKind::Note {
                rect: Rect::new(left, bottom, right - left, top - bottom),
            }
        }
        _ => {
            let (strokes, complete) = read_ink(ffi, annot);
            if !complete {
                out.skipped += 1;
            }
            ink_strokes = strokes;
            let points = ink_strokes.first().cloned()?;
            if ink_strokes.len() > 1 {
                out.extra_ink_strokes += ink_strokes.len() - 1;
            }
            let mut horizontal = 0.0;
            let mut vertical = 0.0;
            let mut width = 0.0;
            let width = if (ffi.get_border)(annot, &mut horizontal, &mut vertical, &mut width) != 0
                && width.is_finite()
                && width > 0.0
            {
                width
            } else {
                2.0 // 外部注释常常没有 /BS；用我们的默认笔宽
            };
            AnnotationKind::Ink { points, width }
        }
    };

    // 用模型的构造函数做一次几何校验；顺手拿到种类默认色/透明度作回退。
    let Some(model) = Annotation::new(page, kind.clone()) else {
        out.skipped += 1;
        return None;
    };
    let id = read_marker(ffi, annot);
    let (color, opacity) = read_color_and_opacity(ffi, annot, &model);

    let body = read_string(ffi, annot, "Contents");
    let rich_preview = if body.as_deref().is_none_or(|s| s.trim().is_empty()) {
        read_string(ffi, annot, "RC")
            .and_then(|xml| rich_text::extract(&xml))
            .map(Into::into)
    } else {
        None
    };
    Some(ReadAnnotation {
        array_index,
        author: read_string(ffi, annot, "T"),
        created: read_string(ffi, annot, "CreationDate").and_then(|text| parse_pdf_date(&text)),
        modified: read_string(ffi, annot, "M").and_then(|text| parse_pdf_date(&text)),
        page,
        id,
        kind,
        color: color.unwrap_or(model.color),
        color_is_default: color.is_none(),
        opacity,
        body,
        rich_preview,
        ink_strokes,
    })
}

/// 颜色/透明度：颜色先 `GetColor`（带 AP 时它必失败），失败再从外观流解析 `RG/rg/G/g`；
/// 不透明度从注释字典读，显式 100% 与未提供值分开处理，与 /NM 的来源无关。
unsafe fn read_color_and_opacity(
    ffi: &Ffi,
    annot: *mut c_void,
    model: &Annotation,
) -> (Option<[u8; 3]>, f32) {
    let mut red = 0u32;
    let mut green = 0u32;
    let mut blue = 0u32;
    let mut alpha = 0u32;
    let color = if (ffi.get_color)(annot, 0, &mut red, &mut green, &mut blue, &mut alpha) != 0 {
        Some([clamp_byte(red), clamp_byte(green), clamp_byte(blue)])
    } else {
        read_ap(ffi, annot).as_deref().and_then(appearance_color)
    };

    let opacity = read_number(ffi, annot, "CA")
        .map(|value| value.clamp(0.0, 1.0))
        .unwrap_or(model.opacity);
    (color, opacity)
}

unsafe fn read_number(ffi: &Ffi, annot: *mut c_void, key: &str) -> Option<f32> {
    let key = CString::new(key).ok()?;
    if (ffi.has_key)(annot, key.as_ptr()) == 0 {
        return None;
    }
    let mut value = 0.0f32;
    if (ffi.get_number_value)(annot, key.as_ptr(), &mut value) == 0 {
        return None;
    }
    value.is_finite().then_some(value)
}

/// 读 AP 内容流：**UTF-16LE**（`FPDFAnnot_GetAP` 的文档语义，不是字节流）。
unsafe fn read_ap(ffi: &Ffi, annot: *mut c_void) -> Option<String> {
    let bytes = (ffi.get_ap)(annot, 0, std::ptr::null_mut(), 0);
    // 2 = "没有这个 appearance mode"（只有 UTF-16 的 BOM/NUL），视为无 AP
    if bytes <= 2 {
        return None;
    }
    let units = bytes as usize / 2 + 1;
    let mut buffer = vec![0u16; units];
    let written = (ffi.get_ap)(
        annot,
        0,
        buffer.as_mut_ptr() as *mut c_void,
        (buffer.len() * 2) as c_ulong,
    );
    if written == 0 {
        return None;
    }
    let units = (written as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..units]);
    let text = text.trim_end_matches('\0').to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 取**最后一个**颜色算子；alpha 由 `read_number("CA")` 负责。
fn appearance_color(content: &str) -> Option<[u8; 3]> {
    let tokens: Vec<&str> = content.split_whitespace().collect();
    let mut color: Option<[u8; 3]> = None;
    for (index, token) in tokens.iter().enumerate() {
        match *token {
            "RG" | "rg" if index >= 3 => {
                if let (Some(r), Some(g), Some(b)) = (
                    unit(tokens[index - 3]),
                    unit(tokens[index - 2]),
                    unit(tokens[index - 1]),
                ) {
                    color = Some([r, g, b]);
                }
            }
            "G" | "g" if index >= 1 => {
                if let Some(gray) = unit(tokens[index - 1]) {
                    color = Some([gray, gray, gray]);
                }
            }
            _ => {}
        }
    }
    color
}

fn number(token: &str) -> Option<f32> {
    token.parse::<f32>().ok().filter(|value| value.is_finite())
}

fn unit(token: &str) -> Option<u8> {
    number(token).map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8)
}

unsafe fn read_quads(ffi: &Ffi, annot: *mut c_void) -> (Vec<Rect>, bool) {
    let count = (ffi.count_attachment_points)(annot);
    let mut quads = Vec::new();
    for index in 0..count {
        let mut quad = FsQuadPointsF::default();
        if (ffi.get_attachment_points)(annot, index, &mut quad) == 0 {
            continue;
        }
        let xs = [quad.x1, quad.x2, quad.x3, quad.x4];
        let ys = [quad.y1, quad.y2, quad.y3, quad.y4];
        if !xs.iter().chain(ys.iter()).all(|value| value.is_finite()) {
            continue;
        }
        let left = xs.iter().copied().fold(f32::INFINITY, f32::min);
        let right = xs.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let bottom = ys.iter().copied().fold(f32::INFINITY, f32::min);
        let top = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        if right > left && top > bottom {
            quads.push(Rect::new(left, bottom, right - left, top - bottom));
        }
    }
    let complete = !quads.is_empty() && quads.len() == count;
    (quads, complete)
}

/// 读出所有 path（S6b：外部墨迹可能一条注释多条 path）。
unsafe fn read_ink(ffi: &Ffi, annot: *mut c_void) -> (Vec<Vec<Point>>, bool) {
    let paths = (ffi.ink_list_count)(annot);
    let mut complete = paths > 0;
    let mut strokes = Vec::new();
    for path_index in 0..paths {
        let count = (ffi.ink_list_path)(annot, path_index, std::ptr::null_mut(), 0);
        if count < 2 {
            continue;
        }
        let mut buffer = vec![FsPointF { x: 0.0, y: 0.0 }; count as usize];
        let written = (ffi.ink_list_path)(annot, path_index, buffer.as_mut_ptr(), count);
        buffer.truncate(written as usize);
        let points: Vec<Point> = buffer
            .iter()
            .filter(|point| point.x.is_finite() && point.y.is_finite())
            .map(|point| Point::new(point.x, point.y))
            .collect();
        complete &= points.len() == count as usize && written == count;
        if points.len() >= 2 {
            strokes.push(points);
        }
    }
    complete &= strokes.len() == paths as usize;
    (strokes, complete)
}

unsafe fn read_string(ffi: &Ffi, annot: *mut c_void, key: &str) -> Option<String> {
    // 只限制附加的富文本预览，不改变原有正文、作者等字段的读取。
    let rich = key == "RC";
    let key = CString::new(key).ok()?;
    let bytes = (ffi.get_string)(annot, key.as_ptr(), std::ptr::null_mut(), 0);
    if bytes <= 2 || (rich && bytes > 1024 * 1024) {
        return None;
    }
    let units = bytes as usize / 2 + 1;
    let mut buffer = vec![0u16; units];
    let written = (ffi.get_string)(
        annot,
        key.as_ptr(),
        buffer.as_mut_ptr(),
        (buffer.len() * 2) as c_ulong,
    );
    if written == 0 {
        return None;
    }
    let units = (written as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..units]);
    let text = text.trim_end_matches('\0').to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

/// 解析 PDF 日期字符串（`D:YYYYMMDDHHmmSS+HH'mm'` / `D:...Z` / 允许 `-` 分隔与缺字段）。
///
/// 返回 Unix 秒（UTC）。时区偏移会折进去，所以不同来源的注释可以放在同一条时间轴上。
pub fn parse_pdf_date(text: &str) -> Option<i64> {
    let trimmed = text.trim();
    let body = trimmed.strip_prefix("D:").unwrap_or(trimmed);
    let bytes = body.as_bytes();
    let mut date_end = body.len();
    let mut offset_minutes = 0i64;
    if let Some(position) = body.find(['Z', 'z']) {
        date_end = position;
    } else {
        // 从第 8 个字符之后找 '+'/'-'：避免把 2026-10-31 里的连字符当成时区。
        for index in 8..bytes.len() {
            if bytes[index] == b'+' || bytes[index] == b'-' {
                date_end = index;
                let sign = if bytes[index] == b'+' { 1 } else { -1 };
                let tail = &body[index + 1..];
                let digits: String = tail.chars().filter(char::is_ascii_digit).collect();
                if digits.len() >= 2 {
                    let hours: i64 = digits[0..2].parse().ok()?;
                    let minutes: i64 = if digits.len() >= 4 {
                        digits[2..4].parse().ok()?
                    } else {
                        0
                    };
                    offset_minutes = sign * (hours * 60 + minutes);
                }
                break;
            }
        }
    }
    let digits: String = body[..date_end]
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let number = |start: usize, len: usize| -> Option<i64> {
        if digits.len() < start + len {
            None
        } else {
            digits[start..start + len].parse().ok()
        }
    };
    let year = number(0, 4)?;
    let month = number(4, 2).unwrap_or(1);
    let day = number(6, 2).unwrap_or(1);
    let hour = number(8, 2).unwrap_or(0);
    let minute = number(10, 2).unwrap_or(0);
    let second = number(12, 2).unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(
        days_from_civil(year, month as u32, day as u32) * 86_400
            + hour * 3_600
            + minute * 60
            + second
            - offset_minutes * 60,
    )
}

/// 公历日期 → 距 1970-01-01 的天数（Howard Hinnant 的 `days_from_civil`）。
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let shifted_month = (i64::from(month) + 9) % 12;
    let day_of_year = (153 * shifted_month + 2) / 5 + i64::from(day) - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn clamp_byte(value: c_uint) -> u8 {
    value.min(255) as u8
}
