//! **S5 写回 PDF**：把标注写成真正的 PDF 注释（S5b-1）。
//!
//! 背景与契约见 [`docs/writeback.md`](../../../docs/writeback.md)
//! 与 D-123/D-124；FFI 的完整说明（函数表、ABI、排查步骤）见
//! [`docs/writeback.md`](../../../docs/writeback.md)。
//!
//! ## 为什么有这一层 FFI
//! `pdfium-render 0.9.4` 没有注释 API，也不暴露 document/page 句柄；而 PDFium 的 C API
//! 提供了创建注释与生成外观的能力。这里用 `libloading` 直接绑定那十几个函数。
//!
//! ## 三条硬约定（改这个文件前先读）
//! 1. **只在子进程里调用**：本模块绕过 `pdfium-render` 的全局锁，与后台渲染线程并发会崩。
//!    产品路径是 `app --writeback <job.json>`（见 `app::writeback`）；
//! 2. **调用方必须先初始化 PDFium**（`backend_pdfium::pdfium()`），本模块不 `Init/Destroy`；
//! 3. **不覆盖输入文件**：本模块只写 `spec.output`；临时文件 + rename + 校验由调用方负责。
//!
//! ## 四种标注怎么写
//! | 种类 | 语义字段 | 外观（`/AP`） |
//! | --- | --- | --- |
//! | 墨迹 | `FPDFAnnot_AddInkStroke` → `/InkList` | `AppendObject` 生成带资源字典的 Form |
//! | 高亮 | `FPDFAnnot_AppendAttachmentPoints` → `/QuadPoints` | **不写**：写了就是不透明填充，会盖住文字 |
//! | 下划线 | 同上 | `SetAP`：每个 quad 底部一条线 |
//! | 删除线 | 同上 | `SetAP`：每个 quad 中线一条线 |
//!
//! 实测依据（无 AP 时的渲染结果）：墨迹不可见（1 px）、下划线 0 px、删除线只覆盖文字（24 px）、
//! 高亮可被 PDFium 合成（文字仍可读）。详见评估 §12。

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void, CString};
use std::os::raw::c_float;
use std::path::{Path, PathBuf};

use pdfcore::annotation::{Annotation, AnnotationKind, TEXT_MARK_LINE_WIDTH, UNDERLINE_GAP};
use pdfcore::prelude::{PageIndex, Point, Rect};

use crate::pdf_index::{ObjectIndex, PageAnnotations, PdfObjectRef};

// ============================================================ 对外类型

/// 一次写回任务。
#[derive(Debug, Clone)]
pub struct WritebackSpec {
    /// 源 PDF（只读，**绝不覆盖**）。
    pub source: PathBuf,
    /// 输出 PDF（通常是 `<原名>.annotated.pdf` 或临时文件）。
    pub output: PathBuf,
    /// 逐页要写入的标注。
    pub pages: Vec<WritebackPage>,
    /// 外部注释正文更新（对象号定位；只改 `/Contents`）。
    pub updates: Vec<WritebackUpdate>,
    /// 外部注释删除（对象号定位；Popup 子对象一并删）。
    pub deletes: Vec<PdfObjectRef>,
}

/// 一条按对象号定位的正文更新。
#[derive(Debug, Clone)]
pub struct WritebackUpdate {
    /// 注释对象号。
    pub reference: PdfObjectRef,
    /// 新正文（空 = 删除 `/Contents`）。
    pub body: Option<String>,
}

/// 某一页要写入的标注。
#[derive(Debug, Clone)]
pub struct WritebackPage {
    /// 页号（0 起）。
    pub page: PageIndex,
    /// 渲染盒左下角在 PDF MediaBox 坐标系中的原点；写回时加回。
    pub origin: Point,
    /// 该页的标注（顺序即写入顺序）。
    pub annotations: Vec<WritebackAnnotation>,
}

/// 一条要写进 PDF 的标注。
///
/// 几何与 `pdfcore::annotation` 完全一致（**未旋转页面空间**）；`body` 是注释正文，
/// 写到 PDF 的 `/Contents`。
#[derive(Debug, Clone)]
pub struct WritebackAnnotation {
    /// 标注 id（用于 `/NM` 标记，保证重复写回不会叠两遍）。`None` 表示不打标记。
    pub id: Option<u64>,
    /// 种类与几何。
    pub kind: AnnotationKind,
    /// RGB。
    pub color: [u8; 3],
    /// 不透明度，写入注释 /CA 及对应的外观图形状态。
    pub opacity: f32,
    /// 正文（写到 `/Contents`，UTF-16LE）。
    pub body: Option<String>,
}

/// 同一输入快照中已由 PDFium 和对象索引逐页核对过的原始计数。
#[derive(Debug, Clone)]
pub struct InputCounts {
    /// 完整输入 PDF 的 SHA-256。
    pub sha256: [u8; 32],
    /// 每页 /Annots 数组的全部条目，包括链接、弹窗及隐藏注释。
    pub pages: Vec<usize>,
}

impl InputCounts {
    fn matches(&self, bytes: &[u8], index: &[PageAnnotations]) -> bool {
        use sha2::{Digest, Sha256};
        self.pages.len() == index.len()
            && self
                .pages
                .iter()
                .zip(index)
                .all(|(&count, entries)| entries.as_ref().is_ok_and(|items| items.len() == count))
            && self.sha256 == Sha256::digest(bytes)[..]
    }
}

/// 增量写回补充数据。
///
/// 不塞进 [`WritebackAnnotation`] 是为了不改已有结构体字面量；
/// 与 [`crate::pdf_patch::InlineChanges`] 一样，属于"旁路"补充数据。
#[derive(Debug, Clone, Default)]
pub struct AnnotationMetadata {
    /// 未提供或与实际输入不符时，回退到 PDFium 逐页统计。
    pub input_counts: Option<InputCounts>,
    /// 仅增量保存支持新增文字回复。键是子项的自有标识。
    pub replies: HashMap<u64, crate::pdf_patch::ReplyTarget>,
    /// 仅增量写回使用。与正文变更分别授权。
    pub styles: Vec<crate::pdf_patch::StyleUpdate>,
    /// 新注释：按 `/NM` 里的 id。
    pub by_id: HashMap<u64, crate::pdf_patch::AnnotationMeta>,
    /// 正文更新：按注释对象号（用来刷新 `/M`）。
    pub by_ref: HashMap<PdfObjectRef, crate::pdf_patch::AnnotationMeta>,
}

/// 写回结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WritebackReport {
    /// 实际写入的注释条数。
    pub annotations: usize,
    /// 输出文件字节数。
    pub bytes: u64,
}

/// 写回失败的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WritebackError {
    /// 文件读写失败（含"输出与源相同"这类契约错误）。
    Io(String),
    /// 找不到/加载不了 PDFium 动态库。
    Library(String),
    /// 任务本身不合法（页号越界、几何退化、输出路径等于源）。
    Invalid(String),
    /// PDFium 调用失败；`stage` 指出是哪一步，便于按文档排查。
    Pdfium {
        /// 失败发生的位置（例如 `FPDFPage_CreateAnnot`）。
        stage: &'static str,
        /// 细节。
        message: String,
    },
}

impl std::fmt::Display for WritebackError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(message) => write!(formatter, "文件操作失败：{message}"),
            Self::Library(message) => write!(formatter, "PDFium 加载失败：{message}"),
            Self::Invalid(message) => write!(formatter, "写回任务不合法：{message}"),
            Self::Pdfium { stage, message } => {
                write!(formatter, "PDFium 调用失败（{stage}）：{message}")
            }
        }
    }
}

impl std::error::Error for WritebackError {}

/// 本模块的 `Result` 别名。
pub type WritebackResult<T> = std::result::Result<T, WritebackError>;

// ============================================================ 写回入口

/// 把 `spec` 里的标注写进 `spec.output`，并**重开输出文件核对注释数量**。
///
/// ## 前置条件
/// * 本进程已初始化 PDFium（`backend_pdfium::pdfium()`）；
/// * 当前进程里**没有其它线程**在使用 PDFium（子进程模型）；
/// * `spec.output != spec.source`（不允许原地覆盖；原子替换由调用方做）。
///
/// ## 行为
/// * 逐页 `FPDFPage_CreateAnnot` + 语义字段 + `SetAP` 外观（高亮除外）；
/// * `FPDF_SaveAsCopy(..., FPDF_NO_INCREMENTAL)` 全量重写；
/// * 保存后重开输出、逐页核对"原有注释 + 新增"的数量与页数；不一致即报错。
pub fn write(spec: &WritebackSpec) -> WritebackResult<WritebackReport> {
    write_with_inline(spec, &crate::pdf_patch::InlineChanges::default())
}

/// 全量写回 + 内联注释改动。
pub fn write_with_inline(
    spec: &WritebackSpec,
    inline: &crate::pdf_patch::InlineChanges,
) -> WritebackResult<WritebackReport> {
    write_with_mode(spec, false, inline, &AnnotationMetadata::default())
}

/// 增量保存：把改动追加到原文件之后（保留原有对象/外部注释的原始结构）。
///
/// 原地写入用它 —— PDFium 全量重写会把 Adobe 等阅读器的对象流展开，
/// 有用户实测 Okular 保存时报“文件有问题”；增量保存不动原有对象（D-141）。
pub fn write_incremental(spec: &WritebackSpec) -> WritebackResult<WritebackReport> {
    // P4c：正文/删除都由 pdf_patch 以对象级增量处理；新注释才需要 PDFium。
    // 不再按 gen>0 做全量兜底。
    write_incremental_with_inline(spec, &crate::pdf_patch::InlineChanges::default())
}

/// 增量写回 + 内联注释改动。
pub fn write_incremental_with_inline(
    spec: &WritebackSpec,
    inline: &crate::pdf_patch::InlineChanges,
) -> WritebackResult<WritebackReport> {
    write_incremental_with_meta(spec, inline, &AnnotationMetadata::default())
}

/// 增量写回：带作者/时间的补充表。
pub fn write_incremental_with_meta(
    spec: &WritebackSpec,
    inline: &crate::pdf_patch::InlineChanges,
    meta: &AnnotationMetadata,
) -> WritebackResult<WritebackReport> {
    write_with_mode(spec, true, inline, meta)
}

fn validate_inline_and_count_deletes(
    pages: &[PageAnnotations],
    inline: &crate::pdf_patch::InlineChanges,
) -> WritebackResult<Vec<usize>> {
    let mut counts = vec![0usize; pages.len()];
    let at = |page: u32, position: usize| {
        let entry = pages
            .get(page as usize)
            .ok_or_else(|| WritebackError::Invalid(format!("页号 {page} 越界")))?
            .as_ref()
            .map_err(|e| WritebackError::Invalid(e.clone()))?
            .iter()
            .filter(|entry| entry.visible_supported())
            .nth(position)
            .ok_or_else(|| {
                WritebackError::Invalid(format!("第 {} 页内联注释位置 {position} 越界", page + 1))
            })?;
        if entry.reference.is_some() {
            return Err(WritebackError::Invalid("目标不是内联注释".into()));
        }
        Ok(entry.protection)
    };
    for update in &inline.updates {
        at(update.page, update.position)?
            .check_body()
            .map_err(|e| WritebackError::Invalid(e.into()))?;
    }
    for delete in &inline.deletes {
        at(delete.page, delete.position)?
            .check_delete()
            .map_err(|e| WritebackError::Invalid(e.into()))?;
        counts[delete.page as usize] += 1;
    }
    Ok(counts)
}

fn only_objectified(spec: &WritebackSpec) -> bool {
    !spec.pages.is_empty()
        && spec.pages.iter().all(|page| {
            page.annotations.iter().all(|annotation| {
                matches!(
                    annotation.kind,
                    AnnotationKind::Highlight { .. }
                        | AnnotationKind::Underline { .. }
                        | AnnotationKind::StrikeOut { .. }
                        | AnnotationKind::Ink { .. }
                        | AnnotationKind::Note { .. }
                )
            })
        })
}

/// 仅计量实际执行的增量写回阶段。输出只包含固定字段，不包含任务内容。
struct WriterTiming {
    last: Option<std::time::Instant>,
    fields: String,
}

impl WriterTiming {
    fn new() -> Self {
        Self {
            last: (std::env::var_os("PDF_READER_TIMING").as_deref() == Some("1".as_ref()))
                .then(std::time::Instant::now),
            fields: String::new(),
        }
    }

    fn end(&mut self, stage: &'static str) {
        use std::fmt::Write;
        if let Some(last) = &mut self.last {
            let now = std::time::Instant::now();
            let elapsed = now.duration_since(*last).as_secs_f64() * 1000.;
            *last = now;
            let _ = write!(self.fields, " {stage}_ms={elapsed:.3}");
        }
    }

    fn finish(mut self, reused: bool) {
        use std::io::Write;
        if self.last.is_some() {
            self.end("OutputCount");
            let mode = if reused { "reused" } else { "scanned" };
            let _ = writeln!(
                std::io::stderr().lock(),
                "[timing] op=Writer counts={mode}{}",
                self.fields
            );
        }
    }
}

fn write_with_mode(
    spec: &WritebackSpec,
    incremental: bool,
    inline: &crate::pdf_patch::InlineChanges,
    meta: &AnnotationMetadata,
) -> WritebackResult<WritebackReport> {
    if spec.source == spec.output {
        return Err(WritebackError::Invalid(
            "输出路径与源文件相同；写回必须写到新文件（替换由调用方原子完成）".to_string(),
        ));
    }
    if !spec.source.is_file() {
        return Err(WritebackError::Io(format!(
            "源文件不存在：{}",
            spec.source.display()
        )));
    }
    validate(spec)?;
    if !meta.replies.is_empty() && (!incremental || !only_objectified(spec)) {
        return Err(WritebackError::Invalid("回复仅支持增量追加文字注释".into()));
    }
    if spec.pages.is_empty()
        && spec.updates.is_empty()
        && spec.deletes.is_empty()
        && inline.is_empty()
        && meta.styles.is_empty()
    {
        // 无任何改动：不要为了“写回”而让 PDFium 重写整份文件。
        std::fs::copy(&spec.source, &spec.output).map_err(|error| {
            WritebackError::Io(format!(
                "复制源文件到 {} 失败：{error}",
                spec.output.display()
            ))
        })?;
        let bytes = std::fs::metadata(&spec.output)
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        return Ok(WritebackReport {
            annotations: 0,
            bytes,
        });
    }

    let mut timing = WriterTiming::new();
    let ffi = Ffi::load()?;
    let source_bytes = std::fs::read(&spec.source)
        .map_err(|error| WritebackError::Io(format!("读取源文件失败：{error}")))?;
    timing.end("Read");
    let source_index = ObjectIndex::new(&source_bytes);
    let page_entries = source_index
        .annotation_index()
        .map_err(|error| WritebackError::Invalid(format!("解析注释对象号失败：{error}")))?;
    if !meta.styles.is_empty()
        && (!incremental
            || meta
                .styles
                .iter()
                .any(|s| spec.deletes.contains(&s.reference)))
    {
        return Err(WritebackError::Invalid(
            "样式更新要求增量写回，且不能同时删除目标".into(),
        ));
    }
    let mut locations = HashMap::new();
    let mut popup_pages = HashMap::new();
    let mut popups: HashMap<PdfObjectRef, PdfObjectRef> = HashMap::new();
    for (page, entries) in page_entries.iter().enumerate() {
        let entries = match entries {
            Ok(entries) => entries,
            // 增量写回只修改指定页。全量重写时每页都要有可靠索引。
            Err(_) if incremental => continue,
            Err(e) => return Err(WritebackError::Invalid(e.clone())),
        };
        for (index, entry) in entries.iter().enumerate() {
            if let Some(reference) = entry.reference {
                if entry.subtype == Some(16) {
                    popup_pages.insert(reference, page);
                }
                if !entry.visible_supported() {
                    continue;
                }
                locations.insert(reference, (page, index, entry.protection));
                if let Some(popup) = entry.popup {
                    popups.insert(reference, popup);
                }
            }
        }
    }
    let mut page_updates: HashMap<usize, Vec<&WritebackUpdate>> = HashMap::new();
    for update in &spec.updates {
        let Some(&(page, _, protection)) = locations.get(&update.reference) else {
            return Err(WritebackError::Invalid(format!(
                "要改正文的注释对象 {:?} 不在当前 PDF 中（可能已被外部修改）",
                update.reference
            )));
        };
        protection
            .check_body()
            .map_err(|e| WritebackError::Invalid(e.into()))?;
        if !incremental {
            // 全量保存时 PDFium 会统一重写对象，仍由它更新；增量保存才走 pdf_patch。
            page_updates.entry(page).or_default().push(update);
        }
    }
    // 删除统一在保存后用 pdf_patch 改页对象；这里只校验对象存在。
    let mut deleted_counts = validate_inline_and_count_deletes(&page_entries, inline)?;
    for reference in &spec.deletes {
        let Some(&(page, _, protection)) = locations.get(reference) else {
            return Err(WritebackError::Invalid(format!(
                "要删除的注释对象 {reference:?} 不在当前 PDF 中（可能已被外部修改）"
            )));
        };
        protection
            .check_delete()
            .map_err(|e| WritebackError::Invalid(e.into()))?;
        deleted_counts[page] += 1;
        if let Some(popup) = popups.get(reference) {
            if let Some(&popup_page) = popup_pages.get(popup) {
                deleted_counts[popup_page] += 1;
            }
        }
    }

    timing.end("Index");
    // 空任务已在上方复制返回。对象级增量路径的 PDFium、索引和补丁共用同一份字节。
    let indexed = incremental && (spec.pages.is_empty() || only_objectified(spec));

    // 期望的逐页注释数（同步之后）；保存后用它核对
    let mut expected: Vec<usize>;
    unsafe {
        let document = if indexed {
            // source_bytes 在关闭句柄后才释放，与打开会话的原生注释读回一致。
            (ffi.load_mem_document)(
                source_bytes.as_ptr().cast(),
                source_bytes.len(),
                std::ptr::null(),
            )
        } else {
            let source = CString::new(spec.source.to_string_lossy().as_ref())
                .map_err(|_| WritebackError::Invalid("源路径含 NUL 字节".to_string()))?;
            (ffi.load_document)(source.as_ptr(), std::ptr::null())
        };
        if document.is_null() {
            return Err(WritebackError::Pdfium {
                stage: "FPDF_LoadDocument",
                message: format!(
                    "打不开 {}（加密文档需要密码；S5b 明确拒绝加密文档）",
                    spec.source.display()
                ),
            });
        }
        // 闸门（用户确认的 S5 策略）：加密 / 有数字签名 → 拒绝。
        // 备注：PDF 的"权限位"只对加密文档存在；既然加密文档整体拒绝，
        // `annotate == false` 这一类也就被这道闸门覆盖了。
        if (ffi.security_revision)(document) >= 0 {
            (ffi.close_document)(document);
            return Err(WritebackError::Invalid(
                "加密文档：写回需要 owner 密码，且权限位可能禁止批注；S5b 拒绝".to_string(),
            ));
        }
        let signatures = (ffi.signature_count)(document);
        if signatures > 0 {
            (ffi.close_document)(document);
            return Err(WritebackError::Invalid(format!(
                "文档带 {signatures} 个数字签名：写回会让签名失效；S5b 拒绝"
            )));
        }

        let page_count = (ffi.page_count)(document).max(0) as usize;

        if page_count != page_entries.len() {
            (ffi.close_document)(document);
            return Err(WritebackError::Invalid("注释索引与 PDF 页数不一致".into()));
        }
        // 写之前先确认页号合法，避免写了一半才失败
        for page in &spec.pages {
            let index = page.page.get() as usize;
            if index >= page_count {
                (ffi.close_document)(document);
                return Err(WritebackError::Invalid(format!(
                    "页号 {} 越界（文档共 {page_count} 页）",
                    page.page.display_number()
                )));
            }
        }

        if indexed {
            timing.end("Open");
            let cached = meta
                .input_counts
                .as_ref()
                .filter(|input| input.matches(&source_bytes, &page_entries));
            let mut source_counts = if let Some(input) = cached {
                (ffi.close_document)(document);
                input.pages.clone()
            } else {
                scan_counts_and_close(&ffi, document, page_count)?
            };
            timing.end("InputCount");
            for (slot, deleted) in source_counts.iter_mut().zip(deleted_counts) {
                *slot = slot.saturating_sub(deleted);
            }
            let mut new_markups = Vec::new();
            let mut new_inks = Vec::new();
            let mut new_notes = Vec::new();
            let mut new_per_page = vec![0usize; page_count];
            for page in &spec.pages {
                for annotation in &page.annotations {
                    let kind = shifted_kind(&annotation.kind, page.origin);
                    if let AnnotationKind::Note { rect } = &kind {
                        new_notes.push(crate::pdf_patch::NewNote {
                            page: page.page.get(),
                            id: annotation.id,
                            rect: *rect,
                            color: annotation.color,
                            opacity: annotation.opacity,
                            body: annotation.body.clone(),
                        });
                        new_per_page[page.page.get() as usize] += 1;
                        continue;
                    }
                    let (kind, quads) = match &kind {
                        // 便签在上面单独收集，不会到这里。
                        AnnotationKind::Note { .. } => continue,
                        AnnotationKind::Highlight { quads } => {
                            (crate::pdf_patch::MarkupKind::Highlight, quads.clone())
                        }
                        AnnotationKind::Underline { quads } => {
                            (crate::pdf_patch::MarkupKind::Underline, quads.clone())
                        }
                        AnnotationKind::StrikeOut { quads } => {
                            (crate::pdf_patch::MarkupKind::StrikeOut, quads.clone())
                        }
                        AnnotationKind::Ink { points, width } => {
                            let (min_x, min_y, max_x, max_y) = points.iter().fold(
                                (
                                    f32::INFINITY,
                                    f32::INFINITY,
                                    f32::NEG_INFINITY,
                                    f32::NEG_INFINITY,
                                ),
                                |(min_x, min_y, max_x, max_y), point| {
                                    (
                                        min_x.min(point.x),
                                        min_y.min(point.y),
                                        max_x.max(point.x),
                                        max_y.max(point.y),
                                    )
                                },
                            );
                            let (min_x, min_y, max_x, max_y) = if min_x.is_finite() {
                                (min_x, min_y, max_x, max_y)
                            } else {
                                (0.0, 0.0, 0.0, 0.0)
                            };
                            new_inks.push(crate::pdf_patch::NewInk {
                                page: page.page.get(),
                                id: annotation.id,
                                rect: Rect::new(
                                    min_x - width * 0.5,
                                    min_y - width * 0.5,
                                    (max_x - min_x) + width,
                                    (max_y - min_y) + width,
                                ),
                                points: points.clone(),
                                width: *width,
                                color: annotation.color,
                                opacity: annotation.opacity,
                                body: annotation.body.clone(),
                            });
                            new_per_page[page.page.get() as usize] += 1;
                            continue;
                        }
                    };
                    let rect = quads
                        .iter()
                        .copied()
                        .reduce(|a, b| a.union(b))
                        .unwrap_or(Rect::new(0.0, 0.0, 0.0, 0.0));
                    new_markups.push(crate::pdf_patch::NewMarkup {
                        page: page.page.get(),
                        id: annotation.id,
                        rect,
                        quads,
                        kind,
                        color: annotation.color,
                        opacity: annotation.opacity,
                        body: annotation.body.clone(),
                    });
                    new_per_page[page.page.get() as usize] += 1;
                }
            }
            for (slot, added) in source_counts.iter_mut().zip(new_per_page) {
                *slot += added;
            }
            let updates: Vec<(PdfObjectRef, Option<String>)> = spec
                .updates
                .iter()
                .map(|update| (update.reference, update.body.clone()))
                .collect();
            let modified = modified_by_ref(meta);
            let mut bytes = if meta.styles.is_empty() {
                crate::pdf_patch::append_indexed_content_updates(&source_index, &updates, &modified)
            } else {
                let styled =
                    crate::pdf_patch::append_styles(&source_index, &page_entries, &meta.styles)
                        .map_err(WritebackError::Invalid)?;
                if updates.is_empty() {
                    Ok(styled)
                } else {
                    // 正文修订以新样式为基准，不能把刚写入的外观引用改回去。
                    crate::pdf_patch::append_content_updates(&styled, &updates, &modified)
                }
            }
            .map_err(WritebackError::Invalid)?;
            // 下一个补丁的输入可能已经有新版本，不能沿用源文件索引。
            drop(source_index);
            drop(source_bytes);
            // 内联位置以源页为准，必须在删除其它对象使下标前移之前应用。
            if !inline.is_empty() {
                bytes = crate::pdf_patch::append_inline_changes(&bytes, inline)
                    .map_err(WritebackError::Invalid)?;
            }
            if !spec.deletes.is_empty() {
                bytes = crate::pdf_patch::append_deletes(&bytes, &spec.deletes)
                    .map_err(WritebackError::Invalid)?;
            }
            if !new_markups.is_empty()
                || !new_inks.is_empty()
                || !new_notes.is_empty()
                || !meta.replies.is_empty()
            {
                bytes = crate::pdf_patch::append_with_replies(
                    &bytes,
                    &new_markups,
                    &new_inks,
                    &new_notes,
                    &meta.by_id,
                    &meta.replies,
                )
                .map_err(WritebackError::Invalid)?;
            }
            timing.end("Patch");
            std::fs::write(&spec.output, &bytes).map_err(|error| {
                WritebackError::Io(format!(
                    "写输出文件 {} 失败：{error}",
                    spec.output.display()
                ))
            })?;
            timing.end("Write");
            verify_counts(spec, &source_counts, &ffi)?;
            timing.finish(cached.is_some());
            return Ok(WritebackReport {
                annotations: new_markups.len() + new_inks.len() + new_notes.len(),
                bytes: bytes.len() as u64,
            });
        }

        drop(source_index);
        drop(source_bytes);
        expected = vec![0usize; page_count];
        let mut desired: HashMap<u32, HashMap<u64, &WritebackAnnotation>> = HashMap::new();
        for page in &spec.pages {
            let entry = desired.entry(page.page.get()).or_default();
            for annotation in &page.annotations {
                if let Some(id) = annotation.id {
                    entry.insert(id, annotation);
                }
            }
        }

        // **同步**（S5c）：以 `/NM` 标记识别"上次写回的注释"。
        // 其它程序加的注释（无标记）一律不碰。
        for (index, expected_slot) in expected.iter_mut().enumerate() {
            let handle = (ffi.load_page)(document, index as c_int);
            if handle.is_null() {
                (ffi.close_document)(document);
                return Err(WritebackError::Pdfium {
                    stage: "FPDF_LoadPage",
                    message: format!("第 {} 页加载失败", index + 1),
                });
            }
            let count = checked_count(&ffi, document, handle, index)?;
            let wanted = desired.get(&(index as u32));
            let mut present: std::collections::HashSet<u64> = std::collections::HashSet::new();
            if let Some(updates) = page_updates.get(&index) {
                for update in updates {
                    let (_, annot_index, _) = locations[&update.reference];
                    let annot = (ffi.get_annot)(handle, annot_index as c_int);
                    if annot.is_null() {
                        (ffi.close_page)(handle);
                        (ffi.close_document)(document);
                        return Err(WritebackError::Pdfium {
                            stage: "FPDFPage_GetAnnot",
                            message: format!("更新第 {} 页 #{}", index + 1, annot_index),
                        });
                    }
                    let ok = update_contents(&ffi, annot, update.body.as_deref());
                    (ffi.close_annot)(annot);
                    if !ok {
                        (ffi.close_page)(handle);
                        (ffi.close_document)(document);
                        return Err(WritebackError::Pdfium {
                            stage: "FPDFAnnot_SetStringValue",
                            message: format!("更新第 {} 页 #{} 的正文", index + 1, annot_index),
                        });
                    }
                }
            }
            for annot_index in 0..count as c_int {
                let annot = (ffi.get_annot)(handle, annot_index);
                if annot.is_null() {
                    continue;
                }
                if let Some(id) = read_marker(&ffi, annot) {
                    if wanted.is_some_and(|map| map.contains_key(&id)) {
                        // 已有注释不在 pages 里（pages 只放新注释）；这里只避免
                        // 同一个新注释因重试被加两遍。是否删除由显式 deletes 决定。
                        present.insert(id);
                    }
                }
                (ffi.close_annot)(annot);
            }
            let mut added = 0usize;
            if let Some(page) = spec
                .pages
                .iter()
                .find(|page| page.page.get() as usize == index)
            {
                for annotation in &page.annotations {
                    if let Some(id) = annotation.id {
                        if present.contains(&id) {
                            continue; // 内容已原地更新或完全没变
                        }
                    }
                    add_annotation(&ffi, handle, annotation, page.origin)?;
                    added += 1;
                }
            }
            *expected_slot = count + added;
            (ffi.close_page)(handle);
        }

        let saved = save(&ffi, document, incremental);
        (ffi.close_document)(document);
        let mut bytes = saved?;
        // P4b：外部注释正文用同 (num,gen) 追加版本，不再交给 PDFium 的
        // SetStringValue（它会写 gen0，重开解析旧代）。
        if incremental && !spec.updates.is_empty() {
            let updates: Vec<(PdfObjectRef, Option<String>)> = spec
                .updates
                .iter()
                .map(|update| (update.reference, update.body.clone()))
                .collect();
            let modified = modified_by_ref(meta);
            bytes = crate::pdf_patch::append_content_updates(&bytes, &updates, &modified)
                .map_err(WritebackError::Invalid)?;
        }
        // 内联位置以源页为准，必须在删除其它对象使下标前移之前应用。
        if !inline.is_empty() {
            bytes = crate::pdf_patch::append_inline_changes(&bytes, inline)
                .map_err(WritebackError::Invalid)?;
        }
        if !spec.deletes.is_empty() {
            bytes = crate::pdf_patch::append_deletes(&bytes, &spec.deletes)
                .map_err(WritebackError::Invalid)?;
        }
        // PDFium 新建的注释是内联字典；Okular 保存这类注释会丢修改（D-142）。
        // 追加一段增量更新，把它们外置成独立对象。
        if let Some(fixed) =
            crate::pdf_repair::externalize_annotations(&bytes).map_err(WritebackError::Invalid)?
        {
            bytes = fixed;
        }
        for (slot, deleted) in expected.iter_mut().zip(deleted_counts) {
            *slot = slot.saturating_sub(deleted);
        }

        std::fs::write(&spec.output, &bytes).map_err(|error| {
            WritebackError::Io(format!(
                "写输出文件 {} 失败：{error}",
                spec.output.display()
            ))
        })?;
    }

    verify_counts(spec, &expected, &ffi)?;

    Ok(WritebackReport {
        // 语义：本次 PDF 里"我们的注释"总数（新增 + 更新 + 未变），便于 UI 报"共 N 条"
        annotations: spec.pages.iter().map(|page| page.annotations.len()).sum(),
        bytes: std::fs::metadata(&spec.output)
            .map(|metadata| metadata.len())
            .unwrap_or(0),
    })
}

/// 把"按对象号的元数据"压成 `对象号 → 修改时间`（写 `/M` 用）。
fn modified_by_ref(meta: &AnnotationMetadata) -> HashMap<PdfObjectRef, i64> {
    meta.by_ref
        .iter()
        .filter_map(|(reference, info)| info.modified.map(|value| (*reference, value)))
        .collect()
}

/// 读回输出文件的逐页注释数（供调用方校验；**不渲染**）。
///
/// 同样要求调用方已初始化 PDFium，且只在子进程/串行测试里调用。
pub fn count_annotations(path: &Path) -> WritebackResult<Vec<usize>> {
    count_with_ffi(path, &Ffi::load()?)
}

/// 负数是 PDFium 计数失败。出错时释放当前页面和文档，调用方必须直接返回。
unsafe fn checked_count(
    ffi: &Ffi,
    document: *mut c_void,
    page: *mut c_void,
    index: usize,
) -> WritebackResult<usize> {
    let count = (ffi.annot_count)(page);
    if count < 0 {
        (ffi.close_page)(page);
        (ffi.close_document)(document);
        return Err(WritebackError::Pdfium {
            stage: "FPDFPage_GetAnnotCount",
            message: format!("第 {} 页注释计数失败", index + 1),
        });
    }
    Ok(count as usize)
}

fn count_with_ffi(path: &Path, ffi: &Ffi) -> WritebackResult<Vec<usize>> {
    let c_path = CString::new(path.to_string_lossy().as_ref())
        .map_err(|_| WritebackError::Invalid("路径含 NUL 字节".to_string()))?;
    unsafe {
        let document = (ffi.load_document)(c_path.as_ptr(), std::ptr::null());
        if document.is_null() {
            return Err(WritebackError::Pdfium {
                stage: "FPDF_LoadDocument",
                message: format!("打不开 {}", path.display()),
            });
        }
        let page_count = (ffi.page_count)(document).max(0) as usize;
        scan_counts_and_close(ffi, document, page_count)
    }
}

/// 接管已打开的文档，成功或失败均关闭句柄。输出核验始终执行此扫描。
unsafe fn scan_counts_and_close(
    ffi: &Ffi,
    document: *mut c_void,
    page_count: usize,
) -> WritebackResult<Vec<usize>> {
    let mut counts = Vec::with_capacity(page_count);
    for index in 0..page_count {
        let page = (ffi.load_page)(document, index as c_int);
        if page.is_null() {
            (ffi.close_document)(document);
            return Err(WritebackError::Pdfium {
                stage: "FPDF_LoadPage",
                message: format!("第 {} 页加载失败", index + 1),
            });
        }
        counts.push(checked_count(ffi, document, page, index)?);
        (ffi.close_page)(page);
    }
    (ffi.close_document)(document);
    Ok(counts)
}

// ============================================================ 内部：校验/写入/外观

fn validate(spec: &WritebackSpec) -> WritebackResult<()> {
    // `pages` 允许为空：表示"把 PDF 里我们写过的注释全部删掉"（叠层已清空时写回）。
    for page in &spec.pages {
        for annotation in &page.annotations {
            // 复用模型的不变量：退化几何/NaN 在入口就拒绝，避免写坏文件
            if Annotation::new(page.page, annotation.kind.clone()).is_none() {
                return Err(WritebackError::Invalid(format!(
                    "第 {} 页有一条几何无效的标注（{:?}）",
                    page.page.display_number(),
                    annotation.kind
                )));
            }
        }
    }
    Ok(())
}

/// 创建一条注释并写完语义字段与外观。
/// 应用层坐标是“渲染盒坐标系”；写 PDF 时必须加回 MediaBox 原点。
fn shifted_kind(kind: &AnnotationKind, origin: Point) -> AnnotationKind {
    let mut kind = kind.clone();
    match &mut kind {
        AnnotationKind::Highlight { quads }
        | AnnotationKind::Underline { quads }
        | AnnotationKind::StrikeOut { quads } => {
            for quad in quads {
                quad.x += origin.x;
                quad.y += origin.y;
            }
        }
        AnnotationKind::Ink { points, .. } => {
            for point in points {
                point.x += origin.x;
                point.y += origin.y;
            }
        }
        AnnotationKind::Note { rect } => {
            rect.x += origin.x;
            rect.y += origin.y;
        }
    }
    kind
}

unsafe fn add_annotation(
    ffi: &Ffi,
    page: *mut c_void,
    annotation: &WritebackAnnotation,
    origin: Point,
) -> WritebackResult<()> {
    let subtype = match &annotation.kind {
        AnnotationKind::Highlight { .. } => ANNOT_HIGHLIGHT,
        AnnotationKind::Underline { .. } => ANNOT_UNDERLINE,
        AnnotationKind::StrikeOut { .. } => ANNOT_STRIKEOUT,
        AnnotationKind::Ink { .. } => ANNOT_INK,
        AnnotationKind::Note { .. } => ANNOT_TEXT,
    };
    let handle = (ffi.create_annot)(page, subtype);
    if handle.is_null() {
        return Err(WritebackError::Pdfium {
            stage: "FPDFPage_CreateAnnot",
            message: format!("创建子类型 {subtype} 失败"),
        });
    }

    let kind = shifted_kind(&annotation.kind, origin);
    let model = Annotation::new(PageIndex::FIRST, kind.clone())
        .ok_or_else(|| WritebackError::Invalid("几何无效".to_string()))?;
    let bounds = model
        .bounds()
        .ok_or_else(|| WritebackError::Invalid("几何没有包围盒".to_string()))?;

    // 下划线在文字下方留 gap；PDFium 的 AP 会被注释 Rect 裁剪，
    // 所以 Rect 也要向下扩，不能只改内容流。
    let (bottom, height) = if matches!(annotation.kind, AnnotationKind::Underline { .. }) {
        (
            bounds.y - UNDERLINE_GAP - TEXT_MARK_LINE_WIDTH * 0.5,
            bounds.height + UNDERLINE_GAP + TEXT_MARK_LINE_WIDTH * 0.5,
        )
    } else {
        (bounds.y, bounds.height)
    };
    let rect = FsRectF {
        left: bounds.x,
        right: bounds.x + bounds.width,
        bottom,
        top: bottom + height,
    };
    if (ffi.set_rect)(handle, &rect) == 0 {
        (ffi.close_annot)(handle);
        return Err(WritebackError::Pdfium {
            stage: "FPDFAnnot_SetRect",
            message: format!("{rect:?}"),
        });
    }
    let [r, g, b] = annotation.color;
    // alpha 同时写进 /CA（透明度）：不写的话读回永远是 1.0，round-trip 不保真（D-134）
    let alpha = (annotation.opacity.clamp(0.0, 1.0) * 255.0).round() as c_uint;
    if (ffi.set_color)(handle, 0, r as c_uint, g as c_uint, b as c_uint, alpha) == 0 {
        (ffi.close_annot)(handle);
        return Err(WritebackError::Pdfium {
            stage: "FPDFAnnot_SetColor",
            message: format!("{r},{g},{b}"),
        });
    }
    // 打印标志（PDF 的 /F 位 3 = Print）。用户打印时注释应该出现。
    let _ = (ffi.set_flags)(handle, ANNOT_FLAG_PRINT);

    if let Some(id) = annotation.id {
        let marker = wide_string(&marker_value(id));
        let key = CString::new("NM").expect("字面量");
        if (ffi.set_string)(handle, key.as_ptr(), marker.as_ptr()) == 0 {
            (ffi.close_annot)(handle);
            return Err(WritebackError::Pdfium {
                stage: "FPDFAnnot_SetStringValue(NM)",
                message: format!("id={id}"),
            });
        }
    }

    if let Some(body) = &annotation.body {
        let wide = wide_string(body);
        let key = CString::new("Contents").expect("字面量");
        if (ffi.set_string)(handle, key.as_ptr(), wide.as_ptr()) == 0 {
            (ffi.close_annot)(handle);
            return Err(WritebackError::Pdfium {
                stage: "FPDFAnnot_SetStringValue(Contents)",
                message: "正文写入失败".to_string(),
            });
        }
    }
    // /M + /CreationDate：其它阅读器用它排序/显示修改时间。
    let date = crate::pdf_patch::pdf_date_now();
    let wide_date = wide_string(&date);
    for key_name in ["M", "CreationDate"] {
        let key = CString::new(key_name).expect("字面量");
        let _ = (ffi.set_string)(handle, key.as_ptr(), wide_date.as_ptr());
    }
    if let Some(author) = crate::pdf_patch::pdf_author() {
        let wide_author = wide_string(&author);
        let key = CString::new("T").expect("字面量");
        let _ = (ffi.set_string)(handle, key.as_ptr(), wide_author.as_ptr());
    }

    // 线宽写进 /BS（编辑器要知道笔宽；PDFium 不会替我们补）
    if let AnnotationKind::Ink { width, .. } = &kind {
        let _ = (ffi.set_border)(handle, 0.0, 0.0, *width);
    }

    // 语义字段：墨迹写 /InkList；文本类写 /QuadPoints
    match &kind {
        AnnotationKind::Ink { points, .. } => {
            if points.len() < 2 {
                (ffi.close_annot)(handle);
                return Err(WritebackError::Invalid("墨迹至少需要两个点".to_string()));
            }
            let stroke: Vec<FsPointF> = points
                .iter()
                .map(|point| FsPointF {
                    x: point.x,
                    y: point.y,
                })
                .collect();
            if (ffi.add_ink_stroke)(handle, stroke.as_ptr(), stroke.len()) < 0 {
                (ffi.close_annot)(handle);
                return Err(WritebackError::Pdfium {
                    stage: "FPDFAnnot_AddInkStroke",
                    message: format!("{} 个点", stroke.len()),
                });
            }
        }
        _ => {
            for quad in kind.quads() {
                let points = quad_points(*quad);
                if (ffi.append_quad)(handle, &points) == 0 {
                    (ffi.close_annot)(handle);
                    return Err(WritebackError::Pdfium {
                        stage: "FPDFAnnot_AppendAttachmentPoints",
                        message: format!("{quad:?}"),
                    });
                }
            }
        }
    }

    // 外观：
    // * 墨迹用 `AppendObject`（PDFium 原生的 Form XObject，带 /Resources 与 /Matrix；
    //   Okular 保存时对只有 /BBox 的 Form 会报错，见 D-132）；
    // * 下划线/删除线只能 `SetAP`（AppendObject 文档明确只支持 ink/stamp）；
    // * 高亮不写（见模块文档）。
    match &kind {
        AnnotationKind::Ink { points, width } => {
            append_ink_object(ffi, handle, points, *width, annotation.color, alpha)?;
        }
        _ => {
            if let Some(content) = appearance_content(&kind, annotation.color, alpha) {
                let wide = wide_string(&content);
                if (ffi.set_ap)(handle, 0, wide.as_ptr()) == 0 {
                    (ffi.close_annot)(handle);
                    return Err(WritebackError::Pdfium {
                        stage: "FPDFAnnot_SetAP",
                        message: "外观写入失败".to_string(),
                    });
                }
            }
        }
    }

    (ffi.close_annot)(handle);
    Ok(())
}

/// PDFium 的 SetAP 仅在 SetColor 的字节 alpha 小于 255 时提供 /GS。
/// 以实际传给 PDFium 的值为准，避免接近 1 的浮点数舍入后引用不存在的资源。
fn appearance_content(kind: &AnnotationKind, color: [u8; 3], alpha: c_uint) -> Option<String> {
    let (quads, middle) = match kind {
        AnnotationKind::Underline { quads } => (quads, false),
        AnnotationKind::StrikeOut { quads } => (quads, true),
        _ => return None,
    };
    Some(crate::appearance::lines(quads, middle, color, alpha < 255))
}

/// 用 PDFium 的路径对象生成墨迹外观，并 `AppendObject` 到注释上。
///
/// PDFium 会生成标准的 Form XObject（含 `/Resources`、`/Matrix`）——别的编辑器
/// （例如 Okular）保存时对缺少这些键的 Form 会报错（D-132）。
/// 失败时由这里负责 `Destroy` 未被接管的路径对象。
unsafe fn append_ink_object(
    ffi: &Ffi,
    annot: *mut c_void,
    points: &[Point],
    width: f32,
    color: [u8; 3],
    alpha: c_uint,
) -> WritebackResult<()> {
    let Some(first) = points.first() else {
        return Err(WritebackError::Invalid("墨迹没有顶点".to_string()));
    };
    let object = (ffi.new_path)(first.x, first.y);
    if object.is_null() {
        return Err(WritebackError::Pdfium {
            stage: "FPDFPageObj_CreateNewPath",
            message: String::new(),
        });
    }
    let mut ok = true;
    for point in &points[1..] {
        if (ffi.path_line_to)(object, point.x, point.y) == 0 {
            ok = false;
            break;
        }
    }
    let [r, g, b] = color;
    if ok {
        ok = (ffi.page_obj_set_stroke_color)(object, r as c_uint, g as c_uint, b as c_uint, alpha)
            != 0;
    }
    if ok {
        ok = (ffi.page_obj_set_stroke_width)(object, width) != 0;
    }
    // 只描边、不填充
    if ok {
        ok = (ffi.path_set_draw_mode)(object, 0, 1) != 0;
    }
    if !ok {
        (ffi.page_obj_destroy)(object);
        return Err(WritebackError::Pdfium {
            stage: "FPDFPath/PageObj",
            message: "构造墨迹路径失败".to_string(),
        });
    }
    // 成功后对象所有权归注释
    if (ffi.append_object)(annot, object) == 0 {
        (ffi.page_obj_destroy)(object);
        return Err(WritebackError::Pdfium {
            stage: "FPDFAnnot_AppendObject",
            message: "外观追加失败".to_string(),
        });
    }
    Ok(())
}

fn quad_points(quad: Rect) -> FsQuadPointsF {
    // PDF /QuadPoints 顺序：左上、右上、左下、右下（默认坐标系，y 向上）
    FsQuadPointsF {
        x1: quad.x,
        y1: quad.y + quad.height,
        x2: quad.x + quad.width,
        y2: quad.y + quad.height,
        x3: quad.x,
        y3: quad.y,
        x4: quad.x + quad.width,
        y4: quad.y,
    }
}

fn wide_string(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe fn save(ffi: &Ffi, document: *mut c_void, incremental: bool) -> WritebackResult<Vec<u8>> {
    let mut writer = Writer {
        base: FpdfFileWrite {
            version: 1,
            write_block: Some(write_block),
        },
        data: Vec::new(),
    };
    // 全量重写（而非增量）：避免在一个可能被其它工具改过的文件上叠增量段
    if (ffi.save_as_copy)(
        document,
        &mut writer.base as *mut FpdfFileWrite,
        if incremental {
            FPDF_INCREMENTAL
        } else {
            FPDF_NO_INCREMENTAL
        },
    ) == 0
    {
        return Err(WritebackError::Pdfium {
            stage: "FPDF_SaveAsCopy",
            message: "保存失败（加密文档需要 owner 密码；S5b 拒绝加密文档）".to_string(),
        });
    }
    Ok(writer.data)
}

fn verify_counts(spec: &WritebackSpec, expected: &[usize], ffi: &Ffi) -> WritebackResult<()> {
    let counts = count_with_ffi(&spec.output, ffi)?;
    if counts.len() != expected.len() {
        return Err(WritebackError::Pdfium {
            stage: "verify",
            message: format!("页数变了：{} → {}", expected.len(), counts.len()),
        });
    }
    for (index, want) in expected.iter().enumerate() {
        if counts[index] != *want {
            return Err(WritebackError::Pdfium {
                stage: "verify",
                message: format!(
                    "第 {} 页注释数 {}，期望 {}（同步后的计数）",
                    index + 1,
                    counts[index],
                    want
                ),
            });
        }
    }
    Ok(())
}

// ============================================================ FFI（详见 docs/writeback.md）

/// 写回标记的前缀：`/NM` = `pd-fr:<id>`。
///
/// 用途：区分"我们写回的注释"与用户/其它程序加的注释，使**原地重复写回幂等**
/// （已有则跳过、overlay 里没了则删掉；其它注释不碰）。见 `write()` 的同步段。
const MARKER_PREFIX: &str = "pd-fr:";

fn marker_value(id: u64) -> String {
    format!("{MARKER_PREFIX}{id}")
}

pub(crate) fn marker_id(value: &str) -> Option<u64> {
    value.strip_prefix(MARKER_PREFIX)?.parse().ok()
}

/// 读一条注释的 `/NM`（UTF-16LE），解析出我们的 id。
pub(crate) unsafe fn read_marker(ffi: &Ffi, annot: *mut c_void) -> Option<u64> {
    let key = CString::new("NM").ok()?;
    let mut buffer = vec![0u16; 64];
    let length = (ffi.get_string)(
        annot,
        key.as_ptr(),
        buffer.as_mut_ptr(),
        (buffer.len() * 2) as c_ulong,
    );
    if length == 0 {
        return None;
    }
    let units = (length as usize / 2).min(buffer.len());
    let text = String::from_utf16_lossy(&buffer[..units]);
    marker_id(text.trim_end_matches('\0'))
}

/// 只改 `/Contents`：原地更新已有注释对象（对象号不变）。
unsafe fn update_contents(ffi: &Ffi, annot: *mut c_void, body: Option<&str>) -> bool {
    let key = CString::new("Contents").expect("字面量");
    let wide = wide_string(body.unwrap_or(""));
    (ffi.set_string)(annot, key.as_ptr(), wide.as_ptr()) != 0
}

pub(crate) const ANNOT_HIGHLIGHT: c_uint = 9;
pub(crate) const ANNOT_UNDERLINE: c_uint = 10;
pub(crate) const ANNOT_STRIKEOUT: c_uint = 12;
pub(crate) const ANNOT_INK: c_uint = 15;
/// PDFium 的 `FPDF_ANNOT_TEXT`（便签图标）。
pub(crate) const ANNOT_TEXT: c_uint = 1;
const ANNOT_FLAG_PRINT: c_int = 4;
const FPDF_NO_INCREMENTAL: c_uint = 2;
const FPDF_INCREMENTAL: c_uint = 1;
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FsPointF {
    pub(crate) x: c_float,
    pub(crate) y: c_float,
}

#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FsQuadPointsF {
    pub(crate) x1: c_float,
    pub(crate) y1: c_float,
    pub(crate) x2: c_float,
    pub(crate) y2: c_float,
    pub(crate) x3: c_float,
    pub(crate) y3: c_float,
    pub(crate) x4: c_float,
    pub(crate) y4: c_float,
}

/// `/Rect` 的字段顺序是 left、top、right、bottom。
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FsRectF {
    pub(crate) left: c_float,
    pub(crate) top: c_float,
    pub(crate) right: c_float,
    pub(crate) bottom: c_float,
}

#[repr(C)]
pub(crate) struct FpdfFileWrite {
    version: c_int,
    write_block: Option<unsafe extern "C" fn(*mut FpdfFileWrite, *const c_void, c_ulong) -> c_int>,
}

#[repr(C)]
struct Writer {
    base: FpdfFileWrite,
    data: Vec<u8>,
}

unsafe extern "C" fn write_block(
    this: *mut FpdfFileWrite,
    data: *const c_void,
    size: c_ulong,
) -> c_int {
    let writer = &mut *(this as *mut Writer);
    if size == 0 {
        return 1;
    }
    let slice = std::slice::from_raw_parts(data as *const u8, size as usize);
    writer.data.extend_from_slice(slice);
    1
}

pub(crate) struct Ffi {
    pub(crate) load_mem_document:
        unsafe extern "C" fn(*const c_void, usize, *const c_char) -> *mut c_void,
    pub(crate) load_document: unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void,
    pub(crate) close_document: unsafe extern "C" fn(*mut c_void),
    pub(crate) page_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) load_page: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    pub(crate) close_page: unsafe extern "C" fn(*mut c_void),
    pub(crate) annot_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) get_annot: unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void,
    pub(crate) create_annot: unsafe extern "C" fn(*mut c_void, c_uint) -> *mut c_void,
    pub(crate) close_annot: unsafe extern "C" fn(*mut c_void),
    pub(crate) set_rect: unsafe extern "C" fn(*mut c_void, *const FsRectF) -> c_int,
    pub(crate) get_rect: unsafe extern "C" fn(*mut c_void, *mut FsRectF) -> c_int,
    pub(crate) set_color:
        unsafe extern "C" fn(*mut c_void, c_uint, c_uint, c_uint, c_uint, c_uint) -> c_int,
    pub(crate) set_flags: unsafe extern "C" fn(*mut c_void, c_int) -> c_int,
    pub(crate) set_string: unsafe extern "C" fn(*mut c_void, *const c_char, *const u16) -> c_int,
    pub(crate) get_string:
        unsafe extern "C" fn(*mut c_void, *const c_char, *mut u16, c_ulong) -> c_ulong,
    pub(crate) add_ink_stroke: unsafe extern "C" fn(*mut c_void, *const FsPointF, usize) -> c_int,
    pub(crate) append_quad: unsafe extern "C" fn(*mut c_void, *const FsQuadPointsF) -> c_int,
    pub(crate) set_ap: unsafe extern "C" fn(*mut c_void, c_uint, *const u16) -> c_int,
    pub(crate) set_border: unsafe extern "C" fn(*mut c_void, c_float, c_float, c_float) -> c_int,
    pub(crate) new_path: unsafe extern "C" fn(c_float, c_float) -> *mut c_void,
    pub(crate) path_line_to: unsafe extern "C" fn(*mut c_void, c_float, c_float) -> c_int,
    pub(crate) path_set_draw_mode: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    pub(crate) page_obj_set_stroke_color:
        unsafe extern "C" fn(*mut c_void, c_uint, c_uint, c_uint, c_uint) -> c_int,
    pub(crate) page_obj_set_stroke_width: unsafe extern "C" fn(*mut c_void, c_float) -> c_int,
    pub(crate) append_object: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub(crate) page_obj_destroy: unsafe extern "C" fn(*mut c_void),
    pub(crate) get_subtype: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) get_ap: unsafe extern "C" fn(*mut c_void, c_int, *mut c_void, c_ulong) -> c_ulong,
    pub(crate) has_key: unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int,
    pub(crate) get_number_value:
        unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_float) -> c_int,
    pub(crate) get_color: unsafe extern "C" fn(
        *mut c_void,
        c_int,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
        *mut c_uint,
    ) -> c_int,
    pub(crate) get_border:
        unsafe extern "C" fn(*mut c_void, *mut c_float, *mut c_float, *mut c_float) -> c_int,
    pub(crate) get_flags: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) count_attachment_points: unsafe extern "C" fn(*mut c_void) -> usize,
    pub(crate) get_attachment_points:
        unsafe extern "C" fn(*mut c_void, usize, *mut FsQuadPointsF) -> c_int,
    pub(crate) ink_list_count: unsafe extern "C" fn(*mut c_void) -> c_ulong,
    pub(crate) ink_list_path:
        unsafe extern "C" fn(*mut c_void, c_ulong, *mut FsPointF, c_ulong) -> c_ulong,
    pub(crate) save_as_copy: unsafe extern "C" fn(*mut c_void, *mut FpdfFileWrite, c_uint) -> c_int,
    pub(crate) security_revision: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) signature_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(crate) _library: libloading::Library,
}

impl Ffi {
    pub(crate) fn load() -> WritebackResult<Self> {
        let path = super::library::pdfium_library_path().ok_or_else(|| {
            WritebackError::Library(
                "找不到 PDFium 动态库（scripts/fetch-pdfium.sh 或 PDFIUM_PATH）".to_string(),
            )
        })?;
        let library = unsafe { libloading::Library::new(&path) }.map_err(|error| {
            WritebackError::Library(format!("加载 {} 失败：{error}", path.display()))
        })?;
        macro_rules! sym {
            ($name:literal, $ty:ty) => {{
                let symbol: libloading::Symbol<$ty> =
                    unsafe { library.get(concat!($name, "\0").as_bytes()) }.map_err(|error| {
                        WritebackError::Library(format!("缺符号 {}：{error}", $name))
                    })?;
                *symbol
            }};
        }
        let ffi = Self {
            load_mem_document: sym!(
                "FPDF_LoadMemDocument64",
                unsafe extern "C" fn(*const c_void, usize, *const c_char) -> *mut c_void
            ),
            load_document: sym!(
                "FPDF_LoadDocument",
                unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void
            ),
            close_document: sym!("FPDF_CloseDocument", unsafe extern "C" fn(*mut c_void)),
            page_count: sym!(
                "FPDF_GetPageCount",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            load_page: sym!(
                "FPDF_LoadPage",
                unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void
            ),
            close_page: sym!("FPDF_ClosePage", unsafe extern "C" fn(*mut c_void)),
            annot_count: sym!(
                "FPDFPage_GetAnnotCount",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            get_annot: sym!(
                "FPDFPage_GetAnnot",
                unsafe extern "C" fn(*mut c_void, c_int) -> *mut c_void
            ),
            create_annot: sym!(
                "FPDFPage_CreateAnnot",
                unsafe extern "C" fn(*mut c_void, c_uint) -> *mut c_void
            ),
            close_annot: sym!("FPDFPage_CloseAnnot", unsafe extern "C" fn(*mut c_void)),
            set_rect: sym!(
                "FPDFAnnot_SetRect",
                unsafe extern "C" fn(*mut c_void, *const FsRectF) -> c_int
            ),
            get_rect: sym!(
                "FPDFAnnot_GetRect",
                unsafe extern "C" fn(*mut c_void, *mut FsRectF) -> c_int
            ),
            set_color: sym!(
                "FPDFAnnot_SetColor",
                unsafe extern "C" fn(*mut c_void, c_uint, c_uint, c_uint, c_uint, c_uint) -> c_int
            ),
            set_flags: sym!(
                "FPDFAnnot_SetFlags",
                unsafe extern "C" fn(*mut c_void, c_int) -> c_int
            ),
            set_string: sym!(
                "FPDFAnnot_SetStringValue",
                unsafe extern "C" fn(*mut c_void, *const c_char, *const u16) -> c_int
            ),
            get_string: sym!(
                "FPDFAnnot_GetStringValue",
                unsafe extern "C" fn(*mut c_void, *const c_char, *mut u16, c_ulong) -> c_ulong
            ),
            add_ink_stroke: sym!(
                "FPDFAnnot_AddInkStroke",
                unsafe extern "C" fn(*mut c_void, *const FsPointF, usize) -> c_int
            ),
            append_quad: sym!(
                "FPDFAnnot_AppendAttachmentPoints",
                unsafe extern "C" fn(*mut c_void, *const FsQuadPointsF) -> c_int
            ),
            set_ap: sym!(
                "FPDFAnnot_SetAP",
                unsafe extern "C" fn(*mut c_void, c_uint, *const u16) -> c_int
            ),
            set_border: sym!(
                "FPDFAnnot_SetBorder",
                unsafe extern "C" fn(*mut c_void, c_float, c_float, c_float) -> c_int
            ),
            new_path: sym!(
                "FPDFPageObj_CreateNewPath",
                unsafe extern "C" fn(c_float, c_float) -> *mut c_void
            ),
            path_line_to: sym!(
                "FPDFPath_LineTo",
                unsafe extern "C" fn(*mut c_void, c_float, c_float) -> c_int
            ),
            path_set_draw_mode: sym!(
                "FPDFPath_SetDrawMode",
                unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int
            ),
            page_obj_set_stroke_color: sym!(
                "FPDFPageObj_SetStrokeColor",
                unsafe extern "C" fn(*mut c_void, c_uint, c_uint, c_uint, c_uint) -> c_int
            ),
            page_obj_set_stroke_width: sym!(
                "FPDFPageObj_SetStrokeWidth",
                unsafe extern "C" fn(*mut c_void, c_float) -> c_int
            ),
            append_object: sym!(
                "FPDFAnnot_AppendObject",
                unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int
            ),
            page_obj_destroy: sym!("FPDFPageObj_Destroy", unsafe extern "C" fn(*mut c_void)),
            get_subtype: sym!(
                "FPDFAnnot_GetSubtype",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            get_ap: sym!(
                "FPDFAnnot_GetAP",
                unsafe extern "C" fn(*mut c_void, c_int, *mut c_void, c_ulong) -> c_ulong
            ),
            has_key: sym!(
                "FPDFAnnot_HasKey",
                unsafe extern "C" fn(*mut c_void, *const c_char) -> c_int
            ),
            get_number_value: sym!(
                "FPDFAnnot_GetNumberValue",
                unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_float) -> c_int
            ),
            get_color: sym!(
                "FPDFAnnot_GetColor",
                unsafe extern "C" fn(
                    *mut c_void,
                    c_int,
                    *mut c_uint,
                    *mut c_uint,
                    *mut c_uint,
                    *mut c_uint,
                ) -> c_int
            ),
            get_border: sym!(
                "FPDFAnnot_GetBorder",
                unsafe extern "C" fn(
                    *mut c_void,
                    *mut c_float,
                    *mut c_float,
                    *mut c_float,
                ) -> c_int
            ),
            get_flags: sym!(
                "FPDFAnnot_GetFlags",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            count_attachment_points: sym!(
                "FPDFAnnot_CountAttachmentPoints",
                unsafe extern "C" fn(*mut c_void) -> usize
            ),
            get_attachment_points: sym!(
                "FPDFAnnot_GetAttachmentPoints",
                unsafe extern "C" fn(*mut c_void, usize, *mut FsQuadPointsF) -> c_int
            ),
            ink_list_count: sym!(
                "FPDFAnnot_GetInkListCount",
                unsafe extern "C" fn(*mut c_void) -> c_ulong
            ),
            ink_list_path: sym!(
                "FPDFAnnot_GetInkListPath",
                unsafe extern "C" fn(*mut c_void, c_ulong, *mut FsPointF, c_ulong) -> c_ulong
            ),
            save_as_copy: sym!(
                "FPDF_SaveAsCopy",
                unsafe extern "C" fn(*mut c_void, *mut FpdfFileWrite, c_uint) -> c_int
            ),
            security_revision: sym!(
                "FPDF_GetSecurityHandlerRevision",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            signature_count: sym!(
                "FPDF_GetSignatureCount",
                unsafe extern "C" fn(*mut c_void) -> c_int
            ),
            // 放在最后：前面的字段初始化借用 `library`，最后再移动
            _library: library,
        };
        Ok(ffi)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdfcore::prelude::Point;

    #[test]
    fn ink_uses_pdfium_native_appearance_not_a_handwritten_stream() {
        // 墨迹的外观由 `AppendObject` 生成（PDFium 会补 /Resources、/Matrix，
        // 别的编辑器保存时才不会报错，D-132）；不再走手写内容流。
        let kind = AnnotationKind::Ink {
            points: vec![
                Point::new(10.0, 20.0),
                Point::new(30.0, 40.0),
                Point::new(50.0, 20.0),
            ],
            width: 2.0,
        };
        assert!(appearance_content(&kind, [255, 0, 0], 255).is_none());
    }

    #[test]
    fn highlight_has_no_appearance_but_underline_and_strikeout_do() {
        let quad = Rect::new(10.0, 20.0, 100.0, 12.0);
        assert!(
            appearance_content(
                &AnnotationKind::Highlight { quads: vec![quad] },
                [255, 255, 0],
                89
            )
            .is_none(),
            "高亮不写 AP（否则不透明填充会盖住文字）"
        );
        let underline = appearance_content(
            &AnnotationKind::Underline { quads: vec![quad] },
            [255, 0, 0],
            204,
        )
        .expect("下划线必须写 AP");
        assert!(
            underline.contains("10.00 17.60 m 110.00 17.60 l"),
            "底线应下移 UNDERLINE_GAP：{underline}"
        );
        assert!(
            underline.contains("/GS gs")
                && !underline
                    .split_whitespace()
                    .any(|op| matches!(op, "CA" | "ca")),
            "透明度只能通过已定义的图形状态设置：{underline}"
        );
        let strike = appearance_content(
            &AnnotationKind::StrikeOut { quads: vec![quad] },
            [255, 0, 0],
            255,
        )
        .expect("删除线必须写 AP");
        assert!(
            !strike.contains("/GS") && !strike.contains(" CA "),
            "完全不透明时没有图形状态资源"
        );
        assert!(
            strike.contains("10.00 24.80 m 110.00 24.80 l"),
            "中线按 STRIKE_FRACTION 在 y=24.8：{strike}"
        );
    }

    #[test]
    fn quad_points_use_pdf_order_upper_left_first() {
        let points = quad_points(Rect::new(10.0, 20.0, 100.0, 12.0));
        // 左上 (10,32) → 右上 (110,32) → 左下 (10,20) → 右下 (110,20)
        assert_eq!(
            (points.x1, points.y1, points.x2, points.y2),
            (10.0, 32.0, 110.0, 32.0)
        );
        assert_eq!(
            (points.x3, points.y3, points.x4, points.y4),
            (10.0, 20.0, 110.0, 20.0)
        );
    }

    #[test]
    fn source_and_output_must_differ() {
        let spec = WritebackSpec {
            updates: Vec::new(),
            deletes: Vec::new(),
            source: PathBuf::from("/tmp/a.pdf"),
            output: PathBuf::from("/tmp/a.pdf"),
            pages: vec![],
        };
        assert!(matches!(write(&spec), Err(WritebackError::Invalid(_))));
    }
}
