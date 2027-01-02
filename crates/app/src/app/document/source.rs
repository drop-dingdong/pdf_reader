//! 页面、注释和保存都使用同一份字节。文件属性只用于界面提示，写入时比较完整内容。
use super::*;
use std::cell::Cell;
use std::io::{self, Read};
use std::sync::OnceLock;

#[derive(Clone)]
pub(in crate::app) struct PdfSource {
    pub(in crate::app) bytes: Arc<[u8]>,
    // 与原件绑定，编辑内存注释时不更新。每次正式读回都重新建立。
    counts: Option<Arc<[usize]>>,
    // 写回计数和已绑定的存档共用快照摘要。
    fingerprint: Arc<OnceLock<persist::PdfSha256>>,
    // 仅记录最近一次通过内容检查的文件属性。失败后保留冲突提示，允许主动重试。
    verified: Cell<Option<PdfFileStamp>>,
    pub(in crate::app) conflict_message: &'static str,
}

impl PdfSource {
    pub(in crate::app) fn read(path: &Path) -> io::Result<Self> {
        let stamp = pdf_file_stamp(path)?;
        let bytes = std::fs::read(path)?.into();
        Ok(Self {
            bytes,
            counts: None,
            fingerprint: Arc::default(),
            verified: Cell::new(Some(stamp)),
            conflict_message: PDF_CONFLICT_MESSAGE,
        })
    }

    /// 只接受已与 PDFium 原始数组逐页配对的完整索引，包含链接和隐藏项。
    pub(super) fn set_checked_counts(&mut self, index: &backend_pdfium::readback::CheckedIndex) {
        self.counts = index.as_ref().ok().and_then(|pages| {
            pages
                .iter()
                .map(|page| page.as_ref().ok().map(Vec::len))
                .collect()
        });
    }

    pub(in crate::app) fn writeback_counts(&self) -> Option<(&str, &[usize])> {
        let counts = self.counts.as_deref()?;
        Some((self.fingerprint().as_str(), counts))
    }

    pub(in crate::app) fn fingerprint(&self) -> &persist::PdfSha256 {
        self.fingerprint
            .get_or_init(|| persist::PdfSha256::compute(&self.bytes))
    }

    /// 后台完成逐字节复核后，交接时只检查文件属性，避免在窗口线程再读整份 PDF。
    pub(super) fn unchanged_since_verify(&self, path: &Path) -> bool {
        self.verified
            .get()
            .is_some_and(|stamp| pdf_file_stamp(path).ok() == Some(stamp))
    }

    pub(in crate::app) fn conflict_hint(&self, path: &Path) -> bool {
        // 仅时间戳变化时核验一次，避免阻止保存内容未变的文件。
        self.verified.get().is_none_or(|stamp| {
            pdf_file_stamp(path).ok() != Some(stamp) && self.verify(path).is_err()
        })
    }

    pub(in crate::app) fn verify(&self, path: &Path) -> std::result::Result<(), String> {
        let current = matching_stamp(path, &self.bytes);
        self.verified.set(current);
        current
            .map(|_| ())
            .ok_or_else(|| self.conflict_message.to_owned())
    }
}

/// 分块比较，避免再分配一份完整 PDF。缺失、读取失败和比较期间变化均不放行。
pub(in crate::app) fn matching_stamp(path: &Path, expected: &[u8]) -> Option<PdfFileStamp> {
    let before = pdf_file_stamp(path).ok()?;
    if before.len != expected.len() as u64 {
        return None;
    }
    let mut file = std::fs::File::open(path).ok()?;
    let mut buffer = vec![0; 128 * 1024];
    for chunk in expected.chunks(buffer.len()) {
        let read = &mut buffer[..chunk.len()];
        file.read_exact(read).ok()?;
        if read != chunk {
            return None;
        }
    }
    (pdf_file_stamp(path).ok()? == before).then_some(before)
}
