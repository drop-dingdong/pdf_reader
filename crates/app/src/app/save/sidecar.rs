//! 一个保存计划中的两份 JSON 可能属于不同的 PDF 字节。
//! 检查旧存档时用原来的 PDF，生成新存档时用即将提交的 PDF。
use super::*;
use document::PdfSource;
use std::path::Path;

pub(super) fn encode(
    data: &persist::SavedData,
    opened: &OpenedDocument,
    source: &PdfSource,
) -> std::result::Result<String, String> {
    let text = data.to_json(source.fingerprint());
    // 仅写 JSON 时不会重开 PDF，也要保证生成的文本可以完整读回。
    document::parse_sidecar(&text, opened, source)
        .map_err(|e| format!("当前数据未通过保存检查，未写入文件。{e}"))?;
    Ok(text)
}

pub(super) fn copy_base(
    target: &Path,
    overwrite: bool,
    opened: &OpenedDocument,
    incoming: &PdfSource,
) -> std::result::Result<Option<String>, String> {
    let path = persist::sidecar_path(target);
    let Some(text) = read_sidecar(&path)? else {
        return Ok(None);
    };
    if !overwrite {
        return Err(format!("目标数据文件已存在，未覆盖：{}", path.display()));
    }
    // 已有副本的页数和指纹可能和当前文档不同。用同一份快照核验它自己的存档。
    let result = match std::fs::metadata(target) {
        Ok(meta) if meta.is_file() => {
            let existing = PdfSource::read(target)
                .map_err(|e| format!("无法读取目标 PDF，已停止覆盖：{e}"))?;
            let document = backend_pdfium::PdfiumBackend::new()
                .open_shared(existing.bytes.clone(), None)
                .map_err(|e| format!("无法核验目标 PDF 的数据文件，已停止覆盖：{e}"))?;
            document::parse_sidecar(&text, &document, &existing)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            document::parse_sidecar(&text, opened, incoming)
        }
        _ => return Err(format!("无法核验目标 PDF：{}", target.display())),
    };
    result.map_err(|e| format!("{e}，不能覆盖 {}", path.display()))?;
    Ok(Some(text))
}
