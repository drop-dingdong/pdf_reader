//! .pdf.json 的字段与版本约束。整份检查通过后才允许迁移和交给阅读器。
use super::*;
use std::collections::HashSet;

type Object = [(String, Json)];

fn check_keys(object: &Object, allowed: &[&str]) -> Parsed<()> {
    for (i, (key, _)) in object.iter().enumerate() {
        if !allowed.contains(&key.as_str()) {
            return Err(format!("无法保留未知字段 {key:?}"));
        }
        if object[..i].field(key).is_some() {
            return Err(format!("字段 {key:?} 重复"));
        }
    }
    Ok(())
}

fn required<'a>(object: &'a Object, key: &str) -> Parsed<&'a Json> {
    object.field(key).ok_or_else(|| format!("缺少 {key}"))
}

fn string<'a>(object: &'a Object, key: &str) -> Parsed<&'a str> {
    required(object, key)?
        .as_str()
        .ok_or_else(|| format!("{key} 必须是字符串"))
}

fn integer(object: &Object, key: &str) -> Parsed<u32> {
    if let Json::Unsigned(value) = required(object, key)? {
        if let Ok(value) = u32::try_from(*value) {
            return Ok(value);
        }
    }
    Err(format!("{key} 必须是范围内的非负整数"))
}

pub(super) fn version(value: &Json) -> Parsed<u32> {
    let root = value.as_object().ok_or("根节点不是对象")?;
    if root.field("version").is_none() {
        return Ok(1);
    }
    match integer(root, "version")? {
        0 => Err("version 必须为正整数".into()),
        n => Ok(n),
    }
}

fn list<T>(value: &Json, name: &str, parse: impl Fn(&Json) -> Parsed<T>) -> Parsed<Vec<T>> {
    value
        .as_array()
        .ok_or_else(|| format!("{name} 不是数组"))?
        .iter()
        .enumerate()
        .map(|(i, item)| parse(item).map_err(|e| format!("{name}[{i}] {e}")))
        .collect()
}

pub(super) fn decode(value: &Json, version: u32) -> Parsed<(SavedData, Option<PdfSha256>)> {
    let root = value.as_object().ok_or("根节点不是对象")?;
    // from_json 允许检查将来的版本，load 在此之前会拒绝新版。
    let legacy =
        version <= 2 || (version > CURRENT_VERSION && root.field("custom_previews").is_none());
    if legacy {
        check_keys(
            root,
            &[
                "version",
                "links",
                "dest_marks",
                "custom_images",
                "custom_texts",
            ],
        )?;
    } else if version >= 6 {
        check_keys(
            root,
            &[
                "version",
                "pdf_sha256",
                "links",
                "dest_marks",
                "custom_previews",
            ],
        )?;
    } else {
        check_keys(root, &["version", "links", "dest_marks", "custom_previews"])?;
    }
    let pdf_sha256 = if version >= 6 && !legacy {
        Some(PdfSha256::parse(string(root, "pdf_sha256")?)?)
    } else {
        None
    };
    if (5..=CURRENT_VERSION).contains(&version) {
        for key in ["links", "dest_marks", "custom_previews"] {
            required(root, key)?;
        }
    }
    let mut data = SavedData {
        version,
        ..Default::default()
    };
    if let Some(links) = root.field("links") {
        data.links = list(links, "links", |page| list(page, "link", parse_link))?;
    }
    if let Some(marks) = root.field("dest_marks") {
        data.dest_marks = list(marks, "dest_marks", |page| {
            list(page, "mark", |value| parse_mark(value, version))
        })?;
    }
    if let Some(items) = root.field("custom_previews") {
        data.custom_previews = list(items, "custom_previews", |item| {
            parse_preview(item, version, None)
        })?;
    }
    for (key, kind) in [
        ("custom_images", SavedCustomKind::Image),
        ("custom_texts", SavedCustomKind::Text),
    ] {
        if let Some(items) = root.field(key) {
            data.custom_previews.extend(list(items, key, |item| {
                parse_preview(item, version.min(2), Some(kind))
            })?);
        }
    }
    data.sync_legacy_lists();
    Ok((data, pdf_sha256))
}

fn parse_link(value: &Json) -> Parsed<Link> {
    let object = value.as_object().ok_or("link 不是对象")?;
    check_keys(object, &["rect", "dest"])?;
    let rect = rectangle(object)?;
    let dest = required(object, "dest")?
        .as_object()
        .ok_or("dest 不是对象")?;
    let destination = match string(dest, "kind")? {
        "page" => {
            check_keys(dest, &["kind", "page", "offset"])?;
            Destination::Page {
                page: PageIndex::new(integer(dest, "page")?),
                offset: dest
                    .field("offset")
                    .map(|v| point(v, "offset"))
                    .transpose()?,
            }
        }
        "uri" => {
            check_keys(dest, &["kind", "uri"])?;
            Destination::Uri(string(dest, "uri")?.to_owned())
        }
        other => return Err(format!("未知的 dest kind {other:?}")),
    };
    Ok(Link { rect, destination })
}

fn parse_mark(value: &Json, version: u32) -> Parsed<SavedMark> {
    let object = value.as_object().ok_or("mark 不是对象")?;
    check_keys(
        object,
        &[
            "point",
            "rect",
            "body",
            "scale",
            "image_id",
            "image_revision",
        ],
    )?;
    let (image_id, image_revision) = identity(object, version, false)?;
    Ok(SavedMark {
        point: point(required(object, "point")?, "point")?,
        rect: rectangle(object)?,
        body: body(object)?,
        scale: scale(object, version)?,
        image_id,
        image_revision,
    })
}

fn parse_preview(
    value: &Json,
    version: u32,
    legacy: Option<SavedCustomKind>,
) -> Parsed<SavedPreview> {
    let object = value.as_object().ok_or("preview 不是对象")?;
    let kind = if let Some(kind) = legacy {
        check_keys(
            object,
            &[
                "page", "point", "rect", "body", "title", "text", "scale", "order",
            ],
        )?;
        if object.field("order").is_some() {
            integer(object, "order")?;
        }
        kind
    } else {
        check_keys(
            object,
            &[
                "kind",
                "page",
                "point",
                "rect",
                "body",
                "title",
                "text",
                "scale",
                "image_id",
                "image_revision",
            ],
        )?;
        match string(object, "kind")? {
            "image" => SavedCustomKind::Image,
            "text" => SavedCustomKind::Text,
            other => return Err(format!("未知 preview kind {other:?}")),
        }
    };
    let is_text = kind == SavedCustomKind::Text;
    let (image_id, image_revision) = identity(object, version, is_text)?;
    let text = if is_text {
        Some(string(object, "text")?.to_owned())
    } else if object.field("text").is_some() {
        return Err("图片预览含文字正文 text".into());
    } else {
        None
    };
    let title = match object.field("title") {
        None if version < 3 => String::new(),
        _ => string(object, "title")?.to_owned(),
    };
    let item = SavedCustom {
        page: PageIndex::new(integer(object, "page")?),
        point: point(required(object, "point")?, "point")?,
        rect: rectangle(object)?,
        body: body(object)?,
        scale: scale(object, version)?,
        title,
        text,
        image_id,
        image_revision,
    };
    Ok(SavedPreview { kind, item })
}

fn identity(object: &Object, version: u32, text: bool) -> Parsed<(String, u64)> {
    if version < 4 {
        if object.field("image_id").is_some() || object.field("image_revision").is_some() {
            return Err("旧版记录不支持 image_id 或 image_revision".into());
        }
        return Ok((String::new(), 0));
    }
    let legacy_text = version == 4 && text;
    let id = match object.field("image_id") {
        None if legacy_text => "",
        _ => string(object, "image_id")?,
    };
    if (!legacy_text && id.is_empty())
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.~".contains(&c))
    {
        return Err("image_id 为空或含非法字符".into());
    }
    let revision = match object.field("image_revision") {
        Some(Json::Unsigned(n)) if !text || *n == 0 => *n,
        None if legacy_text => 0,
        _ => return Err("image_revision 必须是非负整数，文字预览必须为 0".into()),
    };
    Ok((id.to_owned(), revision))
}

pub(super) fn check_ids(data: &SavedData) -> Parsed<()> {
    let mut seen = HashSet::new();
    for id in data
        .dest_marks
        .iter()
        .flatten()
        .map(|m| &m.image_id)
        .chain(data.custom_previews.iter().map(|p| &p.item.image_id))
    {
        if !seen.insert(id) {
            return Err(format!("记录 image_id 重复 {id:?}"));
        }
    }
    Ok(())
}

fn scale(object: &Object, version: u32) -> Parsed<f32> {
    match object.field("scale") {
        None if version <= 2 => Ok(DEFAULT_SCALE),
        Some(value) => {
            let scale = finite(value, "scale")?;
            if scale > 0.0 {
                Ok(scale)
            } else if version <= 2 {
                Ok(DEFAULT_SCALE)
            } else {
                Err("scale 必须大于零".into())
            }
        }
        None => Err("缺少 scale".into()),
    }
}

fn finite(value: &Json, name: &str) -> Parsed<f32> {
    value
        .as_number()
        .filter(|v| v.is_finite())
        .ok_or_else(|| format!("{name} 需要有限数字"))
}

fn numbers<const N: usize>(value: &Json, name: &str) -> Parsed<[f32; N]> {
    let array = value
        .as_array()
        .filter(|a| a.len() == N)
        .ok_or_else(|| format!("{name} 需要 {N} 个数字"))?;
    let mut values = [0.0; N];
    for (slot, item) in values.iter_mut().zip(array) {
        *slot = finite(item, name)?;
    }
    Ok(values)
}

fn point(value: &Json, name: &str) -> Parsed<Point> {
    let [x, y] = numbers(value, name)?;
    Ok(Point::new(x, y))
}

fn rectangle(object: &Object) -> Parsed<Rect> {
    let [x, y, w, h] = numbers(required(object, "rect")?, "rect")?;
    // 文字预览和截图前的图片占位允许零面积。
    if w < 0.0 || h < 0.0 || !(x + w).is_finite() || !(y + h).is_finite() {
        return Err("rect 宽高为负或边界溢出".into());
    }
    Ok(Rect::new(x, y, w, h))
}

fn body(object: &Object) -> Parsed<[f32; 2]> {
    let size = numbers(required(object, "body")?, "body")?;
    if size.iter().any(|v| *v <= 0.0) {
        return Err("body 宽高必须大于零".into());
    }
    Ok(size)
}
