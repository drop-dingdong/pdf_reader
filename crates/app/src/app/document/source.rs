//! 页面、注释和保存都使用同一份字节。文件属性只用于界面提示，写入时比较完整内容。
use super::*;
use std::cell::Cell;
use std::io::{self, Read};
use std::sync::OnceLock;

#[derive(Clone)]
pub(in crate::app) struct PdfSource {
    pub(in crate::app) bytes: Arc<[u8]>,
    // 仅在读写已绑定的存档时求摘要，克隆快照共用结果。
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
            fingerprint: Arc::default(),
            verified: Cell::new(Some(stamp)),
            conflict_message: PDF_CONFLICT_MESSAGE,
        })
    }

    pub(in crate::app) fn fingerprint(&self) -> &persist::PdfSha256 {
        self.fingerprint
            .get_or_init(|| persist::PdfSha256::compute(&self.bytes))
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
