//! 只在候选文档通过全部检查后切换。仅保存 JSON 沿用原会话，不进入这里。
use super::*;
use notes::DocumentNotes;

pub(super) enum Transition {
    Open(Option<Box<persist::Loaded>>),
    AfterSave(SavePlan),
}

impl PdfReaderApp {
    /// 旧会话仍可读取。返回新保存点是否有尚未写入的自定义数据。
    pub(super) fn apply_transition(
        &mut self,
        transition: Transition,
        path: &Path,
        session: &mut DocumentSession,
        base: SidecarState,
    ) -> bool {
        self.clear_session_interactions();
        match transition {
            Transition::Open(saved) => {
                self.leave_document();
                self.restore_reading_position(path, session.page_count());
                self.interaction = InteractionState::default();
                self.zoom_mode = ZoomMode::Custom;
                self.history.clear();
                self.save_flow = SaveFlowState::default();
                self.pending_open = None;
                self.markdown.images.clear();
                self.search_input.clear();
                self.search_open = false;
                self.annotation_search.clear();
                self.collapsed_annotation_pages.clear();
                self.threads = Default::default();

                let notes = DocumentNotes::restore(session, saved.map(|notes| *notes));
                self.navigation = notes.navigation;
                self.outline_rows = notes.outline_rows;
                self.link_marks = notes.link_marks;
                self.dest_marks = notes.dest_marks;
                self.custom_previews = notes.custom_previews;
                self.next_preview_id = notes.next_preview_id;
                self.sidecar_base = base;
                notes.migrated || self.sidecar_base.relinking()
            }
            Transition::AfterSave(plan) => {
                // 原地写回保留正式浮窗。副本沿用预览、引用点和编辑历史，但关闭原件的窗口。
                let copy = matches!(plan, SavePlan::Copy(_));
                if copy {
                    self.leave_document();
                }
                self.interaction.after_save();
                self.keep_reading_position(session);
                let pending = copy && !plan.writes_target_data() && self.has_custom_data();
                if plan.writes_target_data() {
                    self.sidecar_base = base;
                } else if copy {
                    self.sidecar_base = match base {
                        SidecarState::Missing => SidecarState::Missing,
                        _ => SidecarState::Protected("目标已有未合并的数据文件，不能覆盖".into()),
                    };
                }
                // 只写原 PDF 时保留旧 JSON 基线，不能接受外部修改为已合并版本。
                pending
            }
        }
    }

    /// 手动打开（含重开同一路径）或切换副本时，记录原件视图并释放窗口资源。
    fn leave_document(&mut self) {
        self.remember_document_view();
        self.snapshots = SnapshotCache::default();
        self.floats.clear();
        self.next_float_id = 1;
        self.markdown.clear_float_caches();
    }

    /// 清除绑定旧渲染会话的命令、手势和临时提示。正式浮窗由文档切换策略处理。
    fn clear_session_interactions(&mut self) {
        self.commands.clear();
        self.events.clear();
        self.render.reset();
        self.pending_layout = None;
        self.note_dialog = None;
        self.custom_dialog = None;
        self.custom_hover = None;
        self.last_preview_resize = None;
        self.last_dest_resize = None;
        self.hovered_annotation = None;
        self.annotation_focus = None;
        self.context_annotation = None;
        self.context_menu_pos = None;
        self.pending_external_link = None;
        self.click_highlight = None;
        self.highlight_float = None;
        self.hover_tip = None;
        self.scroll_quiet_until = None;
        self.editing_title = None;
        self.editing_body = None;
        self.markdown.reset_hover();
        self.password_for = None;
        self.password_input.clear();
        self.open_path_input.clear();
        self.page_input.clear();
        self.page_edit = None;
        self.zoom_edit = None;
        self.focus_edit = None;
        self.focus_search = false;
        self.search = Default::default();
        self.error = None;
    }
}
