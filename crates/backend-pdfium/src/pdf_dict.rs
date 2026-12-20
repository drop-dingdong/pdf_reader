//! 只扫描顶层字典键。保留原始字节范围，索引和增量写回使用相同的词法规则。
use crate::pdf_index::{balanced_end, is_delimiter, parse_ref_at, skip_space};
use std::ops::Range;

pub(crate) struct Field<'a> {
    pub start: usize,
    pub key: &'a [u8],
    pub value: Range<usize>,
}

pub(crate) fn fields(dict: &[u8]) -> Result<Vec<Field<'_>>, String> {
    if !dict.starts_with(b"<<") || !dict.ends_with(b">>") {
        return Err("PDF 对象不是字典".into());
    }
    let close = dict.len() - 2;
    let mut index = 2;
    let mut result = Vec::new();
    while index < close {
        skip_space(dict, &mut index);
        if index == close {
            break;
        }
        if index > close || dict[index] != b'/' {
            return Err("PDF 字典缺少键名".into());
        }
        let start = index;
        index = token_end(dict, start + 1);
        let key = &dict[start + 1..index];
        skip_space(dict, &mut index);
        let end = match dict.get(index) {
            Some(b'/') => token_end(dict, index + 1),
            Some(b'(' | b'<' | b'[') => balanced_end(dict, index).ok_or("PDF 字典的值不完整")?,
            Some(b'0'..=b'9') => {
                let mut cursor = index;
                if parse_ref_at(dict, &mut cursor).is_some() {
                    cursor
                } else {
                    token_end(dict, index)
                }
            }
            _ => token_end(dict, index),
        };
        if end > close || end <= index {
            return Err("PDF 字典的值不完整".into());
        }
        result.push(Field {
            start,
            key,
            value: index..end,
        });
        index = end;
    }
    Ok(result)
}

pub(crate) fn field_range(dict: &[u8], key: &[u8]) -> Result<Option<Range<usize>>, String> {
    unique_range(&fields(dict)?, key)
}

pub(crate) fn unique_range(
    entries: &[Field<'_>],
    key: &[u8],
) -> Result<Option<Range<usize>>, String> {
    let mut result = None;
    for field in entries {
        if name_is(field.key, key) && result.replace(field.value.clone()).is_some() {
            return Err(format!("字典中 /{} 重复", String::from_utf8_lossy(key)));
        }
    }
    Ok(result)
}

/// PDF 名称里的 #xx 表示一个字节。只比较键，不改写字符串或嵌套对象中的同名内容。
pub(crate) fn name_is(mut encoded: &[u8], name: &[u8]) -> bool {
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

fn token_end(bytes: &[u8], start: usize) -> usize {
    let mut index = start;
    while index < bytes.len() && !is_delimiter(bytes[index]) {
        index += 1;
    }
    index
}
