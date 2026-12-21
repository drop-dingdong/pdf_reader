//! 注释与自定义数据共用一条按时间排列的双端队列。
//! 游标左侧为可撤销记录，右侧为可重做记录。撤销和重做只移动游标，
//! 新编辑截去右侧分支。裁剪左端时保留边界上的文档和 PDF 修订号。

use std::collections::VecDeque;

/// 一条历史记录：描述（给人看，也用于可视列表）+ 命令 + 估算字节数。
#[derive(Debug, Clone)]
pub struct Entry<T> {
    /// 中文描述，例如"高亮（第 3 页）"。
    pub description: String,
    /// 命令本身（撤销/重做时原样交还给应用）。
    pub command: T,
    /// 这条记录占多大（用来按字节裁剪）。
    pub weight: usize,
    /// 单调递增的修订号（保存点按它比较；裁剪不会影响）。
    revision: u64,
    /// 该条应用后，PDF 相关修订号（preview/引用点编辑不推进它）。
    pdf_revision: u64,
}

/// 单栈历史（撤销 + 重做）。
#[derive(Debug, Clone)]
pub struct History<T> {
    entries: VecDeque<Entry<T>>,
    cursor: usize,
    /// 全队列的权重，包含 redo。宽于 usize，避免添加超大条目时溢出。
    bytes: u128,
    /// last_mut 可修改公开的 weight。在移动游标之前核对这一项。
    borrowed_weight: Option<usize>,
    /// 上限（字节）。`0` = 不限制。
    cap: usize,
    /// 已经裁掉多少条（可视列表里可以提示"更早的记录已丢弃"）。
    dropped: usize,
    /// 最后一条被裁掉的记录是剩余历史的起点。
    base: (u64, u64),
    /// 已发出的最大修订号。
    revision: u64,
    /// 已发出的最大 PDF 修订号。
    pdf_revision: u64,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> History<T> {
    /// 默认上限：64 MiB，撤销与重做共享。
    pub const DEFAULT_CAP: usize = 64 * 1024 * 1024;

    /// 空历史（默认上限）。
    pub fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            cursor: 0,
            bytes: 0,
            borrowed_weight: None,
            cap: Self::DEFAULT_CAP,
            dropped: 0,
            base: (0, 0),
            revision: 0,
            pdf_revision: 0,
        }
    }

    /// 改上限（字节；`0` = 不限制）。
    pub fn set_cap(&mut self, cap: usize) {
        self.sync_weight();
        self.cap = cap;
        self.trim();
    }

    /// 记录一条新的编辑。**会清空 redo**（新分支开始了）。
    pub fn push(&mut self, description: impl Into<String>, command: T, weight: usize) {
        self.push_tagged(description, command, weight, true);
    }

    /// 记录一条编辑；`affects_pdf` 标明它是否改变 PDF 里的内容（注释）。
    pub fn push_tagged(
        &mut self,
        description: impl Into<String>,
        command: T,
        weight: usize,
        affects_pdf: bool,
    ) {
        self.sync_weight();
        while self.can_redo() {
            self.discard_future();
        }
        self.revision += 1;
        let pdf_revision = if affects_pdf {
            self.pdf_revision += 1;
            self.pdf_revision
        } else {
            // 编辑笔记时可能刚撤销过 PDF 操作，必须继承当前节点。
            self.current_pdf_revision()
        };
        self.entries.push_back(Entry {
            description: description.into(),
            command,
            weight,
            revision: self.revision,
            pdf_revision,
        });
        self.cursor += 1;
        self.bytes += weight as u128;
        self.trim();
    }

    /// 撤销一步。队列保留原始记录，调用方取得用于反向应用的副本。
    pub fn undo(&mut self) -> Option<Entry<T>>
    where
        T: Clone,
    {
        self.sync_weight();
        let entry = self.peek_undo()?.clone();
        self.cursor -= 1;
        Some(entry)
    }

    /// 重做一步。队列中各条记录的顺序与容量不变。
    pub fn redo(&mut self) -> Option<Entry<T>>
    where
        T: Clone,
    {
        self.sync_weight();
        let entry = self.peek_redo()?.clone();
        self.cursor += 1;
        Some(entry)
    }

    /// 最后一条可撤销命令（用于合并连续 resize）。
    pub fn last_mut(&mut self) -> Option<&mut Entry<T>> {
        let entry = self.entries.get_mut(self.cursor.checked_sub(1)?)?;
        self.borrowed_weight.get_or_insert(entry.weight);
        Some(entry)
    }

    /// 是否可撤销。
    pub fn can_undo(&self) -> bool {
        self.cursor != 0
    }

    /// 是否可重做。
    pub fn can_redo(&self) -> bool {
        self.cursor < self.entries.len()
    }

    /// 下一条将被撤销的描述（用于提示"已撤销：…"之前先取）。
    pub fn peek_undo(&self) -> Option<&Entry<T>> {
        self.entries.get(self.cursor.checked_sub(1)?)
    }

    /// 下一条将被重做的描述。
    pub fn peek_redo(&self) -> Option<&Entry<T>> {
        self.entries.get(self.cursor)
    }

    /// 当前可撤销的全部描述（旧 → 新）。
    pub fn descriptions(&self) -> impl Iterator<Item = &str> {
        self.entries
            .iter()
            .take(self.cursor)
            .map(|entry| entry.description.as_str())
    }

    /// 可撤销的条数（虚拟化列表要知道总行数）。
    pub fn len(&self) -> usize {
        self.cursor
    }

    /// 当前可重做的步数。
    pub fn redo_len(&self) -> usize {
        self.entries.len() - self.cursor
    }

    /// 是否没有任何可撤销的记录。
    pub fn is_empty(&self) -> bool {
        self.cursor == 0
    }

    /// 第 `index` 条（旧 → 新）的描述；越界返回 `None`。
    ///
    /// 可视列表按**行号**取：1000 条编辑时不能每帧把所有描述都排版一遍
    /// （实测 undo 那一帧 323ms，其中几乎全是 1001 个 `ui.label` 的布局与布局缓存）。
    pub fn description(&self, index: usize) -> Option<&str> {
        (index < self.cursor).then(|| self.entries[index].description.as_str())
    }

    /// 已丢弃的条数。
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// 当前仍可撤销或重做的命令。
    pub fn commands(&self) -> impl Iterator<Item = &T> {
        self.entries.iter().map(|entry| &entry.command)
    }

    /// 重绑 PDF 对象号等不改变权重的字段，涵盖可撤销和可重做记录。
    pub fn commands_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.entries.iter_mut().map(|entry| &mut entry.command)
    }

    /// 清空撤销/重做栈（新开文档时用）。
    pub fn clear(&mut self) {
        *self = Self {
            cap: self.cap,
            ..Self::new()
        };
    }

    /// 当前状态对应的修订号。到达裁剪边界时，返回边界修订号。
    pub fn current_revision(&self) -> u64 {
        self.peek_undo().map_or(self.base.0, |entry| entry.revision)
    }

    /// 当前 PDF 修订号。仅编辑笔记不会推进它。
    pub fn current_pdf_revision(&self) -> u64 {
        self.peek_undo()
            .map_or(self.base.1, |entry| entry.pdf_revision)
    }

    /// 撤销与重做记录合计的估算字节数。
    pub fn estimated_bytes(&self) -> u128 {
        match (self.borrowed_weight, self.peek_undo()) {
            (Some(old), Some(entry)) => self.bytes - old as u128 + entry.weight as u128,
            _ => self.bytes,
        }
    }

    fn sync_weight(&mut self) {
        if self.borrowed_weight.is_some() {
            self.bytes = self.estimated_bytes();
            self.borrowed_weight = None;
        }
    }

    fn discard_future(&mut self) {
        let entry = self.entries.pop_back().expect("有可重做的编辑");
        self.bytes -= entry.weight as u128;
    }

    /// 优先裁剪最旧的撤销记录。运行中调低上限时，也可从最远端裁掉重做。
    /// 始终保留最近一次可撤销的操作，只有重做时至少保留下一步。
    fn trim(&mut self) {
        while self.cap != 0 && self.bytes > self.cap as u128 && self.entries.len() > 1 {
            if self.cursor > 1 {
                let entry = self.entries.pop_front().expect("有可撤销的编辑");
                self.bytes -= entry.weight as u128;
                self.cursor -= 1;
                self.base = (entry.revision, entry.pdf_revision);
            } else {
                self.discard_future();
            }
            self.dropped += 1;
        }
        // 大量裁剪或放弃长重做分支后，归还空槽；留出增长空间避免反复扩缩容。
        if self.entries.capacity() > 64 && self.entries.len() < self.entries.capacity() / 4 {
            self.entries.shrink_to(self.entries.len() * 2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_branch_keeps_undone_pdf_position_even_after_trimming() {
        let mut h = History::new();
        h.set_cap(1);
        h.push("A", (), 1);
        h.push("B", (), 1);
        h.undo();
        assert_eq!((h.current_revision(), h.current_pdf_revision()), (1, 1));
        h.push_tagged("笔记", (), 1, false);
        assert_eq!(h.current_pdf_revision(), 1);
        h.undo();
        h.redo();
        assert_eq!(h.current_pdf_revision(), 1);
        h.push("C", (), 1);
        assert_eq!(h.current_pdf_revision(), 3);
    }

    #[test]
    fn undo_and_redo_walk_in_order() {
        let mut history = History::new();
        history.push("第一条", 1, 10);
        history.push("第二条", 2, 10);

        assert_eq!(history.undo().map(|entry| entry.command), Some(2));
        assert_eq!(history.peek_undo().map(|entry| entry.command), Some(1));
        assert_eq!(history.undo().map(|entry| entry.command), Some(1));
        assert!(!history.can_undo());
        assert!(history.undo().is_none(), "栈空时返回 None");

        assert_eq!(history.redo().map(|entry| entry.command), Some(1));
        assert_eq!(history.redo().map(|entry| entry.command), Some(2));
        assert!(!history.can_redo());
    }

    #[test]
    fn pushing_a_new_edit_drops_the_redo_branch() {
        let mut history = History::new();
        history.push("a", 1, 1);
        history.push("b", 2, 1);
        history.undo();
        assert!(history.can_redo());
        history.push("c", 3, 1);
        assert!(!history.can_redo(), "新编辑必须清空重做分支");
        assert_eq!(
            history.descriptions().collect::<Vec<_>>(),
            vec!["a", "c"],
            "撤销掉的那条不应留在撤销栈里"
        );
    }

    #[test]
    fn descriptions_are_indexable_for_virtualized_lists() {
        let mut history = History::new();
        assert!(history.is_empty());
        history.push("高亮（第 1 页）", 1u32, 1);
        history.push("墨迹（第 2 页）", 2u32, 1);
        assert_eq!(history.len(), 2);
        assert_eq!(history.description(0), Some("高亮（第 1 页）"));
        assert_eq!(history.description(1), Some("墨迹（第 2 页）"));
        assert_eq!(history.description(2), None, "越界不能 panic");
    }

    #[test]
    fn byte_cap_drops_the_oldest_entries() {
        let mut history = History::new();
        history.set_cap(25);
        history.push("a", 1, 10);
        history.push("b", 2, 10);
        history.push("c", 3, 10);
        assert_eq!(
            history.descriptions().collect::<Vec<_>>(),
            vec!["b", "c"],
            "超出上限时丢最旧的"
        );
        assert_eq!(history.dropped(), 1);
    }

    #[test]
    fn a_single_huge_entry_is_kept() {
        let mut history = History::new();
        history.set_cap(10);
        history.push("一张截图", 1, 4096);
        assert_eq!(
            history.descriptions().count(),
            1,
            "单条超限也保留（否则撤销等于失效）"
        );
    }

    #[test]
    fn cursor_moves_keep_bytes_and_branch_releases_only_future_entries() {
        let mut h = History::new();
        h.set_cap(30);
        for n in 1..=5 {
            h.push(n.to_string(), n, 10);
        }
        assert_eq!((h.dropped(), h.estimated_bytes()), (2, 30));
        h.undo();
        h.undo();
        assert_eq!((h.len(), h.redo_len(), h.estimated_bytes()), (1, 2, 30));
        assert_eq!(h.descriptions().collect::<Vec<_>>(), ["3"]);
        assert_eq!(h.description(1), None);
        h.commands_mut().for_each(|n| *n += 10);
        assert_eq!(h.redo().unwrap().command, 14);
        h.push_tagged("new", 42, 7, false);
        assert_eq!(h.commands().copied().collect::<Vec<_>>(), [13, 14, 42]);
        assert_eq!((h.redo_len(), h.estimated_bytes(), h.dropped()), (0, 27, 2));
        assert_eq!((h.current_revision(), h.current_pdf_revision()), (6, 4));
        for _ in 0..3 {
            h.undo().unwrap();
        }
        assert_eq!((h.current_revision(), h.current_pdf_revision()), (2, 2));
        assert_eq!(h.estimated_bytes(), 27);
        h.clear();
        assert_eq!(h.estimated_bytes(), 0);
    }

    #[test]
    fn lowering_cap_keeps_a_contiguous_path_around_cursor() {
        let mut h = History::new();
        h.set_cap(0);
        for i in 1..=5 {
            h.push("a", i, 10);
        }
        h.undo();
        h.undo();
        h.set_cap(20);
        assert_eq!((h.len(), h.redo_len(), h.estimated_bytes()), (1, 1, 20));
        assert_eq!(h.current_revision(), 3);
        assert_eq!(h.undo().unwrap().command, 3);
        assert_eq!(h.current_revision(), 2);
        h.set_cap(1);
        assert_eq!(h.estimated_bytes(), 10);
        assert_eq!(h.redo().unwrap().command, 3);
        assert!(!h.can_redo());
    }

    #[test]
    fn changed_tip_weight_and_extreme_weights_do_not_drift() {
        let mut h = History::new();
        h.set_cap(0);
        h.push("a", (), usize::MAX);
        h.push("b", (), 1);
        h.last_mut().unwrap().weight = 2;
        h.last_mut().unwrap().weight = usize::MAX;
        assert_eq!(h.estimated_bytes(), 2 * usize::MAX as u128);
        h.undo();
        h.redo();
        h.set_cap(usize::MAX);
        assert_eq!(h.estimated_bytes(), usize::MAX as u128);
        assert_eq!(h.dropped(), 1);
        h.last_mut().unwrap().weight = 3;
        h.push("c", (), 4);
        assert_eq!(h.estimated_bytes(), 7);
    }

    #[test]
    fn clear_resets_everything() {
        let mut history = History::new();
        history.push("a", 1, 1);
        history.undo();
        history.clear();
        assert!(!history.can_undo() && !history.can_redo());
        assert_eq!(history.descriptions().count(), 0);
    }
}
