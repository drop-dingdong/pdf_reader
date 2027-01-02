/// `CHECK_PDF_FILE` 存在且 qpdf 可用时，检查即将替换目标文件的临时 PDF。
///
/// qpdf 退出码：0 正常，3 有警告；两者放行并记录。其它错误拒绝替换，
/// 避免把最新版本换成结构性损坏的文件。qpdf 不存在时只记录跳过，不阻断保存。
pub(super) fn check_staged_pdf(
    log: &mut Vec<String>,
    bytes: &[u8],
    label: &str,
) -> std::result::Result<(), String> {
    if std::env::var_os("CHECK_PDF_FILE").is_none() {
        return Ok(());
    }
    // 旧流程直接对目标目录里的隐藏暂存名跑 qpdf，实测会 Permission denied；
    // 复制到系统临时目录后再检查即可通过。差别在 qpdf 打开的文件路径/文件系统
    // 语义。检查副本也必须按私有权限独占创建。
    let suffix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let check_path = std::env::temp_dir().join(format!(
        "pdf-reader-qpdf-check-{}-{suffix}.pdf",
        std::process::id()
    ));
    if let Err(error) = crate::private_file::write(&check_path, bytes) {
        log.push(format!(
            "qpdf 检查副本创建失败，跳过完整性检查：{label}（{error}）"
        ));
        return Ok(());
    }
    let output = match std::process::Command::new("qpdf")
        .arg("--check")
        .arg(&check_path)
        .output()
    {
        Ok(output) => output,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let _ = std::fs::remove_file(&check_path);
            log.push("CHECK_PDF_FILE 已设置，但 PATH 中没有 qpdf；跳过完整性检查".into());
            return Ok(());
        }
        Err(error) => {
            let _ = std::fs::remove_file(&check_path);
            return Err(format!("无法运行 qpdf：{error}"));
        }
    };
    let _ = std::fs::remove_file(&check_path);
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    let text = text.trim();
    let code = output.status.code();
    match code {
        Some(0) => {
            log.push(format!("qpdf 检查通过：{label}"));
            Ok(())
        }
        Some(3) => {
            log.push(format!("qpdf 检查通过（有警告）：{label}"));
            Ok(())
        }
        _ => {
            let detail: String = text.chars().take(1200).collect();
            let lower = detail.to_ascii_lowercase();
            // qpdf 连副本都打不开：检查不可用，不是 PDF 损坏。
            if lower.contains("permission denied")
                || lower.contains("access is denied")
                || lower.contains("unable to open")
            {
                log.push(format!(
                    "qpdf 无法读取检查副本（权限/占用），跳过完整性检查：{label}"
                ));
                return Ok(());
            }
            log.push(format!("qpdf 检查失败：{label}（exit {code:?}）{detail}"));
            Err(format!(
                "qpdf 完整性检查失败（exit {code:?}），未替换目标文件：\n{detail}"
            ))
        }
    }
}
