//! P4a：同对象号、同 generation 的正文增量更新。
//!
//! 只做一件事：复制目标注释字典、替换 `/Contents`，把新版本以
//! `<num> <gen> obj … endobj` 追加到文件末尾，再追加经典 xref + trailer `/Prev`。
//! 页对象和 `/Annots` 引用不动；原对象/ObjStm 不动。

use crate::pdf_index::{object_dict, trailer, PdfObjectRef};

/// 追加若干条正文更新；返回新字节。
pub fn append_content_updates(
    pdf: &[u8],
    updates: &[(PdfObjectRef, Option<String>)],
    modified: &std::collections::HashMap<PdfObjectRef, i64>,
) -> Result<Vec<u8>, String> {
    if updates.is_empty() {
        return Ok(pdf.to_vec());
    }
    let trailer = trailer(pdf)?;
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }

    let mut entries: Vec<(PdfObjectRef, usize)> = Vec::with_capacity(updates.len());
    for (reference, body) in updates {
        let dict = object_dict(pdf, *reference)?
            .ok_or_else(|| format!("对象 {reference:?} 不在源文件里"))?;
        let dict = replace_contents(&dict, body.as_deref(), modified.get(reference).copied())?;
        let offset = out.len();
        out.extend_from_slice(format!("{} {} obj\n", reference.num, reference.gen).as_bytes());
        out.extend_from_slice(&dict);
        out.extend_from_slice(b"\nendobj\n");
        entries.push((*reference, offset));
    }

    entries.sort_by_key(|(reference, _)| (reference.num, reference.gen));
    let xref_offset = out.len();
    out.extend_from_slice(b"xref\n");
    for (reference, offset) in &entries {
        out.extend_from_slice(
            format!(
                "{} 1\n{:010} {:05} n \n",
                reference.num, offset, reference.gen
            )
            .as_bytes(),
        );
    }
    let max_number = entries
        .iter()
        .map(|(reference, _)| reference.num)
        .max()
        .unwrap_or(0);
    // 原文件可能含比上一个 trailer /Size 更大的对象（例如 xref stream 自身）；
    // 增量 xref 的 /Size 必须覆盖所有现存对象，否则 Adobe 等严格阅读器会拒绝。
    let highest_existing = crate::pdf_index::highest_object_number(&out);
    let size = trailer
        .size
        .max(max_number + 1)
        .max(highest_existing.saturating_add(1));
    out.extend_from_slice(
        format!(
            "trailer\n<</Size {size} /Root {} {} R /Prev {}>>\nstartxref\n{xref_offset}\n%%EOF\n",
            trailer.root.num, trailer.root.gen, trailer.startxref
        )
        .as_bytes(),
    );
    Ok(out)
}

/// PDF 名称里的 #xx 表示一个字节。只比较键，不改写字符串或嵌套对象中的同名内容。
fn name_is(mut encoded: &[u8], name: &[u8]) -> bool {
    for &expected in name {
        let Some((&first, rest)) = encoded.split_first() else {
            return false;
        };
        let byte = if first == b'#' {
            let [hi, lo, tail @ ..] = rest else {
                return false;
            };
            let (Some(h), Some(l)) = ((*hi as char).to_digit(16), (*lo as char).to_digit(16))
            else {
                return false;
            };
            encoded = tail;
            (h * 16 + l) as u8
        } else {
            encoded = rest;
            first
        };
        if byte != expected {
            return false;
        }
    }
    encoded.is_empty()
}

/// 移除所有顶层正文和修改时间（包括转义和重复键），再写入唯一的新值。
fn replace_contents(
    dict: &[u8],
    body: Option<&str>,
    modified: Option<i64>,
) -> Result<Vec<u8>, String> {
    if !dict.starts_with(b"<<") || !dict.ends_with(b">>") {
        return Err("注释对象不是字典".to_string());
    }
    let mut out = Vec::with_capacity(dict.len() + 64);
    let mut index = 2;
    let close = dict.len() - 2;
    let mut keep_from = 0;
    while index < close {
        skip_space(dict, &mut index);
        if index == close {
            break;
        }
        if index > close || dict[index] != b'/' {
            return Err("注释字典里出现非键 token".to_string());
        }
        let start = index;
        index = token_end(dict, start + 1);
        let key = &dict[start + 1..index];
        skip_space(dict, &mut index);
        let end = value_end(dict, index)?;
        if end > close || end <= index {
            return Err("注释字典的值不完整".into());
        }
        if name_is(key, b"Contents") || name_is(key, b"M") {
            out.extend_from_slice(&dict[keep_from..start]);
            out.push(b' ');
            keep_from = end;
        }
        index = end;
    }
    out.extend_from_slice(&dict[keep_from..close]);
    if let Some(body) = body {
        out.extend_from_slice(format!(" /Contents <{}>", utf16_hex(body)).as_bytes());
    }
    let date = modified
        .map(pdf_date_from_secs)
        .unwrap_or_else(pdf_date_now);
    out.extend_from_slice(format!(" /M ({date})>>").as_bytes());
    Ok(out)
}

fn utf16_hex(text: &str) -> String {
    let mut out = String::from("FEFF");
    for unit in text.encode_utf16() {
        out.push_str(&format!("{unit:04X}"));
    }
    out
}

fn value_end(bytes: &[u8], mut index: usize) -> Result<usize, String> {
    skip_space(bytes, &mut index);
    match bytes.get(index).copied() {
        Some(b'(') => {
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
            Ok(index)
        }
        Some(b'<') if bytes.get(index + 1) == Some(&b'<') => balanced(bytes, index),
        Some(b'<') => {
            index += 1;
            while index < bytes.len() && bytes[index] != b'>' {
                index += 1;
            }
            Ok((index + 1).min(bytes.len()))
        }
        Some(b'[') => balanced(bytes, index),
        Some(b'/') => {
            index += 1;
            while index < bytes.len() && !is_delimiter(bytes[index]) {
                index += 1;
            }
            Ok(index)
        }
        Some(_) => {
            // 先吃掉第一个 token；若后面是 `<num> <num> R`，整个引用一起吃掉。
            let first_end = token_end(bytes, index);
            let mut second = first_end;
            skip_space(bytes, &mut second);
            if bytes.get(second).is_some_and(|byte| byte.is_ascii_digit()) {
                let second_end = token_end(bytes, second);
                let mut third = second_end;
                skip_space(bytes, &mut third);
                if bytes.get(third) == Some(&b'R')
                    && bytes.get(third + 1).is_none_or(|byte| is_delimiter(*byte))
                {
                    return Ok(third + 1);
                }
            }
            Ok(first_end)
        }
        None => Err("缺少值".to_string()),
    }
}

fn token_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() && !is_delimiter(bytes[index]) {
        index += 1;
    }
    index
}

fn balanced(bytes: &[u8], start: usize) -> Result<usize, String> {
    // 与读取页索引时使用同一个扫描器，忽略字符串和注释里的括号。
    crate::pdf_index::balanced_end(bytes, start).ok_or_else(|| "括号不配对".to_owned())
}

fn skip_space(bytes: &[u8], index: &mut usize) {
    while *index < bytes.len() {
        if bytes[*index].is_ascii_whitespace() {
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

fn is_delimiter(byte: u8) -> bool {
    byte.is_ascii_whitespace()
        || matches!(
            byte,
            b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
        )
}

/// 删除若干注释：复制页对象，从 `/Annots` 去掉引用（含 Popup），追加页对象 + xref。
pub fn append_deletes(pdf: &[u8], deletes: &[PdfObjectRef]) -> Result<Vec<u8>, String> {
    use std::collections::{HashMap, HashSet};

    if deletes.is_empty() {
        return Ok(pdf.to_vec());
    }
    let pages = crate::pdf_index::page_objects(pdf)?;
    let mut locations: HashMap<PdfObjectRef, usize> = HashMap::new();
    let mut deleted: HashSet<PdfObjectRef> = deletes.iter().copied().collect();
    for (page, object) in pages.iter().enumerate() {
        for entry in &object.annots {
            if let Some(reference) = entry.reference {
                locations.insert(reference, page);
                if deleted.contains(&reference) {
                    if let Some(popup) = entry.popup {
                        deleted.insert(popup);
                    }
                }
            }
        }
    }
    for reference in deletes {
        if !locations.contains_key(reference) {
            return Err(format!("要删除的注释对象 {reference:?} 不在当前 PDF 中"));
        }
    }

    let trailer = trailer(pdf)?;
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut entries: Vec<(PdfObjectRef, usize)> = Vec::new();
    for object in &pages {
        if !object
            .annots
            .iter()
            .filter_map(|entry| entry.reference)
            .any(|reference| deleted.contains(&reference))
        {
            continue;
        }
        let dict = rewrite_annots(pdf, &object.dict, &deleted)?;
        let offset = out.len();
        out.extend_from_slice(
            format!("{} {} obj\n", object.reference.num, object.reference.gen).as_bytes(),
        );
        out.extend_from_slice(&dict);
        out.extend_from_slice(b"\nendobj\n");
        entries.push((object.reference, offset));
    }

    entries.sort_by_key(|(reference, _)| (reference.num, reference.gen));
    let xref_offset = out.len();
    out.extend_from_slice(b"xref\n");
    for (reference, offset) in &entries {
        out.extend_from_slice(
            format!(
                "{} 1\n{:010} {:05} n \n",
                reference.num, offset, reference.gen
            )
            .as_bytes(),
        );
    }
    let max_number = entries
        .iter()
        .map(|(reference, _)| reference.num)
        .max()
        .unwrap_or(0);
    let size = trailer.size.max(max_number + 1);
    out.extend_from_slice(
        format!(
            "trailer\n<</Size {size} /Root {} {} R /Prev {}>>\nstartxref\n{xref_offset}\n%%EOF\n",
            trailer.root.num, trailer.root.gen, trailer.startxref
        )
        .as_bytes(),
    );
    Ok(out)
}

fn rewrite_annots(
    pdf: &[u8],
    dict: &[u8],
    deleted: &std::collections::HashSet<PdfObjectRef>,
) -> Result<Vec<u8>, String> {
    let key = b"/Annots";
    let index = find_from(dict, 0, key).ok_or_else(|| "页对象缺 /Annots".to_string())?;
    let mut cursor = index + key.len();
    skip_space(dict, &mut cursor);
    let value_start = cursor;
    let value_end = value_end(dict, cursor)?;
    let (array, replace_start, replace_end) = if dict.get(value_start) == Some(&b'[') {
        let end = balanced(dict, value_start)?;
        (dict[value_start + 1..end - 1].to_vec(), value_start, end)
    } else {
        let mut ref_cursor = value_start;
        let reference = parse_ref_at(dict, &mut ref_cursor)
            .ok_or_else(|| "页 /Annots 不是数组也不是引用".to_string())?;
        let array = crate::pdf_index::array_object(pdf, reference)?
            .ok_or_else(|| format!("数组对象 {reference:?} 不存在"))?;
        (array, value_start, value_end)
    };

    let mut kept: Vec<Vec<u8>> = Vec::new();
    for entry in split_entries(&array)? {
        if let Some(reference) = entry_ref(&entry) {
            if deleted.contains(&reference) {
                continue;
            }
        }
        kept.push(entry);
    }
    let mut new_array = Vec::with_capacity(array.len());
    new_array.push(b'[');
    for (index, entry) in kept.iter().enumerate() {
        if index > 0 {
            new_array.push(b' ');
        }
        new_array.extend_from_slice(entry);
    }
    new_array.push(b']');

    let mut out = Vec::with_capacity(dict.len() + new_array.len());
    out.extend_from_slice(&dict[..replace_start]);
    out.extend_from_slice(&new_array);
    out.extend_from_slice(&dict[replace_end..]);
    Ok(out)
}

fn split_entries(array: &[u8]) -> Result<Vec<Vec<u8>>, String> {
    let mut entries = Vec::new();
    let mut index = 0;
    while index < array.len() {
        skip_space(array, &mut index);
        if index >= array.len() {
            break;
        }
        if array[index..].starts_with(b"<<") {
            let end = balanced(array, index)?;
            entries.push(array[index..end].to_vec());
            index = end;
        } else {
            let start = index;
            let mut reference_cursor = index;
            if parse_ref_at(array, &mut reference_cursor).is_none() {
                return Err("Annots 数组里有非法条目".to_string());
            }
            index = reference_cursor;
            entries.push(array[start..index].to_vec());
        }
    }
    Ok(entries)
}

fn entry_ref(entry: &[u8]) -> Option<PdfObjectRef> {
    let mut cursor = 0;
    parse_ref_at(entry, &mut cursor)
}

fn parse_ref_at(bytes: &[u8], cursor: &mut usize) -> Option<PdfObjectRef> {
    let start = *cursor;
    let mut tokens: [&[u8]; 3] = [&[]; 3];
    for token in &mut tokens {
        skip_space(bytes, cursor);
        let token_start = *cursor;
        while *cursor < bytes.len() && !is_delimiter(bytes[*cursor]) {
            *cursor += 1;
        }
        if token_start == *cursor {
            *cursor = start;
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

fn find_from(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|offset| from + offset)
}

/// 一条待写入的新高亮。
pub struct NewHighlight {
    /// 页号（0 起）。
    pub page: u32,
    /// 我们的注释 id（写 `/NM = pd-fr:<id>`）。
    pub id: Option<u64>,
    /// 包围盒。
    pub rect: pdfcore::prelude::Rect,
    /// 逐行矩形。
    pub quads: Vec<pdfcore::prelude::Rect>,
    /// RGB。
    pub color: [u8; 3],
    /// 不透明度。
    pub opacity: f32,
    /// 正文。
    pub body: Option<String>,
}

/// 追加新高亮：分配对象号，写注释对象，复制页对象把 ref 加到 `/Annots`。
pub fn append_new_highlights(pdf: &[u8], highlights: &[NewHighlight]) -> Result<Vec<u8>, String> {
    if highlights.is_empty() {
        return Ok(pdf.to_vec());
    }
    let pages = crate::pdf_index::page_objects(pdf)?;
    let trailer = trailer(pdf)?;
    let next_object = trailer.size.max(
        pages
            .iter()
            .map(|page| page.reference.num)
            .max()
            .unwrap_or(0)
            + 1,
    );
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut entries: Vec<(PdfObjectRef, usize)> = Vec::new();
    let mut by_page: std::collections::BTreeMap<usize, Vec<PdfObjectRef>> =
        std::collections::BTreeMap::new();

    for (index, highlight) in highlights.iter().enumerate() {
        let page = pages
            .get(highlight.page as usize)
            .ok_or_else(|| format!("页号 {} 越界", highlight.page))?;
        let number = next_object + index as u32;
        let offset = out.len();
        let mut dict = format!(
            "<</Type/Annot/Subtype/Highlight/Rect[{:.2} {:.2} {:.2} {:.2}]/QuadPoints[",
            number_f32(highlight.rect.x),
            number_f32(highlight.rect.y),
            number_f32(highlight.rect.x + highlight.rect.width),
            number_f32(highlight.rect.y + highlight.rect.height),
        );
        push_quad_points(&mut dict, &highlight.quads);
        dict.push_str(&format!(
            "]/C[{:.3} {:.3} {:.3}]/CA {:.3}/F 4",
            highlight.color[0] as f32 / 255.0,
            highlight.color[1] as f32 / 255.0,
            highlight.color[2] as f32 / 255.0,
            highlight.opacity.clamp(0.0, 1.0),
        ));
        if let Some(id) = highlight.id {
            dict.push_str(&format!("/NM(pd-fr:{id})"));
        }
        if let Some(body) = &highlight.body {
            dict.push_str(&format!("/Contents <{}>", utf16_hex(body)));
        }
        dict.push_str(&format!(
            "/P {} {} R>>",
            page.reference.num, page.reference.gen
        ));
        out.extend_from_slice(format!("{number} 0 obj\n").as_bytes());
        out.extend_from_slice(dict.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
        let reference = PdfObjectRef {
            num: number,
            gen: 0,
        };
        entries.push((reference, offset));
        by_page
            .entry(highlight.page as usize)
            .or_default()
            .push(reference);
    }

    for (page_index, refs) in by_page {
        let page = &pages[page_index];
        let new_dict = append_annots(pdf, &page.dict, &refs)?;
        let offset = out.len();
        out.extend_from_slice(
            format!("{} {} obj\n", page.reference.num, page.reference.gen).as_bytes(),
        );
        out.extend_from_slice(&new_dict);
        out.extend_from_slice(b"\nendobj\n");
        entries.push((page.reference, offset));
    }

    append_xref(pdf, trailer, &mut out, entries)
}

fn append_annots(pdf: &[u8], dict: &[u8], new_refs: &[PdfObjectRef]) -> Result<Vec<u8>, String> {
    let key = b"/Annots";
    let Some(index) = find_from(dict, 0, key) else {
        let insert_at = dict.len().saturating_sub(2);
        let mut out = dict.to_vec();
        let mut array = String::from(" /Annots [");
        for (i, reference) in new_refs.iter().enumerate() {
            if i > 0 {
                array.push(' ');
            }
            array.push_str(&format!("{} {} R", reference.num, reference.gen));
        }
        array.push(']');
        out.splice(insert_at..insert_at, array.into_bytes());
        return Ok(out);
    };
    let mut cursor = index + key.len();
    skip_space(dict, &mut cursor);
    let value_start = cursor;
    let value_end = value_end(dict, cursor)?;
    let (array, replace_start, replace_end) = if dict.get(value_start) == Some(&b'[') {
        let end = balanced(dict, value_start)?;
        (dict[value_start + 1..end - 1].to_vec(), value_start, end)
    } else {
        let mut ref_cursor = value_start;
        let reference = parse_ref_at(dict, &mut ref_cursor)
            .ok_or_else(|| "页 /Annots 不是数组也不是引用".to_string())?;
        let array = crate::pdf_index::array_object(pdf, reference)?
            .ok_or_else(|| format!("数组对象 {reference:?} 不存在"))?;
        (array, value_start, value_end)
    };
    let mut entries = split_entries(&array)?;
    for reference in new_refs {
        entries.push(format!("{} {} R", reference.num, reference.gen).into_bytes());
    }
    let mut new_array = Vec::new();
    new_array.push(b'[');
    for (i, entry) in entries.iter().enumerate() {
        if i > 0 {
            new_array.push(b' ');
        }
        new_array.extend_from_slice(entry);
    }
    new_array.push(b']');
    let mut out = Vec::with_capacity(dict.len() + new_array.len());
    out.extend_from_slice(&dict[..replace_start]);
    out.extend_from_slice(&new_array);
    out.extend_from_slice(&dict[replace_end..]);
    Ok(out)
}

fn append_xref(
    _pdf: &[u8],
    trailer: crate::pdf_index::Trailer,
    out: &mut Vec<u8>,
    mut entries: Vec<(PdfObjectRef, usize)>,
) -> Result<Vec<u8>, String> {
    entries.sort_by_key(|(reference, _)| (reference.num, reference.gen));
    entries.dedup_by_key(|(reference, _)| *reference);
    let xref_offset = out.len();
    out.extend_from_slice(b"xref\n");
    for (reference, offset) in &entries {
        out.extend_from_slice(
            format!(
                "{} 1\n{:010} {:05} n \n",
                reference.num, offset, reference.gen
            )
            .as_bytes(),
        );
    }
    let max_number = entries
        .iter()
        .map(|(reference, _)| reference.num)
        .max()
        .unwrap_or(0);
    let size = trailer.size.max(max_number + 1);
    out.extend_from_slice(
        format!(
            "trailer\n<</Size {size} /Root {} {} R /Prev {}>>\nstartxref\n{xref_offset}\n%%EOF\n",
            trailer.root.num, trailer.root.gen, trailer.startxref
        )
        .as_bytes(),
    );
    Ok(std::mem::take(out))
}

fn number_f32(value: f32) -> f32 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

/// 写一组 `/QuadPoints` 的 8 个数字，**每个数字后都留空格**。
///
/// 不能只在数字之间加空格：上一 quad 的最后一个数与下一 quad 的第一个数
/// 会粘成 `638.46109.10`，PDF 解析器要么当坏 token、要么错位，
/// 表现为高亮/下划线的选中区域和保存后重开的位置不一致。
fn push_quad_points(dict: &mut String, quads: &[pdfcore::prelude::Rect]) {
    for quad in quads {
        dict.push_str(&format!(
            "{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} {:.2} ",
            number_f32(quad.x),
            number_f32(quad.y + quad.height),
            number_f32(quad.x + quad.width),
            number_f32(quad.y + quad.height),
            number_f32(quad.x),
            number_f32(quad.y),
            number_f32(quad.x + quad.width),
            number_f32(quad.y),
        ));
    }
}

/// 文本类标记的种类（新注释对象化）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkupKind {
    /// 高亮。
    Highlight,
    /// 下划线。
    Underline,
    /// 删除线。
    StrikeOut,
}

/// 一条待写入的新文本标记（高亮/下划线/删除线）。
pub struct NewMarkup {
    /// 页号（0 起）。
    pub page: u32,
    /// 我们的注释 id。
    pub id: Option<u64>,
    /// 包围盒。
    pub rect: pdfcore::prelude::Rect,
    /// 逐行矩形。
    pub quads: Vec<pdfcore::prelude::Rect>,
    /// 种类。
    pub kind: MarkupKind,
    /// RGB。
    pub color: [u8; 3],
    /// 不透明度。
    pub opacity: f32,
    /// 正文。
    pub body: Option<String>,
}

/// 一条新便签（`/Subtype /Text`）：正文在 `/Contents`，几何只有图标矩形。
#[derive(Debug, Clone)]
pub struct NewNote {
    /// 页号（0 起）。
    pub page: u32,
    /// 我们的注释 id（`/NM` 标记）。
    pub id: Option<u64>,
    /// 图标矩形（页面空间）。
    pub rect: pdfcore::prelude::Rect,
    /// RGB。
    pub color: [u8; 3],
    /// 正文。
    pub body: Option<String>,
}

/// 同一批追加所有新注释：高亮/下划线/删除线 + 墨迹 + 便签共用一次页对象和 xref。
pub fn append_new_annotations(
    pdf: &[u8],
    markups: &[NewMarkup],
    inks: &[NewInk],
    notes: &[NewNote],
    meta: &std::collections::HashMap<u64, AnnotationMeta>,
) -> Result<Vec<u8>, String> {
    if markups.is_empty() && inks.is_empty() && notes.is_empty() {
        return Ok(pdf.to_vec());
    }
    let pages = crate::pdf_index::page_objects(pdf)?;
    let trailer = trailer(pdf)?;
    let mut next_object = trailer.size.max(
        pages
            .iter()
            .map(|page| page.reference.num)
            .max()
            .unwrap_or(0)
            + 1,
    );
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut entries: Vec<(PdfObjectRef, usize)> = Vec::new();
    let mut by_page: std::collections::BTreeMap<usize, Vec<PdfObjectRef>> =
        std::collections::BTreeMap::new();

    for markup in markups {
        let page = pages
            .get(markup.page as usize)
            .ok_or_else(|| format!("页号 {} 越界", markup.page))?;
        let annotation_number = next_object;
        next_object += 1;
        let ap_number = if matches!(markup.kind, MarkupKind::Highlight) {
            None
        } else {
            let number = next_object;
            next_object += 1;
            Some(number)
        };

        let display_rect = if markup.kind == MarkupKind::Underline {
            let gap = pdfcore::annotation::UNDERLINE_GAP
                + pdfcore::annotation::TEXT_MARK_LINE_WIDTH * 0.5;
            pdfcore::prelude::Rect::new(
                markup.rect.x,
                markup.rect.y - gap,
                markup.rect.width,
                markup.rect.height + gap,
            )
        } else {
            markup.rect
        };
        if let Some(ap_number) = ap_number {
            let content = if markup.kind == MarkupKind::Underline {
                lines_content(&markup.quads, false, markup.color, markup.opacity)
            } else {
                lines_content(&markup.quads, true, markup.color, markup.opacity)
            };
            let ap = format!(
                "<</Type/XObject/Subtype/Form/FormType 1/BBox[{:.2} {:.2} {:.2} {:.2}]/Matrix[1 0 0 1 0 0]/Resources<<>>/Length {}>>\nstream\n{}\nendstream\nendobj\n",
                number_f32(display_rect.x),
                number_f32(display_rect.y),
                number_f32(display_rect.x + display_rect.width),
                number_f32(display_rect.y + display_rect.height),
                content.len(),
                content
            );
            let offset = out.len();
            out.extend_from_slice(format!("{ap_number} 0 obj\n").as_bytes());
            out.extend_from_slice(ap.as_bytes());
            entries.push((
                PdfObjectRef {
                    num: ap_number,
                    gen: 0,
                },
                offset,
            ));
        }

        let subtype = match markup.kind {
            MarkupKind::Highlight => "Highlight",
            MarkupKind::Underline => "Underline",
            MarkupKind::StrikeOut => "StrikeOut",
        };
        let mut dict = format!(
            "<</Type/Annot/Subtype/{subtype}/Rect[{:.2} {:.2} {:.2} {:.2}]/QuadPoints[",
            number_f32(display_rect.x),
            number_f32(display_rect.y),
            number_f32(display_rect.x + display_rect.width),
            number_f32(display_rect.y + display_rect.height),
        );
        push_quad_points(&mut dict, &markup.quads);
        dict.push_str(&format!(
            "]/C[{:.3} {:.3} {:.3}]/CA {:.3}/F 4",
            markup.color[0] as f32 / 255.0,
            markup.color[1] as f32 / 255.0,
            markup.color[2] as f32 / 255.0,
            markup.opacity.clamp(0.0, 1.0),
        ));
        if let Some(id) = markup.id {
            dict.push_str(&format!("/NM(pd-fr:{id})"));
        }
        if let Some(body) = &markup.body {
            dict.push_str(&format!("/Contents <{}>", utf16_hex(body)));
        }
        let info = markup
            .id
            .and_then(|id| meta.get(&id))
            .cloned()
            .unwrap_or_default();
        let created = info
            .created
            .map(pdf_date_from_secs)
            .unwrap_or_else(pdf_date_now);
        let modified = info
            .modified
            .map(pdf_date_from_secs)
            .unwrap_or_else(|| created.clone());
        dict.push_str(&format!("/M ({modified})/CreationDate ({created})"));
        if let Some(author) = info.author.clone().or_else(pdf_author) {
            dict.push_str(&format!("/T {}", pdf_text(&author)));
        }
        if let Some(ap_number) = ap_number {
            dict.push_str(&format!("/AP<</N {ap_number} 0 R>>"));
        }
        dict.push_str(&format!(
            "/P {} {} R>>",
            page.reference.num, page.reference.gen
        ));
        let offset = out.len();
        out.extend_from_slice(format!("{annotation_number} 0 obj\n").as_bytes());
        out.extend_from_slice(dict.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
        let reference = PdfObjectRef {
            num: annotation_number,
            gen: 0,
        };
        entries.push((reference, offset));
        by_page
            .entry(markup.page as usize)
            .or_default()
            .push(reference);
    }

    for ink in inks {
        let page = pages
            .get(ink.page as usize)
            .ok_or_else(|| format!("页号 {} 越界", ink.page))?;
        let annotation_number = next_object;
        next_object += 1;
        let ap_number = next_object;
        next_object += 1;
        let half = ink.width.max(0.0) * 0.5;
        let bbox = pdfcore::prelude::Rect::new(
            ink.rect.x - half,
            ink.rect.y - half,
            ink.rect.width + ink.width,
            ink.rect.height + ink.width,
        );
        let alpha = ink.opacity.clamp(0.0, 1.0);
        let mut content = format!(
            "q {:.3} {:.3} {:.3} RG {:.2} w 1 J 1 j {:.3} CA {:.3} ca",
            ink.color[0] as f32 / 255.0,
            ink.color[1] as f32 / 255.0,
            ink.color[2] as f32 / 255.0,
            ink.width.max(0.1),
            alpha,
            alpha
        );
        if let Some(first) = ink.points.first() {
            content.push_str(&format!(
                " {:.2} {:.2} m",
                number_f32(first.x),
                number_f32(first.y)
            ));
            for point in &ink.points[1..] {
                content.push_str(&format!(
                    " {:.2} {:.2} l",
                    number_f32(point.x),
                    number_f32(point.y)
                ));
            }
            content.push_str(" S Q");
        } else {
            content = "q Q".to_string();
        }
        let ap = format!(
            "<</Type/XObject/Subtype/Form/FormType 1/BBox[{:.2} {:.2} {:.2} {:.2}]/Matrix[1 0 0 1 0 0]/Resources<</ExtGState<</GS<</Type/ExtGState/CA {:.3}/ca {:.3}>>>>>>/Length {}>>\nstream\n{}\nendstream\nendobj\n",
            number_f32(bbox.x),
            number_f32(bbox.y),
            number_f32(bbox.x + bbox.width),
            number_f32(bbox.y + bbox.height),
            alpha,
            alpha,
            content.len(),
            content
        );
        let offset = out.len();
        out.extend_from_slice(format!("{ap_number} 0 obj\n").as_bytes());
        out.extend_from_slice(ap.as_bytes());
        entries.push((
            PdfObjectRef {
                num: ap_number,
                gen: 0,
            },
            offset,
        ));

        let mut ink_list = String::from("[");
        for (i, point) in ink.points.iter().enumerate() {
            if i > 0 {
                ink_list.push(' ');
            }
            ink_list.push_str(&format!(
                "{:.2} {:.2}",
                number_f32(point.x),
                number_f32(point.y)
            ));
        }
        ink_list.push(']');
        let mut dict = format!(
            "<</Type/Annot/Subtype/Ink/Rect[{:.2} {:.2} {:.2} {:.2}]/InkList[{}]/C[{:.3} {:.3} {:.3}]/CA {:.3}/Border[0 0 {:.2}]/F 4/AP<</N {ap_number} 0 R>>",
            number_f32(ink.rect.x),
            number_f32(ink.rect.y),
            number_f32(ink.rect.x + ink.rect.width),
            number_f32(ink.rect.y + ink.rect.height),
            ink_list,
            ink.color[0] as f32 / 255.0,
            ink.color[1] as f32 / 255.0,
            ink.color[2] as f32 / 255.0,
            alpha,
            ink.width.max(0.1)
        );
        if let Some(id) = ink.id {
            dict.push_str(&format!("/NM(pd-fr:{id})"));
        }
        if let Some(body) = &ink.body {
            dict.push_str(&format!("/Contents <{}>", utf16_hex(body)));
        }
        let info = ink
            .id
            .and_then(|id| meta.get(&id))
            .cloned()
            .unwrap_or_default();
        let created = info
            .created
            .map(pdf_date_from_secs)
            .unwrap_or_else(pdf_date_now);
        let modified = info
            .modified
            .map(pdf_date_from_secs)
            .unwrap_or_else(|| created.clone());
        dict.push_str(&format!("/M ({modified})/CreationDate ({created})"));
        if let Some(author) = info.author.clone().or_else(pdf_author) {
            dict.push_str(&format!("/T {}", pdf_text(&author)));
        }
        dict.push_str(&format!(
            "/P {} {} R>>",
            page.reference.num, page.reference.gen
        ));
        let offset = out.len();
        out.extend_from_slice(format!("{annotation_number} 0 obj\n").as_bytes());
        out.extend_from_slice(dict.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
        let reference = PdfObjectRef {
            num: annotation_number,
            gen: 0,
        };
        entries.push((reference, offset));
        by_page
            .entry(ink.page as usize)
            .or_default()
            .push(reference);
    }

    for note in notes {
        let page = pages
            .get(note.page as usize)
            .ok_or_else(|| format!("页号 {} 越界", note.page))?;
        let annotation_number = next_object;
        next_object += 1;
        let info = note
            .id
            .and_then(|id| meta.get(&id))
            .cloned()
            .unwrap_or_default();
        let created = info
            .created
            .map(pdf_date_from_secs)
            .unwrap_or_else(pdf_date_now);
        let modified = info
            .modified
            .map(pdf_date_from_secs)
            .unwrap_or_else(|| created.clone());
        let mut dict = format!(
            "<</Type/Annot/Subtype/Text/Rect[{} {} {} {}]/C[{:.3} {:.3} {:.3}]/F 4",
            number_f32(note.rect.x),
            number_f32(note.rect.y),
            number_f32(note.rect.x + note.rect.width),
            number_f32(note.rect.y + note.rect.height),
            note.color[0] as f32 / 255.0,
            note.color[1] as f32 / 255.0,
            note.color[2] as f32 / 255.0,
        );
        if let Some(id) = note.id {
            dict.push_str(&format!("/NM(pd-fr:{id})"));
        }
        if let Some(body) = &note.body {
            dict.push_str(&format!("/Contents <{}>", utf16_hex(body)));
        }
        dict.push_str(&format!("/M ({modified})/CreationDate ({created})"));
        if let Some(author) = info.author.clone().or_else(pdf_author) {
            dict.push_str(&format!("/T {}", pdf_text(&author)));
        }
        // 阅读器用 /Name 决定图标（Comment 是最常见的便签图标）。
        // /CA 与 /Border 跟主流阅读器写出来的一致，减少 Poppler 的兼容性警告。
        dict.push_str("/Name/Comment/CA 1/Border[0 0 1]");
        dict.push_str(&format!(
            "/P {} {} R>>",
            page.reference.num, page.reference.gen
        ));
        let offset = out.len();
        out.extend_from_slice(format!("{annotation_number} 0 obj\n").as_bytes());
        out.extend_from_slice(dict.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
        let reference = PdfObjectRef {
            num: annotation_number,
            gen: 0,
        };
        entries.push((reference, offset));
        by_page
            .entry(note.page as usize)
            .or_default()
            .push(reference);
    }

    for (page_index, refs) in by_page {
        let page = &pages[page_index];
        let new_dict = append_annots(pdf, &page.dict, &refs)?;
        let offset = out.len();
        out.extend_from_slice(
            format!("{} {} obj\n", page.reference.num, page.reference.gen).as_bytes(),
        );
        out.extend_from_slice(&new_dict);
        out.extend_from_slice(b"\nendobj\n");
        entries.push((page.reference, offset));
    }

    append_xref(pdf, trailer, &mut out, entries)
}

/// 追加新高亮/下划线/删除线：注释对象 + 可选 AP Form + 页 /Annots + xref。
pub fn append_new_markups(pdf: &[u8], markups: &[NewMarkup]) -> Result<Vec<u8>, String> {
    if markups.is_empty() {
        return Ok(pdf.to_vec());
    }
    let pages = crate::pdf_index::page_objects(pdf)?;
    let trailer = trailer(pdf)?;
    let mut next_object = trailer.size.max(
        pages
            .iter()
            .map(|page| page.reference.num)
            .max()
            .unwrap_or(0)
            + 1,
    );
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut entries: Vec<(PdfObjectRef, usize)> = Vec::new();
    let mut by_page: std::collections::BTreeMap<usize, Vec<PdfObjectRef>> =
        std::collections::BTreeMap::new();

    for markup in markups {
        let page = pages
            .get(markup.page as usize)
            .ok_or_else(|| format!("页号 {} 越界", markup.page))?;
        let annotation_number = next_object;
        next_object += 1;
        let ap_number = if matches!(markup.kind, MarkupKind::Highlight) {
            None
        } else {
            let number = next_object;
            next_object += 1;
            Some(number)
        };

        let display_rect = if markup.kind == MarkupKind::Underline {
            let gap = pdfcore::annotation::UNDERLINE_GAP
                + pdfcore::annotation::TEXT_MARK_LINE_WIDTH * 0.5;
            pdfcore::prelude::Rect::new(
                markup.rect.x,
                markup.rect.y - gap,
                markup.rect.width,
                markup.rect.height + gap,
            )
        } else {
            markup.rect
        };
        if let Some(ap_number) = ap_number {
            let content = if markup.kind == MarkupKind::Underline {
                lines_content(&markup.quads, false, markup.color, markup.opacity)
            } else {
                lines_content(&markup.quads, true, markup.color, markup.opacity)
            };
            let ap = format!(
                "<</Type/XObject/Subtype/Form/FormType 1/BBox[{:.2} {:.2} {:.2} {:.2}]/Matrix[1 0 0 1 0 0]/Resources<<>>/Length {}>>\nstream\n{}\nendstream\nendobj\n",
                number_f32(display_rect.x),
                number_f32(display_rect.y),
                number_f32(display_rect.x + display_rect.width),
                number_f32(display_rect.y + display_rect.height),
                content.len(),
                content
            );
            let offset = out.len();
            out.extend_from_slice(format!("{ap_number} 0 obj\n").as_bytes());
            out.extend_from_slice(ap.as_bytes());
            entries.push((
                PdfObjectRef {
                    num: ap_number,
                    gen: 0,
                },
                offset,
            ));
        }

        let subtype = match markup.kind {
            MarkupKind::Highlight => "Highlight",
            MarkupKind::Underline => "Underline",
            MarkupKind::StrikeOut => "StrikeOut",
        };
        let mut dict = format!(
            "<</Type/Annot/Subtype/{subtype}/Rect[{:.2} {:.2} {:.2} {:.2}]/QuadPoints[",
            number_f32(display_rect.x),
            number_f32(display_rect.y),
            number_f32(display_rect.x + display_rect.width),
            number_f32(display_rect.y + display_rect.height),
        );
        push_quad_points(&mut dict, &markup.quads);
        dict.push_str(&format!(
            "]/C[{:.3} {:.3} {:.3}]/CA {:.3}/F 4",
            markup.color[0] as f32 / 255.0,
            markup.color[1] as f32 / 255.0,
            markup.color[2] as f32 / 255.0,
            markup.opacity.clamp(0.0, 1.0),
        ));
        if let Some(id) = markup.id {
            dict.push_str(&format!("/NM(pd-fr:{id})"));
        }
        if let Some(body) = &markup.body {
            dict.push_str(&format!("/Contents <{}>", utf16_hex(body)));
        }
        let date = pdf_date_now();
        dict.push_str(&format!("/M ({date})/CreationDate ({date})"));
        if let Some(ap_number) = ap_number {
            dict.push_str(&format!("/AP<</N {ap_number} 0 R>>"));
        }
        dict.push_str(&format!(
            "/P {} {} R>>",
            page.reference.num, page.reference.gen
        ));
        let offset = out.len();
        out.extend_from_slice(format!("{annotation_number} 0 obj\n").as_bytes());
        out.extend_from_slice(dict.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
        let reference = PdfObjectRef {
            num: annotation_number,
            gen: 0,
        };
        entries.push((reference, offset));
        by_page
            .entry(markup.page as usize)
            .or_default()
            .push(reference);
    }

    for (page_index, refs) in by_page {
        let page = &pages[page_index];
        let new_dict = append_annots(pdf, &page.dict, &refs)?;
        let offset = out.len();
        out.extend_from_slice(
            format!("{} {} obj\n", page.reference.num, page.reference.gen).as_bytes(),
        );
        out.extend_from_slice(&new_dict);
        out.extend_from_slice(b"\nendobj\n");
        entries.push((page.reference, offset));
    }

    append_xref(pdf, trailer, &mut out, entries)
}

fn lines_content(
    quads: &[pdfcore::prelude::Rect],
    middle: bool,
    color: [u8; 3],
    opacity: f32,
) -> String {
    let alpha = opacity.clamp(0.0, 1.0);
    let mut content = format!(
        "q {:.3} {:.3} {:.3} RG 1 w {:.3} CA {:.3} ca",
        color[0] as f32 / 255.0,
        color[1] as f32 / 255.0,
        color[2] as f32 / 255.0,
        alpha,
        alpha
    );
    for quad in quads {
        let y = if middle {
            quad.y + quad.height * pdfcore::annotation::STRIKE_FRACTION
        } else {
            quad.y - pdfcore::annotation::UNDERLINE_GAP
        };
        content.push_str(&format!(
            " {:.2} {:.2} m {:.2} {:.2} l",
            number_f32(quad.x),
            number_f32(y),
            number_f32(quad.x + quad.width),
            number_f32(y)
        ));
    }
    content.push_str(" S Q");
    content
}

/// 一条待写入的新墨迹。
pub struct NewInk {
    /// 页号。
    pub page: u32,
    /// 我们的注释 id。
    pub id: Option<u64>,
    /// 包围盒。
    pub rect: pdfcore::prelude::Rect,
    /// 折线点。
    pub points: Vec<pdfcore::prelude::Point>,
    /// 线宽。
    pub width: f32,
    /// RGB。
    pub color: [u8; 3],
    /// 不透明度。
    pub opacity: f32,
    /// 正文。
    pub body: Option<String>,
}

/// 追加新墨迹：注释对象 + Form AP（路径描边）+ 页 /Annots + xref。
pub fn append_new_inks(pdf: &[u8], inks: &[NewInk]) -> Result<Vec<u8>, String> {
    if inks.is_empty() {
        return Ok(pdf.to_vec());
    }
    let pages = crate::pdf_index::page_objects(pdf)?;
    let trailer = trailer(pdf)?;
    let mut next_object = trailer.size.max(
        pages
            .iter()
            .map(|page| page.reference.num)
            .max()
            .unwrap_or(0)
            + 1,
    );
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut entries: Vec<(PdfObjectRef, usize)> = Vec::new();
    let mut by_page: std::collections::BTreeMap<usize, Vec<PdfObjectRef>> =
        std::collections::BTreeMap::new();

    for ink in inks {
        let page = pages
            .get(ink.page as usize)
            .ok_or_else(|| format!("页号 {} 越界", ink.page))?;
        let annotation_number = next_object;
        next_object += 1;
        let ap_number = next_object;
        next_object += 1;
        let half = ink.width.max(0.0) * 0.5;
        let bbox = pdfcore::prelude::Rect::new(
            ink.rect.x - half,
            ink.rect.y - half,
            ink.rect.width + ink.width,
            ink.rect.height + ink.width,
        );
        let alpha = ink.opacity.clamp(0.0, 1.0);
        let mut content = format!(
            "q {:.3} {:.3} {:.3} RG {:.2} w 1 J 1 j {:.3} CA {:.3} ca",
            ink.color[0] as f32 / 255.0,
            ink.color[1] as f32 / 255.0,
            ink.color[2] as f32 / 255.0,
            ink.width.max(0.1),
            alpha,
            alpha
        );
        if let Some(first) = ink.points.first() {
            content.push_str(&format!(
                " {:.2} {:.2} m",
                number_f32(first.x),
                number_f32(first.y)
            ));
            for point in &ink.points[1..] {
                content.push_str(&format!(
                    " {:.2} {:.2} l",
                    number_f32(point.x),
                    number_f32(point.y)
                ));
            }
            content.push_str(" S Q");
        } else {
            content = "q Q".to_string();
        }
        let ap = format!(
            "<</Type/XObject/Subtype/Form/FormType 1/BBox[{:.2} {:.2} {:.2} {:.2}]/Matrix[1 0 0 1 0 0]/Resources<</ExtGState<</GS<</Type/ExtGState/CA {:.3}/ca {:.3}>>>>>>/Length {}>>\nstream\n{}\nendstream\nendobj\n",
            number_f32(bbox.x),
            number_f32(bbox.y),
            number_f32(bbox.x + bbox.width),
            number_f32(bbox.y + bbox.height),
            alpha,
            alpha,
            content.len(),
            content
        );
        let offset = out.len();
        out.extend_from_slice(format!("{ap_number} 0 obj\n").as_bytes());
        out.extend_from_slice(ap.as_bytes());
        entries.push((
            PdfObjectRef {
                num: ap_number,
                gen: 0,
            },
            offset,
        ));

        let mut ink_list = String::from("[");
        for (i, point) in ink.points.iter().enumerate() {
            if i > 0 {
                ink_list.push(' ');
            }
            ink_list.push_str(&format!(
                "{:.2} {:.2}",
                number_f32(point.x),
                number_f32(point.y)
            ));
        }
        ink_list.push(']');
        let mut dict = format!(
            "<</Type/Annot/Subtype/Ink/Rect[{:.2} {:.2} {:.2} {:.2}]/InkList[{}]/C[{:.3} {:.3} {:.3}]/CA {:.3}/Border[0 0 {:.2}]/F 4/AP<</N {ap_number} 0 R>>",
            number_f32(ink.rect.x),
            number_f32(ink.rect.y),
            number_f32(ink.rect.x + ink.rect.width),
            number_f32(ink.rect.y + ink.rect.height),
            ink_list,
            ink.color[0] as f32 / 255.0,
            ink.color[1] as f32 / 255.0,
            ink.color[2] as f32 / 255.0,
            alpha,
            ink.width.max(0.1)
        );
        if let Some(id) = ink.id {
            dict.push_str(&format!("/NM(pd-fr:{id})"));
        }
        if let Some(body) = &ink.body {
            dict.push_str(&format!("/Contents <{}>", utf16_hex(body)));
        }
        let date = pdf_date_now();
        dict.push_str(&format!("/M ({date})/CreationDate ({date})"));
        dict.push_str(&format!(
            "/P {} {} R>>",
            page.reference.num, page.reference.gen
        ));
        let offset = out.len();
        out.extend_from_slice(format!("{annotation_number} 0 obj\n").as_bytes());
        out.extend_from_slice(dict.as_bytes());
        out.extend_from_slice(b"\nendobj\n");
        let reference = PdfObjectRef {
            num: annotation_number,
            gen: 0,
        };
        entries.push((reference, offset));
        by_page
            .entry(ink.page as usize)
            .or_default()
            .push(reference);
    }

    for (page_index, refs) in by_page {
        let page = &pages[page_index];
        let new_dict = append_annots(pdf, &page.dict, &refs)?;
        let offset = out.len();
        out.extend_from_slice(
            format!("{} {} obj\n", page.reference.num, page.reference.gen).as_bytes(),
        );
        out.extend_from_slice(&new_dict);
        out.extend_from_slice(b"\nendobj\n");
        entries.push((page.reference, offset));
    }
    append_xref(pdf, trailer, &mut out, entries)
}

/// 一条注释的元数据（作者与时间）。写回时按注释 id / 对象号查表。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AnnotationMeta {
    /// `/T` 作者；`None` = 回落到 [`pdf_author`]。
    pub author: Option<String>,
    /// `/CreationDate`（Unix 秒，UTC）；`None` = 用当前时间。
    pub created: Option<i64>,
    /// `/M`（Unix 秒，UTC）；`None` = 用 `created`，再退回当前时间。
    pub modified: Option<i64>,
}

/// Unix 秒 → PDF 日期字符串（`D:YYYYMMDDHHmmSSZ`，UTC）。
pub fn pdf_date_from_secs(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "D:{year:04}{month:02}{day:02}{:02}{:02}{:02}Z",
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60,
        seconds_of_day % 60
    )
}

/// 当前 UTC 时间的 PDF 日期字符串（`D:YYYYMMDDHHmmSSZ`）。
pub fn pdf_date_now() -> String {
    let seconds = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .unwrap_or(0);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = seconds_of_day / 3600;
    let minute = (seconds_of_day % 3600) / 60;
    let second = seconds_of_day % 60;
    format!("D:{year:04}{month:02}{day:02}{hour:02}{minute:02}{second:02}Z")
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let mut year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = (day_of_year - (153 * month_prime + 2) / 5 + 1) as u32;
    let month = (month_prime + if month_prime < 10 { 3 } else { -9 }) as u32;
    if month <= 2 {
        year += 1;
    }
    (year, month, day)
}

/// 内联注释正文更新：页号 + 页内**可见支持注释**的位置（0 起）。
pub struct InlineUpdate {
    /// 页号（0 起）。
    pub page: u32,
    /// 该页可见支持注释中的位置（0 起）。
    pub position: usize,
    /// 新正文；`None` = 删除 `/Contents`。
    pub body: Option<String>,
}

/// 内联注释删除：页号 + 位置。
pub struct InlineDelete {
    /// 页号（0 起）。
    pub page: u32,
    /// 该页可见支持注释中的位置（0 起）。
    pub position: usize,
}

/// 内联注释改动（更新 + 删除）。
#[derive(Default)]
pub struct InlineChanges {
    /// 正文更新。
    pub updates: Vec<InlineUpdate>,
    /// 删除。
    pub deletes: Vec<InlineDelete>,
}

impl InlineChanges {
    /// 是否没有任何改动。
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.deletes.is_empty()
    }
}

/// 改写内联注释：复制页对象，修改/删除 `/Annots` 里的内联字典，再追加页对象 + xref。
pub fn append_inline_changes(pdf: &[u8], changes: &InlineChanges) -> Result<Vec<u8>, String> {
    patch_page_annotations(pdf, changes, &[])
}

/// 增量删除只移除页数组中的条目。保存原条目供同一文档会话撤销，
/// 不解析或重建外观、笔画、作者等第三方字段。
#[derive(Clone)]
pub struct RemovedAnnotation {
    page: u32,
    entry: Vec<u8>,
    popup: Option<PdfObjectRef>,
}

impl RemovedAnnotation {
    /// 间接对象仍在增量 PDF 内，正文修改可继续按原引用写回。
    pub fn reference(&self) -> Option<PdfObjectRef> {
        entry_ref(&self.entry)
    }

    /// 内联正文需要在放回页数组之前更新。
    pub fn set_inline_body(&mut self, body: Option<&str>) -> Result<(), String> {
        self.entry = replace_contents(&self.entry, body, None)?;
        Ok(())
    }
}

/// 位置与 InlineChanges 相同，均按该页可见且支持的注释计数。
pub fn capture_removed_annotations(
    pdf: &[u8],
    positions: &[(u32, usize)],
) -> Result<Vec<RemovedAnnotation>, String> {
    if positions.is_empty() {
        return Ok(Vec::new());
    }
    let pages = crate::pdf_index::page_objects(pdf)?;
    let mut arrays = std::collections::BTreeMap::new();
    let mut result = Vec::with_capacity(positions.len());
    for &(page, position) in positions {
        let object = pages.get(page as usize).ok_or("注释页号越界")?;
        if let std::collections::btree_map::Entry::Vacant(slot) = arrays.entry(page) {
            let (raw, _) = annots_entries(pdf, &object.dict)?;
            if raw.len() != object.annots.len() {
                return Err("页 /Annots 条目数与索引不一致".into());
            }
            slot.insert((raw, supported_positions(&object.annots)));
        }
        let (raw, supported) = &arrays[&page];
        let index = *supported.get(position).ok_or("待删除注释位置越界")?;
        let entry = &raw[index];
        let item = &object.annots[index];
        if entry_ref(entry) != item.reference
            || (item.reference.is_none() && !entry.starts_with(b"<<"))
        {
            return Err("待删除注释与页索引不一致".into());
        }
        // append_deletes 仅连带移除间接注释在页数组中的 Popup。
        let popup = item.popup.filter(|popup| {
            item.reference.is_some() && object.annots.iter().any(|a| a.reference == Some(*popup))
        });
        result.push(RemovedAnnotation {
            page,
            entry: entry.clone(),
            popup,
        });
    }
    Ok(result)
}

/// 将已撤销删除的记录追加到原页末尾，不改变其余内联注释的写回位置。
pub fn restore_annotations(pdf: &[u8], restored: &[RemovedAnnotation]) -> Result<Vec<u8>, String> {
    patch_page_annotations(pdf, &InlineChanges::default(), restored)
}

fn supported_positions(annots: &[crate::pdf_index::PageAnnot]) -> Vec<usize> {
    annots
        .iter()
        .enumerate()
        .filter_map(|(index, entry)| entry.visible_supported().then_some(index))
        .collect()
}

fn patch_page_annotations(
    pdf: &[u8],
    changes: &InlineChanges,
    restored: &[RemovedAnnotation],
) -> Result<Vec<u8>, String> {
    if changes.is_empty() && restored.is_empty() {
        return Ok(pdf.to_vec());
    }
    let pages = crate::pdf_index::page_objects(pdf)?;
    let trailer = trailer(pdf)?;
    let mut out = pdf.to_vec();
    if !out.ends_with(b"\n") {
        out.push(b'\n');
    }
    let mut entries: Vec<(PdfObjectRef, usize)> = Vec::new();
    let mut pages_to_write: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    for update in &changes.updates {
        pages_to_write.insert(update.page as usize);
    }
    for delete in &changes.deletes {
        pages_to_write.insert(delete.page as usize);
    }
    pages_to_write.extend(restored.iter().map(|a| a.page as usize));
    for page_index in pages_to_write {
        let page = pages
            .get(page_index)
            .ok_or_else(|| format!("页号 {page_index} 越界"))?;
        let (mut raw, range) = annots_entries(pdf, &page.dict)?;
        let supported = supported_positions(&page.annots);
        if raw.len() != page.annots.len() {
            return Err("页 /Annots 条目数与索引不一致".to_string());
        }
        let mut remove = std::collections::BTreeSet::new();
        for delete in changes
            .deletes
            .iter()
            .filter(|delete| delete.page as usize == page_index)
        {
            let raw_index = *supported.get(delete.position).ok_or_else(|| {
                format!(
                    "第 {} 页内联注释位置 {} 越界",
                    page_index + 1,
                    delete.position
                )
            })?;
            remove.insert(raw_index);
        }
        for update in changes
            .updates
            .iter()
            .filter(|update| update.page as usize == page_index)
        {
            let raw_index = *supported.get(update.position).ok_or_else(|| {
                format!(
                    "第 {} 页内联注释位置 {} 越界",
                    page_index + 1,
                    update.position
                )
            })?;
            if !raw[raw_index].starts_with(b"<<") {
                return Err(format!(
                    "第 {} 页注释位置 {} 不是内联字典",
                    page_index + 1,
                    update.position
                ));
            }
            raw[raw_index] = replace_contents(&raw[raw_index], update.body.as_deref(), None)?;
        }
        for annotation in restored.iter().filter(|a| a.page as usize == page_index) {
            if let Some(reference) = annotation.reference() {
                if page.annots.iter().any(|a| a.reference == Some(reference))
                    || object_dict(pdf, reference)?.is_none()
                {
                    return Err("待恢复的注释引用重复或原对象已不存在".into());
                }
            }
            raw.push(annotation.entry.clone());
            if let Some(popup) = annotation.popup {
                if !page.annots.iter().any(|a| a.reference == Some(popup)) {
                    raw.push(format!("{} {} R", popup.num, popup.gen).into_bytes());
                }
            }
        }
        let raw: Vec<Vec<u8>> = raw
            .into_iter()
            .enumerate()
            .filter_map(|(index, entry)| (!remove.contains(&index)).then_some(entry))
            .collect();
        let new_dict = replace_annots(&page.dict, range, &raw)?;
        let offset = out.len();
        out.extend_from_slice(
            format!("{} {} obj\n", page.reference.num, page.reference.gen).as_bytes(),
        );
        out.extend_from_slice(&new_dict);
        out.extend_from_slice(b"\nendobj\n");
        entries.push((page.reference, offset));
    }
    append_xref(pdf, trailer, &mut out, entries)
}

type AnnotsEntries = (Vec<Vec<u8>>, (usize, usize));

fn annots_entries(pdf: &[u8], dict: &[u8]) -> Result<AnnotsEntries, String> {
    let key = b"/Annots";
    let index = find_from(dict, 0, key).ok_or_else(|| "页没有 /Annots".to_string())?;
    let mut cursor = index + key.len();
    skip_space(dict, &mut cursor);
    let start = cursor;
    let end = value_end(dict, cursor)?;
    let array = if dict.get(start) == Some(&b'[') {
        let close = balanced(dict, start)?;
        dict[start + 1..close - 1].to_vec()
    } else {
        let mut ref_cursor = start;
        let reference = parse_ref_at(dict, &mut ref_cursor)
            .ok_or_else(|| "页 /Annots 不是数组也不是引用".to_string())?;
        crate::pdf_index::array_object(pdf, reference)?
            .ok_or_else(|| format!("数组对象 {reference:?} 不存在"))?
    };
    Ok((split_entries(&array)?, (start, end)))
}

fn replace_annots(
    dict: &[u8],
    range: (usize, usize),
    entries: &[Vec<u8>],
) -> Result<Vec<u8>, String> {
    let mut array = vec![b'['];
    for (index, entry) in entries.iter().enumerate() {
        if index > 0 {
            array.push(b' ');
        }
        array.extend_from_slice(entry);
    }
    array.push(b']');
    let mut out = Vec::with_capacity(dict.len() + array.len());
    out.extend_from_slice(&dict[..range.0]);
    out.extend_from_slice(&array);
    out.extend_from_slice(&dict[range.1..]);
    Ok(out)
}

/// 新注释作者：优先环境变量，其次系统用户名；空则不写 `/T`。
pub fn pdf_author() -> Option<String> {
    for key in ["PDF_READER_AUTHOR", "USER", "USERNAME"] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim();
            if !value.is_empty() {
                return Some(value.to_string());
            }
        }
    }
    None
}

fn pdf_text(value: &str) -> String {
    format!("<{}>", utf16_hex(value))
}

#[cfg(test)]
mod contents_tests {
    use super::*;

    #[test]
    fn escaped_top_level_keys_are_replaced_without_touching_nested_values() {
        let dict = b"<< /A << /Contents (nested ] >>) /M (inner) >> /B [(lit) <ff>] /Conten#74s (old) /Contents 7 0 R /#4d (old-date) /#4D (again) /ContentsExtra (keep) >>";
        let result = replace_contents(dict, Some("汉"), Some(0)).unwrap();
        let text = std::str::from_utf8(&result).unwrap();
        assert!(text.contains("/A << /Contents (nested ] >>) /M (inner) >> /B [(lit) <ff>]"));
        assert!(text.contains("/ContentsExtra (keep)"));
        assert!(text.contains("/Contents <FEFF6C49>"));
        assert!(text.contains(&format!("/M ({})", pdf_date_from_secs(0))));
        for unwanted in ["old", "7 0 R", "again", "#4d", "#4D", "Conten#74s"] {
            assert!(!text.contains(unwanted), "{text}");
        }
        let cleared = replace_contents(&result, None, Some(1)).unwrap();
        assert_eq!(
            String::from_utf8(cleared)
                .unwrap()
                .matches("/Contents ")
                .count(),
            1
        );
    }

    #[test]
    fn truncated_annotation_values_fail_closed() {
        for dict in [
            b"<< /Contents >>".as_slice(),
            b"<< /Contents (bad >>",
            b"<< /Contents [1 >>",
        ] {
            assert!(replace_contents(dict, None, None).is_err());
        }
    }
}
