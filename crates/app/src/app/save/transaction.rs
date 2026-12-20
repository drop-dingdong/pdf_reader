//! 同目录暂存。提交前为已有目标准备恢复副本，任何一步失败按反序恢复。
//! 单个 rename 原子替换；跨文件回滚只覆盖进程仍运行时可报告的错误。

use super::{
    document::{matching_stamp, PdfSource},
    pdf_file_stamp, read_sidecar, Overwrite, PdfFileStamp,
};
use crate::export::{backup_path, staging_path_for};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

enum Original {
    Pdf(Option<PdfFileStamp>, Overwrite),
    Notes(Option<String>),
}

pub(super) struct StagedFile {
    target: PathBuf,
    temporary: PathBuf,
    owns_temporary: bool,
    original: Original,
    backup: Option<PathBuf>,
    keep_backup: bool,
    installed: Option<PdfFileStamp>,
    expected: Option<Arc<[u8]>>,
}

fn stamp(path: &Path) -> Result<Option<PdfFileStamp>, String> {
    match fs::symlink_metadata(path) {
        Ok(meta) if !meta.is_file() => Err(format!("目标不是普通文件：{}", path.display())),
        Ok(_) => pdf_file_stamp(path).map(Some).map_err(|e| e.to_string()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("无法检查 {}：{e}", path.display())),
    }
}

impl StagedFile {
    pub(super) fn pdf(
        target: &Path,
        overwrite: Overwrite,
        keep_backup: bool,
    ) -> Result<Self, String> {
        let old = stamp(target)?;
        if old.is_some() && matches!(overwrite, Overwrite::Unconfirmed) {
            return Err(format!("目标已存在，未覆盖：{}", target.display()));
        }
        Ok(Self::new(
            target,
            Original::Pdf(old, overwrite),
            keep_backup,
        ))
    }

    pub(super) fn notes(
        target: &Path,
        original: Option<String>,
        text: &str,
        keep_backup: bool,
    ) -> Result<Self, String> {
        let mut file = Self::new(target, Original::Notes(original), keep_backup);
        file.verify()?;
        let mut output = file.create_temporary()?;
        output
            .write_all(text.as_bytes())
            .and_then(|_| output.sync_all())
            .map_err(|e| format!("暂存数据文件 {} 失败：{e}", target.display()))?;
        file.expect_bytes(Arc::from(text.as_bytes()));
        Ok(file)
    }

    fn new(target: &Path, original: Original, keep_backup: bool) -> Self {
        Self {
            target: target.to_owned(),
            temporary: staging_path_for(target),
            owns_temporary: false,
            original,
            backup: None,
            keep_backup,
            installed: None,
            expected: None,
        }
    }

    fn create_temporary(&mut self) -> Result<File, String> {
        let file = File::create_new(&self.temporary)
            .map_err(|e| format!("无法暂存 {}：{e}", self.target.display()))?;
        self.owns_temporary = true;
        Ok(file)
    }

    pub(super) fn write_pdf(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut output = self.create_temporary()?;
        output
            .write_all(bytes)
            .and_then(|_| output.sync_all())
            .map_err(|error| format!("暂存 PDF 快照失败：{error}"))
    }

    pub(super) fn expect_bytes(&mut self, bytes: Arc<[u8]>) {
        self.expected = Some(bytes);
    }

    pub(super) fn path(&self) -> &Path {
        &self.temporary
    }

    pub(super) fn use_temporary(&mut self, path: PathBuf) {
        if self.owns_temporary {
            let _ = fs::remove_file(&self.temporary);
        }
        self.temporary = path;
        self.owns_temporary = true;
    }

    fn verify(&self) -> Result<bool, String> {
        let current = stamp(&self.target)?;
        let same = match &self.original {
            Original::Pdf(old, _) => current == *old,
            Original::Notes(old) => read_sidecar(&self.target)? == *old,
        };
        if !same {
            return Err(format!("文件已被外部修改、新建或删除：{}。已停止覆盖，请另存为新路径并取消写入原数据文件。", self.target.display()));
        }
        Ok(current.is_some())
    }

    fn prepare(&mut self) -> Result<(), String> {
        if self.verify()? {
            let backup = backup_path(&self.target);
            // 临时恢复点优先用硬链接。显式要求保留的备份必须独立复制。
            if self.keep_backup || fs::hard_link(&self.target, &backup).is_err() {
                let mut src = File::open(&self.target).map_err(|e| e.to_string())?;
                let mut dst = File::create_new(&backup)
                    .map_err(|e| format!("备份 {} 失败：{e}", self.target.display()))?;
                self.backup = Some(backup);
                // 回滚后仍能用打开时的时间戳重试，避免把自己的恢复当作外部修改。
                io::copy(&mut src, &mut dst)
                    .and_then(|_| src.metadata()?.modified())
                    .and_then(|mtime| dst.set_modified(mtime))
                    .and_then(|_| dst.sync_all())
                    .map_err(|e| format!("备份 {} 失败：{e}", self.target.display()))?;
            } else {
                self.backup = Some(backup);
            }
        }
        Ok(())
    }

    fn install(&mut self) -> Result<(), String> {
        let new_stamp = pdf_file_stamp(&self.temporary).map_err(|e| e.to_string())?;
        self.verify()?;
        // JSON 此时可能已由本事务替换，只核对尚未替换的 PDF。
        if let Original::Pdf(_, Overwrite::Copy(version)) = self.original {
            version.verify_pdf(&self.target)?;
        }
        // rename 失败时绝不能先删除目标再重试。
        fs::rename(&self.temporary, &self.target)
            .map_err(|e| format!("替换 {} 失败：{e}", self.target.display()))?;
        self.installed = Some(new_stamp);
        Ok(())
    }

    fn rollback(&mut self) -> Result<(), String> {
        let Some(installed) = self.installed else {
            return Ok(());
        };
        // 恢复失败也不能清掉唯一的旧副本。
        let backup = self.backup.take();
        let recovery = backup
            .as_deref()
            .map(|p| format!("，原文件保留在 {}", p.display()))
            .unwrap_or_default();
        if stamp(&self.target).ok().flatten() != Some(installed)
            || self
                .expected
                .as_ref()
                .is_some_and(|bytes| matching_stamp(&self.target, bytes).is_none())
        {
            return Err(format!(
                "{} 又有变化，未覆盖{recovery}",
                self.target.display()
            ));
        }
        match backup {
            Some(path) => fs::rename(path, &self.target),
            None => fs::remove_file(&self.target),
        }
        .map_err(|e| format!("恢复 {} 失败：{e}{recovery}", self.target.display()))
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        if self.owns_temporary && self.installed.is_none() {
            let _ = fs::remove_file(&self.temporary);
        }
        if let Some(path) = self.backup.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(super) fn commit(
    mut files: Vec<StagedFile>,
    source: Option<(&Path, &PdfSource)>,
    reopen: impl FnOnce() -> Result<(), String>,
) -> Result<Vec<PathBuf>, String> {
    for file in &mut files {
        file.prepare()?;
    }
    for file in &files {
        if let Original::Pdf(_, Overwrite::Copy(version)) = file.original {
            version.verify(&file.target)?;
        }
    }
    // 备份和写回可能耗时。替换第一份文件前复查源 PDF，若 PDF 排在 JSON 后面，
    // 在替换原 PDF 前再检查一次。任何一步不匹配都沿用同一条回滚路径。
    let result = files
        .iter_mut()
        .enumerate()
        .try_for_each(|(index, file)| {
            if let Some((path, snapshot)) = source {
                if index == 0 || file.target == path {
                    snapshot.verify(path)?;
                }
            }
            file.install()
        })
        .and_then(|()| reopen());
    if let Err(mut error) = result {
        for file in files.iter_mut().rev() {
            if let Err(detail) = file.rollback() {
                error.push_str(&format!("\n{detail}"));
            }
        }
        return Err(error);
    }
    Ok(files
        .iter_mut()
        .filter(|f| f.keep_backup)
        .filter_map(|f| f.backup.take())
        .collect())
}
