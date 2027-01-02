//! 候选会话的创建和读回校验。原生读回前等待渲染和搜索归还 PDFium。
use super::*;
use backend_pdfium::{
    pdf_index::PdfVersion,
    readback::{CheckedIndex, Readback},
    PdfiumBackend,
};

pub(super) enum LoadRequest<'a> {
    Open {
        password: Option<&'a str>,
    },
    AfterSave {
        expected: PdfSource,
        original_pages: Arc<[PageGeometry]>,
        plan: SavePlan,
        data: &'a str,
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
    pub cacheable: bool,
}

/// 普通打开允许只读降级。写回重开时读取失败必须由事务回滚，不能安装空模型。
pub(super) fn check_annotations(
    page_count: u32,
    source: &[u8],
    index: std::result::Result<Vec<backend_pdfium::pdf_index::PageAnnotations>, String>,
    result: std::result::Result<Readback, String>,
    after_save: bool,
) -> Result<(Readback, CheckedIndex)> {
    match result {
        Ok(readback) => Ok(readback.with_source_index(page_count, index, source)),
        Err(error) if after_save => Err(CoreError::Backend(error)),
        Err(error) => Ok((Readback::default(), Err(format!("注释读取失败：{error}")))),
    }
}

pub(super) fn version_read_only(version: Option<PdfVersion>) -> bool {
    version.is_none_or(PdfVersion::below_annotation_support)
}

impl PreparedDocument {
    pub fn read(
        path: &Path,
        request: LoadRequest<'_>,
        op: &mut Operation,
        control: &backend_pdfium::readback::ScanControl,
        cache: Option<&DocumentCache>,
        pause_for_readback: impl FnOnce(&mut Operation),
    ) -> Result<Self> {
        let check_cancel = || {
            if control.cancelled() {
                Err(CoreError::Cancelled)
            } else {
                Ok(())
            }
        };
        check_cancel()?;
        let password = match &request {
            LoadRequest::Open { password } => *password,
            LoadRequest::AfterSave { .. } => None,
        };
        op.enter(Stage::Source);
        let mut source = match &request {
            LoadRequest::Open { .. } => PdfSource::read(path).map_err(|error| {
                let reason = match error.kind() {
                    std::io::ErrorKind::NotFound => "文件不存在".to_string(),
                    _ if path.is_dir() => "路径指向目录，请选择 PDF 文件".to_string(),
                    _ => error.to_string(),
                };
                CoreError::Io(reason)
            })?,
            LoadRequest::AfterSave { expected, .. } => expected.clone(),
        };
        check_cancel()?;
        op.enter(Stage::Pdfium);
        let loaded = PdfiumBackend::new()
            .load_shared(source.bytes.clone(), password)
            .map_err(|error| match error {
                CoreError::PasswordRequired if password.is_some() => CoreError::IncorrectPassword,
                other => other,
            })?;
        // PDFium 可能“打开成功但页数为 0”（空页树、损坏对象、未启用的过滤器）。
        // 必须在建 DocumentSession / 访问第 1 页之前拒绝，否则会报 page#1/0。
        if loaded.info().page_count == 0 {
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
        // 原生读回绕过 pdfium-render 全局锁。旧会话归还 PDFium 后才可逐页扫描。
        pause_for_readback(op);
        check_cancel()?;
        // 仅普通打开读缓存。命中时先从本次快照构造索引，确定哪些页面仍需原生加载。
        let cache = cache.filter(|_| {
            matches!(request, LoadRequest::Open { password: None }) && !loaded.info().encrypted
        });
        let table = cache.and_then(|cache| {
            op.enter(Stage::CacheRead);
            cache.read(&source, loaded.info().page_count)
        });
        let index_first = table.as_ref().map(|_| {
            op.enter(Stage::Index);
            backend_pdfium::pdf_index::annotation_index_with_version(&source.bytes)
        });
        check_cancel()?;
        op.enter(Stage::ScanWithAnnotations);
        let (scan, skipped) = match (table, &index_first) {
            (Some(table), Some((_, index))) => {
                loaded.scan_with_navigation(control, table.pages, table.nav, index)?
            }
            _ => (loaded.scan_with_control(control)?, 0),
        };
        op.record_scan(scan.combined);
        if cache.is_some() {
            op.record_cache(skipped);
        }

        let opened = scan.opened;
        op.enter(Stage::Session);
        let origins: Vec<Point> = opened
            .document
            .page_geometries()
            .map(|geometries| geometries.iter().map(|page| page.origin).collect())
            .unwrap_or_default();
        let raster = opened.raster.clone();
        let concurrency = opened.capabilities.max_concurrency as usize;
        let render_cache = Arc::new(LruCache::with_default_capacity());
        let scheduler = Arc::new(WorkerScheduler::new(raster, concurrency));

        let session = DocumentSession::new(
            opened,
            render_cache,
            scheduler,
            Box::new(VerticalLayout),
            Box::new(RangeSelection::new()),
        )?;

        check_cancel()?;
        let (version, index) = index_first.unwrap_or_else(|| {
            op.enter(Stage::Index);
            backend_pdfium::pdf_index::annotation_index_with_version(&source.bytes)
        });
        check_cancel()?;
        op.enter(Stage::Sidecar);
        let sidecar = load_notes(path, session.opened(), &source, &request);
        let (base, saved) = match sidecar {
            Ok(notes) => notes,
            Err(error) => (SidecarState::Protected(error), None),
        };
        if let LoadRequest::AfterSave {
            plan,
            data,
            original_pages,
            ..
        } = &request
        {
            if original_pages.len() != session.page_count() as usize {
                return Err(CoreError::CorruptDocument(
                    "保存前后的页数不一致，已中止提交".into(),
                ));
            }
            if original_pages != &session.opened().document.page_geometries()? {
                return Err(CoreError::CorruptDocument(
                    "保存前后的页面尺寸、原点或旋转不一致，已中止提交".into(),
                ));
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

        op.enter(Stage::MatchIndex);
        let (mut readback, ref_pages) = check_annotations(
            session.page_count(),
            &source.bytes,
            index,
            scan.readback,
            matches!(request, LoadRequest::AfterSave { .. }),
        )?;
        source.set_checked_counts(&ref_pages);
        op.enter(Stage::Validate);
        op.counts(session.page_count(), readback.annotations.len());
        let transition = match request {
            LoadRequest::Open { .. } => Transition::Open(saved.map(Box::new)),
            LoadRequest::AfterSave { plan, .. } => Transition::AfterSave(plan),
        };
        let info = session.opened().document.info();
        if info.encrypted {
            source.conflict_message = ENCRYPTED_CONFLICT_MESSAGE;
        }
        if version_read_only(version) || info.has_signatures || info.encrypted {
            // 文档只读时不能触发 /NM 重建。核对原始索引后，重号的后续条目沿用外部
            // 注释的会话 ID 和原件校验，另存副本也不会把它们误认成待删除的旧对象。
            let mut seen = std::collections::HashSet::new();
            for item in &mut readback.annotations {
                if item.id.is_some_and(|id| !seen.insert(id)) {
                    item.id = None;
                }
            }
        }
        annotations::normalize_readback_geometry(&mut readback, &origins);
        check_cancel()?;
        op.enter(Stage::Verify);
        // 打开期间发生变化，或替换后目标与暂存结果不同，都不能接管会话。
        source
            .verify(path)
            .map_err(|_| CoreError::Io("读取期间 PDF 发生变化或无法核验，请重试".into()))?;
        let cacheable = scan.combined
            && !info.encrypted
            && readback.skipped == 0
            && ref_pages
                .as_ref()
                .is_ok_and(|pages| pages.iter().all(|page| page.is_ok()));
        let doc = Self {
            cacheable,
            source,
            path: path.to_owned(),
            session,
            version,
            readback,
            ref_pages,
            base,
            transition,
        };
        if let Some(cache) = cache.filter(|_| cacheable) {
            check_cancel()?;
            op.enter(Stage::CacheWrite);
            let _ = cache.store(&doc, None);
        }
        Ok(doc)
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
