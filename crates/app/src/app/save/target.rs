//! 另存覆盖的授权只对勾选时的目标文件对有效。保存锁协调同时运行的阅读器。
use crate::persist;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::fs::{self, File, TryLockError};
use std::io::{self, Read};
use std::path::Path;

type Fingerprint = [u8; 32];

/// 即使文件还不存在，也要让相对路径与父目录别名指向同一把锁。
fn path_key(path: &Path) -> io::Result<Fingerprint> {
    let path = std::path::absolute(path)?;
    let parent = path
        .parent()
        .ok_or(io::ErrorKind::InvalidInput)?
        .canonicalize()?;
    let full = parent.join(path.file_name().ok_or(io::ErrorKind::InvalidInput)?);
    #[cfg(windows)]
    let full = std::path::PathBuf::from(full.to_string_lossy().to_lowercase());
    Ok(Sha256::digest(full.as_os_str().as_encoded_bytes()).into())
}

/// 区分不存在和空文件。按块读取，避免把待覆盖的整份 PDF 长期留在内存中。
fn version(path: &Path) -> Result<Fingerprint, String> {
    fn read(path: &Path) -> io::Result<Fingerprint> {
        let mut hash = Sha256::new();
        hash.update(path_key(path)?);
        match fs::symlink_metadata(path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => hash.update([0]),
            Err(e) => return Err(e),
            Ok(meta) if !meta.is_file() => return Err(io::Error::other("目标不是普通文件")),
            Ok(_) => {
                let mut file = File::open(path)?;
                let mut buf = vec![0; 128 * 1024];
                hash.update([1]);
                loop {
                    let n = file.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    hash.update(&buf[..n]);
                }
            }
        }
        Ok(hash.finalize().into())
    }
    read(path).map_err(|error| format!("无法核对目标 {}：{error}", path.display()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app) struct CopyVersion {
    pdf: Fingerprint,
    notes: Fingerprint,
}

impl CopyVersion {
    pub(in crate::app) fn capture(pdf: &Path) -> Result<Self, String> {
        // 避免捕获另一窗口提交到一半的文件对。等待用户选择期间不持锁。
        let _lock = lock_document(pdf)?;
        Ok(Self {
            pdf: version(pdf)?,
            notes: version(&persist::sidecar_path(pdf))?,
        })
    }

    pub(super) fn verify_pdf(&self, pdf: &Path) -> Result<(), String> {
        if version(pdf)? != self.pdf {
            return Err("确认覆盖后目标 PDF 已变化，请检查文件并重新确认覆盖。".into());
        }
        Ok(())
    }

    pub(super) fn verify(&self, pdf: &Path) -> Result<(), String> {
        self.verify_pdf(pdf)?;
        if version(&persist::sidecar_path(pdf))? != self.notes {
            return Err("确认覆盖后目标数据文件已变化，请检查文件并重新确认覆盖。".into());
        }
        Ok(())
    }
}

fn lock_path(path: &Path) -> io::Result<std::path::PathBuf> {
    fn hex(bytes: &[u8]) -> String {
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            let _ = write!(text, "{byte:02x}");
        }
        text
    }
    // 同一系统临时目录可能由多个用户共用，按用户目录分开存放空锁文件。
    let home = std::env::home_dir().unwrap_or_default();
    let user = Sha256::digest(home.as_os_str().as_encoded_bytes());
    let dir = std::env::temp_dir().join(format!("pdf-reader-locks-{}", hex(&user[..16])));
    #[cfg(unix)]
    let created = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&dir)
    };
    #[cfg(not(unix))]
    let created = fs::create_dir(&dir);
    match created {
        Ok(()) => {}
        Err(e)
            if e.kind() == io::ErrorKind::AlreadyExists && fs::symlink_metadata(&dir)?.is_dir() => {
        }
        Err(e) => return Err(e),
    }
    Ok(dir.join(format!("{}.lock", hex(&path_key(path)?))))
}

/// 不能锁 PDF 自身：rename 后，新进程会打开不同的文件对象。使用固定的空文件，
/// 不在释放锁时删除，避免其他进程仍持有旧句柄。异常退出也由系统释放锁。
pub(super) fn lock_document(path: &Path) -> Result<File, String> {
    let failed = |e| format!("无法锁定 {}，已停止保存：{e}", path.display());
    let lock = lock_path(path).map_err(failed)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock)
        .map_err(failed)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(format!(
            "另一个阅读器正在保存 {}。编辑已保留，请稍后重试或另存到其他路径。",
            path.display()
        )),
        Err(TryLockError::Error(error)) => Err(failed(error)),
    }
}
