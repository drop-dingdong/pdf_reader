//! 画布拖动在绘制前处理一次。起点用按下位置，松手才提交编辑。
use super::*;
use egui::PointerButton;
use pdfcore::annotation::AnnotationKind;

impl PdfReaderApp {
    pub(super) fn handle_canvas_drag(
        &mut self,
        ui: &egui::Ui,
        session: &mut DocumentSession,
        canvas: egui::Rect,
        response: &egui::Response,
    ) {
        let primary = PointerButton::Primary;
        if !ui.input(|i| i.focused) {
            self.interaction.drag = None;
            return;
        }
        let scroll = session.viewport().scroll;
        if self.runtime.diag.enabled()
            && (response.dragged() || response.drag_stopped() || response.clicked())
        {
            self.runtime.diag.line(format!(
                "[拖动] started={} dragged={} stopped={} clicked={} 工具={:?} 指针={:?} delta={:?} 当前scroll=({:.1},{:.1})",
                response.drag_started(), response.dragged(), response.drag_stopped(), response.clicked(),
                self.interaction.tool(), response.interact_pointer_pos(), response.drag_delta(), scroll.x, scroll.y
            ));
        }
        if response.drag_started_by(primary) {
            let (origin, modifiers) = ui.input(|i| (i.pointer.press_origin(), i.modifiers));
            let Some(origin) = origin else { return };
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                return;
            }
            let content = canvas_to_content(canvas, origin, scroll);
            self.interaction.drag = self.begin_drag(session, content, modifiers);
            if self.runtime.diag.enabled() {
                self.runtime.diag.line(format!(
                    "[时序] 拖动开始 t={:.6}s",
                    self.runtime.started_at.elapsed().as_secs_f64()
                ));
            }
            self.runtime.drag_started_at = Some(self.runtime.clock.now());
            self.runtime.last_pan_at = None;
        }
        let releasing = response.drag_stopped_by(primary);
        if !response.dragged_by(primary) && !releasing {
            // 丢失指针捕获时不能留下阻塞纹理上传的手势，也不能当成松手提交。
            self.interaction.drag = None;
            return;
        }
        let Some(drag) = &mut self.interaction.drag else {
            return;
        };
        ui.ctx().request_repaint();
        if let Some(position) = response.interact_pointer_pos() {
            let content = canvas_to_content(canvas, position, scroll);
            match drag {
                Drag::Pan => self.pan_canvas(session, response.drag_delta()),
                Drag::Select(_) => {
                    if let Some(text) = session.text_position_at(content) {
                        session.handle(ViewerCommand::SelectExtend(text), &mut self.events);
                    }
                }
                Drag::Ink(stroke) => {
                    if let Some(placement) = session.placement(stroke.page()) {
                        stroke.push(placement.content_to_page(content));
                    }
                }
                Drag::MoveInk(moving) => {
                    if let Some(placement) = session.placement(moving.page) {
                        let current = placement.content_to_page(content);
                        moving.delta =
                            Vec2::new(current.x - moving.start.x, current.y - moving.start.y);
                    }
                }
            }
        }
        if releasing {
            self.finish_drag(session);
        }
    }

    fn begin_drag(
        &mut self,
        session: &mut DocumentSession,
        content: Point,
        modifiers: egui::Modifiers,
    ) -> Option<Drag> {
        if self.interaction.capturing() || self.interaction.note() {
            return None;
        }
        if self.interaction.tool() == Tool::Ink {
            let Some((page, point)) = self.page_at_content(session, content) else {
                self.message = "请在页面上开始画墨迹".into();
                return None;
            };
            self.message = "正在画墨迹（Esc 取消）".into();
            return Some(Drag::Ink(InkStroke::start(page, self.ink_width, point)));
        }
        let armed = self.interaction.disarm();
        if self.interaction.can_move_ink() && (modifiers.alt || modifiers.ctrl || armed.is_some()) {
            if let Some(id) = self
                .annotation_at(session, content)
                .filter(|id| armed.is_none_or(|required| *id == required))
            {
                let annotation = self.annotations.get(id)?;
                if annotation.kind.ink().is_some() {
                    let page = annotation.page;
                    if self.annotation_pdf.external_ids.contains(&id) {
                        self.message = "外部注释暂不支持移动".into();
                        return None;
                    }
                    if self.annotation_pdf.annotations_disabled
                        || !self.annotation_page_writable(page)
                    {
                        self.message = "该页只读，不能移动墨迹".into();
                        return None;
                    }
                    let start = session.placement(page)?.content_to_page(content);
                    self.message = "移动墨迹：松手提交，Esc 取消".into();
                    return Some(Drag::MoveInk(InkMove {
                        id,
                        page,
                        start,
                        delta: Vec2::ZERO,
                    }));
                }
            }
        }
        if self.interaction.selecting(modifiers.shift) {
            // 从空白处起拖，不得延长旧选区或对它施加标记。
            let text = session.text_position_at(content)?;
            session.handle(
                ViewerCommand::SetSelectionGranularity(SelectionGranularity::Char),
                &mut self.events,
            );
            session.handle(ViewerCommand::SelectBegin(text), &mut self.events);
            return Some(Drag::Select(self.interaction.markup()));
        }
        Some(Drag::Pan)
    }

    fn finish_drag(&mut self, session: &mut DocumentSession) {
        if self.runtime.diag.enabled() {
            if let Some(start) = self.runtime.drag_started_at {
                self.runtime.diag.line(format!(
                    "[时序] 拖动结束 t={:.6}s 全程={:.1}ms",
                    self.runtime.started_at.elapsed().as_secs_f64(),
                    self.runtime
                        .clock
                        .now()
                        .saturating_duration_since(start)
                        .as_secs_f64()
                        * 1000.0
                ));
            }
        }
        self.runtime.drag_started_at = None;
        self.runtime.last_pan_at = None;
        match self.interaction.drag.take() {
            Some(Drag::Select(Some(tool))) => {
                self.annotate_selection(session, tool);
            }
            Some(Drag::Ink(stroke)) => match stroke.finish() {
                Some((page, points, width)) => {
                    self.annotate_ink(page, &points, width);
                }
                None => self.message = "这一笔太短：至少需要两个点".into(),
            },
            Some(Drag::MoveInk(moving)) => self.commit_ink_move(moving),
            _ => {}
        }
    }

    fn commit_ink_move(&mut self, moving: InkMove) {
        let Some(before) = self.annotations.get(moving.id).cloned() else {
            return;
        };
        let Some((points, width)) = before.kind.ink() else {
            return;
        };
        let points = moving.translate(points);
        let mut after = before.clone();
        after.kind = AnnotationKind::Ink { points, width };
        if after.kind == before.kind {
            self.message = "墨迹位置未变".into();
            return;
        }
        after.pdf_ref = None;
        after.modified = Some(unix_now());
        self.apply_edit(AppEdit::MoveAnnotation { before, after }, true);
        self.message = "已移动墨迹（Ctrl+Z 可回原位）".into();
    }

    fn pan_canvas(&mut self, session: &mut DocumentSession, delta: egui::Vec2) {
        let before = session.viewport().scroll;
        session.handle(
            ViewerCommand::ScrollBy(Vec2::new(-delta.x, -delta.y)),
            &mut self.events,
        );
        let after = session.viewport().scroll;
        // 拖动也是"视图在动" → 同样静默，避免预览在拖动中闪现
        self.scroll_quiet_until = Some(self.runtime.clock.now() + HOVER_SCROLL_QUIET);
        if self.runtime.diag.enabled() && after != before {
            let now = self.runtime.clock.now();
            let since_start = self
                .runtime
                .drag_started_at
                .map(|start| now.duration_since(start).as_secs_f64() * 1000.0)
                .unwrap_or(0.0);
            let since_last = self
                .runtime
                .last_pan_at
                .map(|last| now.duration_since(last).as_secs_f64() * 1000.0)
                .unwrap_or(f64::NAN);
            self.runtime.diag.line(format!(
                "[时序] 拖动位移生效 t={:.6}s Δ起={:.1}ms Δ上次={:.1}ms scroll=({:.1},{:.1})",
                self.runtime.started_at.elapsed().as_secs_f64(),
                since_start,
                since_last,
                after.x,
                after.y
            ));
            self.runtime.last_pan_at = Some(now);
            // "因为拖动而重新决定显示内容"= 可见页集合发生变化（要换/补位图）
            let mut visible = Vec::new();
            session.visible_pages(&mut visible);
            if visible != self.runtime.last_visible {
                self.runtime.diag.line(format!(
                    "[时序] 可见页集变化 t={:.6}s Δ起={:.1}ms 可见页={:?}",
                    self.runtime.started_at.elapsed().as_secs_f64(),
                    since_start,
                    visible
                        .iter()
                        .map(|page| page.display_number())
                        .collect::<Vec<_>>()
                ));
                self.runtime.last_visible = visible;
            }
        }
    }
}
