//! `PdfReaderApp` 的状态组：运行时诊断/时钟、保存/关闭流程、Markdown/数学/图片缓存。
//!
//! 这些字段不参与持久化，也不决定文档内容；把它们收在明确的组里，避免继续散落在
//! `PdfReaderApp` 的平面字段中。热点字段（session/floats/annotations 等）仍留在顶层。

use super::*;

/// 运行时诊断/时间状态。
/// 消息侧栏的一条历史。
pub(super) struct MessageLogEntry {
    /// 本地时间 `HH:MM:SS`。
    pub(super) at: String,
    pub(super) text: String,
}

pub(super) struct RuntimeState {
    /// 诊断输出（环境变量 `PDF_READER_DIAGNOSE=1` 开启）。
    pub(super) diag: crate::diag::Diagnostics,
    /// 最近消息（最多 100 条），供消息侧栏回看。
    pub(super) messages: std::collections::VecDeque<MessageLogEntry>,
    /// 上一条已入历史的消息文本，避免同一状态每帧重复。
    pub(super) last_logged_message: String,
    /// 消息侧栏是否展开。
    pub(super) show_messages: bool,
    /// 行为性截止时间用的时钟（真实时间；回放器注入可推进的时钟）。
    pub(super) clock: crate::clock::Clock,
    /// 进程/回放启动时刻；时序诊断相对于它。
    pub(super) started_at: std::time::Instant,
    /// 上次诊断输出的时间（限流到每秒一次）。
    pub(super) last_report: std::time::Instant,
    /// 本帧累计的像素转换/上传耗时。
    pub(super) last_convert_ms: f64,
    /// 本帧累计的纹理上传耗时。
    pub(super) last_upload_ms: f64,
    /// 缩放/旋转后的静默截止时间：此前不提交新渲染。
    pub(super) preview_until: Option<std::time::Instant>,
    /// 上一帧观察到的缩放。
    pub(super) last_zoom: f32,
    /// 上一帧观察到的旋转。
    pub(super) last_rotation: Rotation,
    /// 本次拖动开始时刻（拖动结束清空）。
    pub(super) drag_started_at: Option<std::time::Instant>,
    /// 上一次“拖动位移生效”的诊断时刻。
    pub(super) last_pan_at: Option<std::time::Instant>,
    /// 上一次记录的可见页集。
    pub(super) last_visible: Vec<PageIndex>,
}

/// 与当前文档快照绑定。整笔仅允许平移，用首点记录位置基准，无须复制整条笔迹。
#[derive(Clone, Copy, PartialEq)]
pub(super) struct SavedStyle {
    pub(super) color: [u8; 3],
    pub(super) opacity: f32,
    pub(super) width: Option<f32>,
    pub(super) ink_anchor: Option<Point>,
}
impl SavedStyle {
    pub(super) fn of(a: &pdfcore::annotation::Annotation) -> Self {
        Self {
            color: a.color,
            opacity: a.opacity,
            width: a.kind.ink().map(|(_, width)| width),
            ink_anchor: a.kind.ink().and_then(|(points, _)| points.first().copied()),
        }
    }
}

#[derive(Clone)]
pub(super) struct RemovedOriginal {
    pub(super) style: Option<SavedStyle>,
    pub(super) entry: backend_pdfium::pdf_patch::RemovedAnnotation,
    pub(super) body: Option<String>,
    pub(super) external: bool,
    pub(super) rich_text: bool,
    pub(super) rich_preview: Option<RichPreview>,
}

impl RuntimeState {
    /// 用注入的时钟/诊断构造；启动时刻与上次报告时刻都取注入时钟的当前值。
    pub(super) fn new(clock: crate::clock::Clock, diag: crate::diag::Diagnostics) -> Self {
        let boot = clock.now();
        Self {
            diag,
            messages: std::collections::VecDeque::new(),
            last_logged_message: String::new(),
            show_messages: false,
            clock,
            started_at: boot,
            last_report: boot,
            last_convert_ms: 0.0,
            last_upload_ms: 0.0,
            preview_until: None,
            last_zoom: 1.0,
            last_rotation: Rotation::None,
            drag_started_at: None,
            last_pan_at: None,
            last_visible: Vec::new(),
        }
    }
}

/// 保存/关闭流程的对话框与一次性状态。
///
/// 这些字段都只在“用户发起保存/整理/关闭”到“动作完成或取消”之间有意义；
/// 按组放在这里，避免和文档内容/浮窗状态混在一起。
#[derive(Default)]
pub(super) struct SaveFlowState {
    /// 另存为对话框中的目标路径；`None` = 未打开。
    pub(super) save_as: Option<String>,
    /// 另存为对话框的错误提示。
    pub(super) save_as_error: Option<String>,
    pub(super) copy_options: CopyOptions,
    /// 整理副本对话框里的目标路径；`None` = 未打开。
    pub(super) compact_dialog: Option<String>,
    /// 整理副本的错误提示。
    pub(super) compact_error: Option<String>,
    /// 每次手动打开文档重新确认，只有写入成功才在本次会话内生效。
    pub(super) plaintext_acknowledged: bool,
    /// 确认框内的临时选择，取消或写入失败不更改全局偏好。
    pub(super) remember_plaintext: bool,
    /// 是否正在等原地保存确认。
    pub(super) pending_in_place: bool,
    /// 保存确认框里的错误。
    pub(super) in_place_error: Option<String>,
    /// 关闭/切换文件前的未保存提示。
    pub(super) pending_action: Option<PendingAction>,
    /// 处理输入草稿时挂起的关闭或切换动作。
    pub(super) pending_edit_action: Option<EditDiscardAction>,
    /// 提示里的错误（保存失败/冲突等）。
    pub(super) pending_action_error: Option<String>,
    /// 用户已经决定关闭：下一次 close_requested 不再拦截。
    pub(super) closing_after_decision: bool,
    /// Ctrl+S 在 egui 帧内无法安全借 session；延后到 session 放回后执行。
    pub(super) pending_save: bool,
}

/// Markdown / 数学 / 内部图片的会话内缓存。
///
/// 这些数据都能从正文/图片记录重建，不持久化；放在一组是为了让“按需重建”
/// 的生命周期清晰，并避免和文档/浮窗字段混在一起。
pub(super) struct MarkdownState {
    /// hover Markdown 专用的解析/标题缓存。
    pub(super) hover_cache: egui_commonmark::CommonMarkCache,
    /// 当前 hover Markdown 对应的 preview 键；变化时清缓存。
    pub(super) hover_key: Option<PreviewKey>,
    /// 每个浮窗独立的 `egui_commonmark` 排版/图片缓存。
    pub(super) caches: std::collections::HashMap<u64, egui_commonmark::CommonMarkCache>,
    /// 每个 Markdown 浮窗上一帧的滚动偏移/内容尺寸。
    pub(super) viewports: std::collections::HashMap<u64, (egui::Vec2, egui::Vec2)>,
    /// 每个浮窗的 Markdown 预处理缓存（按源文本哈希失效）。
    pub(super) prepared: std::collections::HashMap<u64, PreparedMarkdown>,
    /// 本帧是否有 Markdown 浮窗渲染过；用于把外部链接改成状态栏提示。
    pub(super) rendered: bool,
    /// LaTeX 公式的 PNG 纹理缓存与内嵌字体（全局共用）。
    pub(super) math_cache: std::rc::Rc<std::cell::RefCell<crate::math::MathCache>>,
    /// 保存正文后，下一帧把公式错误合并到“已更新内容”提示里。
    pub(super) math_recheck_pending: bool,
    /// Markdown 内部图片的 PNG 字节缓存。
    pub(super) images: crate::image_store::ImageStore,
}

impl Default for MarkdownState {
    fn default() -> Self {
        Self {
            hover_cache: egui_commonmark::CommonMarkCache::default(),
            hover_key: None,
            caches: std::collections::HashMap::new(),
            viewports: std::collections::HashMap::new(),
            prepared: std::collections::HashMap::new(),
            rendered: false,
            math_cache: std::rc::Rc::new(std::cell::RefCell::new(crate::math::MathCache::new())),
            math_recheck_pending: false,
            images: crate::image_store::ImageStore::default(),
        }
    }
}

/// 注释与 PDF 对象号之间的会话内簿记。
///
/// 这组字段只在“打开/读回 → 编辑 → 写回/重开”之间有意义；集中后，
/// `merge_readback`、`pdf_ref_changes` 和重开逻辑的输入边界更清楚。
#[derive(Default)]
pub(super) struct AnnotationPdfState {
    /// 绘制菜单时文档会话临时借出，回复入口也必须遵守加密限制。
    pub(super) encrypted: bool,
    /// 与写回子进程共用 PDFium 的签名计数判据。
    pub(super) has_signatures: bool,
    /// 本会话里“来自 PDF、但不属于 overlay”的注释 id。
    pub(super) external_ids: std::collections::HashSet<AnnotationId>,
    /// 按会话 ID 绑定单条原件的限制，删除后从 RemovedAnnotation 恢复。
    pub(super) protections:
        std::collections::HashMap<AnnotationId, backend_pdfium::pdf_index::AnnotationProtection>,
    /// 带弹窗或回复关系的自有对象。当前会话内保留身份，供撤销恢复关联。
    pub(super) linked_ids: std::collections::HashSet<AnnotationId>,
    /// 修改正文会替换富文本副本，编辑时提前提示。
    pub(super) rich_text: std::collections::HashSet<AnnotationId>,
    /// 仅缓存没有可用普通正文的富文本预览，随文档切换清理。
    pub(super) rich_previews: std::collections::HashMap<AnnotationId, RichPreview>,
    /// 打开时 PDF 里所有支持注释的对象号（用于计算待删除集合）。
    pub(super) opened_pdf_refs: std::collections::BTreeSet<pdfcore::annotation::PdfObjectRef>,
    /// 仅记录外观核验通过且身份唯一的自有注释。
    pub(super) styles: std::collections::HashMap<AnnotationId, SavedStyle>,
    /// 打开时每个对象号的正文（用于外部注释正文差分）。
    pub(super) opened_pdf_bodies:
        std::collections::HashMap<pdfcore::annotation::PdfObjectRef, Option<String>>,
    /// 打开时对象号 → 会话 id（撤销/重做后快照可能暂时没有 pdf_ref）。
    pub(super) opened_id_by_ref:
        std::collections::HashMap<pdfcore::annotation::PdfObjectRef, AnnotationId>,
    /// 内联注释：id → (页号, 该页可见支持注释中的位置)。
    pub(super) inline_refs: std::collections::HashMap<AnnotationId, (PageIndex, usize)>,
    /// 打开时内联注释的正文，用于判断是否需要页级正文 patch。
    pub(super) opened_inline_bodies: std::collections::HashMap<(PageIndex, usize), Option<String>>,
    /// 按页内可见位置记录原件。外部注释、内联字典、多段墨迹均需原样恢复。
    pub(super) originals: std::collections::BTreeMap<(u32, usize), AnnotationId>,
    /// 已在增量保存中移除、仍可通过历史恢复的原件。
    pub(super) removed: std::collections::HashMap<AnnotationId, RemovedOriginal>,
    /// 读回发现重复 `/NM`，需要在下次保存时重建对象并重写标记。
    pub(super) repair_needed: bool,
    /// 打开的 PDF 有效版本（文件头 + Catalog `/Version`）。
    pub(super) version: Option<backend_pdfium::pdf_index::PdfVersion>,
    /// 版本低于 1.5 或无法确认：保留打开/阅读，但不启用注释编辑。
    pub(super) annotations_disabled: bool,
    /// `pdf_index` 无法把读回结果与对象 ref 对上：保留显示，但禁止 PDF 写回。
    pub(super) index_error: Option<String>,
    /// 每页注释索引是否完整；false = 该页旧注释只读、禁止在该页新建/改注释。
    pub(super) page_index: std::collections::BTreeMap<u32, bool>,
}

impl RuntimeState {
    /// 保留应用时钟与诊断记录，清理上一会话的渲染计时和可见页。
    pub(super) fn reset_for_session(&mut self, session: &DocumentSession) {
        self.last_convert_ms = 0.0;
        self.last_upload_ms = 0.0;
        self.preview_until = None;
        self.last_zoom = session.state().zoom;
        self.last_rotation = session.state().user_rotation;
        self.drag_started_at = None;
        self.last_pan_at = None;
        self.last_visible.clear();
    }
}

impl MarkdownState {
    pub(super) fn forget_float(&mut self, id: u64) {
        self.caches.remove(&id);
        self.viewports.remove(&id);
        self.prepared.remove(&id);
    }

    pub(super) fn reset_hover(&mut self) {
        self.hover_cache = Default::default();
        self.hover_key = None;
    }

    pub(super) fn clear_float_caches(&mut self) {
        self.caches.clear();
        self.viewports.clear();
        self.prepared.clear();
        self.rendered = false;
        self.math_cache.borrow_mut().clear();
        self.math_recheck_pending = false;
    }
}

impl AnnotationPdfState {
    pub(super) fn copy_restriction(&self) -> Option<&'static str> {
        self.encrypted.then_some("加密文档不能另存 PDF 副本")
    }

    /// 注释权限独立于数据文件，签名文档仍可逐字节复制。
    pub(super) fn write_restriction(&self) -> Option<&'static str> {
        if self.encrypted {
            Some("加密文档的 PDF 注释只读")
        } else {
            self.has_signatures
                .then_some("文档包含数字签名，全部注释只读")
        }
    }

    pub(super) fn version_warning(&self) -> String {
        match self.version {
            Some(v) => format!("PDF {} 低于 1.5，注释只读，文档仍可阅读", v.label()),
            None => "无法确认 PDF 版本，注释只读，文档仍可阅读".into(),
        }
    }
}
