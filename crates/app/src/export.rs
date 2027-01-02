//! 导出带标注的 PDF（S5b-2）：**主进程侧**的编排。
//!
//! 分工：
//! * 本模块：目标路径、job JSON、起子进程、写后冒烟校验、`temp → 最终名` 的原子改名；
//! * 子进程（`app --writeback`）：真正的 FFI 写回（见 [`docs/writeback.md`]）。
//!
//! 为什么写回必须在子进程：FFI 绕过 pdfium-render 的全局锁，与后台渲染线程并发会崩（D-124）。
//! 因此这里只调用"另一个进程"，**绝不**在本进程里调 `writeback::write`。
//!
//! 落盘顺序：`<stem>.annotated.pdf.tmp-<pid>` → 校验 → rename 成 `<stem>.annotated.pdf`。
//! 目标已存在时直接拒绝（用户确认：不覆盖）。

use std::path::{Path, PathBuf};

use crate::json::quote;

use backend_pdfium::document::PdfProbe;
use backend_pdfium::pdf_patch::{InlineChanges, StyleUpdate};
use pdfcore::annotation::{AnnotationKind, PdfObjectRef};
use pdfcore::prelude::{PageIndex, Point, Scale};

/// 一条要导出的标注（已从 overlay 与正文表里取好）。
#[derive(Debug, Clone)]
pub struct ExportItem {
    /// 仅文字回复携带直接上级。
    pub reply_to: Option<backend_pdfium::pdf_patch::ReplyTarget>,
    /// 标注 id（写回时用作 `/NM` 标记，保证重复写回幂等）。
    pub id: Option<u64>,
    /// 页号。
    pub page: PageIndex,
    /// 种类与几何（页面空间）。
    pub kind: AnnotationKind,
    /// 该页渲染盒原点；写回时加回 MediaBox 坐标。
    pub origin: Point,
    /// RGB。
    pub color: [u8; 3],
    /// 不透明度，由写回子进程写入 PDF。
    pub opacity: f32,
    /// 正文（已按 `#annot:<id>` 从 `custom_texts` 取好）。
    pub body: Option<String>,
    /// 作者（`/T`）。
    pub author: Option<String>,
    /// 创建时间（Unix 秒，UTC；`/CreationDate`）。
    pub created: Option<i64>,
    /// 修改时间（Unix 秒，UTC；`/M`）。
    pub modified: Option<i64>,
}

/// 按对象号更新外部注释的正文。
#[derive(Debug, Clone)]
pub struct RefUpdate {
    /// 注释对象号。
    pub reference: PdfObjectRef,
    /// 新正文。
    pub body: Option<String>,
    /// 修改时间（Unix 秒，UTC；刷新 `/M`）。
    pub modified: Option<i64>,
}

/// 导出结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    /// 最终文件。
    pub output: PathBuf,
    /// 写入的标注条数。
    pub annotations: usize,
    /// 文件字节数。
    pub bytes: u64,
}

/// `<pdf>` → 同目录 `<stem>.annotated.pdf`（例如 `book.pdf` → `book.annotated.pdf`）。
pub fn default_output_path(pdf: &Path) -> PathBuf {
    let stem = pdf
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| "document".to_string());
    pdf.with_file_name(format!("{stem}.annotated.pdf"))
}

/// 目标文件已存在时必须拒绝（不覆盖用户文件）。
pub fn ensure_destination_free(output: &Path) -> Result<(), String> {
    if output.exists() {
        return Err(format!(
            "已存在同名文件，不覆盖：{}（请先改名或删除它）",
            output.display()
        ));
    }
    Ok(())
}

/// 生成子进程的 job JSON：按页分组，路径用绝对路径。
///
/// 手写序列化（与 `persist` 一样的极简风格），正文按 JSON 规则转义。
pub fn job_json(pdf: &Path, output: &Path, items: &[ExportItem], incremental: bool) -> String {
    job_json_with_refs(pdf, output, items, &[], &[], incremental)
}

/// 带对象号 updates/deletes 的 job。
pub fn job_json_with_refs(
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    incremental: bool,
) -> String {
    job_json_with_refs_and_inline(
        pdf,
        output,
        items,
        updates,
        deletes,
        &InlineChanges::default(),
        incremental,
    )
}

/// 带内联注释改动的 job。
pub fn job_json_with_refs_and_inline(
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
    incremental: bool,
) -> String {
    job_with_styles(
        pdf,
        output,
        items,
        updates,
        deletes,
        inline,
        &[],
        None,
        incremental,
    )
}

#[allow(clippy::too_many_arguments)]
fn job_with_styles(
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
    styles: &[StyleUpdate],
    counts: Option<(&str, &[usize])>,
    incremental: bool,
) -> String {
    let mut pages: Vec<(u32, Vec<&ExportItem>)> = Vec::new();
    for item in items {
        let index = item.page.get();
        match pages.iter_mut().find(|(page, _)| *page == index) {
            Some((_, group)) => group.push(item),
            None => pages.push((index, vec![item])),
        }
    }

    let mut out = String::from("{\n");
    out.push_str(&format!("  \"pdf\": {},\n", quote(&pdf.to_string_lossy())));
    out.push_str(&format!(
        "  \"output\": {},\n",
        quote(&output.to_string_lossy())
    ));
    if incremental {
        out.push_str("  \"incremental\": true,\n");
        if let Some((hash, pages)) = counts {
            use std::fmt::Write;
            let _ = write!(
                out,
                "  \"input_counts\": {{\"sha256\": {}, \"pages\": [",
                quote(hash)
            );
            for (i, n) in pages.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                let _ = write!(out, "{n}");
            }
            out.push_str("]},\n");
        }
    }
    out.push_str("  \"pages\": [\n");
    for (page_index, (page, group)) in pages.iter().enumerate() {
        let origin = group.first().map(|item| item.origin).unwrap_or_default();
        out.push_str(&format!(
            "    {{ \"page\": {page}, \"origin\": [{}, {}], \"annotations\": [\n",
            origin.x, origin.y
        ));
        for (item_index, item) in group.iter().enumerate() {
            out.push_str("      ");
            out.push_str(&annotation_json(item));
            if item_index + 1 < group.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("    ] }");
        if page_index + 1 < pages.len() {
            out.push(',');
        }
        out.push('\n');
    }
    out.push_str("  ]");
    if !updates.is_empty() {
        out.push_str(",\n  \"updates\": [\n");
        for (index, update) in updates.iter().enumerate() {
            out.push_str(&format!(
                "    {{ \"num\": {}, \"gen\": {}, \"body\": {}{} }}",
                update.reference.num,
                update.reference.gen,
                update
                    .body
                    .as_deref()
                    .map(quote)
                    .unwrap_or_else(|| "null".to_string()),
                update
                    .modified
                    .map(|seconds| format!(", \"modified\": {seconds}"))
                    .unwrap_or_default()
            ));
            if index + 1 < updates.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]");
    }
    if !deletes.is_empty() {
        out.push_str(",\n  \"deletes\": [\n");
        for (index, reference) in deletes.iter().enumerate() {
            out.push_str(&format!(
                "    {{ \"num\": {}, \"gen\": {} }}",
                reference.num, reference.gen
            ));
            if index + 1 < deletes.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]");
    }
    if !styles.is_empty() {
        out.push_str(",\n  \"styles\": [");
        for (i, s) in styles.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            out.push_str(&format!(
                r#"{{"num":{},"gen":{},"page":{},"id":{},"modified":{}"#,
                s.reference.num, s.reference.gen, s.page, s.id, s.modified
            ));
            if let Some(c) = s.color {
                out.push_str(&format!(r#","color":{c:?}"#));
            }
            if let Some(alpha) = s.opacity {
                out.push_str(&format!(r#","opacity":{alpha}"#));
            }
            if let Some([dx, dy]) = s.ink_delta {
                out.push_str(&format!(r#","ink_delta":[{dx},{dy}]"#));
            }
            if let Some(w) = s.width {
                out.push_str(&format!(r#","width":{w}"#));
            }
            out.push('}');
        }
        out.push(']');
    }
    if !inline.updates.is_empty() {
        out.push_str(",\n  \"inline_updates\": [\n");
        for (index, update) in inline.updates.iter().enumerate() {
            out.push_str(&format!(
                "    {{ \"page\": {}, \"position\": {}, \"body\": {} }}",
                update.page,
                update.position,
                update
                    .body
                    .as_deref()
                    .map(quote)
                    .unwrap_or_else(|| "null".to_string())
            ));
            if index + 1 < inline.updates.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]");
    }
    if !inline.deletes.is_empty() {
        out.push_str(",\n  \"inline_deletes\": [\n");
        for (index, delete) in inline.deletes.iter().enumerate() {
            out.push_str(&format!(
                "    {{ \"page\": {}, \"position\": {} }}",
                delete.page, delete.position
            ));
            if index + 1 < inline.deletes.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("  ]");
    }
    out.push_str("\n}\n");
    out
}

fn annotation_json(item: &ExportItem) -> String {
    let mut fields: Vec<String> = Vec::new();
    if let Some(id) = item.id {
        fields.push(format!("\"id\": {id}"));
    }
    if let Some(target) = item.reply_to {
        use backend_pdfium::pdf_patch::ReplyTarget;
        fields.push(match target {
            ReplyTarget::Existing(r) => {
                format!(r#""reply_to": {{"num": {}, "gen": {}}}"#, r.num, r.gen)
            }
            ReplyTarget::New(id) => format!(r#""reply_to": {{"new": {id}}}"#),
        });
    }
    match &item.kind {
        AnnotationKind::Highlight { quads } => {
            fields.push("\"kind\": \"highlight\"".to_string());
            fields.push(format!("\"quads\": {}", quads_json(quads)));
        }
        AnnotationKind::Underline { quads } => {
            fields.push("\"kind\": \"underline\"".to_string());
            fields.push(format!("\"quads\": {}", quads_json(quads)));
        }
        AnnotationKind::StrikeOut { quads } => {
            fields.push("\"kind\": \"strike_out\"".to_string());
            fields.push(format!("\"quads\": {}", quads_json(quads)));
        }
        AnnotationKind::Note { rect } => {
            fields.push("\"kind\": \"note\"".to_string());
            fields.push(format!(
                "\"rect\": [{:.2}, {:.2}, {:.2}, {:.2}]",
                rect.x, rect.y, rect.width, rect.height
            ));
        }
        AnnotationKind::Ink { points, width } => {
            fields.push("\"kind\": \"ink\"".to_string());
            let points: Vec<String> = points
                .iter()
                .map(|point| format!("[{:.2}, {:.2}]", point.x, point.y))
                .collect();
            fields.push(format!("\"points\": [{}]", points.join(", ")));
            fields.push(format!("\"width\": {width:.2}"));
        }
    }
    fields.push(format!(
        "\"color\": [{}, {}, {}]",
        item.color[0], item.color[1], item.color[2]
    ));
    fields.push(format!("\"opacity\": {}", item.opacity));
    if let Some(body) = &item.body {
        fields.push(format!("\"body\": {}", quote(body)));
    }
    if let Some(author) = &item.author {
        fields.push(format!("\"author\": {}", quote(author)));
    }
    if let Some(created) = item.created {
        fields.push(format!("\"created\": {created}"));
    }
    if let Some(modified) = item.modified {
        fields.push(format!("\"modified\": {modified}"));
    }
    format!("{{ {} }}", fields.join(", "))
}

fn quads_json(quads: &[pdfcore::prelude::Rect]) -> String {
    let quads: Vec<String> = quads
        .iter()
        .map(|quad| {
            format!(
                "[{:.2}, {:.2}, {:.2}, {:.2}]",
                quad.x, quad.y, quad.width, quad.height
            )
        })
        .collect();
    format!("[{}]", quads.join(", "))
}

/// 导出：写 job → 起子进程（`--writeback`）→ 校验 → 原子改名。
///
/// * `expected_pages` 用来确认写回没有改变页数；
/// * 校验只做"能重开 + 页数一致 + 能渲染一页"的冒烟检查 —— **不比较像素**：
///   PDFium 的整页渲染在旋转页上对注释有已知的位置偏差（`docs/writeback.md` L3）；
/// * 失败时清理临时文件；目标已存在时不做任何事。
pub fn export(
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    expected_pages: u32,
) -> Result<ExportReport, String> {
    export_with_refs(pdf, output, items, &[], &[], expected_pages)
}

/// [`export`] 的带对象号变更版本。
pub fn export_with_refs(
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    expected_pages: u32,
) -> Result<ExportReport, String> {
    export_with_refs_and_inline(
        pdf,
        output,
        items,
        updates,
        deletes,
        &InlineChanges::default(),
        expected_pages,
    )
}

/// 带内联注释改动的导出。
pub fn export_with_refs_and_inline(
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
    expected_pages: u32,
) -> Result<ExportReport, String> {
    let executable =
        std::env::current_exe().map_err(|error| format!("找不到自身可执行文件：{error}"))?;
    export_with_refs_and_executable(
        &executable,
        pdf,
        output,
        items,
        updates,
        deletes,
        inline,
        expected_pages,
    )
}

/// [`export`] 的实现：`executable` 是"子进程要跑的程序"（产品是自身 exe，测试可替换）。
#[cfg(test)]
fn export_with(
    executable: &Path,
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    expected_pages: u32,
) -> Result<ExportReport, String> {
    export_with_refs_and_executable(
        executable,
        pdf,
        output,
        items,
        &[],
        &[],
        &InlineChanges::default(),
        expected_pages,
    )
}

#[allow(clippy::too_many_arguments)]
fn export_with_refs_and_executable(
    executable: &Path,
    pdf: &Path,
    output: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
    expected_pages: u32,
) -> Result<ExportReport, String> {
    // 子进程按"相对 job 文件所在目录"解析路径，而 job 写在系统临时目录里 ——
    // 所以父进程必须先把路径转成绝对路径（用户实测：相对路径被解析成 /tmp/scripts/...）。
    let pdf = absolute_path(pdf)?;
    let output = absolute_path(output)?;
    let (pdf, output) = (pdf.as_path(), output.as_path());
    ensure_destination_free(output)?;
    if !pdf.is_file() {
        return Err(format!("源文件不存在：{}", pdf.display()));
    }

    // 临时文件放在目标同目录：rename 必须同文件系统才是原子的
    let temporary = temporary_path(output);
    crate::private_file::create(&temporary).map_err(|e| format!("创建导出暂存文件失败：{e}"))?;

    // 导出副本也用增量：保留源文件的对象流/外部注释结构。
    // 用户实测：全量重写 Adobe 的 PDF 后，Okular 另存会报“文件有问题”。
    if let Err(error) = run_child_refs(
        executable,
        pdf,
        &temporary,
        items,
        updates,
        deletes,
        inline,
        &[],
        None,
        true,
    ) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }

    let report = finalize(&temporary, output, expected_pages, items);
    if report.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    report
}

#[allow(clippy::too_many_arguments)]
fn run_child_refs(
    executable: &Path,
    pdf: &Path,
    temporary: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
    styles: &[StyleUpdate],
    counts: Option<(&str, &[usize])>,
    incremental: bool,
) -> Result<(), String> {
    let job_path = std::env::temp_dir().join(format!(
        "pdf-export-{}-{}.json",
        std::process::id(),
        unique_suffix()
    ));
    crate::private_file::write(
        &job_path,
        job_with_styles(
            pdf,
            temporary,
            items,
            updates,
            deletes,
            inline,
            styles,
            counts,
            incremental,
        )
        .as_bytes(),
    )
    .map_err(|error| format!("写 job {} 失败：{error}", job_path.display()))?;
    let child = std::process::Command::new(executable)
        .arg("--writeback")
        .arg(&job_path)
        .output();
    let _ = std::fs::remove_file(&job_path);
    let child = child.map_err(|error| format!("启动写回子进程失败：{error}"))?;
    if child.status.success() {
        // 子进程的其余输出可能含路径和正文，不能作为计时记录透传。
        if std::env::var_os("PDF_READER_TIMING").as_deref() == Some("1".as_ref()) {
            use std::io::Write;
            if let Some(row) = String::from_utf8_lossy(&child.stderr)
                .lines()
                .find(|line| line.starts_with("[timing] op=Writer "))
            {
                let _ = writeln!(std::io::stderr().lock(), "{row}");
            }
        }
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&child.stderr);
    let stdout = String::from_utf8_lossy(&child.stdout);
    let detail = if stderr.trim().is_empty() {
        stdout.trim().to_string()
    } else {
        stderr.trim().to_string()
    };
    Err(format!("写回子进程失败：{detail}"))
}

/// **原地写回的“暂存”阶段**：把标注写成源文件同目录的临时文件（不替换、不删源）。
///
/// 返回临时文件路径；调用方负责：关闭文档 → 备份 → `rename` → 重开。
/// 失败时临时文件已被清理。
pub fn stage_in_place(
    pdf: &Path,
    items: &[ExportItem],
    expected_pages: u32,
) -> Result<PathBuf, String> {
    stage_in_place_with_refs(pdf, items, &[], &[], expected_pages)
}

/// [`stage_in_place`] 的带对象号变更版本。
pub fn stage_in_place_with_refs(
    pdf: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    expected_pages: u32,
) -> Result<PathBuf, String> {
    stage_in_place_with_refs_and_inline(
        pdf,
        items,
        updates,
        deletes,
        &InlineChanges::default(),
        expected_pages,
    )
}

/// 带内联注释改动的原地暂存。
pub fn stage_in_place_with_refs_and_inline(
    pdf: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
    expected_pages: u32,
) -> Result<PathBuf, String> {
    stage_with_styles(
        pdf,
        items,
        updates,
        deletes,
        inline,
        &[],
        None,
        expected_pages,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn stage_with_styles(
    pdf: &Path,
    items: &[ExportItem],
    updates: &[RefUpdate],
    deletes: &[PdfObjectRef],
    inline: &InlineChanges,
    styles: &[StyleUpdate],
    counts: Option<(&str, &[usize])>,
    expected_pages: u32,
    mut op: Option<&mut crate::operation::Operation>,
) -> Result<PathBuf, String> {
    let pdf = absolute_path(pdf)?;
    if !pdf.is_file() {
        return Err(format!("源文件不存在：{}", pdf.display()));
    }
    // 集成测试可注入真实 app 二进制（回放测试进程本身不处理 `--writeback`）；
    // 产品路径不设置该变量，仍用当前 exe。
    let executable = std::env::var_os("PDF_READER_WRITEBACK_EXE")
        .map(PathBuf::from)
        .map(Ok)
        .unwrap_or_else(std::env::current_exe)
        .map_err(|error| format!("找不到自身可执行文件：{error}"))?;
    let temporary = temporary_path(&pdf);
    crate::private_file::create(&temporary).map_err(|e| format!("创建写回暂存文件失败：{e}"))?;
    if let Some(op) = &mut op {
        op.enter(crate::operation::Stage::Writer);
    }
    if let Err(error) = run_child_refs(
        &executable,
        &pdf,
        &temporary,
        items,
        updates,
        deletes,
        inline,
        styles,
        counts,
        true,
    ) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    if let Some(op) = op {
        op.enter(crate::operation::Stage::Smoke);
    }
    if let Err(error) = smoke_check(&temporary, expected_pages, items) {
        let _ = std::fs::remove_file(&temporary);
        return Err(error);
    }
    Ok(temporary)
}

/// 为目标文件准备同目录临时路径（另存为/覆盖保存用，保证 rename 不跨文件系统）。
pub fn staging_path_for(output: &Path) -> PathBuf {
    let name = output
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "document.pdf".to_string());
    output.with_file_name(format!(".{name}.tmp-{}", unique_suffix()))
}

/// 原地写回前的备份路径：`<pdf>.bak-<nanos>`（不覆盖旧备份）。
pub fn backup_path(pdf: &Path) -> PathBuf {
    let name = pdf
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "document.pdf".to_string());
    pdf.with_file_name(format!("{name}.bak-{}", unique_suffix()))
}

/// 校验临时文件并原子改名（失败时**不**删除临时文件，由调用方决定）。
fn finalize(
    temporary: &Path,
    output: &Path,
    expected_pages: u32,
    items: &[ExportItem],
) -> Result<ExportReport, String> {
    smoke_check(temporary, expected_pages, items)?;
    std::fs::rename(temporary, output)
        .map_err(|error| format!("改名到 {} 失败：{error}", output.display()))?;
    let bytes = std::fs::metadata(output)
        .map(|metadata| metadata.len())
        .unwrap_or(0);
    Ok(ExportReport {
        output: output.to_path_buf(),
        annotations: items.len(),
        bytes,
    })
}

/// 主进程侧的冒烟校验：能重开、页数一致、能渲染一页。
fn smoke_check(path: &Path, expected_pages: u32, items: &[ExportItem]) -> Result<(), String> {
    let probe = PdfProbe::open(path).map_err(|error| format!("导出的文件打不开：{error}"))?;
    let pages = probe.page_count();
    if pages != expected_pages {
        return Err(format!("页数变了：{expected_pages} → {pages}"));
    }
    // 只渲染一页做冒烟检查；缩放 0.5 控制开销
    let page = items
        .first()
        .map(|item| item.page)
        .unwrap_or(PageIndex::FIRST);
    probe
        .render_page(page, Scale(0.5))
        .map_err(|error| format!("导出的文件渲染失败：{error}"))?;
    Ok(())
}

/// 转成绝对路径（只用 `current_dir`，不访问文件系统、不要求存在）。
///
/// 不用 `std::path::absolute`：它 1.79 才稳定，而本项目的 MSRV 是 1.75
/// （clippy 的 `incompatible_msrv` 会拦）。
fn absolute_path(path: &Path) -> Result<PathBuf, String> {
    if path.is_absolute() {
        return Ok(path.to_path_buf());
    }
    std::env::current_dir()
        .map(|directory| directory.join(path))
        .map_err(|error| format!("当前目录不可用（无法绝对化 {}）：{error}", path.display()))
}

fn temporary_path(output: &Path) -> PathBuf {
    let name = output
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "export.pdf".to_string());
    output.with_file_name(format!(
        "{name}.tmp-{}-{}",
        std::process::id(),
        unique_suffix()
    ))
}

fn unique_suffix() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::json::JsonLookup;

    fn highlight() -> ExportItem {
        ExportItem {
            reply_to: None,
            origin: Point::ORIGIN,
            id: Some(1),
            page: PageIndex::FIRST,
            kind: AnnotationKind::Highlight {
                quads: vec![pdfcore::prelude::Rect::new(10.0, 20.0, 100.0, 12.0)],
            },
            color: [255, 214, 0],
            opacity: 0.35,
            body: Some("第一行\u{c}\n第二行 \"引号\"".to_string()),
            author: None,
            created: None,
            modified: None,
        }
    }

    #[test]
    fn output_path_replaces_the_extension() {
        assert_eq!(
            default_output_path(Path::new("/tmp/book.pdf")),
            PathBuf::from("/tmp/book.annotated.pdf")
        );
        assert_eq!(
            default_output_path(Path::new("no-extension")),
            PathBuf::from("no-extension.annotated.pdf"),
        );
    }

    #[test]
    fn job_json_keeps_the_page_origin_for_writeback() {
        let mut item = highlight();
        item.origin = Point::new(36.0, 36.0);
        let job = job_json(
            Path::new("/tmp/in.pdf"),
            Path::new("/tmp/out.pdf"),
            &[item],
            false,
        );
        let root = crate::json::Json::parse(&job).expect("合法 JSON");
        let origin = root
            .as_object()
            .and_then(|root| root.field("pages"))
            .and_then(|pages| pages.as_array())
            .and_then(|pages| pages.first())
            .and_then(|page| page.as_object())
            .and_then(|page| page.field("origin"))
            .and_then(|origin| origin.as_array())
            .expect("origin");
        assert_eq!(origin[0].as_number(), Some(36.0));
        assert_eq!(origin[1].as_number(), Some(36.0));
    }

    #[test]
    fn job_json_is_parseable_and_keeps_geometry_and_body() {
        let job = job_json(
            Path::new("/tmp/in.pdf"),
            Path::new("/tmp/out.pdf"),
            &[highlight()],
            false,
        );
        let root = crate::json::Json::parse(&job).expect("job 必须是合法 JSON");
        let root = root.as_object().expect("顶层对象");
        assert_eq!(
            root.field("pdf").and_then(|value| value.as_str()),
            Some("/tmp/in.pdf")
        );
        let pages = root
            .field("pages")
            .and_then(|value| value.as_array())
            .expect("pages");
        assert_eq!(pages.len(), 1);
        let annotations = pages[0]
            .as_object()
            .and_then(|page| page.field("annotations"))
            .and_then(|value| value.as_array())
            .expect("annotations");
        assert_eq!(annotations.len(), 1);
        let annotation = annotations[0].as_object().expect("annotation");
        assert_eq!(
            annotation.field("kind").and_then(|value| value.as_str()),
            Some("highlight")
        );
        assert_eq!(
            annotation.field("body").and_then(|value| value.as_str()),
            Some("第一行\u{c}\n第二行 \"引号\""),
            "正文必须原样（含换行与引号）"
        );
    }

    #[test]
    fn job_json_carries_ref_updates_and_deletes() {
        let update = RefUpdate {
            reference: PdfObjectRef { num: 16, gen: 0 },
            body: Some("新正文".to_string()),
            modified: None,
        };
        let delete = PdfObjectRef { num: 18, gen: 1 };
        let job = job_json_with_refs(
            Path::new("/tmp/in.pdf"),
            Path::new("/tmp/out.pdf"),
            &[],
            &[update],
            &[delete],
            true,
        );
        assert!(job.contains("\"updates\""), "{job}");
        assert!(job.contains("\"num\": 16"), "{job}");
        assert!(job.contains("\"body\": \"新正文\""), "{job}");
        assert!(job.contains("\"deletes\""), "{job}");
        assert!(job.contains("\"gen\": 1"), "{job}");
    }

    #[test]
    fn job_json_groups_multiple_annotations_by_page() {
        let ink = ExportItem {
            reply_to: None,
            origin: Point::ORIGIN,
            id: Some(2),
            page: PageIndex::new(2),
            kind: AnnotationKind::Ink {
                points: vec![
                    pdfcore::prelude::Point::new(1.0, 2.0),
                    pdfcore::prelude::Point::new(3.0, 4.0),
                ],
                width: 2.0,
            },
            color: [25, 25, 25],
            opacity: 1.0,
            body: None,
            author: None,
            created: None,
            modified: None,
        };
        let job = job_json(
            Path::new("/tmp/a.pdf"),
            Path::new("/tmp/b.pdf"),
            &[highlight(), ink],
            false,
        );
        let root = crate::json::Json::parse(&job).expect("合法 JSON");
        let pages = root
            .as_object()
            .expect("顶层对象")
            .field("pages")
            .and_then(|value| value.as_array())
            .expect("pages");
        assert_eq!(pages.len(), 2, "两个不同的页应当分成两组");
        assert_eq!(
            pages[1]
                .as_object()
                .and_then(|page| page.field("page"))
                .and_then(|value| value.as_number()),
            Some(2.0)
        );
    }

    #[test]
    fn an_existing_destination_is_refused() {
        let dir = std::env::temp_dir().join(format!(
            "pdf-export-test-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("建目录");
        let target = dir.join("book.annotated.pdf");
        std::fs::write(&target, b"existing").expect("写占位");
        let error = ensure_destination_free(&target).expect_err("已存在必须拒绝");
        assert!(error.contains("不覆盖"), "实际：{error}");
        assert_eq!(
            std::fs::read(&target).expect("读回"),
            b"existing",
            "不能动已有文件"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn smoke_checks_selected_page_before_rename() {
        let _guard = crate::pdfium_test_lock();
        if backend_pdfium::pdfium().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "pdf-smoke-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir(&dir).unwrap();
        let staged = dir.join("staged.pdf");
        let output = dir.join("final.pdf");
        std::fs::write(&staged, b"broken").unwrap();
        let error = finalize(&staged, &output, 2, &[]).unwrap_err();
        assert!(error.contains("打不开"), "{error}");
        assert!(!output.exists());

        std::fs::write(&staged, backend_pdfium::fixtures::two_page_pdf()).unwrap();
        smoke_check(&staged, 2, &[]).unwrap();
        let mut item = highlight();
        item.page = PageIndex::new(1); // 带 /Rotate 90
        smoke_check(&staged, 2, std::slice::from_ref(&item)).unwrap();

        // 必须验证第一条新增注释所在页，越界不能退回首页或截断页号。
        item.page = PageIndex::new(65536);
        let items = [item, highlight()];
        let error = finalize(&staged, &output, 2, &items).unwrap_err();
        assert!(error.contains("渲染失败"), "{error}");
        assert!(staged.exists() && !output.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn finalize_checks_and_moves_a_real_written_file_into_place() {
        let _guard = crate::pdfium_test_lock();
        if backend_pdfium::pdfium().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!(
            "pdf-export-finalize-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("建目录");
        let source = dir.join("in.pdf");
        std::fs::write(&source, backend_pdfium::fixtures::two_page_pdf()).expect("写样本");
        let temporary = dir.join("book.annotated.pdf.tmp-1");
        let spec = backend_pdfium::writeback::WritebackSpec {
            updates: Vec::new(),
            deletes: Vec::new(),
            source,
            output: temporary.clone(),
            pages: vec![backend_pdfium::writeback::WritebackPage {
                origin: Point::ORIGIN,
                page: PageIndex::FIRST,
                annotations: vec![backend_pdfium::writeback::WritebackAnnotation {
                    id: Some(1),
                    kind: AnnotationKind::Highlight {
                        quads: vec![pdfcore::prelude::Rect::new(50.0, 660.0, 200.0, 14.0)],
                    },
                    color: [255, 255, 0],
                    opacity: 0.35,
                    body: Some("导出校验".to_string()),
                }],
            }],
        };
        backend_pdfium::writeback::write(&spec).expect("先写一份真实 PDF");

        let items = [ExportItem {
            reply_to: None,
            origin: Point::ORIGIN,
            id: Some(1),
            page: PageIndex::FIRST,
            kind: AnnotationKind::Highlight {
                quads: vec![pdfcore::prelude::Rect::new(50.0, 660.0, 200.0, 14.0)],
            },
            color: [255, 255, 0],
            opacity: 0.35,
            body: Some("导出校验".to_string()),
            author: None,
            created: None,
            modified: None,
        }];
        let output = dir.join("book.annotated.pdf");
        let report = finalize(&temporary, &output, 2, &items).expect("校验并改名");
        assert_eq!(report.annotations, 1);
        assert!(output.is_file(), "最终文件必须存在");
        assert!(!temporary.exists(), "临时文件必须被 rename 掉");
        assert!(report.bytes > 0);

        // 页数不符时必须失败，且**不改名**
        let error =
            finalize(&output, &dir.join("bad.pdf"), 99, &items).expect_err("页数不符必须失败");
        assert!(error.contains("页数变了"), "实际：{error}");
        assert!(!dir.join("bad.pdf").exists());

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 子进程失败时：错误里带它的 stderr、临时文件被清理、目标不产生。
    #[cfg(unix)]
    #[test]
    fn a_failing_child_propagates_stderr_and_leaves_no_files() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "pdf-export-child-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("建目录");
        let pdf = dir.join("in.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n").expect("写占位");
        let fake_child = dir.join("fake-child.sh");
        std::fs::write(
            &fake_child,
            "#!/bin/sh\necho '假子进程：加密文档被拒绝' >&2\nexit 3\n",
        )
        .expect("写脚本");
        std::fs::set_permissions(&fake_child, std::fs::Permissions::from_mode(0o755))
            .expect("加执行位");

        let output = dir.join("book.annotated.pdf");
        let error = export_with(&fake_child, &pdf, &output, &[highlight()], 1)
            .expect_err("子进程失败必须冒泡");
        assert!(
            error.contains("假子进程：加密文档被拒绝"),
            "错误必须带子进程 stderr：{error}"
        );
        assert!(!output.exists(), "失败不能留下最终文件");
        // 临时文件：扫同目录（名字以目标名开头）
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .expect("读目录")
            .filter_map(|entry| entry.ok())
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("book.annotated.pdf.tmp-")
            })
            .collect();
        assert!(leftovers.is_empty(), "临时文件必须被清理：{leftovers:?}");

        std::fs::remove_dir_all(&dir).ok();
    }

    /// 回归：父进程传给子进程的 job 里，路径**必须是绝对路径**。
    ///
    /// 用户实测事故：`cargo run -p app -- scripts/replay/x.pdf` 打开文档后导出，
    /// job 里写的是相对路径，子进程按 job 所在目录（/tmp）解析 → `/tmp/scripts/...` 找不到。
    #[cfg(unix)]
    #[test]
    fn job_paths_are_absolutized_before_the_child_resolves_them() {
        use std::os::unix::fs::PermissionsExt;

        let cwd = std::env::current_dir().expect("当前目录");
        // 用一个**相对路径**的已存在文件当源（内容不重要：假子进程不解析 PDF）
        let relative_pdf = Path::new("Cargo.toml");
        assert!(
            relative_pdf.is_file(),
            "测试前提：crate 目录下应有 Cargo.toml"
        );
        let expected_pdf = cwd.join(relative_pdf);

        let dir = std::env::temp_dir().join(format!(
            "pdf-export-absolute-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("建目录");
        let fake_child = dir.join("dump-job.sh");
        // 把 job（$2）原样打到 stderr，然后失败退出
        std::fs::write(&fake_child, "#!/bin/sh\ncat \"$2\" >&2\nexit 1\n").expect("写脚本");
        std::fs::set_permissions(&fake_child, std::fs::Permissions::from_mode(0o755))
            .expect("加执行位");

        let error = export_with(
            &fake_child,
            relative_pdf,
            &dir.join("out.pdf"),
            &[highlight()],
            1,
        )
        .expect_err("假子进程必然失败");

        let expected = format!("\"pdf\": \"{}\"", expected_pdf.display());
        assert!(
            error.contains(&expected),
            "job 里的 pdf 必须是绝对路径 {expected:?}，实际错误：{error}"
        );
        assert!(
            !error.contains("\"pdf\": \"Cargo.toml\""),
            "不得把相对路径原样写进 job：{error}"
        );
        assert!(
            error.contains("\"incremental\": true"),
            "导出副本也应走增量保存：{error}"
        );

        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(unix)]
    #[test]
    fn empty_export_is_allowed_and_reaches_the_child() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "pdf-export-empty-{}-{}",
            std::process::id(),
            unique_suffix()
        ));
        std::fs::create_dir_all(&dir).expect("建目录");
        let pdf = dir.join("in.pdf");
        std::fs::write(&pdf, b"%PDF-1.4\n").expect("写占位");
        let child = dir.join("fail.sh");
        std::fs::write(&child, "#!/bin/sh\nexit 3\n").expect("写脚本");
        std::fs::set_permissions(&child, std::fs::Permissions::from_mode(0o755)).expect("加执行位");
        // 空集合不再被"没有标注"提前拒绝：会走到子进程（然后由假子进程失败）
        let error =
            export_with(&child, &pdf, &dir.join("out.pdf"), &[], 1).expect_err("假子进程必然失败");
        assert!(error.contains("写回子进程失败"), "实际：{error}");
        assert!(!dir.join("out.pdf").exists());
        std::fs::remove_dir_all(&dir).ok();
    }
}
