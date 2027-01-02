//! 后端工厂：[`PdfBackend`] 的 PDFium 实现。

use std::sync::Arc;

use pdfcore::prelude::*;

use crate::document::{PdfiumDocument, SharedDocument};
use crate::raster::PdfiumRaster;
use crate::readback::{read_with_pages, PageData, Readback, ScanControl};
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
    pub fn load_shared<'p>(
        &self,
        bytes: Arc<[u8]>,
        password: Option<&'p str>,
    ) -> Result<LoadedPdf<'p>> {
        let document = crate::library::pdfium()?
            .load_pdf_from_reader(std::io::Cursor::new(bytes.clone()), password)
            .map_err(crate::to_core_error)?;
        let info = crate::document::collect_info(&document, document.pages().len() as u32);
        Ok(LoadedPdf {
            backend: *self,
            bytes,
            password,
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
pub struct LoadedPdf<'p> {
    bytes: Arc<[u8]>,
    password: Option<&'p str>,
    backend: PdfiumBackend,
    document: pdfium_render::prelude::PdfDocument<'static>,
    info: DocumentInfo,
}

/// 页面数据完整时仍可能有注释错误。交给调用方决定只读降级或中止保存。
pub struct ScannedPdf {
    /// 可用于创建阅读会话的文档。
    pub opened: OpenedDocument,
    /// 同一份快照的原始注释读回结果。
    pub readback: std::result::Result<Readback, String>,
    /// 是否成功共用一次逐页加载。
    pub combined: bool,
}

impl LoadedPdf<'_> {
    /// 真实页数、加密及签名状态始终来自当前文档。
    pub fn info(&self) -> &DocumentInfo {
        &self.info
    }

    /// 仅采集页面和导航数据。
    pub fn scan(self) -> Result<OpenedDocument> {
        Ok(self
            .backend
            .assemble(SharedDocument::from_document(self.document, self.info)?))
    }

    /// 从同一快照一次逐页加载，获取页面、导航和注释。
    /// 与 readback::read_bytes 一样，调用方必须先暂停其他 PDFium 调用。
    pub fn scan_with_annotations(self) -> Result<ScannedPdf> {
        self.scan_with_control(&ScanControl::default())
    }

    /// 同 scan_with_annotations，允许打开任务按页取消。调用方须独占 PDFium。
    pub fn scan_with_control(self, control: &ScanControl) -> Result<ScannedPdf> {
        let mut pages = PageData::default();
        let readback = read_with_pages(&self.bytes, self.password, &mut pages, control);
        // 取消留下的半张页表不能触发独立扫描或只读降级。
        if control.cancelled() {
            return Err(CoreError::Cancelled);
        }
        self.finish_scan(pages, readback)
    }

    /// 仅用于非加密文档的普通打开。调用方须独占 PDFium，传入同一字节快照
    /// 经完整扫描核验的几何、原生导航，以及重新解析的对象索引。返回跳过的页数。
    /// 任何原始条目未与内部链接一一对应时，该页仍由 PDFium 读取。
    pub fn scan_with_navigation(
        self,
        control: &ScanControl,
        geometries: Vec<PageGeometry>,
        navigation: NavigationIndex,
        index: &crate::readback::CheckedIndex,
    ) -> Result<(ScannedPdf, usize)> {
        let count = self.info.page_count as usize;
        let fallback = |pdf: Self| pdf.scan_with_control(control).map(|scan| (scan, 0));
        let Ok(pages) = index else {
            return fallback(self);
        };
        if self.info.encrypted
            || self.password.is_some()
            || pages.len() != count
            || geometries.len() != count
            || navigation.links_by_page.len() != count
        {
            return fallback(self);
        }
        let counts: Vec<_> = pages
            .iter()
            .zip(&navigation.links_by_page)
            .map(|(entries, links)| {
                let entries = entries.as_ref().ok()?;
                crate::pdf_index::PageAnnot::navigation_only(entries, links.len())
                    .then_some(entries.len())
            })
            .collect();
        let skipped = counts.iter().flatten().count();
        if skipped == 0 {
            return fallback(self);
        }
        let readback = crate::readback::read_selected(&self.bytes, control, &counts);
        if control.cancelled() {
            return Err(CoreError::Cancelled);
        }
        if !readback
            .as_ref()
            .is_ok_and(|r| r.page_counts.len() == count && r.skipped == 0)
        {
            return fallback(self);
        }
        let opened = self.backend.assemble(SharedDocument {
            document: self.document,
            info: self.info,
            geometries: geometries.into(),
            navigation: Arc::new(navigation),
        });
        Ok((
            ScannedPdf {
                opened,
                readback,
                combined: false,
            },
            skipped,
        ))
    }

    fn finish_scan(
        self,
        pages: PageData,
        readback: std::result::Result<Readback, String>,
    ) -> Result<ScannedPdf> {
        let count = self.info.page_count as usize;
        let combined = count > 0
            && pages.geometries.len() == count
            && pages.links_by_page.len() == count
            && readback
                .as_ref()
                .is_ok_and(|r| r.page_counts.len() == count);
        let opened = if combined {
            let navigation = NavigationIndex {
                outline: crate::document::collect_outline(&self.document),
                links_by_page: pages.links_by_page,
                ..Default::default()
            };
            self.backend.assemble(SharedDocument {
                document: self.document,
                info: self.info,
                geometries: pages.geometries.into(),
                navigation: Arc::new(navigation),
            })
        } else {
            // 加载失败的页不能造成下标错位。独立重建整张页表，保留原始读回错误。
            self.scan()?
        };
        Ok(ScannedPdf {
            opened,
            readback,
            combined,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_page_table_falls_back_without_masking_read_errors() {
        if let Err(error) = crate::pdfium() {
            assert_ne!(
                std::env::var("PDF_READER_REQUIRE_PDFIUM").as_deref(),
                Ok("1"),
                "{error}"
            );
            return;
        }
        let bytes: Arc<[u8]> = crate::fixtures::linked_pages_pdf(2).into();
        let backend = PdfiumBackend::new();
        let expected = backend.open_shared(bytes.clone(), None).unwrap().document;
        for native in [
            Err("read failed".to_owned()),
            Ok(Readback {
                page_counts: vec![None, Some(1)],
                skipped: 1,
                ..Default::default()
            }),
        ] {
            // 只收集到了第二页的数据，不能误作第一页。
            let pages = PageData {
                geometries: vec![expected.page_geometries().unwrap()[1]],
                links_by_page: vec![expected.navigation().unwrap().links_by_page[1].clone()],
            };
            let scan = backend
                .load_shared(bytes.clone(), None)
                .unwrap()
                .finish_scan(pages, native.clone())
                .unwrap();
            assert!(!scan.combined);
            assert_eq!(scan.readback, native);
            assert_eq!(
                scan.opened.document.page_geometries().unwrap(),
                expected.page_geometries().unwrap()
            );
            assert_eq!(
                scan.opened.document.navigation().unwrap(),
                expected.navigation().unwrap()
            );
        }
    }
}
