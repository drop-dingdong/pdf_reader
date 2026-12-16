//! `app::canvas::interact`：画布输入、右键、点击/拖动与帧尾浮窗。

use super::super::*;
use super::*;

use crate::app::paint::canvas_to_content;
use eframe::egui;

impl PdfReaderApp {
    /// 滚轮缩放/滚动、拖动当帧生效、墨迹/选字/平移的拖拽起点。
    pub(super) fn handle_canvas_input(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut DocumentSession,
        canvas: egui::Rect,
        response: &egui::Response,
    ) {
        // ---- 滚轮（在面板绘制之后读，且仅当指针在画布上）----
        //
        // 1. **必须等侧栏/工具栏绘制完再读**：egui 的 `ScrollArea` 会消费滚动增量，
        //    消费后 `smooth_scroll_delta` 归零；此前在面板绘制前读取，于是"侧栏滚动时文档也动"。
        // 2. 加指针位置判据，双保险（且行为可预期）。
        // 3. 当帧直接执行，滚轮少延迟一帧。
        let pointer_over_canvas = ui
            .ctx()
            .pointer_hover_pos()
            .is_some_and(|position| canvas.contains(position));
        // 浮窗是画布上的不透明覆盖层：指针在浮窗上时，滚轮/缩放只归浮窗内部
        // （Markdown 的 ScrollArea 会自己消费）。否则文档会跟着一起滚。
        let over_float = self.interaction.pin().is_none()
            && ui.ctx().pointer_hover_pos().is_some_and(|position| {
                self.floats
                    .iter()
                    .any(|window| window.rect.contains(position))
                    || self
                        .hover_tip
                        .as_ref()
                        .and_then(|tip| tip.rect)
                        .is_some_and(|rect| rect.contains(position))
            });
        // 指针在编辑窗口/帮助窗口等 Area 上时，滚轮归该窗口（例如编辑区的
        // ScrollArea），不能先被画布消费。`layer_id_at` 用的是上一帧的图层，
        // 对正在打开的窗口最多晚一帧，可接受。
        let over_window = ui.ctx().pointer_hover_pos().is_some_and(|position| {
            ui.ctx()
                .layer_id_at(position)
                .is_some_and(|layer| layer != egui::LayerId::background())
        });
        // Alt 悬停在墨迹上：抓手光标，提示可以拖动。
        let (alt, ctrl) = ui
            .ctx()
            .input(|input| (input.modifiers.alt, input.modifiers.ctrl));
        if (alt || ctrl || self.interaction.armed().is_some()) && self.interaction.can_move_ink() {
            if let Some(position) = ui.ctx().pointer_hover_pos() {
                if self.canvas_hover_allowed(
                    ui.ctx(),
                    canvas,
                    position,
                    ui.ctx().egui_is_using_pointer(),
                ) {
                    let content = canvas_to_content(canvas, position, session.viewport().scroll);
                    if self.annotation_at(session, content).is_some_and(|id| {
                        self.interaction.armed().is_none_or(|armed| armed == id)
                            && !self.annotation_pdf.external_ids.contains(&id)
                            && self.annotations.get(id).is_some_and(|annotation| {
                                annotation.kind.ink().is_some()
                                    && self.annotation_page_writable(annotation.page)
                            })
                    }) {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
                    }
                }
            }
        }
        if (self.interaction.note() || self.interaction.pin().is_some()) && pointer_over_canvas {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if !self.interaction.capturing()
            && wheel_targets_canvas_with_float(pointer_over_canvas && !over_window, over_float)
        {
            let (scroll_delta, zoom_delta, modifiers) = ui.input(|input| {
                (
                    input.smooth_scroll_delta,
                    input.zoom_delta(),
                    input.modifiers,
                )
            });
            // 注意：**只有真的产生了滚动/缩放命令**才开启静默窗口。
            // 曾经把开窗写在"指针在画布上"的分支里，结果静止悬停时也每帧刷新，
            // 静默窗口永不结束 → 正常悬停也看不到预览。
            let mut view_changed = false;
            // 勾选"横向滚动"：纵向分量改作横向，横向分量丢弃（用户要求）；拖动不受影响
            let scroll_delta = if self.horizontal_scroll {
                egui::vec2(scroll_delta.y, 0.0)
            } else {
                egui::vec2(scroll_delta.x, scroll_delta.y)
            };
            let scroll_before = session.viewport().scroll;
            if let Some(command) = command_for_scroll(
                scroll_delta,
                modifiers.ctrl || modifiers.command,
                session.state().zoom,
            ) {
                session.handle(command, &mut self.events);
                view_changed = true;
                if self.runtime.diag.enabled() {
                    let after = session.viewport().scroll;
                    let viewport = session.viewport().size;
                    self.runtime.diag.line(format!(
                            "[滚动] 滚轮 delta=({:.1},{:.1}) scroll ({:.1},{:.1})→({:.1},{:.1}) 视口={}x{} 横向布局={}",
                            scroll_delta.x, scroll_delta.y, scroll_before.x, scroll_before.y,
                            after.x, after.y, viewport.width, viewport.height,
                            self.horizontal_layout
                        ));
                }
            }
            if let Some(command) = command_for_zoom_delta(zoom_delta, session.state().zoom) {
                session.handle(command, &mut self.events);
                view_changed = true;
            }
            if view_changed {
                // 视图刚被滚动/缩放 → 静默一段时间，期间不显示悬停预览（用户要求）
                self.scroll_quiet_until = Some(self.runtime.clock.now() + HOVER_SCROLL_QUIET);
                ui.ctx().request_repaint();
            }
        }

        self.handle_canvas_drag(ui, session, canvas, response);
    }

    /// 右键：记录指针下的注释，菜单由 `draw_annotation_context_menu` 绘制。
    pub(super) fn handle_secondary_click(
        &mut self,
        ui: &mut egui::Ui,
        session: &DocumentSession,
        ctx: &CanvasPaint,
    ) {
        let canvas = ctx.canvas;
        let scroll = ctx.scroll;
        // 2a'') 右键：记录指针下的注释；菜单由 draw_annotation_context_menu 绘制。
        // 用原始指针事件，不受 popup 捕获影响；在另一条注释上右键可直接切换。
        if !self.interaction.capturing() && ui.input(|i| i.pointer.secondary_clicked()) {
            if let Some(position) = ui.input(|i| i.pointer.interact_pos()) {
                // 右键目标也按归属判定：面板/弹层/拖拽/浮窗覆盖处不把下面的注释当目标。
                let allowed = self.canvas_hover_allowed(
                    ui.ctx(),
                    canvas,
                    position,
                    ui.ctx().egui_is_using_pointer(),
                );
                if allowed {
                    let content = canvas_to_content(canvas, position, scroll);
                    let id = self.annotation_at(session, content);
                    self.context_annotation = id;
                    self.context_menu_pos = id.map(|_| position);
                } else if self.topmost_float_at(position).is_some() {
                    // 指针在浮窗上：清掉画布注释菜单，避免右键浮窗时菜单指向下面的注释。
                    self.context_annotation = None;
                    self.context_menu_pos = None;
                }
            }
        }
    }

    /// 点击/双击：选字、便签选点、Pin、打开注释、跟随链接。
    pub(super) fn handle_canvas_interaction(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut DocumentSession,
        ctx: &CanvasPaint,
        response: &egui::Response,
    ) {
        let canvas = ctx.canvas;
        let scroll = ctx.scroll;
        // 3) 交互
        //
        // 在画布上按下时主动结束文本输入：否则工具栏的搜索框仍持有焦点，
        // `Ctrl+C` 会被它吃掉，用户看到的现象是"选中了却复制不出来"（人工验收反馈）。
        if response.drag_started()
            || response.clicked()
            || response.double_clicked()
            || response.triple_clicked()
        {
            ui.memory_mut(|memory| memory.stop_text_input());
        }

        if self.interaction.capturing() || !response.clicked() {
            return;
        }
        let Some(position) = response.interact_pointer_pos() else {
            return;
        };
        // 自定义预览选点时固定浮窗已隐藏，仍需排除面板和覆盖画布的窗口。
        if !self.canvas_hover_allowed(ui.ctx(), canvas, position, false) {
            return;
        }
        let content = canvas_to_content(canvas, position, scroll);
        if self.interaction.note() || self.interaction.pin().is_some() {
            self.finish_point_selection(session, content);
        } else if response.double_clicked() {
            if let Some(text) = session.text_position_at(content) {
                self.commands.push(ViewerCommand::SetSelectionGranularity(
                    SelectionGranularity::Word,
                ));
                self.commands.push(ViewerCommand::SelectBegin(text));
            }
        } else if let Some(id) = self.annotation_at(session, content) {
            // 标注画在链接框上方，重叠时优先响应标注。
            self.open_annotation_note(id, position);
        } else if !self.follow_link(session, content)
            && self.interaction.selecting(ui.input(|i| i.modifiers.shift))
        {
            if let Some(text) = session.text_position_at(content) {
                self.commands.push(ViewerCommand::SetSelectionGranularity(
                    SelectionGranularity::Char,
                ));
                self.commands.push(ViewerCommand::SelectBegin(text));
            } else {
                self.commands.push(ViewerCommand::SelectClear);
            }
        }
    }

    /// 帧尾：记录画布矩形、悬停预览、浮窗尺寸回写、绘制浮窗/临时预览。
    pub(super) fn finish_canvas_frame(
        &mut self,
        ui: &mut egui::Ui,
        session: &mut DocumentSession,
        ctx: &CanvasPaint,
    ) {
        let canvas = ctx.canvas;
        let scroll = ctx.scroll;
        // 记下画布矩形/图层：侧栏（在该函数之前绘制）需要它来给浮窗定位；
        // 指针归属需要图层来区分画布本层与编辑窗口。
        self.canvas_rect = canvas;
        self.canvas_layer = ui.layer_id();

        // 悬停预览：**先只做检测与状态更新**（含"同一目的地已固定 → 高亮 + 置顶"）
        if !self.interaction.capturing() && self.interaction.pin().is_none() {
            self.update_hover_preview(ui, session, canvas, scroll);
        }

        // 浮窗尺寸变化 → 回写正文尺寸到来源数据（用户要求：改大小即记住正文面积）
        // 先收集，再统一走 apply_edit，保证一次 resize 进入撤销栈。
        let mut preview_resizes: Vec<(PreviewKey, egui::Vec2, egui::Vec2)> = Vec::new();
        let mut dest_resizes: Vec<(PageIndex, usize, egui::Vec2, egui::Vec2)> = Vec::new();
        for window in std::mem::take(&mut self.floats) {
            let body = window.body;
            if let Some((page, index)) = window.origin {
                if let Some(mark) = self
                    .dest_marks
                    .get(page.get() as usize)
                    .and_then(|marks| marks.get(index))
                {
                    if body_size_changed(mark.body_size, body) {
                        dest_resizes.push((page, index, mark.body_size, body));
                    }
                }
            }
            if let Some(index) = window.custom_index() {
                if let Some(preview) = self.custom_previews.get(index) {
                    if body_size_changed(preview.body_size, body) {
                        preview_resizes.push((
                            PreviewKey {
                                page: preview.page,
                                id: preview.id,
                            },
                            preview.body_size,
                            body,
                        ));
                    }
                }
            }
            self.floats.push(window);
        }
        for (key, before, after) in preview_resizes {
            self.apply_preview_resize(key, before, after);
        }
        for (page, index, before, after) in dest_resizes {
            self.apply_dest_resize(page, index, before, after);
        }

        // 固定浮窗：绘制与注册都在此；后加入的在更上层（见 draw_floats）
        if !self.interaction.capturing() && self.interaction.pin().is_none() {
            // 正在显示、但还没拿到预览图的自定义图片 preview：每帧重试一次。
            // 旧实现只在"悬浮/点击侧栏条目"时重试，于是"点了但渲染还没好"的浮窗
            // 会一直空着（D-101 把初次生成改成了"提交渲染 + 等待"，必须有重试入口）。
            self.ensure_pending_custom_snapshots(ui, session);
            self.ensure_pending_dest_snapshots(ui, session);
            self.ensure_markdown_image_owners(ui, session);
            self.draw_floats(ui, canvas);
            // 正文编辑：只检测双击并打开正式编辑窗口（编辑窗口在 draw_edit_dialogs 里）
            self.detect_body_double_click(ui);
            // 临时预览**最后**绘制 → 真正位于最上层（用户要求）
            self.draw_hover_preview(ui, canvas);
            // 侧栏条目悬浮 → 主视图右侧的临时浮窗
            self.draw_sidebar_hover_float(ui, canvas);
            // 公式失败只做短暂状态提示；下一条消息会直接顶替。
            self.take_math_error();
            // Markdown 链接只提示，不打开浏览器（与 PDF URI 的行为一致）。
            self.consume_markdown_links(ui.ctx());
        } else if self.interaction.capturing() {
            self.draw_capture(ui, canvas, session, scroll);
        }
    }
}
