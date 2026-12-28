//! 只提取 XHTML 的可见文字，不加载资源、不解析外部实体、不生成 Markdown。
use roxmltree::{Document, Node, ParsingOptions};

pub(super) fn extract(xml: &str) -> Option<String> {
    let doc = Document::parse_with_options(
        xml.trim_start_matches('\u{feff}').trim(),
        ParsingOptions {
            allow_dtd: false,
            nodes_limit: 32_768,
            ..Default::default()
        },
    )
    .ok()?;
    let root = doc.root_element();
    let body = if root.has_tag_name("html") {
        root.children().find(|n| n.has_tag_name("body"))?
    } else {
        root
    };
    let mut text = String::new();
    collect(body, 0, &mut text)?;
    let len = text.trim_end().len();
    text.truncate(len);
    (!text.is_empty()).then_some(text)
}

fn line_break(out: &mut String, force: bool) {
    if out.ends_with(' ') {
        out.pop();
    }
    if !out.is_empty() && (force || !out.ends_with('\n')) {
        out.push('\n');
    }
}

fn collect(node: Node<'_, '_>, depth: usize, out: &mut String) -> Option<()> {
    if depth > 64 {
        return None;
    }
    if node.is_text() {
        for c in node.text()?.chars() {
            if matches!(c, ' ' | '\n' | '\r' | '\t') {
                if !out.is_empty() && !out.ends_with([' ', '\n']) {
                    out.push(' ');
                }
            } else {
                out.push(c);
            }
        }
        return Some(());
    }
    if !node.is_element() {
        return Some(());
    }
    let tag = node.tag_name().name();
    if matches!(tag, "head" | "script" | "style" | "object" | "iframe") {
        return Some(());
    }
    if tag == "br" {
        line_break(out, true);
        return Some(());
    }
    let block = matches!(
        tag,
        "p" | "div" | "li" | "tr" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
    );
    if block {
        line_break(out, false);
    }
    for child in node.children() {
        collect(child, depth + 1, out)?;
    }
    if block {
        line_break(out, false);
    }
    Some(())
}

/// 外层 None 表示编码或过滤器应交给 PDFium。已识别的 UTF-8 若解析失败则保留失败状态。
pub(super) fn from_stream(pdf: &[u8], start: usize) -> Option<Option<String>> {
    use crate::pdf_dict::field_range;
    use crate::pdf_index::{balanced_end, number_value};
    use std::io::Read;
    const MAX: usize = 1024 * 1024;
    let end = balanced_end(pdf, start)?;
    let dict = pdf.get(start..end)?;
    let len = number_value(dict, b"/Length")?;
    let data = pdf.get(end..)?.trim_ascii_start().strip_prefix(b"stream")?;
    let data = data
        .strip_prefix(b"\r\n")
        .or_else(|| data.strip_prefix(b"\n"))?;
    let raw = data.get(..len)?;
    if !data[len..].trim_ascii_start().starts_with(b"endstream") {
        return None;
    }
    let mut decoded = Vec::new();
    let bytes = match field_range(dict, b"Filter").ok()?.map(|r| &dict[r]) {
        None | Some(b"null") => raw,
        Some(filter)
            if filter == b"/FlateDecode"
                || filter
                    .strip_prefix(b"[")
                    .and_then(|v| v.strip_suffix(b"]"))
                    .is_some_and(|v| v.trim_ascii() == b"/FlateDecode") =>
        {
            flate2::read::ZlibDecoder::new(raw)
                .take((MAX + 1) as u64)
                .read_to_end(&mut decoded)
                .ok()?;
            &decoded
        }
        _ => return None,
    };
    if bytes.len() > MAX {
        return Some(None);
    }
    let xml = std::str::from_utf8(bytes).ok()?;
    Some(extract(xml))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_paragraphs_inline_spans_and_literal_markup() {
        let xml = r#"<html xmlns="http://www.w3.org/1999/xhtml">
            <head><title>hidden</title></head><body>
            <p>这里<b>重要</b> &amp; &#x1F4DD; <i>note</i></p>
            <p>**保留**<br/>$x$<script>skip</script><style>css</style><img src="file:example"/></p>
        </body></html>"#;
        assert_eq!(
            extract(xml).as_deref(),
            Some("这里重要 & 📝 note\n**保留**\n$x$")
        );
        assert_eq!(
            extract("<body>A<br/><br/>B</body>").as_deref(),
            Some("A\n\nB")
        );
    }
    #[test]
    fn raw_stream_obeys_length_and_utf8_encoding() {
        let xml = "<body>中文</body>";
        let stream = format!("<< /Length {} >>\r\nstream\r\n{xml}\nendstream", xml.len());
        assert_eq!(from_stream(stream.as_bytes(), 0), Some(Some("中文".into())));
        assert!(from_stream(&stream.as_bytes()[..stream.len() - 3], 0).is_none());
        assert!(from_stream(b"<< /Length 2 0 R >>stream\nab\nendstream", 0).is_none());
    }

    #[test]
    fn rejects_empty_invalid_or_excessive_markup() {
        for xml in [
            "<body> </body>",
            "<p>bad",
            "<!DOCTYPE p [<!ENTITY x 'test'>]><p>&x;</p>",
        ] {
            assert!(extract(xml).is_none());
        }
        assert!(extract(&format!("{}a{}", "<p>".repeat(70), "</p>".repeat(70))).is_none());
    }
}
