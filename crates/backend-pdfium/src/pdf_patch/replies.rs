//! 只在本次修订内将父项身份转换成真实 PDF 引用。拒绝跨页、分组和环。
use super::NewNote;
use crate::pdf_index::{PageObject, PdfObjectRef};
use std::collections::{HashMap, HashSet};

/// 新建文字回复的直接上级。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyTarget {
    /// 同一输入 PDF 中的已有对象，包含 generation。
    Existing(PdfObjectRef),
    /// 本次保存同时创建的父项，尚未分配 PDF 对象号。
    New(u64),
}

pub(super) fn resolve(
    pages: &[PageObject<'_>],
    notes: &[NewNote],
    created: &HashMap<u64, (u32, PdfObjectRef)>,
    targets: &HashMap<u64, ReplyTarget>,
) -> Result<HashMap<u64, PdfObjectRef>, String> {
    let mut result = HashMap::new();
    if targets.is_empty() {
        return Ok(result);
    }
    let mut entries = HashMap::new();
    let mut blocked = HashSet::new();
    for (page, data) in pages.iter().enumerate() {
        for entry in data.annots.iter().flatten() {
            if let Some(r) = entry.reference {
                if entries.insert(r, (page as u32, entry)).is_some() || !entry.visible_supported() {
                    blocked.insert(r);
                }
            }
            if let Some(parent) = entry.reply_to {
                if !entry.ordinary_reply {
                    blocked.insert(parent);
                    blocked.extend(entry.reference);
                }
            }
        }
    }
    let mut edges = HashMap::new();
    for note in notes {
        let Some(id) = note.id else { continue };
        let Some(target) = targets.get(&id) else {
            continue;
        };
        let parent = match *target {
            ReplyTarget::Existing(r) => {
                let (page, entry) = entries.get(&r).ok_or("回复的父项已删除或不可用")?;
                if *page != note.page {
                    return Err("不能跨页回复".into());
                }
                entry.protection.check_reply()?;
                r
            }
            ReplyTarget::New(parent) => {
                let (page, r) = created.get(&parent).ok_or("未找到同批新建的回复父项")?;
                if *page != note.page {
                    return Err("不能跨页回复".into());
                }
                *r
            }
        };
        result.insert(id, parent);
        edges.insert(created[&id].1, parent);
    }
    if result.len() != targets.len() {
        return Err("只有新建的文字便签可以作为回复".into());
    }
    // 每条链只走一次，已有的父项也要能沿同页普通回复抵达根。
    let mut checked = HashSet::new();
    for &child in edges.keys() {
        let mut current = child;
        let mut path = HashSet::new();
        while !checked.contains(&current) {
            if blocked.contains(&current) || !path.insert(current) {
                return Err("回复链存在分组、重复引用或循环".into());
            }
            if let Some(&next) = edges.get(&current) {
                current = next;
            } else if let Some((page, entry)) = entries.get(&current) {
                let Some(next) = entry.reply_to else { break };
                if entries.get(&next).map(|p| p.0) != Some(*page) {
                    return Err("回复链断开或跨页".into());
                }
                current = next;
            } else {
                break; // 无上级的同批新注释
            }
        }
        checked.extend(path);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pdf_patch::append_with_replies;
    use ReplyTarget::New;

    fn note(page: u32, id: u64) -> NewNote {
        NewNote {
            page,
            id: Some(id),
            rect: pdfcore::prelude::Rect::new(44., 50., 18., 18.),
            color: [255, 190, 20],
            opacity: 1.,
            body: Some(format!("entry {id}")),
        }
    }

    #[test]
    fn verify_parent_before_emitting_reply_including_forward_references() {
        let pdf = include_bytes!("../../../../test_samples/highlight-colors.pdf");
        let append = |notes: &[NewNote], edges: &[(u64, ReplyTarget)]| {
            append_with_replies(
                pdf,
                &[],
                &[],
                notes,
                &HashMap::new(),
                &edges.iter().copied().collect(),
            )
        };
        let notes = [note(0, 1), note(0, 2)];
        let bytes = append(&notes, &[(1, New(2))]).unwrap();
        let data = crate::pdf_index::page_annotations(&bytes).unwrap();
        let entries = &data[0][data[0].len() - 2..];
        assert!(entries[0].ordinary_reply);
        assert!(entries[1].reference.is_some());
        assert_eq!(entries[0].reply_to, entries[1].reference);
        for edges in [
            vec![(1, New(2)), (2, New(1))],
            vec![(1, New(1))],
            vec![(1, New(3))],
            vec![(3, New(2))],
            vec![(2, ReplyTarget::Existing(PdfObjectRef { num: 999, gen: 0 }))],
        ] {
            assert!(append(&notes, &edges).is_err());
        }
        for other in [note(1, 2), note(0, 1)] {
            assert!(append(&[note(0, 1), other], &[(1, New(2))]).is_err());
        }
    }
}
