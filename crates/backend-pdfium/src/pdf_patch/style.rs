//! 样式只替换指定的顶层值。正常外观必须与当前有效修订中的自有 Form 匹配。
use super::*;
use crate::pdf_dict::{unique_range, Field};
use crate::pdf_index::{PageAnnot, PageAnnotations};
use pdfcore::prelude::{Point, Rect};
use std::collections::{HashMap, HashSet};

/// 独立于正文、删除和新增的样式差分。None 表示保留原始字段字节。
#[derive(Clone, Debug)]
pub struct StyleUpdate {
    /// 当前 PDF 的间接引用。
    pub reference: PdfObjectRef,
    /// 原件的 pd-fr 标识。
    pub id: u64,
    /// 零起始页码。
    pub page: u32,
    /// 新 RGB。
    pub color: Option<[u8; 3]>,
    /// 新不透明度。
    pub opacity: Option<f32>,
    /// 单段墨迹的新线宽。
    pub width: Option<f32>,
    /// 整笔平移量，单位为 1/100 PDF 用户空间单位。不能替换或删减任意点。
    pub ink_delta: Option<[i32; 2]>,
    /// 确定的修改时间，供两个进程独立生成同一修订。
    pub modified: i64,
}

fn number(bytes: &[u8]) -> Option<f32> {
    if !bytes
        .iter()
        .all(|c| matches!(c, b'0'..=b'9' | b'.' | b'-' | b'+'))
    {
        return None;
    }
    std::str::from_utf8(bytes)
        .ok()?
        .parse::<f32>()
        .ok()
        .filter(|v| v.is_finite())
}

fn array(bytes: &[u8]) -> Option<Vec<f32>> {
    bytes
        .strip_prefix(b"[")?
        .strip_suffix(b"]")?
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty())
        .map(number)
        .collect()
}

fn value<'a>(dict: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    Some(&dict[field_range(dict, key).ok()??])
}

enum Path {
    Lines(Vec<Rect>, bool),
    Ink(Vec<Point>, f32),
}

impl Path {
    fn read(subtype: u32, dict: &[u8]) -> Option<Self> {
        match subtype {
            10 | 12 => {
                let raw = array(value(dict, b"QuadPoints")?)?;
                let (rows, []) = raw.as_chunks::<8>() else {
                    return None;
                };
                if rows.is_empty() {
                    return None;
                }
                let mut quads = Vec::with_capacity(rows.len());
                for &[x, top, right, y2, x2, bottom, right2, y3] in rows {
                    if x != x2
                        || top != y2
                        || right != right2
                        || bottom != y3
                        || right <= x
                        || top <= bottom
                    {
                        return None;
                    }
                    quads.push(Rect::new(x, bottom, right - x, top - bottom));
                }
                Some(Self::Lines(quads, subtype == 12))
            }
            15 => {
                let border = array(value(dict, b"Border")?)?;
                let &[0., 0., width] = border.as_slice() else {
                    return None;
                };
                let list = value(dict, b"InkList")?
                    .strip_prefix(b"[")?
                    .strip_suffix(b"]")?;
                let raw = array(list.trim_ascii())?;
                let (pairs, []) = raw.as_chunks::<2>() else {
                    return None;
                };
                if pairs.len() < 2 || width < 0.1 {
                    return None;
                }
                Some(Self::Ink(
                    pairs.iter().map(|&[x, y]| Point::new(x, y)).collect(),
                    width,
                ))
            }
            _ => None,
        }
    }

    fn content(&self, color: [u8; 3]) -> String {
        match self {
            Self::Lines(quads, middle) => crate::appearance::lines(quads, *middle, color, true),
            Self::Ink(points, width) => crate::appearance::ink(points, *width, color),
        }
    }
}

fn bounds(dict: &[u8]) -> Option<Rect> {
    let [x, y, right, top]: [f32; 4] = array(value(dict, b"Rect")?)?.try_into().ok()?;
    (right > x && top > y).then(|| Rect::new(x, y, right - x, top - y))
}

pub(crate) fn editable_style(
    index: &ObjectIndex<'_>,
    a: &PageAnnot,
    dict: &[u8],
    entries: &[Field<'_>],
) -> bool {
    accepts(index, a, dict, entries).is_some()
}

fn accepts(
    index: &ObjectIndex<'_>,
    a: &PageAnnot,
    dict: &[u8],
    entries: &[Field<'_>],
) -> Option<()> {
    if !a.protection.can_rebuild() {
        return None;
    }
    let range = |key: &[u8]| unique_range(entries, key).ok();
    let get = |key: &[u8]| Some(&dict[range(key)??]);
    for key in [b"AS".as_slice(), b"BS", b"BE"] {
        if range(key)?.is_some() {
            return None;
        }
    }
    range(b"M")?;
    // 有效引用之间的关联在建立整份索引后检查。歧义字段不视为“没有关联”。
    if range(b"Popup")?.is_some() != a.popup.is_some()
        || range(b"IRT")?.is_some() != a.reply_to.is_some()
        || (range(b"RT")?.is_some() && a.reply_to.is_none())
    {
        return None;
    }
    if let Some(rc) = range(b"RC")? {
        // 样式补丁只保留原始值，不解码或改写富文本。仅支持直接字符串或间接流。
        let raw = &dict[rc];
        let string = raw.starts_with(b"(") || (raw.starts_with(b"<") && !raw.starts_with(b"<<"));
        if !string {
            let r = entry_ref(raw)?;
            let stream = index
                .object_body(r)?
                .get(index.dict(r)?.len()..)?
                .trim_ascii_start();
            if !stream.starts_with(b"stream\n") && !stream.starts_with(b"stream\r\n") {
                return None;
            }
        }
    }
    let color = a.color?;
    let alpha = number(get(b"CA")?)?;
    let bbox = bounds(dict)?;
    if array(get(b"C")?)?.len() != 3 || !(0.0..=1.0).contains(&alpha) {
        return None;
    }
    let ap = range(b"AP")?;
    let subtype = a.subtype?;
    if matches!(subtype, 1 | 9) {
        return ap.is_none().then_some(());
    }
    let ap = &dict[ap?];
    if fields(ap).ok()?.len() != 1 {
        return None;
    }
    let r = entry_ref(value(ap, b"N")?)?;
    let path = Path::read(subtype, dict)?;
    let mut expected = Vec::new();
    append_form(
        &mut expected,
        &mut vec![],
        r.num,
        bbox,
        alpha,
        &path.content(color),
    );
    let header = format!("{} 0 obj\n", r.num);
    let form = expected.strip_prefix(header.as_bytes())?;
    index.object_body(r)?.starts_with(form).then_some(())
}

fn replace(dict: &mut Vec<u8>, key: &[u8], value: String) -> Result<(), String> {
    let range = field_range(dict, key)?.ok_or("样式字段缺失")?;
    dict.splice(range, value.bytes());
    Ok(())
}

// 输入已经由 accepts 校验为一笔和一个矩形。直接平移原始 PDF 坐标，
// 保留小数位以及原有留白，不把页面原点、笔宽或上次拖动重复算进去。
fn translate_pairs(raw: &[u8], delta: [i32; 2]) -> Result<String, String> {
    use std::fmt::Write;
    let s = std::str::from_utf8(raw).map_err(|_| "墨迹坐标无效")?;
    let mut out = String::with_capacity(s.len());
    for (i, token) in s
        .trim_matches(|c: char| c == '[' || c == ']' || c.is_ascii_whitespace())
        .split_ascii_whitespace()
        .enumerate()
    {
        let v = token.parse::<f64>().map_err(|_| "墨迹坐标无效")?;
        let digits = token
            .split_once('.')
            .map_or(2, |(_, decimals)| decimals.len().clamp(2, 15));
        let next = v + f64::from(delta[i % 2]) / 100.;
        if i > 0 {
            out.push(' ');
        }
        write!(out, "{next:.digits$}").unwrap();
    }
    Ok(out)
}

pub(crate) fn append_styles(
    index: &ObjectIndex<'_>,
    pages: &[PageAnnotations],
    updates: &[StyleUpdate],
) -> Result<Vec<u8>, String> {
    let wanted: HashSet<_> = updates.iter().map(|u| u.reference).collect();
    let mut targets = HashMap::new();
    let mut ids = HashSet::new();
    let mut duplicates = HashSet::new();
    for (p, page) in pages.iter().enumerate() {
        let Ok(entries) = page else { continue };
        for a in entries {
            if let Some(id) = a.marker {
                if !ids.insert(id) {
                    duplicates.insert(id);
                }
            }
            if let Some(r) = a.reference.filter(|r| wanted.contains(r)) {
                if targets.insert(r, (p, a)).is_some() {
                    return Err("注释对象被多处引用，不能修改样式".into());
                }
            }
        }
    }
    let mut trailer = index.trailer()?;
    let mut out = index.bytes().to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut entries = vec![];
    for change in updates {
        let r = change.reference;
        let (page, a) = targets.remove(&r).ok_or("样式更新目标缺失或重复")?;
        if page != change.page as usize
            || a.marker != Some(change.id)
            || duplicates.contains(&change.id)
            || !a.editable_style
        {
            return Err("原注释身份、权限或外观不支持修改样式".into());
        }
        let mut dict = index.dict(r).ok_or("缺少注释对象")?.to_vec();
        let subtype = a.subtype.ok_or("缺少注释类型")?;
        if change.color.is_none()
            && change.opacity.is_none()
            && change.width.is_none()
            && change.ink_delta.is_none()
        {
            return Err("空样式更新".into());
        }
        if let Some(delta) = change.ink_delta {
            // 先移动再添加回复时，撤销/重做的同批任务可能还含指向原件的普通回复。
            // editable_style 已核对父子关系，平移保留父项引用，不改动回复本身。
            if subtype != 15
                || delta == [0, 0]
                || a.rich_text
                || a.popup.is_some()
                || a.reply_to.is_some()
            {
                return Err("不支持平移该注释或位移无效".into());
            }
            let points = translate_pairs(value(&dict, b"InkList").ok_or("墨迹缺少坐标")?, delta)?;
            replace(&mut dict, b"InkList", format!("[[{points}]]"))?;
            if change.width.is_none() {
                let rect = translate_pairs(value(&dict, b"Rect").ok_or("墨迹缺少边界")?, delta)?;
                replace(&mut dict, b"Rect", format!("[{rect}]"))?;
            }
        }
        if let Some(c) = change.color {
            let [red, green, blue] = c.map(|v| f32::from(v) / 255.);
            replace(&mut dict, b"C", format!("[{red:.3} {green:.3} {blue:.3}]"))?;
        }
        if let Some(alpha) = change.opacity {
            if !(0.0..=1.0).contains(&alpha) {
                return Err("无效的不透明度".into());
            }
            replace(&mut dict, b"CA", format!("{alpha:.3}"))?;
        }
        if let Some(width) = change.width {
            if subtype != 15 || !(0.1..=8.0).contains(&width) {
                return Err("仅支持单段墨迹的有效线宽".into());
            }
            replace(&mut dict, b"Border", format!("[0 0 {width:.2}]"))?;
        }
        if !matches!(subtype, 1 | 9) {
            let path = Path::read(subtype, &dict).ok_or("线条几何不可用")?;
            if let (Some(_), Path::Ink(points, width)) = (change.width, &path) {
                let mut min = points[0];
                let mut max = min;
                for p in points {
                    min.x = min.x.min(p.x);
                    min.y = min.y.min(p.y);
                    max.x = max.x.max(p.x);
                    max.y = max.y.max(p.y);
                }
                let half = width / 2.;
                replace(
                    &mut dict,
                    b"Rect",
                    format!(
                        "[{:.2} {:.2} {:.2} {:.2}]",
                        min.x - half,
                        min.y - half,
                        max.x + half,
                        max.y + half
                    ),
                )?;
            }
            let bbox = bounds(&dict).ok_or("外观边界无效")?;
            let color = change.color.or(a.color).ok_or("颜色无效")?;
            let alpha = value(&dict, b"CA").and_then(number).ok_or("不透明度无效")?;
            let num = trailer.allocate()?;
            append_form(
                &mut out,
                &mut entries,
                num,
                bbox,
                alpha,
                &path.content(color),
            );
            replace(&mut dict, b"AP", format!("<</N {num} 0 R>>"))?;
        }
        let date = format!("({})", pdf_date_from_secs(change.modified));
        if field_range(&dict, b"M")?.is_some() {
            replace(&mut dict, b"M", date)?
        } else {
            dict.truncate(dict.len() - 2);
            dict.extend_from_slice(format!(" /M {date}>>").as_bytes());
        }
        entries.push((r, out.len()));
        out.extend_from_slice(format!("{} {} obj\n", r.num, r.gen).as_bytes());
        out.extend_from_slice(&dict);
        out.extend_from_slice(b"\nendobj\n");
    }
    append_xref(trailer, out, entries)
}

/// 子进程先写一段确定的样式修订。主进程从原件重建，逐字节核对包括新 Form、xref
/// 在内的整个前缀。后续正文、删除、新增仍以核对后的字节为基准，不能再次改样式。
pub fn verify_style_prefix<'a>(
    source: &'a [u8],
    written: &'a [u8],
    changes: &[StyleUpdate],
) -> Result<&'a [u8], String> {
    if changes.is_empty() {
        return Ok(source);
    }
    let index = ObjectIndex::new(source);
    let expected = append_styles(&index, &index.annotation_index()?, changes)?;
    if !written.starts_with(&expected) {
        return Err("样式修订与预期不一致".into());
    }
    Ok(&written[..expected.len()])
}

#[cfg(test)]
mod tests {
    use super::*;
    const SOURCE: &[u8] = include_bytes!("../../../../test_samples/annotation-restyle-before.pdf");

    fn change(a: PageAnnot) -> StyleUpdate {
        StyleUpdate {
            reference: a.reference.unwrap(),
            id: a.marker.unwrap(),
            page: 0,
            color: Some([255, 0, 255]),
            opacity: None,
            width: None,
            ink_delta: None,
            modified: 1700000010,
        }
    }

    #[test]
    fn verify_binds_metadata_and_fresh_form_to_the_style_request() {
        let index = ObjectIndex::new(SOURCE);
        let pages = index.annotation_index().unwrap();
        let updates = [change(pages[0].as_ref().unwrap()[1])];
        let bytes = append_styles(&index, &pages, &updates).unwrap();
        assert_eq!(
            verify_style_prefix(SOURCE, &bytes, &updates).unwrap(),
            bytes
        );
        for needle in [b"/VendorData".as_slice(), b"1.000 0.000 1.000 RG"] {
            let mut corrupted = bytes.clone();
            let offset = corrupted
                .windows(needle.len())
                .rposition(|v| v == needle)
                .unwrap();
            assert!(offset >= SOURCE.len());
            corrupted[offset + 1] ^= 1;
            assert!(verify_style_prefix(SOURCE, &corrupted, &updates).is_err());
        }
    }

    #[test]
    fn ink_move_only_translates_coordinates_and_appearance() {
        let index = ObjectIndex::new(SOURCE);
        let pages = index.annotation_index().unwrap();
        let ink = pages[0].as_ref().unwrap()[3];
        let r = ink.reference.unwrap();
        let old = index.dict(r).unwrap();
        let update = StyleUpdate {
            color: None,
            ink_delta: Some([825, -1150]),
            ..change(ink)
        };
        let updates = [update];
        let mut bytes = append_styles(&index, &pages, &updates).unwrap();
        verify_style_prefix(SOURCE, &bytes, &updates).unwrap();
        let result = ObjectIndex::new(&bytes);
        let new = result.dict(r).unwrap();
        assert!(result.annotation_index().unwrap()[0].as_ref().unwrap()[3].editable_style);
        for key in [
            "VendorData",
            "Subj",
            "Contents",
            "T",
            "CreationDate",
            "F",
            "P",
            "NM",
            "C",
            "CA",
            "Border",
        ] {
            let original = value(old, key.as_bytes()).unwrap();
            assert_eq!(value(new, key.as_bytes()).unwrap(), original, "{key}");
        }
        assert_ne!(value(new, b"AP"), value(old, b"AP"));
        assert_eq!(
            value(new, b"Rect").unwrap(),
            b"[258.63 181.88 408.87 214.12]"
        );
        let points = value(new, b"InkList").unwrap();
        assert_eq!(points,b"[[260.25 194.50 278.25 183.50 306.25 212.50 323.25 194.50 384.25 194.50 407.25 203.50]]");
        let offset = bytes
            .windows(points.len())
            .rposition(|w| w == points)
            .unwrap();
        bytes[offset + 2] = b'3';
        assert!(verify_style_prefix(SOURCE, &bytes, &updates).is_err());
    }

    #[test]
    fn reject_invalid_style_requests_even_without_the_ui() {
        let index = ObjectIndex::new(SOURCE);
        let pages = index.annotation_index().unwrap();
        let entries = pages[0].as_ref().unwrap();
        let ok = change(entries[1]);
        for invalid in [
            change(
                *entries
                    .iter()
                    .find(|e| e.marker == Some(1_700_000_000_000_006))
                    .unwrap(),
            ),
            StyleUpdate {
                id: 1,
                ..ok.clone()
            },
            StyleUpdate {
                page: 1,
                ..ok.clone()
            },
            StyleUpdate {
                ink_delta: Some([1, 2]),
                ..ok.clone()
            },
            StyleUpdate {
                ink_delta: Some([0, 0]),
                ..change(entries[3])
            },
            StyleUpdate {
                width: Some(1.),
                ..ok.clone()
            },
            StyleUpdate {
                width: Some(0.),
                ..change(entries[3])
            },
            StyleUpdate {
                opacity: Some(f32::NAN),
                ..ok.clone()
            },
        ] {
            assert!(append_styles(&index, &pages, &[invalid]).is_err());
        }
        assert!(append_styles(&index, &pages, &[ok.clone(), ok]).is_err());
    }

    #[test]
    fn fractional_strikeout_can_be_restyled_after_reopening() {
        let rect = Rect::new(100., 110.004, 75.123, 13.006);
        let markup = NewMarkup {
            page: 0,
            id: Some(1234),
            rect,
            quads: vec![rect],
            kind: MarkupKind::StrikeOut,
            color: [15, 30, 125],
            opacity: 1.,
            body: None,
        };
        let bytes = append_new_annotations(SOURCE, &[markup], &[], &[], &HashMap::new()).unwrap();
        let index = ObjectIndex::new(&bytes);
        let pages = index.annotation_index().unwrap();
        let a = *pages[0].as_ref().unwrap().last().unwrap();
        assert_eq!(a.marker, Some(1234));
        append_styles(&index, &pages, &[change(a)]).unwrap();
    }

    fn revise(num: u32, key: &[u8], value: &str) -> Vec<u8> {
        let index = ObjectIndex::new(SOURCE);
        let mut trailer = index.trailer().unwrap();
        let mut out = SOURCE.to_vec();
        let mut entries = vec![];
        let r = PdfObjectRef { num, gen: 0 };
        let mut dict = index.dict(r).unwrap().to_vec();
        let raw = if value == "stream" {
            let stream = PdfObjectRef {
                num: trailer.allocate().unwrap(),
                gen: 0,
            };
            let text = "<p><b>Original</b></p>";
            entries.push((stream, out.len()));
            out.extend_from_slice(
                format!(
                    "{} 0 obj\n<</Length {}>>\nstream\n{text}\nendstream\nendobj\n",
                    stream.num,
                    text.len()
                )
                .as_bytes(),
            );
            format!("{} 0 R", stream.num)
        } else {
            value.to_string()
        };
        replace(&mut dict, key, raw).unwrap();
        entries.push((r, out.len()));
        out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
        out.extend_from_slice(&dict);
        out.extend_from_slice(b"\nendobj\n");
        append_xref(trailer, out, entries).unwrap()
    }

    #[test]
    fn ambiguous_links_and_rich_only_do_not_authorize_restyle() {
        for (num, key, value, affected) in [
            (44, b"RT".as_slice(), "/Group", &[0, 4][..]),
            (44, b"RT", "/R /R#54 /Group", &[0, 4]),
            (44, b"IRT", "44 0 R", &[4]),
            (44, b"IRT", "999 0 R", &[4]),
            (45, b"Parent", "38 0 R", &[0, 4]),
            (37, b"Contents", "(   )", &[0]),
            (37, b"RC", "(old) /R#43 (duplicate)", &[0]),
            (37, b"RC", "38 0 R", &[0]),
        ] {
            let pdf = revise(num, key, value);
            let index = ObjectIndex::new(&pdf);
            let pages = index.annotation_index().unwrap();
            let entries = pages[0].as_ref().unwrap();
            for &i in affected {
                let item: PageAnnot = entries[i];
                assert!(!item.editable_style, "{num} {value} #{i}");
                assert!(append_styles(&index, &pages, &[change(item)]).is_err());
            }
            assert!(entries[1].editable_style);
        }
    }

    #[test]
    fn preserve_rich_text_bytes_popup_and_ordinary_reply() {
        for pdf in [
            SOURCE.to_vec(),
            revise(37, b"RC", "stream"),
            revise(44, b"RT", "/#52"),
        ] {
            let index = ObjectIndex::new(&pdf);
            let pages = index.annotation_index().unwrap();
            let entries = pages[0].as_ref().unwrap();
            let bytes =
                append_styles(&index, &pages, &[change(entries[0]), change(entries[4])]).unwrap();
            let updated = ObjectIndex::new(&bytes);
            for (i, key) in [
                (0, b"RC".as_slice()),
                (0, b"Popup"),
                (0, b"Contents"),
                (4, b"IRT"),
                (4, b"RT"),
                (5, b"Parent"),
            ] {
                let r = entries[i].reference.unwrap();
                let original = value(index.dict(r).unwrap(), key).unwrap();
                assert_eq!(value(updated.dict(r).unwrap(), key), Some(original));
                if key == b"RC" {
                    if let Some(stream) = entry_ref(original) {
                        // 仍指向同一段流字节，不能给原流追加另一版内容。
                        assert_eq!(
                            bytes.len() - updated.object_body(stream).unwrap().len(),
                            pdf.len() - index.object_body(stream).unwrap().len()
                        );
                    }
                }
            }
        }
    }
}
