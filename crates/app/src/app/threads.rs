//! 普通回复的会话视图。PDF 对象引用只在核验过的读回索引里配对；新建回复也按直接父项 ID 记录，写回时解析实际引用。
use super::*;
use backend_pdfium::readback::CheckedIndex;
use pdfcore::annotation::{AnnotationKind, PdfObjectRef};
use std::collections::{HashMap, HashSet};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) struct Node {
    pub root: AnnotationId,
    pub parent: Option<AnnotationId>,
    pub depth: usize,
    pub descendants: usize,
    pub anchor: AnnotationId,
}

#[derive(Default)]
pub(super) struct Threads {
    // 删除后保留边以支持跨保存撤销；没有对应活跃对象时不折叠任何内容。
    parents: HashMap<AnnotationId, AnnotationId>,
    // 无法确认上级的条目及分组关系不能作为回复入口。
    blocked: HashSet<AnnotationId>,
    nodes: HashMap<AnnotationId, Node>,
    members: HashMap<AnnotationId, Vec<AnnotationId>>,
    // 用当前可见的父链判断编辑范围，不依赖上次写盘时的层级。
    nested_roots: HashSet<AnnotationId>,
    pub expanded: HashSet<AnnotationId>,
    // 上次量得的高度只用于屏幕外占位，不复用正文、控件或权限。
    pub heights: HashMap<AnnotationId, f32>,
    pub folded: HashSet<AnnotationId>,
    pub focus: Option<(AnnotationId, Instant)>,
    pub scroll_to: Option<AnnotationId>,
}

impl Threads {
    pub fn bind(&mut self, pages: &CheckedIndex, store: &AnnotationStore) {
        let entries = || {
            pages
                .iter()
                .flatten()
                .filter_map(|p| p.as_ref().ok())
                .flatten()
        };
        if self.parents.is_empty()
            && self.blocked.is_empty()
            && !entries().any(|e| e.reply_to.is_some())
        {
            return;
        }
        // CheckedIndex 已将引用重复的页置为 Err，不从未配对页猜测归属。
        let mut ids = HashMap::new();
        for a in store.iter() {
            self.parents.remove(&a.id);
            self.blocked.remove(&a.id);
            if let Some(r) = a.pdf_ref {
                ids.insert(r, a.id);
            }
        }
        let resolve = |r: backend_pdfium::pdf_index::PdfObjectRef| {
            ids.get(&PdfObjectRef {
                num: r.num,
                gen: r.gen,
            })
            .copied()
        };
        for e in entries().filter(|e| e.reply_to.is_some()) {
            let child = e.reference.and_then(resolve);
            let parent = e.reply_to.and_then(resolve);
            if e.ordinary_reply && e.visible_supported() {
                if let (Some(child), Some(parent)) = (child, parent) {
                    self.parents.insert(child, parent);
                    continue;
                }
            }
            self.blocked.extend(child);
            if !e.ordinary_reply {
                self.blocked.extend(parent);
            }
        }
        self.rebuild(store);
    }

    /// 裁剪历史或放弃重做分支后，只有增删命令还能复活不在文档中的回复。
    pub fn prune_history(
        &mut self,
        store: &AnnotationStore,
        history: &crate::history::History<AppEdit>,
    ) {
        if self.parents.is_empty() && self.blocked.is_empty() {
            return;
        }
        let recoverable: HashSet<_> = history
            .commands()
            .filter_map(|edit| match edit {
                AppEdit::AddAnnotation { annotation }
                | AppEdit::DeleteAnnotation { annotation } => Some(annotation.id),
                _ => None,
            })
            .collect();
        let keep = |id: &AnnotationId| store.get(*id).is_some() || recoverable.contains(id);
        // 仅按子项筛选，不能把未配对的现存回复误判成根。
        self.parents.retain(|child, _| keep(child));
        self.blocked.retain(keep);
        self.expanded.retain(keep);
        self.folded.retain(keep);
        if self.parents.capacity() > 64 && self.parents.len() < self.parents.capacity() / 4 {
            self.parents.shrink_to(self.parents.len() * 2);
        }
    }

    pub fn parent(&self, id: AnnotationId) -> Option<AnnotationId> {
        self.parents.get(&id).copied()
    }
    pub fn is_nested(&self, id: AnnotationId) -> bool {
        self.nested_roots.contains(&self.root(id))
    }
    pub fn has_children(&self, id: AnnotationId) -> bool {
        self.node(id).is_some_and(|n| n.descendants > 0)
    }

    pub fn involved(&self, id: AnnotationId) -> bool {
        self.nodes.contains_key(&id)
            || self.parents.contains_key(&id)
            || self.parents.values().any(|&p| p == id)
    }

    pub fn rebuild(&mut self, store: &AnnotationStore) {
        self.nodes.clear();
        self.members.clear();
        self.nested_roots.clear();
        if self.parents.is_empty() {
            return;
        }
        let annotations: HashMap<_, _> = store.iter().map(|a| (a.id, a)).collect();
        let mut children: HashMap<_, Vec<_>> = HashMap::new();
        for (&child, &parent) in &self.parents {
            if let (Some(a), Some(p)) = (annotations.get(&child), annotations.get(&parent)) {
                if a.page == p.page {
                    children.entry(parent).or_default().push(child);
                }
            }
        }
        for list in children.values_mut() {
            list.sort_by_key(|&id| (annotations[&id].created, id.get()));
        }
        // 仅从无父项的根出发，不递归。环及父项不可用的链保留独立显示。
        for &root in children.keys().filter(|id| !self.parents.contains_key(id)) {
            let group = self.members.entry(root).or_default();
            let mut stack = vec![(root, 0, root, None)];
            while let Some((id, depth, anchor, start)) = stack.pop() {
                if let Some(first) = start {
                    self.nodes.get_mut(&id).unwrap().descendants = group.len() - first;
                    continue;
                }
                if depth == 2 {
                    self.nested_roots.insert(root);
                }
                let anchor = if matches!(annotations[&id].kind, AnnotationKind::Note { .. }) {
                    anchor
                } else {
                    id
                };
                if self
                    .parents
                    .get(&id)
                    .is_some_and(|p| self.blocked.contains(p))
                {
                    self.blocked.insert(id);
                }
                self.nodes.insert(
                    id,
                    Node {
                        root,
                        depth,
                        anchor,
                        parent: self.parents.get(&id).copied(),
                        descendants: 0,
                    },
                );
                group.push(id);
                if let Some(list) = children.get(&id) {
                    stack.push((id, depth, anchor, Some(group.len())));
                    stack.extend(
                        list.iter()
                            .rev()
                            .map(|&child| (child, depth + 1, anchor, None)),
                    );
                }
            }
        }
        if self
            .scroll_to
            .is_some_and(|id| !self.nodes.contains_key(&id))
        {
            self.scroll_to = None;
            self.focus = None;
        }
    }

    pub fn node(&self, id: AnnotationId) -> Option<Node> {
        self.nodes.get(&id).copied()
    }
    pub fn root(&self, id: AnnotationId) -> AnnotationId {
        self.node(id).map_or(id, |n| n.root)
    }
    pub fn anchor(&self, id: AnnotationId) -> AnnotationId {
        self.node(id).map_or(id, |n| n.anchor)
    }
    pub fn group(&self, root: AnnotationId) -> &[AnnotationId] {
        self.members.get(&root).map_or(&[], Vec::as_slice)
    }
    /// 跳过收起分支，只为当前可见的回复准备正文和图片。
    pub fn displayed(&self, root: AnnotationId) -> impl Iterator<Item = AnnotationId> + '_ {
        let group = self.group(root);
        let mut cursor = 0;
        std::iter::from_fn(move || {
            let &id = group.get(cursor)?;
            cursor += 1;
            if self.folded.contains(&id) {
                cursor += self.nodes[&id].descendants;
            }
            Some(id)
        })
    }

    pub fn reveal(&mut self, id: AnnotationId, until: Instant) {
        if let Some(node) = self.node(id) {
            self.focus = Some((id, until));
            self.scroll_to = Some(id);
            if node.parent.is_none() {
                self.folded.remove(&id);
            }
            let mut parent = node.parent;
            while let Some(p) = parent {
                self.folded.remove(&p);
                self.expanded.insert(p);
                parent = self.nodes[&p].parent;
            }
        }
    }
}

/// 使用和页面绘制相同的内容空间。标记为屏幕固定尺寸，不改变注释几何。
pub(super) fn badge(
    placement: &pdfcore::layout::PagePlacement,
    annotation: &pdfcore::annotation::Annotation,
    count: usize,
) -> Option<Rect> {
    let area = if let AnnotationKind::Note { rect } = annotation.kind {
        let icon = note_icon_rect(placement, rect);
        if !icon.is_positive() {
            return None;
        }
        Rect::new(icon.left(), icon.top(), icon.width(), icon.height())
    } else {
        placement.rect_to_content(annotation.bounds()?)
    };
    let width = if count < 10 { 24. } else { 36. };
    let x = if area.right() + width + 4. <= placement.rect.right() {
        area.right() + 4.
    } else {
        area.x - width - 4.
    };
    let paper = placement.rect;
    Some(Rect::new(
        x.clamp(paper.x, (paper.right() - width).max(paper.x)),
        (area.y - 3.).clamp(paper.y, (paper.bottom() - 17.).max(paper.y)),
        width,
        17.,
    ))
}

impl Threads {
    // 按页时按根的位置排序，最近修改时按串内最新命中项排序。筛选时不折叠结果。
    pub fn arrange(&self, rows: &mut Vec<AnnotationRow>, recent: bool, filtering: bool) {
        if self.nodes.is_empty() {
            return;
        }
        let mut order = Vec::new();
        let mut seen = HashSet::new();
        let mut remaining: HashMap<_, _> = rows
            .drain(..)
            .map(|row| {
                order.push(row.id);
                (row.id, row)
            })
            .collect();
        for id in order {
            let root = self.root(id);
            if !recent && root != id && remaining.contains_key(&root) {
                continue;
            }
            if !seen.insert(root) {
                continue;
            }
            let group = self.group(root);
            if group.is_empty() {
                if let Some(row) = remaining.remove(&id) {
                    rows.push(row);
                }
                continue;
            }
            let mut i = 0;
            while i < group.len() {
                let item = group[i];
                if let Some(row) = remaining.remove(&item) {
                    rows.push(row);
                }
                i += 1;
                if !filtering && !self.expanded.contains(&item) {
                    i += self.nodes[&item].descendants;
                }
            }
        }
    }
}

mod create;
#[cfg(test)]
mod tests;

#[cfg(test)]
mod benchmark;
