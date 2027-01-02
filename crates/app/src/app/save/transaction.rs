//! 同目录暂存。提交前为已有目标准备恢复副本，任何一步失败按反序恢复。
//! 单个 rename 原子替换；跨文件回滚只覆盖进程仍运行时可报告的错误。

use super::{
    document::{matching_stamp, PdfSource},
    pdf_file_stamp, read_sidecar, Overwrite, PdfFileStamp,
};
use crate::export::{backup_path, staging_path_for};
use crate::operation::{Operation, Stage};
use crate::private_file;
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
    directory: PathBuf,
    handle: Option<File>,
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

/// 仅继承普通访问位，不能把 setuid、setgid 等特殊位复制到新文件。
fn preserve_mode(_original: &fs::Metadata, _output: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        _output.set_permissions(fs::Permissions::from_mode(
            _original.permissions().mode() & 0o777,
        ))?;
    }
    Ok(())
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
        Self::new(target, Original::Pdf(old, overwrite), keep_backup)
    }

    pub(super) fn notes(
        target: &Path,
        original: Option<String>,
        text: &str,
        keep_backup: bool,
    ) -> Result<Self, String> {
        let mut file = Self::new(target, Original::Notes(original), keep_backup)?;
        file.verify()?;
        let output = file.create_temporary()?;
        output
            .write_all(text.as_bytes())
            .and_then(|_| output.sync_all())
            .map_err(|e| format!("暂存数据文件 {} 失败：{e}", target.display()))?;
        file.expect_bytes(Arc::from(text.as_bytes()));
        Ok(file)
    }

    fn new(target: &Path, original: Original, keep_backup: bool) -> Result<Self, String> {
        // 输入快照和子进程输出在同一私有目录内，仍可原子替换到同一文件系统。
        let directory = staging_path_for(target);
        private_file::create_dir(&directory).map_err(|e| format!("创建暂存目录失败：{e}"))?;
        Ok(Self {
            target: target.to_owned(),
            temporary: directory.join("pending"),
            directory,
            handle: None,
            original,
            backup: None,
            keep_backup,
            installed: None,
            expected: None,
        })
    }

    fn create_temporary(&mut self) -> Result<&mut File, String> {
        let file = private_file::create(&self.temporary)
            .map_err(|e| format!("无法暂存 {}：{e}", self.target.display()))?;
        Ok(self.handle.insert(file))
    }

    pub(super) fn write_pdf(&mut self, bytes: &[u8]) -> Result<(), String> {
        let output = self.create_temporary()?;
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

    pub(super) fn use_temporary(&mut self, path: PathBuf) -> Result<(), String> {
        self.handle.take();
        if let Err(error) = fs::remove_file(&self.temporary) {
            let _ = fs::remove_file(&path);
            return Err(format!("清理写回输入失败：{error}"));
        }
        self.temporary = path;
        stamp(&self.temporary)?;
        let file = File::options()
            .read(true)
            .write(true)
            .open(&self.temporary)
            .map_err(|e| format!("打开写回结果失败：{e}"))?;
        file.sync_all()
            .map_err(|e| format!("同步写回结果失败：{e}"))?;
        self.handle = Some(file);
        Ok(())
    }

    /// 检查真实文件和完整内容。长度、修改时间相同也不足以证明暂存未变。
    fn verify_bytes(&self, path: &Path) -> Result<PdfFileStamp, String> {
        let changed = || {
            format!(
                "暂存文件缺失、被替换或内容已变化，已停止保存：{}",
                self.target.display()
            )
        };
        let meta = fs::symlink_metadata(path).map_err(|_| changed())?;
        if !meta.is_file() {
            return Err(changed());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let file = self.handle.as_ref().ok_or_else(changed)?;
            let opened = file.metadata().map_err(|_| changed())?;
            if meta.nlink() != 1 || (meta.dev(), meta.ino()) != (opened.dev(), opened.ino()) {
                return Err(changed());
            }
        }
        let bytes = self.expected.as_deref().ok_or_else(changed)?;
        matching_stamp(path, bytes).ok_or_else(changed)
    }

    fn verify(&self) -> Result<bool, String> {
        let current = stamp(&self.target)?;
        let same = match &self.original {
            Original::Pdf(old, _) => current == *old,
            Original::Notes(old) => read_sidecar(&self.target)? == *old,
        };
        if !same {
            return Err(format!(
                "文件已被外部修改、新建或删除：{}。已停止覆盖，请先核对外部改动。",
                self.target.display()
            ));
        }
        Ok(current.is_some())
    }

    fn prepare(&mut self) -> Result<(), String> {
        if self.verify()? {
            let backup = backup_path(&self.target);
            // 临时恢复点优先用硬链接。显式要求保留的备份必须独立复制。
            if self.keep_backup || fs::hard_link(&self.target, &backup).is_err() {
                let mut src = File::open(&self.target).map_err(|e| e.to_string())?;
                let mut dst = private_file::create(&backup)
                    .map_err(|e| format!("备份 {} 失败：{e}", self.target.display()))?;
                self.backup = Some(backup);
                // 回滚后仍能用打开时的时间戳重试，避免把自己的恢复当作外部修改。
                io::copy(&mut src, &mut dst)
                    .and_then(|_| preserve_mode(&src.metadata()?, &dst))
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
        let new_stamp = self.verify_bytes(&self.temporary)?;
        let existed = self.verify()?;
        // JSON 此时可能已由本事务替换，只核对尚未替换的 PDF。
        if let Original::Pdf(_, Overwrite::Copy(version)) = self.original {
            version.verify_pdf(&self.target)?;
        }
        if existed {
            let metadata = fs::symlink_metadata(&self.target).map_err(|e| e.to_string())?;
            let file = self.handle.as_ref().ok_or("缺少暂存文件句柄")?;
            preserve_mode(&metadata, file).map_err(|e| format!("保留文件权限失败：{e}"))?;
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
        if self.verify_bytes(&self.target).ok() != Some(installed) {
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
        self.handle.take();
        if self.installed.is_none() {
            let _ = fs::remove_file(&self.temporary);
        }
        let _ = fs::remove_dir(&self.directory);
        if let Some(path) = self.backup.take() {
            let _ = fs::remove_file(path);
        }
    }
}

pub(super) fn commit<T>(
    mut files: Vec<StagedFile>,
    source: Option<(&Path, &PdfSource)>,
    op: &mut Operation,
    reopen: impl FnOnce(&mut Operation) -> Result<T, String>,
) -> Result<(Vec<PathBuf>, T), String> {
    op.enter(Stage::Commit);
    for file in &mut files {
        file.prepare()?;
    }
    for file in &files {
        if let Original::Pdf(_, Overwrite::Copy(version)) = file.original {
            version.verify(&file.target)?;
        }
    }
    // 任一成员失效时，连第一份文件也不要安装。
    for file in &files {
        file.verify_bytes(&file.temporary)?;
    }
    // 备份和写回可能耗时。替换第一份文件前复查源 PDF，若 PDF 排在 JSON 后面，
    // 在替换原 PDF 前再检查一次。任何一步不匹配都沿用同一条回滚路径。
    // 工作线程在替换后异常展开时，仍须先走恢复流程，不能由 Drop 清理唯一备份。
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        files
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
            .and_then(|()| {
                // 另存时同步的原 JSON 和仅保存笔记的 JSON 都不会随目标 PDF 重开。
                for file in &files {
                    if matches!(file.original, Original::Notes(_)) {
                        file.verify_bytes(&file.target)?;
                    }
                }
                reopen(op)
            })
    }))
    .unwrap_or_else(|_| Err("提交或重开任务异常结束".into()));
    let verified = result.map_err(|mut error| {
        op.enter(Stage::Rollback);
        for file in files.iter_mut().rev() {
            if let Err(detail) = file.rollback() {
                error.push_str(&format!("\n{detail}"));
            }
        }
        error
    })?;
    Ok((
        files
            .iter_mut()
            .filter(|f| f.keep_backup)
            .filter_map(|f| f.backup.take())
            .collect(),
        verified,
    ))
}
