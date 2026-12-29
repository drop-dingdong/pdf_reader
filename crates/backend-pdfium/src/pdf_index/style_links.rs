//! 在界面和写回共用的索引中核对整页关联。单条样式检查无法发现指向它的分组成员。
use super::*;
use std::collections::HashSet;

fn reference(dict: &[u8], key: &[u8]) -> Option<PdfObjectRef> {
    parse_ref_at(&dict[field_range(dict, key).ok()??], &mut 0)
}

fn ordinary_reply(dict: &[u8]) -> bool {
    match field_range(dict, b"RT") {
        Ok(None) => true, // PDF 缺省值是 /R
        Ok(Some(range)) => dict[range]
            .strip_prefix(b"/")
            .is_some_and(|v| name_is(v, b"R")),
        Err(_) => false,
    }
}

pub(super) fn restrict(index: &ObjectIndex<'_>, pages: &mut [PageAnnotations]) {
    let entries = || {
        pages
            .iter()
            .enumerate()
            .flat_map(|(page, result)| result.iter().flatten().map(move |a| (page, a)))
    };
    if !entries().any(|(_, a)| a.popup.is_some() || a.reply_to.is_some()) {
        return;
    }
    // 同一对象出现两次时无法确定归属。这里只保留引用和页内条目，不复制字典。
    let mut by_ref = HashMap::new();
    for (page, a) in entries() {
        if let Some(r) = a.reference {
            by_ref
                .entry(r)
                .and_modify(|slot| *slot = None)
                .or_insert(Some((page, a)));
        }
    }
    let unique = |r: PdfObjectRef, page| {
        by_ref
            .get(&r)
            .copied()
            .flatten()
            .filter(|(p, _)| *p == page)
            .map(|(_, a)| a)
    };
    let mut blocked = HashSet::new();
    let mut replies = Vec::new();
    let mut popups = HashMap::new();
    for (page, a) in entries() {
        if let Some(child) = a.popup {
            let valid = a.reference.is_some()
                && unique(child, page).is_some_and(|p| p.subtype == Some(16))
                && index.dict(child).and_then(|d| reference(d, b"Parent")) == a.reference;
            if !valid {
                blocked.extend(a.reference);
            }
            if let Some(previous) = popups.insert(child, a.reference) {
                blocked.extend(previous);
                blocked.extend(a.reference);
            }
        }
        let Some(parent) = a.reply_to else { continue };
        let Some(child) = a.reference else {
            blocked.insert(parent);
            continue;
        };
        // 首批仅支持同页、独立、单层的普通回复。分组、环和缺失父项不改样式。
        let valid = unique(parent, page)
            .is_some_and(|p| p.visible_supported() && p.reply_to.is_none())
            && unique(child, page).is_some()
            && a.visible_supported()
            && index.dict(child).is_some_and(ordinary_reply);
        if !valid {
            blocked.extend([child, parent]);
        }
        replies.push((parent, child));
    }
    // 若回复本身还有下级，直接父项也不参与本轮样式编辑。
    for &(parent, child) in &replies {
        if blocked.contains(&child) {
            blocked.insert(parent);
        }
    }
    for (parent, child) in replies {
        if blocked.contains(&parent) {
            blocked.insert(child);
        }
    }
    for a in pages.iter_mut().flatten().flatten() {
        if a.reference.is_some_and(|r| blocked.contains(&r)) {
            a.editable_style = false;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_ordinary_or_default_reply_types_are_allowed() {
        assert!(ordinary_reply(b"<< /IRT 4 0 R >>"));
        assert!(ordinary_reply(b"<< /IRT 4 0 R /R#54 /#52 >>"));
        assert!(!ordinary_reply(b"<< /IRT 4 0 R /RT /Gr#6Fup >>"));
        assert!(!ordinary_reply(b"<< /IRT 4 0 R /RT /R /RT /R >>"));
    }
}
