//! 阅读工具、临时模式和一次拖动的生命周期。工具栏、回放、快捷键共用同一组转换。

use super::*;

#[derive(Default)]
enum Mode {
    #[default]
    Read,
    Markup(MarkupTool),
    Ink,
    Note,
    Pin(CustomKind),
    Armed(AnnotationId),
    Capture(CaptureState),
}

/// 从按下到松开只认一种手势。临时几何不进入注释集合或保存快照。
pub(super) enum Drag {
    Pan,
    Select(Option<MarkupTool>),
    Ink(InkStroke),
    MoveInk(InkMove),
}

pub(super) struct InkMove {
    pub id: AnnotationId,
    pub page: PageIndex,
    pub start: Point,
    pub delta: Vec2,
}

impl InkMove {
    pub(super) fn translate(&self, points: &[Point]) -> Vec<Point> {
        points
            .iter()
            .map(|p| Point::new(p.x + self.delta.x, p.y + self.delta.y))
            .collect()
    }
}

#[derive(Default)]
pub(super) struct InteractionState {
    /// 仅由显式选择平移/选字、进入自定义取点更新。注释间切换不改写它。
    reading: Tool,
    mode: Mode,
    pub drag: Option<Drag>,
}

impl InteractionState {
    fn enter(&mut self, mode: Mode) {
        self.drag = None;
        self.mode = mode;
    }

    pub(super) fn resume_reading(&mut self) {
        self.enter(Mode::Read);
    }

    pub(super) fn cancel_drag_and_disarm(&mut self) {
        self.drag = None;
        self.disarm();
    }

    pub(super) fn after_save(&mut self) {
        self.drag = None;
        if !matches!(self.mode, Mode::Ink | Mode::Markup(_)) {
            self.resume_reading();
        }
    }

    #[cfg(test)]
    pub(super) fn previous_tool(&self) -> Option<Tool> {
        (!matches!(self.mode, Mode::Read)).then_some(self.reading)
    }

    pub(super) fn tool(&self) -> Tool {
        match self.mode {
            Mode::Markup(_) => Tool::Select,
            Mode::Ink => Tool::Ink,
            _ => self.reading,
        }
    }

    pub(super) fn markup(&self) -> Option<MarkupTool> {
        match self.mode {
            Mode::Markup(tool) => Some(tool),
            _ => None,
        }
    }

    pub(super) fn selecting(&self, shift: bool) -> bool {
        match self.mode {
            Mode::Markup(_) => true,
            Mode::Read | Mode::Armed(_) => (self.reading == Tool::Select) != shift,
            _ => false,
        }
    }

    pub(super) fn note(&self) -> bool {
        matches!(self.mode, Mode::Note)
    }

    pub(super) fn pin(&self) -> Option<CustomKind> {
        match self.mode {
            Mode::Pin(kind) => Some(kind),
            _ => None,
        }
    }

    pub(super) fn capturing(&self) -> bool {
        matches!(self.mode, Mode::Capture(_))
    }

    pub(super) fn capture_mut(&mut self) -> Option<&mut CaptureState> {
        match &mut self.mode {
            Mode::Capture(state) => Some(state),
            _ => None,
        }
    }

    pub(super) fn can_move_ink(&self) -> bool {
        matches!(self.mode, Mode::Read | Mode::Armed(_))
    }

    pub(super) fn armed(&self) -> Option<AnnotationId> {
        match self.mode {
            Mode::Armed(id) => Some(id),
            _ => None,
        }
    }

    pub(super) fn disarm(&mut self) -> Option<AnnotationId> {
        let id = self.armed()?;
        self.resume_reading();
        Some(id)
    }

    pub(super) fn drawing(&self) -> bool {
        matches!(self.drag, Some(Drag::Ink(_)))
    }

    fn cancel_edit_drag(&mut self) -> Option<&'static str> {
        let message = match self.drag {
            Some(Drag::Ink(_)) => "已取消这一笔",
            Some(Drag::MoveInk(_)) => "已取消移动",
            _ => return None,
        };
        self.drag = None;
        Some(message)
    }

    /// 一次 Esc 只处理一层。截图的 Enter/Esc 由截图区域接收。
    pub(super) fn escape(&mut self) -> Option<&'static str> {
        if let Some(message) = self.cancel_edit_drag() {
            return Some(message);
        }
        let message = match self.mode {
            Mode::Read | Mode::Capture(_) => return None,
            Mode::Markup(_) => "已退出标记模式",
            Mode::Ink => "已退出墨迹模式",
            Mode::Note => "已取消便签",
            Mode::Pin(_) => "已退出自定义preview",
            Mode::Armed(_) => "已取消移动",
        };
        self.resume_reading();
        Some(message)
    }
}

impl PdfReaderApp {
    pub(super) fn switch_tool(&mut self, tool: Tool) {
        if tool == Tool::Ink {
            self.enter_ink_mode();
            return;
        }
        if self.interaction.drawing() {
            self.message = "已切换工具，未完成的一笔已丢弃".into();
        }
        self.interaction.reading = tool;
        if self.interaction.pin().is_none()
            || crate::view::pin_exits_on_mode_change(tool == Tool::Select, false)
        {
            self.interaction.resume_reading();
        }
    }

    fn begin_annotation_mode(&mut self, mode: Mode, message: impl Into<String>) {
        if let Some(reason) = self.annotation_pdf.write_restriction() {
            self.message = reason.into();
            return;
        }
        self.interaction.enter(mode);
        self.message = message.into();
    }

    pub(super) fn toggle_markup_tool(&mut self, tool: MarkupTool) {
        if self.interaction.markup() == Some(tool) {
            self.interaction.resume_reading();
            self.message = "已退出标记模式".into();
        } else {
            self.begin_annotation_mode(
                Mode::Markup(tool),
                format!("{}模式：拖选文字即可添加，Esc 退出", tool.label()),
            );
        }
    }

    pub(super) fn enter_ink_mode(&mut self) {
        if self.interaction.tool() != Tool::Ink {
            self.begin_annotation_mode(Mode::Ink, "墨迹模式：拖动绘制，Esc 退出");
        }
    }

    pub(super) fn enter_note_mode(&mut self) {
        self.begin_annotation_mode(Mode::Note, "便签：点击页面位置，然后输入正文（Esc 取消）");
    }

    pub(super) fn enter_pin(&mut self, kind: CustomKind) {
        if !self.require_data_write() {
            return;
        }
        self.interaction.reading = Tool::Pan;
        self.interaction.enter(Mode::Pin(kind));
        self.message = "当前自定义preview：点击页面确定位置（Esc 取消）".into();
    }

    pub(super) fn arm_ink_move(&mut self, id: AnnotationId) {
        self.interaction.enter(Mode::Armed(id));
        self.message = "已选中墨迹：拖动它即可移动（Esc 取消）".into();
    }

    pub(super) fn enter_capture(&mut self, state: CaptureState) {
        if state.target != CaptureTarget::Plain && !self.require_data_write() {
            return;
        }
        self.context_menu_pos = None;
        self.context_annotation = None;
        self.interaction.enter(Mode::Capture(state));
    }
}
