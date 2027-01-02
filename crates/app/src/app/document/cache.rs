//! 可丢弃的原生页表。文件名只用全文摘要，目录中没有 PDF 路径和用户编辑。
use super::*;
use std::fs::{self, File};
use std::io::{self, Read};
use std::time::{Duration, SystemTime};

mod codec;
pub(super) use codec::Table;

const MAX_FILE: usize = 8 * 1024 * 1024;
const MAX_FILES: usize = 100;
const MAX_TOTAL: u64 = 128 * 1024 * 1024;
const MAX_AGE: Duration = Duration::from_secs(90 * 86400);

#[derive(Clone)]
pub(in crate::app) struct DocumentCache(PathBuf);

fn absolute(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn header(source: &PdfSource) -> Option<Vec<u8>> {
    // 系统库无法定位时不复用。库升级、替换后旧页表失效。
    let meta = fs::metadata(backend_pdfium::library::pdfium_library_path()?).ok()?;
    let time = meta
        .modified()
        .ok()?
        .duration_since(SystemTime::UNIX_EPOCH)
        .ok()?;
    let mut bytes = source.fingerprint().as_str().as_bytes().to_vec();
    bytes.extend_from_slice(&meta.len().to_le_bytes());
    bytes.extend_from_slice(&time.as_nanos().to_le_bytes());
    Some(bytes)
}

impl DocumentCache {
    pub(in crate::app) fn system() -> Option<Self> {
        if std::env::var_os("PDF_READER_CACHE").as_deref() == Some("0".as_ref()) {
            return None;
        }
        let root = if cfg!(windows) {
            absolute("LOCALAPPDATA")?
        } else if cfg!(target_os = "macos") {
            absolute("HOME")?.join("Library/Caches")
        } else {
            absolute("XDG_CACHE_HOME").or_else(|| absolute("HOME").map(|p| p.join(".cache")))?
        };
        Some(Self(root.join("pdf-reader").join("navigation")))
    }

    fn path(&self, source: &PdfSource) -> PathBuf {
        self.0
            .join(format!("{}.nav", source.fingerprint().as_str()))
    }

    // 读写和清空使用同一把短锁，不等待其他进程。禁止将软链接目录当作清理目标。
    fn lock(&self) -> io::Result<File> {
        fs::create_dir_all(self.0.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        if let Err(e) = crate::private_file::create_dir(&self.0) {
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(e);
            }
        }
        let dir = fs::symlink_metadata(&self.0)?;
        if !dir.is_dir() {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if dir.permissions().mode() & 0o077 != 0 {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        let lock = self.0.join(".lock");
        let file = match crate::private_file::create(&lock) {
            Ok(f) => f,
            Err(e)
                if e.kind() == io::ErrorKind::AlreadyExists
                    && fs::symlink_metadata(&lock)?.is_file() =>
            {
                File::options().write(true).open(lock)?
            }
            Err(e) => return Err(e),
        };
        file.try_lock()?;
        // 只有持锁进程能写暂存文件。异常退出留下的半份缓存不能阻塞以后写入。
        let pending = self.0.join(".writing");
        if fs::symlink_metadata(&pending).is_ok_and(|m| m.is_file()) {
            fs::remove_file(pending)?;
        }
        Ok(file)
    }

    fn prune(&self, limit: usize, capacity: u64, now: SystemTime) -> io::Result<usize> {
        let mut entries = Vec::new();
        for entry in fs::read_dir(&self.0)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(key) = name.to_str().and_then(|s| s.strip_suffix(".nav")) else {
                continue;
            };
            if key.len() != 64
                || !key.bytes().all(|b| b.is_ascii_hexdigit())
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            let meta = entry.metadata()?;
            entries.push((meta.modified()?, entry.path(), meta.len()));
        }
        entries.sort_unstable_by_key(|a| std::cmp::Reverse(a.0));
        let mut count = 0;
        let mut used = 0;
        let mut removed = 0;
        for (time, path, len) in entries {
            if count >= limit
                || len > MAX_FILE as u64
                || len > capacity - used
                || now.duration_since(time).unwrap_or_default() >= MAX_AGE
            {
                fs::remove_file(path)?;
                removed += 1;
            } else {
                count += 1;
                used += len;
            }
        }
        Ok(removed)
    }

    pub(in crate::app) fn clear(&self) -> io::Result<usize> {
        let _lock = self.lock()?;
        self.prune(0, 0, SystemTime::now())
    }

    pub(super) fn read(&self, source: &PdfSource, count: u32) -> Option<Table> {
        let header = header(source)?;
        let path = self.path(source);
        let _lock = self.lock().ok()?;
        let now = SystemTime::now();
        self.prune(MAX_FILES, MAX_TOTAL, now).ok()?;
        let meta = fs::symlink_metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_FILE as u64 {
            return None;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return None;
            }
        }
        let file = File::options()
            .read(true)
            .write(cfg!(windows))
            .open(&path)
            .ok()?;
        let mut bytes = Vec::new();
        (&file)
            .take(MAX_FILE as u64 + 1)
            .read_to_end(&mut bytes)
            .ok()?;
        let table = codec::decode(&bytes, &header, count)?;
        let _ = file.set_modified(now);
        Some(table)
    }

    // 只有全量合并扫描且每页核验成功才发布。缓存故障不改变打开或提交结果。
    pub(super) fn store(&self, doc: &PreparedDocument, previous: Option<&PdfSource>) -> Option<()> {
        let opened = doc.session.opened();
        if opened.document.info().encrypted || !doc.cacheable {
            return None;
        }
        let pages = opened.document.page_geometries().ok()?;
        let nav = opened.document.navigation().ok()?;
        let useful = doc
            .ref_pages
            .as_ref()
            .ok()?
            .iter()
            .zip(&nav.links_by_page)
            .any(|(page, links)| {
                page.as_ref().is_ok_and(|entries| {
                    backend_pdfium::pdf_index::PageAnnot::navigation_only(entries, links.len())
                })
            });
        if !useful {
            return None;
        }
        let data = codec::encode(&header(&doc.source)?, &pages, &nav)?;
        let target = self.path(&doc.source);
        let _lock = self.lock().ok()?;
        let tmp = self.0.join(".writing");
        crate::private_file::write(&tmp, &data).ok()?;
        if fs::rename(&tmp, &target).is_err() {
            let _ = fs::remove_file(tmp);
            return None;
        }
        if let Some(old) = previous {
            let old = self.path(old);
            if old != target {
                let _ = fs::remove_file(old);
            }
        }
        self.prune(MAX_FILES, MAX_TOTAL, SystemTime::now()).ok()?;
        Some(())
    }
}

#[cfg(test)]
mod tests;
