//! 后端工厂：[`PdfBackend`] 的 PDFium 实现。

use std::sync::Arc;

use pdfcore::prelude::*;

use crate::document::{PdfiumDocument, SharedDocument};
use crate::raster::PdfiumRaster;
use crate::text::PdfiumTextLayer;

/// PDFium 后端。
///
/// 该类型无状态（每次 `open` 都从进程级 [`crate::pdfium`] 单例取绑定），
/// 因此可以安全地在多线程间共享，也可以放进 `Vec<Arc<dyn PdfBackend>>` 做多后端回退。
#[derive(Debug, Default, Clone, Copy)]
pub struct PdfiumBackend {
    /// 是否让 PDFium 把注释**烤进位图**。默认 `false`：应用有自己的标注叠层，
    /// 烤进去会双份绘制、而且删掉 overlay 注释后它还会从 PDF 里显示出来。
    /// 只有"验证写回外观"的测试/校验才显式打开（见 `with_annotations`）。
    render_annotations: bool,
}

impl PdfiumBackend {
    /// 构造：**不渲染** PDF 注释（应用叠层的语义）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 显式要求把 PDF 注释渲染进位图（验证注释外观时用）。
    pub fn with_annotations(mut self, render: bool) -> Self {
        self.render_annotations = render;
        self
    }

    /// 当前是否渲染注释。
    pub const fn renders_annotations(&self) -> bool {
        self.render_annotations
    }
}

impl PdfBackend for PdfiumBackend {
    fn name(&self) -> &'static str {
        "pdfium"
    }

    fn capabilities(&self) -> Capabilities {
        // PDFium 全能力；`max_concurrency = 1` 由 `Capabilities::full()` 保证
        // （PDFium 不是线程安全的，调度器据此只起一个渲染线程）。
        Capabilities::full()
    }

    fn open(&self, source: Source<'_>, password: Option<&str>) -> Result<OpenedDocument> {
        let pdfium = crate::library::pdfium()?;
        // 打开时一次性备好页几何表与导航索引（D-01 / D-08）
        Ok(self.assemble(SharedDocument::open(pdfium, source, password)?))
    }
}

impl PdfiumBackend {
    /// 与保存流程共享只读 PDF 快照。PDFium 后续的按需读取不会再访问原路径。
    pub fn open_shared(&self, bytes: Arc<[u8]>, password: Option<&str>) -> Result<OpenedDocument> {
        self.load_shared(bytes, password)?.scan()
    }

    /// 打开快照、验证口令并读取文档信息，暂不逐页扫描。
    pub fn load_shared(&self, bytes: Arc<[u8]>, password: Option<&str>) -> Result<LoadedPdf> {
        let document = crate::library::pdfium()?
            .load_pdf_from_reader(std::io::Cursor::new(bytes), password)
            .map_err(crate::to_core_error)?;
        let info = crate::document::collect_info(&document, document.pages().len() as u32);
        Ok(LoadedPdf {
            backend: *self,
            document,
            info,
        })
    }

    fn assemble(&self, document: SharedDocument) -> OpenedDocument {
        let shared = Arc::new(document);
        OpenedDocument::new(
            Arc::new(PdfiumDocument(shared.clone())),
            Arc::new(PdfiumRaster {
                shared: shared.clone(),
                render_annotations: self.render_annotations,
            }),
            // PDFium 总能提供文本层；扫描件只是没有字符，而不是没有文本层
            Some(Arc::new(PdfiumTextLayer(shared))),
            self.capabilities(),
        )
    }
}

/// 已通过 PDFium 打开的快照。页面几何和原生导航在此边界统一取得。
pub struct LoadedPdf {
    backend: PdfiumBackend,
    document: pdfium_render::prelude::PdfDocument<'static>,
    info: DocumentInfo,
}

impl LoadedPdf {
    /// 真实页数、加密及签名状态始终来自当前文档。
    pub fn info(&self) -> &DocumentInfo {
        &self.info
    }

    /// 从原件采集完整的页面和导航数据。保存核验也走这条路径。
    pub fn scan(self) -> Result<OpenedDocument> {
        Ok(self
            .backend
            .assemble(SharedDocument::from_document(self.document, self.info)?))
    }
}
