//! 候选会话的创建和读回校验。原生读回前等待渲染和搜索归还 PDFium。
use super::*;
use backend_pdfium::{
    pdf_index::PdfVersion,
    readback::{CheckedIndex, Readback},
    PdfiumBackend,
};
use std::collections::BTreeMap;

pub(super) enum LoadRequest<'a> {
    Open {
        password: Option<&'a str>,
    },
    AfterSave {
        expected: PdfSource,
        plan: SavePlan,
        data: &'a str,
        annotation_count: usize,
        owned_bodies: BTreeMap<u64, (PageIndex, Option<&'a str>)>,
    },
}

pub(super) struct PreparedDocument {
    pub path: PathBuf,
    pub source: PdfSource,
    pub session: DocumentSession,
    pub version: Option<PdfVersion>,
    pub readback: Readback,
    pub ref_pages: CheckedIndex,
    pub base: SidecarState,
    pub transition: Transition,
}

/// 普通打开允许只读降级。写回重开时读取失败必须由事务回滚，不能安装空模型。
pub(super) fn check_annotations(
    page_count: u32,
    index: std::result::Result<Vec<backend_pdfium::pdf_index::PageAnnotations>, String>,
    result: std::result::Result<Readback, String>,
    after_save: bool,
) -> Result<(Readback, CheckedIndex)> {
    match result {
        Ok(readback) => {
            let pages = readback.check_index(page_count, index);
            Ok((readback, pages))
        }
        Err(error) if after_save => Err(CoreError::Backend(error)),
        Err(error) => Ok((Readback::default(), Err(format!("注释读取失败：{error}")))),
    }
}

impl PreparedDocument {
    pub fn read(
        path: &Path,
        previous: Option<&mut DocumentSession>,
        search: &mut search::SearchState,
        request: LoadRequest<'_>,
    ) -> Result<Self> {
        let password = match &request {
            LoadRequest::Open { password } => *password,
            LoadRequest::AfterSave { .. } => None,
        };
        let source = match &request {
            LoadRequest::Open { .. } => PdfSource::read(path)?,
            LoadRequest::AfterSave { expected, .. } => expected.clone(),
        };
        #[cfg(test)]
        crate::app::load_benchmark::mark("source");
        let opened = PdfiumBackend::new().open_shared(source.bytes.clone(), password)?;
        #[cfg(test)]
        crate::app::load_benchmark::mark("backend");
        // PDFium 可能“打开成功但页数为 0”（空页树、损坏对象、未启用的过滤器）。
        // 必须在建 DocumentSession / 访问第 1 页之前拒绝，否则会报 page#1/0。
        if opened.page_count() == 0 {
            let has_brotli = source
                .bytes
                .windows(b"/BrotliDecode".len())
                .any(|window| window == b"/BrotliDecode");
            let reason = if has_brotli {
                "PDF 页数为 0（可能使用了当前 PDFium 未启用的 Brotli 压缩）"
            } else {
                "PDF 页数为 0（空文档或页面树损坏）"
            };
            return Err(CoreError::CorruptDocument(reason.to_string()));
        }
        // 版本只用于注释能力提示；实际能否写回还看 pdf_index 的对象配对。
        let version = PdfVersion::document(&source.bytes);
        #[cfg(test)]
        crate::app::load_benchmark::mark("version");
        let origins: Vec<Point> = opened
            .document
            .page_geometries()
            .map(|geometries| geometries.iter().map(|page| page.origin).collect())
            .unwrap_or_default();
        let raster = opened.raster.clone();
        let concurrency = opened.capabilities.max_concurrency as usize;
        let cache = Arc::new(LruCache::with_default_capacity());
        let scheduler = Arc::new(WorkerScheduler::new(raster, concurrency));

        let session = DocumentSession::new(
            opened,
            cache,
            scheduler,
            Box::new(VerticalLayout),
            Box::new(RangeSelection::new()),
        )?;

        #[cfg(test)]
        crate::app::load_benchmark::mark("session");
        let index = backend_pdfium::pdf_index::annotation_index(&source.bytes);
        #[cfg(test)]
        crate::app::load_benchmark::mark("index");
        let sidecar = load_notes(path, session.opened(), &source, &request);
        let (base, saved) = match sidecar {
            Ok(notes) => notes,
            Err(error) => (SidecarState::Protected(error), None),
        };
        if let LoadRequest::AfterSave { plan, data, .. } = &request {
            if previous.as_deref().map(DocumentSession::page_count) != Some(session.page_count()) {
                return Err(CoreError::CorruptDocument(
                    "保存前后的页数不一致，已中止提交".into(),
                ));
            }
            if let Some(old) = previous.as_deref() {
                if old.opened().document.page_geometries()?
                    != session.opened().document.page_geometries()?
                {
                    return Err(CoreError::CorruptDocument(
                        "保存前后的页面尺寸、原点或旋转不一致，已中止提交".into(),
                    ));
                }
            }
            if plan.writes_target_data() && base.baseline() != Ok(Some(*data)) {
                return Err(CoreError::Io("写入的数据文件无法完整读回".into()));
            }
            // 未写 JSON 的路径也可能在暂存期间出现外部存档，不能留下错配的文件对。
            if !plan.writes_target_data()
                && (base.baseline().is_err()
                    || saved.as_ref().is_some_and(|notes| {
                        matches!(plan, SavePlan::InPlace(_)) || notes.pdf_sha256.is_none()
                    }))
            {
                return Err(CoreError::Io(
                    "目标数据文件与保存后的 PDF 无法核对，请另存到新路径".into(),
                ));
            }
        }

        #[cfg(test)]
        crate::app::load_benchmark::mark("sidecar");
        // 新会话尚未提交渲染。原生注释接口不受 pdfium-render 全局锁保护。
        search.pause_for_readback();
        #[cfg(test)]
        crate::app::load_benchmark::mark("search_wait");
        if let Some(old) = previous {
            old.cancel_and_wait_for_renders();
        }
        #[cfg(test)]
        crate::app::load_benchmark::mark("render_wait");
        let (mut readback, ref_pages) = check_annotations(
            session.page_count(),
            index,
            backend_pdfium::readback::read_bytes(&source.bytes, password),
            matches!(request, LoadRequest::AfterSave { .. }),
        )?;
        #[cfg(test)]
        crate::app::load_benchmark::mark("readback");
        let transition = match request {
            LoadRequest::Open { .. } => Transition::Open(saved.map(Box::new)),
            LoadRequest::AfterSave {
                plan,
                annotation_count,
                owned_bodies,
                ..
            } => {
                let mut remaining = owned_bodies;
                for annotation in &readback.annotations {
                    if let Some(id) = annotation.id {
                        if remaining.remove(&id)
                            != Some((annotation.page, annotation.body.as_deref()))
                        {
                            return Err(CoreError::CorruptDocument(format!(
                                "保存后注释 #{id} 的标识、页码或正文不一致，已中止提交"
                            )));
                        }
                    }
                }
                if !remaining.is_empty() || annotation_count != readback.annotations.len() {
                    return Err(CoreError::CorruptDocument(
                        "保存前后的注释数量或标识不一致，已中止提交".into(),
                    ));
                }
                Transition::AfterSave(plan)
            }
        };
        PdfReaderApp::normalize_readback_geometry(&mut readback, &origins);
        #[cfg(test)]
        crate::app::load_benchmark::mark("validate");
        // 打开期间发生变化，或替换后目标与暂存结果不同，都不能接管会话。
        source
            .verify(path)
            .map_err(|_| CoreError::Io("读取期间 PDF 发生变化或无法核验，请重试".into()))?;
        #[cfg(test)]
        crate::app::load_benchmark::mark("verify");
        Ok(Self {
            source,
            path: path.to_owned(),
            session,
            version,
            readback,
            ref_pages,
            base,
            transition,
        })
    }
}

fn load_notes(
    path: &Path,
    opened: &OpenedDocument,
    source: &PdfSource,
    request: &LoadRequest<'_>,
) -> std::result::Result<(SidecarState, Option<persist::Loaded>), String> {
    let Some(text) = read_sidecar(&persist::sidecar_path(path))? else {
        return Ok((SidecarState::Missing, None));
    };
    let saved = match request {
        LoadRequest::AfterSave { .. } => parse_sidecar(&text, opened, source)?,
        LoadRequest::Open { .. } => {
            let saved = notes::validated_sidecar(&text, opened)?;
            if notes::mismatched(&saved, source) {
                return Ok((SidecarState::Relinking(text), Some(saved)));
            }
            saved
        }
    };
    Ok((SidecarState::Loaded(text), Some(saved)))
}
