//! 编辑历史（撤销 / 重做）—— D-118 S3。
//!
//! **一条栈，严格时间序**：注释编辑与"重选截图/引用点"混在同一个历史里。分成两条栈会让
//! Ctrl+Z 的语义变得不可预测（"撤销刚才那件事"必须按时间，而不是按类别）。
//!
//! 三个设计点：
//! * **按字节设上限**（不是按条数）：注释命令一字节量级、截图命令数 MB，
//!   按字节才能让"注释留很多、截图留很少"自然发生；
//! * **命令持有旧值**：撤销时把值**移回**应用，不做深拷贝（否则截图会让内存翻 N 倍）；
//! * **可撤销粒度由调用方决定**：一次拖拽 = 一条命令（不是每帧一条）。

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
    undo: Vec<Entry<T>>,
    redo: Vec<Entry<T>>,
    /// 上限（字节）。`0` = 不限制。
    cap: usize,
    /// 已经裁掉多少条（可视列表里可以提示"更早的记录已丢弃"）。
    dropped: usize,
    /// 最后一条被裁掉的记录是剩余历史的起点。
    base: (u64, u64),
    /// 已发出的最大修订号。
    revision: u64,
    /// 当前状态对应的修订号（空历史 = 0）。
    position: u64,
    /// 已发出的最大 PDF 修订号。
    pdf_revision: u64,
    /// 当前状态对应的 PDF 修订号。
    pdf_position: u64,
}

impl<T> Default for History<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T> History<T> {
    /// 默认上限：64 MiB（够放很多注释命令、但放不下几十张截图）。
    pub const DEFAULT_CAP: usize = 64 * 1024 * 1024;

    /// 空历史（默认上限）。
    pub fn new() -> Self {
        Self {
            undo: Vec::new(),
            redo: Vec::new(),
            cap: Self::DEFAULT_CAP,
            dropped: 0,
            base: (0, 0),
            revision: 0,
            position: 0,
            pdf_revision: 0,
            pdf_position: 0,
        }
    }

    /// 改上限（字节；`0` = 不限制）。
    pub fn set_cap(&mut self, cap: usize) {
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
        self.revision += 1;
        self.position = self.revision;
        if affects_pdf {
            self.pdf_revision += 1;
            self.pdf_position = self.pdf_revision;
        }
        // 仅改笔记时继承当前节点。撤销后，最大修订号可能属于已丢弃的分支。
        self.undo.push(Entry {
            description: description.into(),
            command,
            weight,
            revision: self.revision,
            pdf_revision: self.pdf_position,
        });
        self.redo.clear();
        self.trim();
    }

    /// 撤销：返回需要应用的那条命令（已移入重做栈）。
    ///
    /// 要求 `T: Clone` —— 但调用方的命令类型**必须让 clone 是廉价的**
    /// （截图之类的大对象用 `Arc` 包一层），否则撤销会把内存放大 N 倍。
    pub fn undo(&mut self) -> Option<Entry<T>>
    where
        T: Clone,
    {
        let entry = self.undo.pop()?;
        self.position = self
            .undo
            .last()
            .map(|entry| entry.revision)
            .unwrap_or(self.base.0);
        self.pdf_position = self
            .undo
            .last()
            .map(|entry| entry.pdf_revision)
            .unwrap_or(self.base.1);
        self.redo.push(entry.clone());
        Some(entry)
    }

    /// 重做：返回需要应用的那条命令。
    pub fn redo(&mut self) -> Option<Entry<T>>
    where
        T: Clone,
    {
        let entry = self.redo.pop()?;
        self.position = entry.revision;
        self.pdf_position = entry.pdf_revision;
        self.undo.push(entry.clone());
        Some(entry)
    }

    /// 最后一条可撤销命令（用于合并连续 resize）。
    pub fn last_mut(&mut self) -> Option<&mut Entry<T>> {
        self.undo.last_mut()
    }

    /// 是否可撤销。
    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    /// 是否可重做。
    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// 下一条将被撤销的描述（用于提示"已撤销：…"之前先取）。
    pub fn peek_undo(&self) -> Option<&Entry<T>> {
        self.undo.last()
    }

    /// 下一条将被重做的描述。
    pub fn peek_redo(&self) -> Option<&Entry<T>> {
        self.redo.last()
    }

    /// 当前可撤销的全部描述（旧 → 新）。
    pub fn descriptions(&self) -> impl Iterator<Item = &str> {
        self.undo.iter().map(|entry| entry.description.as_str())
    }

    /// 可撤销的条数（虚拟化列表要知道总行数）。
    pub fn len(&self) -> usize {
        self.undo.len()
    }

    /// 是否没有任何可撤销的记录。
    pub fn is_empty(&self) -> bool {
        self.undo.is_empty()
    }

    /// 第 `index` 条（旧 → 新）的描述；越界返回 `None`。
    ///
    /// 可视列表按**行号**取：1000 条编辑时不能每帧把所有描述都排版一遍
    /// （实测 undo 那一帧 323ms，其中几乎全是 1001 个 `ui.label` 的布局与布局缓存）。
    pub fn description(&self, index: usize) -> Option<&str> {
        self.undo.get(index).map(|entry| entry.description.as_str())
    }

    /// 已丢弃的条数。
    pub fn dropped(&self) -> usize {
        self.dropped
    }

    /// 当前仍可撤销或重做的命令。
    pub fn commands(&self) -> impl Iterator<Item = &T> {
        self.undo
            .iter()
            .chain(&self.redo)
            .map(|entry| &entry.command)
    }

    /// 遍历/修改所有命令（撤销栈 + 重做栈），用于写回后把注释快照重新绑定到 PDF 对象号。
    pub fn commands_mut(&mut self) -> impl Iterator<Item = &mut T> {
        self.undo
            .iter_mut()
            .chain(self.redo.iter_mut())
            .map(|entry| &mut entry.command)
    }

    /// 清空撤销/重做栈（新开文档时用）。
    pub fn clear(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.dropped = 0;
        self.base = (0, 0);
        self.revision = 0;
        self.position = 0;
        self.pdf_revision = 0;
        self.pdf_position = 0;
    }

    /// 当前状态对应的修订号（保存点与它比较判断脏位）。
    pub fn current_revision(&self) -> u64 {
        self.position
    }

    /// 当前状态对应的 PDF 修订号（preview/引用点编辑不影响它）。
    pub fn current_pdf_revision(&self) -> u64 {
        self.pdf_position
    }

    /// 按字节裁剪：从**最旧**的一端丢。
    fn trim(&mut self) {
        if self.cap == 0 {
            return;
        }
        let mut total: usize = self.undo.iter().map(|entry| entry.weight).sum();
        while total > self.cap && self.undo.len() > 1 {
            let removed = self.undo.remove(0);
            total = total.saturating_sub(removed.weight);
            self.base = (removed.revision, removed.pdf_revision);
            self.dropped += 1;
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
    fn clear_resets_everything() {
        let mut history = History::new();
        history.push("a", 1, 1);
        history.undo();
        history.clear();
        assert!(!history.can_undo() && !history.can_redo());
        assert_eq!(history.descriptions().count(), 0);
    }
}
