//! 主进程提交前独立核对暂存 PDF 中允许变化的对象及字段。
use super::*;
use std::collections::{HashMap, HashSet};

/// 仅允许改写页字典的 /Annots 和指定注释的正文、修改时间。
/// 原文件的正文、外观、字体、图像及对象流即使仍在文件前缀中，也不能被新 xref 遮蔽。
pub fn verify_incremental(
    original: &[u8],
    written: &[u8],
    updates: &[PdfObjectRef],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
) -> Result<(), String> {
    if !written.starts_with(original) {
        return Err("增量写回结果与打开的 PDF 快照不一致".into());
    }
    if written.len() == original.len() {
        return Ok(());
    }
    let index = ObjectIndex::new(original);
    let changes = crate::pdf_compact::appended_objects(written, original.len(), index.trailer()?)?;
    let pages: HashMap<_, _> = index
        .page_objects()?
        .into_iter()
        .enumerate()
        .map(|(i, p)| (p.reference, (i, p)))
        .collect();
    let updates: HashSet<_> = updates.iter().copied().collect();
    let deletes: HashSet<_> = deletes.iter().copied().collect();
    // 权限只能取自原件，不能用输出中已改动的标志判断。
    for entry in pages
        .values()
        .filter_map(|(_, page)| page.annots.as_ref().ok())
        .flatten()
    {
        if let Some(r) = entry.reference {
            if updates.contains(&r) {
                entry.protection.check_body()?;
            }
            if deletes.contains(&r) {
                entry.protection.check_delete()?;
            }
        }
    }
    let mut final_pages = HashMap::new();
    for (r, dict) in changes {
        let original = index.dict(r).ok_or_else(|| format!("意外覆盖对象 {r:?}"))?;
        if pages.contains_key(&r) {
            unchanged_except(original, dict, &[b"Annots"])?;
            final_pages.insert(r, dict);
        } else if updates.contains(&r) {
            verify_body_update(original, dict)?;
        } else {
            return Err(format!("增量写回覆盖了未授权修改的对象 {r:?}"));
        }
    }
    for (r, dict) in final_pages {
        let (page, old) = &pages[&r];
        let entries = old.annots.as_ref().map_err(Clone::clone)?;
        let (before, _) = annots_entries(&index, old.dict)?;
        let (after, _) = annots_entries(&index, dict)?;
        // 恢复条目和新建注释均追加在尾部。核对原有幸存条目的顺序，包括链接和未知类型。
        let positions = supported_positions(entries);
        let at = |pos: usize| positions.get(pos).copied().ok_or("内联注释位置越界");
        let mut removed = HashSet::new();
        let mut edited = HashSet::new();
        for d in inline.deletes.iter().filter(|d| d.page as usize == *page) {
            let i = at(d.position)?;
            entries[i].protection.check_delete()?;
            removed.insert(i);
        }
        for u in inline.updates.iter().filter(|u| u.page as usize == *page) {
            let i = at(u.position)?;
            entries[i].protection.check_body()?;
            edited.insert(i);
        }
        let popups: HashSet<_> = entries
            .iter()
            .filter(|e| e.reference.is_some_and(|r| deletes.contains(&r)))
            .filter_map(|e| e.popup)
            .collect();
        let mut kept = after.iter();
        for (i, item) in before.iter().enumerate() {
            if removed.contains(&i)
                || entry_ref(item).is_some_and(|r| deletes.contains(&r) || popups.contains(&r))
            {
                continue;
            }
            let next = kept.next().ok_or("增量写回丢失了原有注释或链接")?;
            if edited.contains(&i) {
                verify_body_update(item, next)?;
            } else if item != next {
                return Err(format!("第 {} 页原有注释或链接意外改变", page + 1));
            }
        }
    }
    Ok(())
}

fn verify_body_update(before: &[u8], after: &[u8]) -> Result<(), String> {
    if field_range(after, b"RC")?.is_some() {
        return Err("更新正文后仍包含富文本副本".into());
    }
    unchanged_except(before, after, &[b"Contents", b"RC", b"M"])
}

fn unchanged_except(before: &[u8], after: &[u8], allowed: &[&[u8]]) -> Result<(), String> {
    fn retained<'a>(dict: &'a [u8], allowed: &[&[u8]]) -> Result<Vec<&'a [u8]>, String> {
        Ok(fields(dict)?
            .into_iter()
            .filter(|f| !allowed.iter().any(|key| name_is(f.key, key)))
            .map(|f| &dict[f.start..f.value.end])
            .collect())
    }
    if retained(before, allowed)? != retained(after, allowed)? {
        return Err("增量写回改变了受保护的对象字段".into());
    }
    Ok(())
}
