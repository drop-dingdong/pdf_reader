//! 从 PDF 字节里解析页面顺序与每页注释的对象号 `(num, gen)`。
//!
//! 解析页和注释索引：
//! * 扫直接对象 + ObjStm（FlateDecode）里的对象；
//! * 从 trailer `/Root` 沿 `/Pages` → `/Kids` 走页面树，得到页序；
//! * 读每页 `/Annots` 及备用的注释颜色，能拿到的引用返回 `Some((num, gen))`，内联字典返回 `None`。
//!
//! 不依赖 PDFium；解析失败返回错误，调用方决定是否退回“无对象号”。

mod protection;
mod style_links;
pub use protection::AnnotationProtection;

use crate::pdf_compact::{Entry, Parsed};
use crate::pdf_dict::{field_range, fields, name_is, unique_range};
use std::borrow::Cow;
use std::collections::HashMap;

use flate2::read::ZlibDecoder;
use std::io::Read;

/// PDF 版本（用于注释能力判断；只比较主/次版本）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PdfVersion {
    /// 主版本，例如 1、2。
    pub major: u8,
    /// 次版本，例如 4、5、7。
    pub minor: u8,
}

impl PdfVersion {
    /// 1.5：本软件开始支持注释编辑的版本边界。
    pub const ANNOTATION_MIN: Self = Self { major: 1, minor: 5 };

    /// 从 `%PDF-1.x` 文件头读取版本。
    pub fn from_header(pdf: &[u8]) -> Option<Self> {
        let start = find_from(pdf, 0, b"%PDF-")? + b"%PDF-".len();
        let end = pdf[start..]
            .iter()
            .position(|byte| !byte.is_ascii_digit() && *byte != b'.')
            .map(|offset| start + offset)
            .unwrap_or(pdf.len());
        Self::parse(&pdf[start..end])
    }

    /// 从任意 `1.7` / `2.0` 文本解析。
    pub fn parse(text: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(text).ok()?;
        let (major, minor) = text.split_once('.')?;
        let minor = minor.split(|ch: char| !ch.is_ascii_digit()).next()?;
        Some(Self {
            major: major.parse().ok()?,
            minor: minor.parse().ok()?,
        })
    }

    /// 有效版本：文件头与 Catalog `/Version` 取较高者（Catalog 可覆盖文件头）。
    pub fn document(pdf: &[u8]) -> Option<Self> {
        let header = Self::from_header(pdf);
        let catalog = find_from(pdf, 0, b"/Version").and_then(|index| {
            let mut cursor = index + b"/Version".len();
            skip_space(pdf, &mut cursor);
            if pdf.get(cursor) == Some(&b'/') {
                cursor += 1;
            }
            Self::parse(&pdf[cursor..])
        });
        match (header, catalog) {
            (Some(header), Some(catalog)) => Some(header.max(catalog)),
            (Some(header), None) => Some(header),
            (None, Some(catalog)) => Some(catalog),
            (None, None) => None,
        }
    }

    /// 是否低于注释支持边界。
    pub fn below_annotation_support(self) -> bool {
        self < Self::ANNOTATION_MIN
    }

    /// 用于信息栏/诊断的文本。
    pub fn label(self) -> String {
        format!("{}.{}", self.major, self.minor)
    }
}

/// 注释的对象号 + generation。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PdfObjectRef {
    /// 对象号。
    pub num: u32,
    /// generation。
    pub gen: u16,
}

/// 一个页对象（用于删除时重写 `/Annots`）。
#[derive(Debug, Clone)]
pub(crate) struct PageObject<'a> {
    pub reference: PdfObjectRef,
    pub dict: &'a [u8],
    pub annots: PageAnnotations,
}

/// 页面 `/Annots` 里的一条（包括 Popup 等不支持的子类型）。
#[derive(Debug, Clone, Copy)]
pub struct PageAnnot {
    /// 独立对象引用；内联字典为 `None`。
    pub reference: Option<PdfObjectRef>,
    /// PDF 子类型编号（Highlight=9、Underline=10、StrikeOut=12、Ink=15、Popup=16）；
    /// 未知/无 `/Subtype` 为 `None`。
    pub subtype: Option<u32>,
    /// 本程序写入的直接字符串标记。
    pub marker: Option<u64>,
    /// `/Popup` 子对象引用。
    pub popup: Option<PdfObjectRef>,
    /// 顶层 `/C` 的灰度或 RGB 颜色，仅用于核对成功后的颜色回退。
    pub color: Option<[u8; 3]>,
    /// 墨迹的 /BS /W，存在时优先于 /Border。
    pub ink_width: Option<f32>,
    /// 顶层富文本正文。纯文本编辑须明确提示格式变化。
    pub rich_text: bool,
    /// 未加密的间接 /RC 数据流字典在当前快照中的起点。配对后才读取 XML。
    pub rich_stream_start: Option<usize>,
    /// PDF 标志及富文本对操作的限制。
    pub protection: AnnotationProtection,
    /// 回复或分组指向的原注释。
    pub reply_to: Option<PdfObjectRef>,
    /// 有 /IRT 且 /RT 是普通回复或缺省。分组及歧义类型不能折叠到讨论串。
    pub ordinary_reply: bool,
    /// 样式字段和外观能否按本程序的格式更新。仍需核对权限、身份及关联。
    pub editable_style: bool,
    /// Hidden/NoView 等不显示标志。
    pub hidden: bool,
}

impl PageAnnot {
    /// 读回配对、页内位置更新和撤销恢复必须使用同一组可见注释。
    pub fn visible_supported(&self) -> bool {
        !self.hidden && matches!(self.subtype, Some(1 | 9 | 10 | 12 | 15))
    }
}

struct RawObject<'a> {
    // 直接对象借用输入。对象流内的条目只复制自身，释放解压后的整段数据。
    bytes: Cow<'a, [u8]>,
    // 仅 ObjStm 需要流内容。在解析该流时才解压，之后只保留字典。
    stream: Option<std::ops::Range<usize>>,
}

/// 每页的 `/Annots` 条目：`Some(ref)` 是独立对象，`None` 是内联字典。
pub fn page_annotation_refs(pdf: &[u8]) -> Result<Vec<Vec<Option<PdfObjectRef>>>, String> {
    Ok(page_annotations(pdf)?
        .into_iter()
        .map(|page| page.into_iter().map(|entry| entry.reference).collect())
        .collect())
}

/// 每页的 `/Annots` 条目（含 subtype/Popup/隐藏标志）。
pub fn page_annotations(pdf: &[u8]) -> Result<Vec<Vec<PageAnnot>>, String> {
    annotation_index(pdf)?.into_iter().collect()
}

/// 页面树完整时，允许单页索引失败而不丢失其他页。
pub type PageAnnotations = Result<Vec<PageAnnot>, String>;

/// 外层错误为页树不可用，内层错误只影响对应的一页。
pub fn annotation_index(pdf: &[u8]) -> Result<Vec<PageAnnotations>, String> {
    ObjectIndex::new(pdf).annotation_index()
}

/// 索引只属于构造它的不可变 PDF 字节。增量追加后必须从新字节重新构建。
pub(crate) struct ObjectIndex<'a> {
    pdf: &'a [u8],
    objects: HashMap<PdfObjectRef, RawObject<'a>>,
    directory: Result<Parsed, String>,
}

impl<'a> ObjectIndex<'a> {
    pub(crate) fn new(pdf: &'a [u8]) -> Self {
        let mut objects = HashMap::new();
        let directory = Parsed::parse(pdf).map_err(|e| e.to_string());
        if let Ok(xref) = &directory {
            scan_objects(pdf, &mut objects, xref);
            scan_object_streams(pdf, &mut objects, xref);
        }
        Self {
            pdf,
            objects,
            directory,
        }
    }

    // 只在写入时核对未登记的高编号对象。
    pub(crate) fn trailer(&self) -> Result<Trailer, String> {
        let directory = self.directory.as_ref().map_err(Clone::clone)?;
        if directory.encrypted {
            return Err("不支持对加密 PDF 追加修订".into());
        }
        let (num, gen) = directory.root.ok_or("交叉引用链缺少 /Root")?;
        let root = PdfObjectRef { num, gen };
        if self.dict(root).is_none() {
            return Err("交叉引用链中的根对象不可用".into());
        }
        let highest = directory
            .entries
            .keys()
            .next_back()
            .copied()
            .unwrap_or(0)
            .max(highest_object_number(self.pdf));
        let size = directory
            .size_hint
            .max(highest.checked_add(1).ok_or("PDF 对象号溢出")?);
        Ok(Trailer {
            root,
            info: directory.info,
            id: directory.id.clone(),
            size,
            startxref: directory.startxref,
        })
    }

    pub(crate) fn object_body(&self, r: PdfObjectRef) -> Option<&[u8]> {
        let Entry::InFile { gen, offset } = *self.directory.as_ref().ok()?.entries.get(&r.num)?
        else {
            return None;
        };
        if r.gen != gen {
            return None;
        }
        let start = crate::pdf_compact::object_body_start(self.pdf, r.num, gen, offset).ok()?;
        self.pdf.get(start..)
    }

    pub(crate) fn bytes(&self) -> &'a [u8] {
        self.pdf
    }

    pub(crate) fn dict(&self, reference: PdfObjectRef) -> Option<&[u8]> {
        let bytes = self.objects.get(&reference)?.bytes.as_ref();
        bytes.starts_with(b"<<").then_some(bytes)
    }

    pub(crate) fn array(&self, reference: PdfObjectRef) -> Option<&[u8]> {
        self.objects
            .get(&reference)?
            .bytes
            .strip_prefix(b"[")?
            .strip_suffix(b"]")
    }

    pub(crate) fn annotation_index(&self) -> Result<Vec<PageAnnotations>, String> {
        let mut pages: Vec<_> = self
            .page_objects()?
            .into_iter()
            .map(|page| page.annots)
            .collect();
        style_links::restrict(self, &mut pages);
        Ok(pages)
    }

    pub(crate) fn page_objects(&self) -> Result<Vec<PageObject<'_>>, String> {
        let (num, gen) = self
            .directory
            .as_ref()
            .map_err(Clone::clone)?
            .root
            .ok_or("找不到 /Root")?;
        let root = PdfObjectRef { num, gen };
        let pages_ref =
            get_ref(self, root, b"/Pages").ok_or_else(|| "找不到 /Pages".to_string())?;
        let mut out = Vec::new();
        walk_page_objects(self, pages_ref, 0, &mut out)?;
        Ok(out)
    }
}

fn walk_page_objects<'a>(
    index: &'a ObjectIndex<'_>,
    reference: PdfObjectRef,
    depth: usize,
    out: &mut Vec<PageObject<'a>>,
) -> Result<(), String> {
    if depth > 64 {
        return Err("页面树太深".to_string());
    }
    let dict = index
        .dict(reference)
        .ok_or_else(|| format!("页面对象 {reference:?} 不存在"))?;
    if is_name(dict, b"/Type", b"/Pages") {
        for kid in refs_for(dict, b"/Kids", index).ok_or_else(|| "Pages 缺 /Kids".to_string())? {
            walk_page_objects(index, kid, depth + 1, out)?;
        }
        return Ok(());
    }
    // PDFium 增量写出的页对象可能省略 `/Type /Page`；页树 `/Kids` 下
    // 非 `/Pages` 的节点按页处理。
    out.push(PageObject {
        reference,
        dict,
        annots: annots_of(dict, index),
    });
    Ok(())
}

/// PDF trailer 的关键字段（用于追加增量更新）。
#[derive(Debug)]
pub(crate) struct Trailer {
    pub root: PdfObjectRef,
    pub info: Option<(u32, u16)>,
    pub id: Option<Vec<u8>>,
    pub size: u32,
    pub startxref: usize,
}

/// 扫描文件里出现过的最大对象号（含 xref stream 自身等未进入新 xref 的对象）。
///
/// 增量写回只追加新对象，但 `/Size` 必须覆盖**所有现存对象**；只取上一个
/// trailer 的 `/Size` 会在原文件含更高编号对象（常见于 xref stream）时写出
/// 非法 `/Size`，Adobe 等严格阅读器会拒绝后续页面/注释。
pub(crate) fn highest_object_number(pdf: &[u8]) -> u32 {
    let mut highest = 0;
    let mut cursor = 0;
    while let Some(found) = find_from(pdf, cursor, b" obj") {
        let mut line_start = found;
        while line_start > 0 && pdf[line_start - 1] != b'\n' && pdf[line_start - 1] != b'\r' {
            line_start -= 1;
        }
        let header = String::from_utf8_lossy(&pdf[line_start..found]);
        if let Some(token) = header.split_whitespace().next() {
            if let Ok(number) = token.parse::<u32>() {
                highest = highest.max(number);
            }
        }
        cursor = found + 4;
    }
    highest
}

fn annots_of(dict: &[u8], index: &ObjectIndex<'_>) -> PageAnnotations {
    let Some(range) = field_range(dict, b"Annots")? else {
        return Ok(Vec::new());
    };
    let value = &dict[range];
    let array = if value.starts_with(b"[") {
        &value[1..value.len() - 1]
    } else if value == b"null" {
        return Ok(Vec::new());
    } else {
        let r = parse_ref_at(value, &mut 0).ok_or("页 /Annots 不是数组或引用")?;
        index.array(r).ok_or("找不到 /Annots 数组对象")?
    };
    let mut out = Vec::new();
    let mut cursor = 0;
    loop {
        skip_space(array, &mut cursor);
        if cursor == array.len() {
            break;
        }
        let (reference, entry) = if array[cursor..].starts_with(b"<<") {
            let start = cursor;
            cursor = balanced_end(array, cursor).ok_or("注释字典不完整")?;
            (None, &array[start..cursor])
        } else {
            let r = parse_ref_at(array, &mut cursor).ok_or("注释数组条目无法识别")?;
            (Some(r), index.dict(r).ok_or("找不到注释对象")?)
        };
        out.push(annotation_entry(reference, entry, index)?);
    }
    // /Popup 不能把链接或另一条普通注释变成连带删除目标。
    for item in &out {
        if let Some(popup) = item.popup {
            let child = index.dict(popup).ok_or("找不到 /Popup 子对象")?;
            if annotation_entry(Some(popup), child, index)?.subtype != Some(16) {
                return Err("/Popup 指向非弹窗对象".into());
            }
        }
    }
    Ok(out)
}

fn annotation_entry(
    reference: Option<PdfObjectRef>,
    dict: &[u8],
    index: &ObjectIndex<'_>,
) -> Result<PageAnnot, String> {
    let entries = fields(dict)?;
    let value = |key: &[u8]| unique_range(&entries, key).map(|range| range.map(|r| &dict[r]));
    let subtype = match value(b"Subtype")? {
        None => None,
        Some(raw) => {
            let name = raw.strip_prefix(b"/").ok_or("注释子类型不是直接名称")?;
            [
                (b"Text".as_slice(), 1),
                (b"Highlight", 9),
                (b"Underline", 10),
                (b"StrikeOut", 12),
                (b"Ink", 15),
                (b"Popup", 16),
            ]
            .into_iter()
            .find(|(k, _)| name_is(name, k))
            .map(|(_, code)| code)
        }
    };
    let flags = match value(b"F")? {
        None | Some(b"null") => 0,
        Some(raw) => std::str::from_utf8(raw)
            .ok()
            .and_then(|s| s.parse::<i64>().ok())
            .ok_or("注释标志不完整")?,
    };
    let popup = value(b"Popup")?.and_then(|v| parse_ref_at(v, &mut 0));
    let marker = value(b"NM")?.and_then(direct_marker);
    // 颜色并不参与对象身份判定。缺失、重复或无法解析时仍允许配对。
    let color = value(b"C")
        .ok()
        .flatten()
        .and_then(|v| annotation_color(v, index));
    let ink_width = if subtype == Some(15) {
        value(b"BS")
            .ok()
            .flatten()
            .and_then(|bs| border_width(bs, index))
    } else {
        None
    };
    let rich_text = entries
        .iter()
        .any(|f| name_is(f.key, b"RC") && &dict[f.value.clone()] != b"null");
    let contents = if rich_text {
        value(b"Contents").ok().flatten()
    } else {
        None
    };
    let rich_stream_start = if rich_text {
        value(b"RC")
            .ok()
            .flatten()
            .and_then(|v| parse_ref_at(v, &mut 0))
            .and_then(|r| {
                let xref = index.directory.as_ref().ok()?;
                let Entry::InFile { gen, offset } = *xref.entries.get(&r.num)? else {
                    return None;
                };
                if xref.encrypted || gen != r.gen || index.dict(r).is_none() {
                    return None;
                }
                crate::pdf_compact::object_body_start(index.pdf, r.num, r.gen, offset).ok()
            })
    } else {
        None
    };
    let reply_to = match value(b"IRT")? {
        None | Some(b"null") => None,
        Some(v) => Some(parse_ref_at(v, &mut 0).ok_or("注释 /IRT 不是对象引用")?),
    };
    let mut entry = PageAnnot {
        editable_style: false,
        rich_stream_start,
        ink_width,
        rich_text,
        protection: AnnotationProtection::new(flags, rich_text, contents),
        reply_to,
        ordinary_reply: reply_to.is_some() && style_links::ordinary_reply(dict),
        color,
        reference,
        subtype,
        popup,
        hidden: flags & (2 | 32) != 0,
        marker,
    };
    if marker.is_some() && reference.is_some() && entry.visible_supported() {
        entry.editable_style = crate::pdf_patch::editable_style(index, &entry, dict, &entries);
    }
    Ok(entry)
}

/// 缺失或不支持的样式保留 PDFium 的回退值。只读直接数值，不扫描嵌套键。
fn border_width(bs: &[u8], index: &ObjectIndex<'_>) -> Option<f32> {
    let dict = if bs.starts_with(b"<<") {
        bs
    } else {
        index.dict(parse_ref_at(bs, &mut 0)?)?
    };
    let token = &dict[field_range(dict, b"W").ok()??];
    if !token.iter().all(|c| matches!(c, b'0'..=b'9' | b'.' | b'+')) {
        return None;
    }
    let width: f32 = std::str::from_utf8(token).ok()?.parse().ok()?;
    (width.is_finite() && width > 0.0).then_some(width)
}

/// 只接受 DeviceGray 和 DeviceRGB。空数组表示无颜色，CMYK 不能截取前三项当作 RGB。
fn annotation_color(value: &[u8], index: &ObjectIndex<'_>) -> Option<[u8; 3]> {
    let array = if let Some(array) = value.strip_prefix(b"[") {
        array.strip_suffix(b"]")?
    } else {
        index.array(parse_ref_at(value, &mut 0)?)?
    };
    let mut cursor = 0;
    let mut rgb = [0; 3];
    for (i, channel) in rgb.iter_mut().enumerate() {
        skip_space(array, &mut cursor);
        if i == 1 && cursor == array.len() {
            return Some([rgb[0]; 3]);
        }
        let start = cursor;
        while cursor < array.len() && !is_delimiter(array[cursor]) {
            cursor += 1;
        }
        let token = &array[start..cursor];
        if !token
            .iter()
            .all(|c| matches!(c, b'0'..=b'9' | b'.' | b'-' | b'+'))
        {
            return None;
        }
        let value: f32 = std::str::from_utf8(token).ok()?.parse().ok()?;
        if !(0.0..=1.0).contains(&value) {
            return None;
        }
        *channel = (value * 255.0).round() as u8;
    }
    skip_space(array, &mut cursor);
    (cursor == array.len()).then_some(rgb)
}

/// 只解析本程序的短 ASCII 标记。PDFium 也能把同一标记保存为 UTF-16BE 十六进制字符串。
fn direct_marker(value: &[u8]) -> Option<u64> {
    let mut decoded = Vec::new();
    let bytes = if let Some(hex) = value.strip_prefix(b"<").and_then(|v| v.strip_suffix(b">")) {
        let mut digits = hex.iter().copied().filter(|b| !b.is_ascii_whitespace());
        while let Some(hi) = digits.next() {
            if decoded.len() >= 64 {
                return None;
            }
            let lo = digits.next().unwrap_or(b'0');
            decoded.push(((hi as char).to_digit(16)? * 16 + (lo as char).to_digit(16)?) as u8);
        }
        decoded.as_slice()
    } else {
        value.strip_prefix(b"(")?.strip_suffix(b")")?
    };
    if bytes.len() > 64 {
        return None;
    }
    if let Some(wide) = bytes.strip_prefix(&[0xfe, 0xff]) {
        let (pairs, []) = wide.as_chunks::<2>() else {
            return None;
        };
        let text: String = pairs
            .iter()
            .map(|&pair| char::from_u32(u16::from_be_bytes(pair) as u32))
            .collect::<Option<_>>()?;
        crate::writeback::marker_id(&text)
    } else {
        crate::writeback::marker_id(std::str::from_utf8(bytes).ok()?)
    }
}

pub(crate) fn parse_ref_at(bytes: &[u8], cursor: &mut usize) -> Option<PdfObjectRef> {
    let start = *cursor;
    let mut tokens: [&[u8]; 3] = [&[]; 3];
    for token in &mut tokens {
        skip_space(bytes, cursor);
        let token_start = *cursor;
        while *cursor < bytes.len() && !is_delimiter(bytes[*cursor]) {
            *cursor += 1;
        }
        if token_start == *cursor {
            return None;
        }
        *token = &bytes[token_start..*cursor];
    }
    if tokens[2] != b"R" {
        *cursor = start;
        return None;
    }
    Some(PdfObjectRef {
        num: std::str::from_utf8(tokens[0]).ok()?.parse().ok()?,
        gen: std::str::from_utf8(tokens[1]).ok()?.parse().ok()?,
    })
}

fn refs_for(dict: &[u8], key: &[u8], index: &ObjectIndex<'_>) -> Option<Vec<PdfObjectRef>> {
    let array = array_value(dict, key, index)?;
    let mut out = Vec::new();
    let mut cursor = 0;
    while cursor < array.len() {
        skip_space(array, &mut cursor);
        if cursor >= array.len() {
            break;
        }
        out.push(parse_ref_at(array, &mut cursor)?);
    }
    Some(out)
}

fn get_ref(objects: &ObjectIndex<'_>, reference: PdfObjectRef, key: &[u8]) -> Option<PdfObjectRef> {
    let dict = objects.dict(reference)?;
    let range = field_range(dict, &key[1..]).ok()??;
    parse_ref_at(&dict[range], &mut 0)
}

fn is_name(dict: &[u8], key: &[u8], name: &[u8]) -> bool {
    field_range(dict, &key[1..])
        .ok()
        .flatten()
        .and_then(|range| dict[range].strip_prefix(b"/"))
        .is_some_and(|value| name_is(value, &name[1..]))
}

fn array_value<'a>(dict: &'a [u8], key: &[u8], objects: &'a ObjectIndex<'_>) -> Option<&'a [u8]> {
    let mut cursor = field_range(dict, &key[1..]).ok()??.start;
    if dict.get(cursor) == Some(&b'[') {
        let end = balanced_end(dict, cursor)?;
        return Some(&dict[cursor + 1..end - 1]);
    }
    // `/Kids 16 0 R`：数组是独立对象
    let reference = parse_ref_at(dict, &mut cursor)?;
    objects.array(reference)
}

#[cfg(test)]
thread_local! {
    static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

fn scan_objects<'a>(
    pdf: &'a [u8],
    objects: &mut HashMap<PdfObjectRef, RawObject<'a>>,
    xref: &Parsed,
) {
    #[cfg(test)]
    SCANS.set(SCANS.get() + 1);
    for (&num, entry) in &xref.entries {
        let Entry::InFile { gen, offset } = *entry else {
            continue;
        };
        let Ok(body_start) = crate::pdf_compact::object_body_start(pdf, num, gen, offset) else {
            continue;
        };
        insert_object(pdf, objects, PdfObjectRef { num, gen }, body_start);
    }
}

fn insert_object<'a>(
    pdf: &'a [u8],
    objects: &mut HashMap<PdfObjectRef, RawObject<'a>>,
    reference: PdfObjectRef,
    body_start: usize,
) {
    let body = &pdf[body_start..];
    if !body.starts_with(b"[") && !body.starts_with(b"<<") {
        return;
    }
    let Some(body_end) = balanced_end(pdf, body_start) else {
        return;
    };
    let mut after = body_end;
    while after < pdf.len() && pdf[after].is_ascii_whitespace() {
        after += 1;
    }
    let mut stream = None;
    if body.starts_with(b"<<")
        && pdf[after..].starts_with(b"stream")
        && is_name(&pdf[body_start..body_end], b"/Type", b"/ObjStm")
    {
        let data_start = after + b"stream".len();
        let data_start = skip_eol(pdf, data_start);
        let data_end = if let Some(length) = dict_length(&pdf[body_start..body_end]) {
            data_start.saturating_add(length).min(pdf.len())
        } else {
            find_from(pdf, data_start, b"endstream").unwrap_or(pdf.len())
        };
        stream = Some(data_start..data_end);
    }
    objects.insert(
        reference,
        RawObject {
            bytes: Cow::Borrowed(&pdf[body_start..body_end]),
            stream,
        },
    );
}

fn dict_length(dict: &[u8]) -> Option<usize> {
    number_value(dict, b"/Length")
}

pub(crate) fn decompress(raw: &[u8]) -> Option<Vec<u8>> {
    let mut decoder = ZlibDecoder::new(raw);
    let mut out = Vec::new();
    decoder.read_to_end(&mut out).ok().map(|_| out)
}

fn skip_eol(bytes: &[u8], mut index: usize) -> usize {
    if bytes.get(index) == Some(&b'\r') {
        index += 1;
    }
    if bytes.get(index) == Some(&b'\n') {
        index += 1;
    }
    index
}

/// 解析 ObjStm：把其中的对象按对象号放进同一个表。
fn scan_object_streams(
    pdf: &[u8],
    objects: &mut HashMap<PdfObjectRef, RawObject<'_>>,
    xref: &Parsed,
) {
    // 同一对象流可能有多个增量版本，只解析直接对象表中仍生效的流。
    let streams: Vec<_> = objects
        .iter()
        .filter_map(|(reference, object)| {
            let range = object.stream.clone()?;
            let count = number_value(&object.bytes, b"/N")?;
            let first = number_value(&object.bytes, b"/First")?;
            let filter = field_range(&object.bytes, b"Filter")
                .ok()?
                .map(|r| &object.bytes[r]);
            let flate = match filter {
                None => false,
                Some(b"/FlateDecode") => true,
                Some(array)
                    if array.starts_with(b"[")
                        && array.ends_with(b"]")
                        && array[1..array.len() - 1].trim_ascii() == b"/FlateDecode" =>
                {
                    true
                }
                _ => return None,
            };
            Some((reference.num, range, count, first, flate))
        })
        .collect();
    for (container, range, count, first, flate) in streams {
        let raw = &pdf[range];
        let data = if flate {
            let Some(bytes) = decompress(raw) else {
                continue;
            };
            Cow::Owned(bytes)
        } else {
            Cow::Borrowed(raw)
        };
        // 每个对象至少要有一对编号和偏移，异常头部不能令循环越过流本身。
        if first > data.len() || count > first / 3 {
            continue;
        }
        let Some(entries) = stream_offsets(&data[..first], count) else {
            continue;
        };
        for (index, (num, start)) in entries.iter().enumerate() {
            let end = entries
                .get(index + 1)
                .map(|(_, next)| *next)
                .unwrap_or(data.len());
            if *start >= end || end > data.len() {
                continue;
            }
            // xref 指定容器和序号。即使对象流在文件末尾，也不能盖过当前有效的直接对象。
            if xref.entries.get(num)
                != Some(&Entry::InStream {
                    container,
                    index: index as u32,
                })
            {
                continue;
            }
            let reference = PdfObjectRef { num: *num, gen: 0 };
            let Some(bytes) = object_stream_container(&data[*start..end]) else {
                continue;
            };
            objects.insert(
                reference,
                RawObject {
                    bytes: Cow::Owned(bytes.to_vec()),
                    stream: None,
                },
            );
        }
    }
}

/// 头部必须独立包含 N 对整数，不能从正文借数字或把失败的偏移当成零。
fn stream_offsets(header: &[u8], count: usize) -> Option<Vec<(u32, usize)>> {
    let mut cursor = 0;
    let mut entries = Vec::new();
    for _ in 0..count {
        let num = u32::try_from(crate::pdf_compact::parse_uint(header, &mut cursor)?).ok()?;
        let offset = crate::pdf_compact::parse_uint(header, &mut cursor)?;
        let start = header.len().checked_add(offset)?;
        if num == 0 || entries.last().is_some_and(|&(_, last)| last >= start) {
            return None;
        }
        entries.push((num, start));
    }
    skip_space(header, &mut cursor);
    (cursor == header.len()).then_some(entries)
}

/// 对象流偏移之间可能有空白或注释。只接受一个完整的字典或数组。
fn object_stream_container(entry: &[u8]) -> Option<&[u8]> {
    let mut start = 0;
    skip_space(entry, &mut start);
    if !entry[start..].starts_with(b"<<") && !entry[start..].starts_with(b"[") {
        return None;
    }
    let end = balanced_end(entry, start)?;
    let mut after = end;
    skip_space(entry, &mut after);
    (after == entry.len()).then(|| &entry[start..end])
}

pub(crate) fn number_value(dict: &[u8], key: &[u8]) -> Option<usize> {
    let range = field_range(dict, &key[1..]).ok()??;
    std::str::from_utf8(&dict[range]).ok()?.parse().ok()
}

pub(crate) fn is_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || byte == 0
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

pub(crate) fn skip_space(bytes: &[u8], index: &mut usize) {
    while *index < bytes.len() {
        if bytes[*index].is_ascii_whitespace() || bytes[*index] == 0 {
            *index += 1;
        } else if bytes[*index] == b'%' {
            while *index < bytes.len() && !matches!(bytes[*index], b'\n' | b'\r') {
                *index += 1;
            }
        } else {
            break;
        }
    }
}

pub(crate) fn find_from(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

pub(crate) fn balanced_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut index = start;
    let mut dict_depth = 0i32;
    let mut array_depth = 0i32;
    while index < bytes.len() {
        match bytes[index] {
            b'%' => {
                while index < bytes.len() && !matches!(bytes[index], b'\n' | b'\r') {
                    index += 1;
                }
            }
            b'(' => {
                index += 1;
                let mut depth = 1;
                while index < bytes.len() && depth > 0 {
                    match bytes[index] {
                        b'\\' => index += 2,
                        b'(' => {
                            depth += 1;
                            index += 1;
                        }
                        b')' => {
                            depth -= 1;
                            index += 1;
                        }
                        _ => index += 1,
                    }
                }
            }
            b'<' if bytes.get(index + 1) == Some(&b'<') => {
                dict_depth += 1;
                index += 2;
            }
            b'>' if bytes.get(index + 1) == Some(&b'>') => {
                dict_depth -= 1;
                index += 2;
            }
            b'<' => {
                while index < bytes.len() && bytes[index] != b'>' {
                    index += 1;
                }
                index += 1;
            }
            b'[' => {
                array_depth += 1;
                index += 1;
            }
            b']' => {
                array_depth -= 1;
                index += 1;
            }
            _ => index += 1,
        }
        if dict_depth == 0 && array_depth == 0 && index > start {
            return (index <= bytes.len()).then_some(index);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/s6b")
            .join(name)
    }

    #[test]
    fn batch_updates_share_one_scan_and_reindex_new_bytes() {
        use crate::pdf_patch::{append_content_updates, append_indexed_content_updates};
        let source = crate::fixtures::batch_notes_pdf();
        let initial = SCANS.get();
        let index = ObjectIndex::new(&source);
        let entries = index.annotation_index().unwrap();
        let mut updates: Vec<_> = entries
            .iter()
            .enumerate()
            .map(|(i, page)| {
                let reference = page.as_ref().unwrap()[0].reference.unwrap();
                (reference, Some(format!("changed {i}")))
            })
            .collect();
        let dates = updates.iter().map(|(r, _)| (*r, 0)).collect();
        let bytes = append_indexed_content_updates(&index, &updates, &dates).unwrap();
        assert_eq!(SCANS.get() - initial, 1);
        assert!(bytes.starts_with(&source));
        assert_eq!(
            append_content_updates(&source, &updates, &dates).unwrap(),
            bytes
        );
        assert_eq!(SCANS.get() - initial, 2);
        let first = updates[0].0;
        assert!(find_from(index.dict(first).unwrap(), 0, b"(note 1)").is_some());
        let next = ObjectIndex::new(&bytes);
        for (reference, _) in &updates {
            let dict = next.dict(*reference).unwrap();
            assert!(find_from(dict, 0, b"/Contents <FEFF").is_some());
            assert!(find_from(dict, 0, b"/M (D:1970").is_some());
        }
        let cleared = append_indexed_content_updates(&next, &[(first, None)], &dates).unwrap();
        let final_index = ObjectIndex::new(&cleared);
        assert!(find_from(final_index.dict(first).unwrap(), 0, b"/Contents").is_none());
        assert_eq!(final_index.dict(updates[1].0), next.dict(updates[1].0));
        updates.last_mut().unwrap().0.gen = 1;
        assert!(append_content_updates(&source, &updates, &dates).is_err());
        let before_empty = SCANS.get();
        assert_eq!(
            append_content_updates(&source, &[], &dates).unwrap(),
            source
        );
        assert_eq!(SCANS.get(), before_empty);
    }

    #[test]
    fn indirect_arrays_and_restored_references_do_not_rescan_per_page() {
        use crate::pdf_patch::{append_deletes, capture_removed_annotations, restore_annotations};
        let source = crate::fixtures::batch_notes_pdf();
        let positions: Vec<_> = (0..100).map(|p| (p, 0)).collect();
        let before = SCANS.get();
        let removed = capture_removed_annotations(&source, &positions).unwrap();
        assert_eq!(SCANS.get() - before, 1);
        let refs: Vec<_> = removed.iter().map(|r| r.reference().unwrap()).collect();
        let deleted = append_deletes(&source, &refs).unwrap();
        assert_eq!(SCANS.get() - before, 2);
        let restored = restore_annotations(&deleted, &removed).unwrap();
        assert_eq!(SCANS.get() - before, 3);
        assert!(page_annotations(&deleted)
            .unwrap()
            .iter()
            .all(Vec::is_empty));
        assert_eq!(
            page_annotation_refs(&restored).unwrap(),
            page_annotation_refs(&source).unwrap()
        );
    }

    // 生成最小的 xref 流，明确 5、6 号对象是直接对象还是对象流成员。
    fn with_stream_index(mut pdf: Vec<u8>, compressed: bool) -> Vec<u8> {
        let offset = pdf.len();
        let mut data = Vec::new();
        for n in [1, 5, 6] {
            if n > 1 && compressed {
                data.extend_from_slice(&[2, 0, 1, n - 5]);
            } else {
                let key = format!("{n} 0 obj");
                let at = find_from(&pdf, 0, key.as_bytes()).unwrap();
                data.push(1);
                data.extend_from_slice(&(at as u16).to_be_bytes());
                data.push(0);
            }
        }
        pdf.extend_from_slice(
            b"7 0 obj\n<</Type/XRef/Size 8/Index[1 1 5 2]/W[1 2 1]/Length 12>>stream\n",
        );
        pdf.extend_from_slice(&data);
        pdf.extend_from_slice(
            format!("\nendstream\nendobj\nstartxref\n{offset}\n%%EOF\n").as_bytes(),
        );
        pdf
    }

    #[test]
    fn object_stream_entries_allow_comments_but_no_extra_values() {
        let pdf = b"1 0 obj\n<< /Type /ObjStm /N 2 /First 9 >>\nstream\n5 0 6 11 [6 0 R]% x\n<< /Contents (a %) >> % end\nendstream\nendobj\n";
        let pdf = with_stream_index(pdf.to_vec(), true);
        let index = ObjectIndex::new(&pdf);
        assert_eq!(
            index.array(PdfObjectRef { num: 5, gen: 0 }).unwrap(),
            b"6 0 R"
        );
        assert_eq!(
            index.dict(PdfObjectRef { num: 6, gen: 0 }).unwrap(),
            b"<< /Contents (a %) >>"
        );
        assert_eq!(object_stream_container(b"[6 0 R] [7 0 R]"), None);
        assert_eq!(object_stream_container(b"[6 0 R"), None);
    }

    #[test]
    fn newer_direct_objects_and_arrays_survive_object_stream_expansion() {
        let pdf = b"1 0 obj\n<< /Type /ObjStm /N 2 /First 8 >>\nstream\n5 0 6 7 [4 0 R]<< /Contents (old) >>\nendstream\nendobj\n";
        let array = PdfObjectRef { num: 5, gen: 0 };
        let note = PdfObjectRef { num: 6, gen: 0 };
        let mut older =
            b"5 0 obj\n[3 0 R]\nendobj\n6 0 obj\n<< /Contents (earlier) >>\nendobj\n".to_vec();
        older.extend_from_slice(pdf);
        // 同一组物理字节，改变 xref 的指向就应选中不同版本。
        let direct = with_stream_index(older.clone(), false);
        let index = ObjectIndex::new(&direct);
        assert_eq!(index.array(array).unwrap(), b"3 0 R");
        assert_eq!(index.dict(note).unwrap(), b"<< /Contents (earlier) >>");
        let older = with_stream_index(older, true);
        let index = ObjectIndex::new(&older);
        assert_eq!(index.array(array).unwrap(), b"4 0 R");
        assert!(find_from(index.dict(note).unwrap(), 0, b"(old)").is_some());
        let mut bytes = pdf.to_vec();
        bytes.extend_from_slice(
            b"5 0 obj\n[6 0 R]\nendobj\n6 0 obj\n<< /Contents (new) >>\nendobj\n",
        );
        let bytes = with_stream_index(bytes, false);
        let index = ObjectIndex::new(&bytes);
        assert_eq!(index.array(array).unwrap(), b"6 0 R");
        assert_eq!(index.dict(note).unwrap(), b"<< /Contents (new) >>");
    }

    #[test]
    fn page_annotation_refs_for_real_samples() {
        for name in [
            "okular.pdf",
            "okular_without_content.pdf",
            "evince.pdf",
            "firefox.pdf",
            "adobe.pdf",
            "foxit.pdf",
        ] {
            let bytes = std::fs::read(fixture(name)).expect("读样本");
            let pages =
                page_annotation_refs(&bytes).unwrap_or_else(|error| panic!("{name}: {error}"));
            let counts: Vec<usize> = pages
                .iter()
                .map(|refs| refs.iter().filter(|r| r.is_some()).count())
                .collect();
            let inline: Vec<usize> = pages
                .iter()
                .map(|refs| refs.iter().filter(|r| r.is_none()).count())
                .collect();
            eprintln!(
                "[{name}] pages={} refs={counts:?} inline={inline:?}",
                pages.len()
            );
            assert_eq!(pages.len(), 2, "{name}: 应有 2 页");
        }
    }

    #[test]
    fn ink_border_style_supports_direct_and_indirect_dictionaries() {
        let pdf = with_stream_index(
            b"1 0 obj\n<<>>\nendobj\n5 0 obj\n<< /#57 4.25 >>\nendobj\n6 0 obj\n<<>>\nendobj\n"
                .to_vec(),
            false,
        );
        let index = ObjectIndex::new(&pdf);
        let width = |bs: &str| {
            let dict = format!("<< /Subtype /Ink /Border [0 0 2] /B#53 {bs} >>");
            annotation_entry(None, dict.as_bytes(), &index)
                .unwrap()
                .ink_width
        };
        assert_eq!(width("5 0 R"), Some(4.25));
        assert_eq!(width("<< /W .75 >>"), Some(0.75));
        for bs in [
            "<< /W -1 >>",
            "<< /W 0 >>",
            "<< /W 1e5 >>",
            "<< /Style << /W 4 >> >>",
            "<< /W 3 /#57 1 >>",
            "8 0 R",
        ] {
            assert_eq!(width(bs), None, "{bs}");
        }
    }

    #[test]
    fn invalid_reply_target_cannot_masquerade_as_a_root() {
        let index = ObjectIndex::new(b"");
        let entry = |dict: &[u8]| annotation_entry(None, dict, &index);
        assert!(entry(b"<< /Subtype /Text /IRT (bad) >>").is_err());
        assert_eq!(
            entry(b"<< /Subtype /Text /IRT null >>").unwrap().reply_to,
            None
        );
        assert_eq!(
            entry(b"<< /Subtype /Text /IRT 42 3 R >>").unwrap().reply_to,
            Some(PdfObjectRef { num: 42, gen: 3 })
        );
    }

    #[test]
    fn annotation_color_reads_only_valid_top_level_arrays() {
        let pdf = with_stream_index(
            b"1 0 obj\n<<>>\nendobj\n5 0 obj\n[.2 .4 .6]\nendobj\n6 0 obj\n<<>>\nendobj\n".to_vec(),
            false,
        );
        let index = ObjectIndex::new(&pdf);
        let color = |fields: &str| {
            let dict = format!("<< /Subtype /Highlight /A << /C [0] >> {fields} >>");
            annotation_entry(None, dict.as_bytes(), &index)
                .unwrap()
                .color
        };
        assert_eq!(color("/#43 [1 % green\n .384308 0]"), Some([255, 98, 0]));
        assert_eq!(color("/C [0.5]"), Some([128; 3]));
        assert_eq!(color("/C 5 0 R"), Some([51, 102, 153]));
        for invalid in [
            "",
            "/C []",
            "/C [1 0]",
            "/C [0 0 1 0]",
            "/C [1 2 0]",
            "/C [-.1]",
            "/C [1e-1]",
            "/C [NaN]",
            "/C [0] /#43 [1]",
            "/C 8 0 R",
        ] {
            assert_eq!(color(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn escaped_fields_and_direct_marker_encodings_match() {
        for marker in [
            "(pd-fr:42)",
            "<70642d66 723a3432>",
            "<FEFF00700064002D00660072003A00340032>",
        ] {
            let dict=format!("<< /Foo ( /F 2 /NM \\(pd-fr:7\\)) /A << /Subtype /Ink >> /Sub#74ype /Te#78t /#46 4 /N#4d {marker} /Pop#75p 12 0 R >>");
            let item = annotation_entry(None, dict.as_bytes(), &ObjectIndex::new(&[])).unwrap();
            assert!(item.visible_supported());
            assert_eq!(item.subtype, Some(1));
            assert_eq!(item.marker, Some(42));
            assert_eq!(item.popup.unwrap().num, 12);
        }
        assert!(annotation_entry(None, b"<< /F 4 /#46 2 >>", &ObjectIndex::new(&[])).is_err());
    }

    #[test]
    fn highest_object_number_covers_xref_stream_objects() {
        let bytes = b"%PDF-1.7\n1 0 obj\n<<>>\nendobj\n1318 0 obj\n<< /Type /XRef >>\nendobj\n";
        assert_eq!(highest_object_number(bytes), 1318);
    }

    #[test]
    fn indirect_stream_length_is_not_treated_as_bytes() {
        assert_eq!(dict_length(b"<< /Length 123 >>"), Some(123));
        assert_eq!(dict_length(b"<< /Length 154 0 R >>"), None);
    }

    #[test]
    fn reads_header_and_catalog_versions() {
        assert_eq!(
            PdfVersion::document(b"%PDF-1.4\n..."),
            Some(PdfVersion { major: 1, minor: 4 })
        );
        assert_eq!(
            PdfVersion::document(b"%PDF-1.7\n..."),
            Some(PdfVersion { major: 1, minor: 7 })
        );
        assert_eq!(
            PdfVersion::document(b"%PDF-1.5\n... /Version /1.7 ..."),
            Some(PdfVersion { major: 1, minor: 7 })
        );
        assert_eq!(
            PdfVersion::document(b"%PDF-2.0\n..."),
            Some(PdfVersion { major: 2, minor: 0 })
        );
        assert_eq!(PdfVersion::document(b"not a pdf"), None);
    }

    #[test]
    fn annotation_min_boundary_is_1_5() {
        assert!(PdfVersion { major: 1, minor: 4 }.below_annotation_support());
        assert!(!PdfVersion { major: 1, minor: 5 }.below_annotation_support());
        assert!(!PdfVersion { major: 1, minor: 7 }.below_annotation_support());
        assert!(!PdfVersion { major: 2, minor: 0 }.below_annotation_support());
    }
}
