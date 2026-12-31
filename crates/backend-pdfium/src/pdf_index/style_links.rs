//! 在界面和写回共用的索引中核对整页关联。单条样式检查无法发现指向它的分组成员。
use super::*;
use std::collections::HashSet;

fn reference(dict: &[u8], key: &[u8]) -> Option<PdfObjectRef> {
    parse_ref_at(&dict[field_range(dict, key).ok()??], &mut 0)
}

pub(super) fn ordinary_reply(dict: &[u8]) -> bool {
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
    let mut adjacent: HashMap<PdfObjectRef, Vec<PdfObjectRef>> = HashMap::new();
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
        if !unique(parent, page).is_some_and(PageAnnot::visible_supported)
            || unique(child, page).is_none()
            || !a.visible_supported()
            || !a.ordinary_reply
        {
            blocked.extend([child, parent]);
        }
        adjacent.entry(child).or_default().push(parent);
        adjacent.entry(parent).or_default().push(child);
    }
    // 跨保存回放的原件可能仍含待撤销的多级回复，或已恢复待重做的回复。
    // 每个唯一子项至多有一个直接上级，连通分量必须恰有一个无上级的根。
    // 无根即含环。按整个分量传播拒绝结果，不能依赖 /Annots 中的排列顺序。
    let mut component = Vec::new();
    let mut visited = HashSet::new();
    for &start in adjacent.keys() {
        if !visited.insert(start) {
            continue;
        }
        component.clear();
        component.push(start);
        let mut roots = 0;
        let mut invalid = false;
        let mut cursor = 0;
        while cursor < component.len() {
            let r = component[cursor];
            cursor += 1;
            invalid |= blocked.contains(&r);
            if by_ref
                .get(&r)
                .copied()
                .flatten()
                .is_some_and(|(_, a)| a.reply_to.is_none())
            {
                roots += 1;
            }
            component.extend(
                adjacent[&r]
                    .iter()
                    .copied()
                    .filter(|next| visited.insert(*next)),
            );
        }
        if invalid || roots != 1 {
            blocked.extend(component.iter().copied());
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

    #[test]
    fn style_history_requires_an_unambiguous_tree_in_any_array_order() {
        let bytes = crate::fixtures::long_thread_pdf();
        let index = ObjectIndex::new(&bytes);
        let mut entries = index.page_objects().unwrap().remove(0).annots.unwrap();
        // 单独测试关联判定，模拟均已通过单条外观检查的 50 个分支。
        for item in &mut entries {
            item.editable_style = true;
        }
        let mut other = entries[0];
        other.reference = Some(PdfObjectRef { num: 5000, gen: 0 });
        for case in [
            "tree",
            "cycle",
            "group",
            "missing",
            "duplicate",
            "cross-page",
            "inline",
        ] {
            let mut group = entries.clone();
            let mut extra = vec![];
            match case {
                "tree" => {}
                "cycle" => {
                    group[0].reply_to = group[20].reference;
                    group[0].ordinary_reply = true;
                }
                "group" => group[20].ordinary_reply = false,
                "missing" => group[0].reply_to = Some(PdfObjectRef { num: 6000, gen: 0 }),
                "duplicate" => group.push(group[20]),
                "cross-page" => extra.push(group.remove(20)),
                "inline" => {
                    group[20].reference = None;
                    group[20].editable_style = false;
                }
                _ => unreachable!(),
            }
            for _ in 0..2 {
                group.reverse();
                let mut raw = group.clone();
                raw.push(other);
                let mut pages = [Ok(raw), Ok(extra.clone())];
                restrict(&index, &mut pages);
                let first = pages[0].as_ref().unwrap();
                assert!(first.last().unwrap().editable_style);
                assert!(
                    first[..group.len()]
                        .iter()
                        .chain(pages[1].iter().flatten())
                        .all(|a| a.editable_style == (case == "tree")),
                    "{case}"
                );
            }
        }
    }
}
