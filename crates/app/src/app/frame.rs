//! 帧调度、快捷键归属和会话命令分发。

use super::*;

use crate::view::command_for_key;
use eframe::egui;
use egui::{Key, Modifiers};

impl PdfReaderApp {
    /// egui 的模态层在帧末更新，直接检查本帧刚打开的对话框以覆盖第一帧。
    pub(super) fn dialog_owns_keyboard(&self, ctx: &egui::Context) -> bool {
        self.editing_body.is_some() || self.modal_owns_keyboard(ctx)
    }

    pub(super) fn modal_owns_keyboard(&self, ctx: &egui::Context) -> bool {
        self.editing_title.is_some()
            || self.note_dialog.is_some()
            || self.custom_dialog.is_some()
            || self.password_for.is_some()
            || self.pending_external_link.is_some()
            || self.save_flow.pending_action.is_some()
            || self.save_flow.pending_edit_action.is_some()
            || self.save_flow.pending_in_place
            || self.save_flow.save_as.is_some()
            || self.save_flow.compact_dialog.is_some()
            || ctx.memory(|m| m.top_modal_layer().is_some())
            || ctx.any_popup_open()
    }

    /// 采集输入 → 命令。
    fn collect_commands(
        &mut self,
        ctx: &egui::Context,
        session: &DocumentSession,
    ) -> canvas::CanvasShortcuts {
        let mut shortcuts = canvas::CanvasShortcuts::default();
        // 保存是全局动作：不能被“输入框有焦点”或截图模式吞掉。
        // 正文编辑有未提交草稿时先提示，避免 Ctrl+S 保存了旧内容却让用户以为草稿已落盘。
        let save_shortcut = ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key {
                        key: Key::S,
                        pressed: true,
                        modifiers,
                        ..
                    } if modifiers.ctrl || modifiers.command
                )
            })
        });
        if save_shortcut {
            if self.note_dialog.is_some() || self.custom_dialog.is_some() {
                // 重开 PDF 会释放会话里的输入框，草稿必须先由当前对话框提交。
                self.message = "请先完成或取消当前输入，再保存文档".into();
            } else if self.editing_body.is_some() {
                self.message = "正文编辑器有未保存草稿：请用 Ctrl+Enter 保存正文".to_string();
            } else if self.dialog_owns_keyboard(ctx) {
                self.message = "请先完成当前对话框操作，再保存文档".into();
            } else {
                // 本函数持有的是 `session` 的借用，而 `save_all` 需要 `self.session`
                // （此刻字段是 None）；延后到本帧末尾 session 放回后再写。
                self.save_flow.pending_save = true;
            }
            return shortcuts;
        }
        // 正文编辑和截图各自在窗口中处理 Esc/Enter，不能再退出下层工具。
        if self.interaction.capturing() || self.dialog_owns_keyboard(ctx) {
            return shortcuts;
        }
        let focused = ctx.memory(|memory| memory.focused());
        let search = egui::Id::unique("document-search");
        if focused.is_some_and(|id| id != search) {
            return shortcuts;
        }
        if ctx.input(|i| i.modifiers.command && i.key_pressed(Key::F)) {
            self.search_open = !self.search_open;
            self.focus_search = self.search_open;
            if !self.search_open {
                ctx.memory_mut(|m| m.surrender_focus(search));
            }
            return shortcuts;
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            if self.context_menu_pos.take().is_some() {
                self.context_annotation = None;
            } else if self.search_open && self.interaction.drag.is_none() {
                self.search_open = false;
                self.focus_search = false;
                ctx.memory_mut(|m| m.surrender_focus(search));
            } else if let Some(message) = self.interaction.escape() {
                self.message = message.into();
            } else {
                self.interaction.drag = None;
                self.commands.push(ViewerCommand::SelectClear);
            }
            return shortcuts;
        }
        if focused.is_some() {
            return shortcuts;
        }
        let page_count = session.page_count();

        // 键盘
        let pressed: Vec<(Key, Modifiers)> = ctx.input(|input| {
            input
                .events
                .iter()
                .filter_map(|event| match event {
                    egui::Event::Key {
                        key,
                        pressed: true,
                        modifiers,
                        ..
                    } => Some((*key, *modifiers)),
                    _ => None,
                })
                .collect()
        });
        // 复制：egui 把 Ctrl/Cmd+C 翻译成 `Event::Copy`（**不是** Key 事件），
        // 因此必须单独识别它 —— 这就是第二轮验收里"复制按钮可用但 Ctrl+C 无反应"的原因。
        let copy_event = ctx.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::Copy))
        });
        if copy_event {
            self.commands.push(ViewerCommand::CopySelection);
        }
        for (key, modifiers) in pressed {
            // 已经由 Event::Copy 处理过时不重复处理（避免复制两次）
            if copy_event && key == Key::C {
                continue;
            }
            let command_modifier = modifiers.ctrl || modifiers.command;
            if key == Key::Z && command_modifier {
                if modifiers.shift {
                    self.redo_edit();
                } else {
                    self.undo_edit();
                }
                continue;
            }
            if key == Key::Delete || key == Key::Backspace {
                // 本帧的指针归属要等画布完成命中检测后才能确定。
                shortcuts.delete = self.interaction.drag.is_none();
                continue;
            }
            if key == Key::H && !modifiers.any() {
                shortcuts.highlight = self.interaction.drag.is_none();
                continue;
            }
            if let Some(command) = command_for_key(key, modifiers, page_count) {
                self.commands.push(command);
            }
        }

        shortcuts
    }

    /// 处理"把文件拖进窗口"。
    ///
    /// **必须在没有文档时也执行**：v1 把它放在"已有会话"的分支里，
    /// 导致启动后（空状态）拖入 PDF 毫无反应 —— 人工验收反馈的缺陷之一。
    pub(super) fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let (hovered, dropped) = ctx.input(|input| {
            (
                input
                    .raw
                    .hovered_files
                    .iter()
                    .map(|file| (file.path.clone(), file.mime.clone()))
                    .collect::<Vec<_>>(),
                input
                    .raw
                    .dropped_files
                    .iter()
                    .map(|file| file.path().to_path_buf())
                    .collect::<Vec<_>>(),
            )
        });
        if !hovered.is_empty() && !self.drag_hover_logged {
            eprintln!("[drag] hovered files: {hovered:?}");
            self.drag_hover_logged = true;
        } else if hovered.is_empty() {
            self.drag_hover_logged = false;
        }
        if !dropped.is_empty() {
            eprintln!("[drag] dropped files: {dropped:?}");
        }
        if let Some(path) = dropped.into_iter().next() {
            self.request_open(path);
        }
    }

    /// 把命令交给会话，并把事件翻译成界面动作。
    pub(super) fn apply_and_pump(&mut self, ctx: &egui::Context, session: &mut DocumentSession) {
        for command in std::mem::take(&mut self.commands) {
            session.handle(command, &mut self.events);
        }
        session.pump(&mut self.events);

        for event in std::mem::take(&mut self.events) {
            match event {
                SessionEvent::CopyToClipboard(text) => {
                    ctx.copy_text(text.clone());
                    self.message = format!("已复制 {} 个字符", text.chars().count());
                }
                SessionEvent::PageRenderFailed { page, error } => {
                    // 切布局/跳页会取消在途渲染；"任务已取消"不是失败，别弹给用户。
                    if !error.is_cancelled() {
                        self.error =
                            Some(format!("第 {} 页渲染失败：{error}", page.display_number()));
                    }
                }
                SessionEvent::Error(error) => self.error = Some(error.to_string()),
                SessionEvent::CurrentPageChanged(page) => {
                    // 页码输入框跟随真实当前页，避免显示过期数字
                    self.page_input = page.display_number().to_string();
                }
                _ => {}
            }
        }
    }

    /// 是否正处于"缩放/旋转预览窗口"内（此刻只显示旧图，不提交渲染）。
    /// 返回"该页当前波段**第一块就绪**以来"的毫秒数（0 = 还没有任何块就绪）。
    ///
    /// 计时起点刻意选在"第一块就绪"而不是"波段变化"：
    /// * 慢手势（滚轮按住 1 秒以上）期间不断改波段，若从波段变化开始计时，
    ///   等渲染真正开始时早已超时 —— 第一块一到就触发兜底，白块又回来了；
    /// * 从"第一块"开始计时，语义正好是"用户已经看到半张图多久了"。
    ///
    /// 波段不变就不重置：同波段内滚动时新块本来就要现渲染，
    /// 等过 [`view::READY_TIMEOUT_MS`] 后应显示"已就绪 + 补白"，而不是一直糊着（D-96）。
    pub(super) fn note_band_wait(
        &mut self,
        page: PageIndex,
        scale_milli: u32,
        ready: usize,
    ) -> u64 {
        let now = self.runtime.clock.now();
        if ready == 0 {
            self.band_since.remove(&page);
            return 0;
        }
        match self.band_since.get(&page) {
            Some((milli, since)) if *milli == scale_milli => {
                now.saturating_duration_since(*since).as_millis() as u64
            }
            _ => {
                self.band_since.insert(page, (scale_milli, now));
                0
            }
        }
    }

    pub(super) fn previewing(&self) -> bool {
        self.runtime
            .preview_until
            .is_some_and(|deadline| self.runtime.clock.now() < deadline)
    }

    /// 没有打开文档时的空状态界面。
    pub(super) fn draw_empty(&mut self, ui: &mut egui::Ui) {
        egui::CentralPanel::default().show(ui, |ui| {
            egui::ScrollArea::vertical().show(ui, |ui| {
                ui.add_space((ui.available_height() * 0.25).min(180.0));
                ui.vertical_centered(|ui| {
                    ui.set_max_width(ui.available_width().min(640.0));
                    ui.heading("打开 PDF");
                    ui.add_space(8.0);
                    ui.label("粘贴文件路径后按回车，也可以在支持拖放的桌面上拖入 PDF。");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        let input = ui.add(
                            egui::TextEdit::singleline(&mut self.open_path_input)
                                .id(egui::Id::unique("open-pdf-path"))
                                .desired_width((ui.available_width() - 70.0).max(80.0))
                                .hint_text("PDF 文件路径"),
                        );
                        let enter = input.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                        let path = self.open_path_input.trim();
                        let clicked = ui
                            .add_enabled(!path.is_empty(), egui::Button::new("打开"))
                            .clicked();
                        if !path.is_empty() && (enter || clicked) {
                            self.request_open(PathBuf::from(path));
                            ui.ctx().request_repaint();
                        }
                    });
                    if let Some(error) = &self.error {
                        ui.add_space(12.0);
                        let mut lines = error.splitn(2, '\n');
                        let summary = lines.next().unwrap_or_default();
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(summary).color(ui.visuals().error_fg_color),
                            )
                            .wrap()
                            .selectable(true),
                        );
                        if let Some(details) = lines.next() {
                            ui.collapsing("错误详情", |ui| {
                                ui.add(egui::Label::new(details).wrap().selectable(true));
                            });
                        }
                    }
                });
            });
        });
    }
}

impl PdfReaderApp {
    pub(super) fn frame(&mut self, ui: &mut egui::Ui) {
        // 上一条状态消息在这里入历史；本帧新产生的消息在下一帧入，避免读到半成品。
        self.record_message();
        let ctx = ui.ctx().clone();
        // 显式两态主题：不依赖 Linux/Windows 的系统主题上报。
        ctx.set_theme(if self.dark_mode {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        self.ensure_image_loaders(&ctx);
        self.apply_pending_window_size(&ctx);
        if ctx.input(|input| input.viewport().close_requested()) {
            if self.save_flow.closing_after_decision {
                self.remember_document_view();
                self.flush_settings(Some(&ctx));
            } else if self.body_edit_dirty() {
                // 正文窗口里有未保存草稿：先取消关闭，交给编辑确认框。
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.save_flow.pending_edit_action.is_none() {
                    self.save_flow.pending_edit_action = Some(EditDiscardAction::Quit);
                }
            } else if !self.is_dirty() {
                self.remember_document_view();
                self.flush_settings(Some(&ctx));
            } else {
                // 有未保存改动：取消这次关闭；提示已经开着也不能放行。
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                if self.save_flow.pending_action.is_none() {
                    self.save_flow.pending_action = Some(PendingAction {
                        kind: PendingActionKind::Quit,
                    });
                    self.save_flow.pending_action_error = None;
                }
            }
        }

        // 拖放打开：**空状态下也必须处理**（v1 只在已有会话时读取，导致启动后拖入无反应）
        self.handle_dropped_files(&ctx);
        // 写入确认框在借用 session 前处理，保存成功可能切换会话
        self.draw_pending_action_dialog(&ctx);
        self.draw_in_place_dialog(&ctx);
        self.draw_save_as_dialog(&ctx);
        self.draw_compact_dialog(&ctx);
        self.draw_history_window(&ctx);

        // 拖放/菜单请求的文件必须在“空状态提前返回”之前真正打开；否则
        // pending_open 只会在已有 session 的帧末尾消费，启动后拖入 PDF 没反应。
        if let Some(path) = self.pending_open.take() {
            self.open(&path, None);
            ctx.request_repaint();
        }
        self.apply_pending_view_restore(&ctx);
        // 把会话临时取出，避免与 `self` 的其它字段发生借用冲突
        let Some(mut session) = self.session.take() else {
            self.draw_message_log(ui);
            self.draw_empty(ui);
            self.draw_password_prompt(&ctx);
            return;
        };

        let frame_start = std::time::Instant::now();
        // 高亮只维持一帧：由本帧的悬停判定重新设置
        self.highlight_float = None;
        // 点击产生的一次性高亮（D-118）：在计时内**每帧**生效，并请求"到期时重绘"。
        // 少了这次请求，空闲时 egui 不会再画一帧 —— 高亮会一直停在屏幕上，
        // 直到下一次鼠标移动之类的事件（用户实测"移开指针后高亮不定长地持续"）。
        if let Some((id, until)) = self.click_highlight {
            let now = self.runtime.clock.now();
            if now < until {
                self.highlight_float = Some(id);
                ctx.request_repaint_after(until - now);
            } else {
                self.click_highlight = None;
            }
        }
        let shortcuts = self.collect_commands(&ctx, &session);
        if self.interaction.capturing() {
            // 丢弃工具栏等来源的命令：截图期间不改动主视图内容；
            // 注意仍然要跑 `apply_and_pump` —— 它负责 `pump`，瓦片加载得以继续。
            self.commands.clear();
        }
        // 布局切换（纵向/横向）：拿到 &mut session 才能替换布局实现
        if let Some(horizontal) = self.pending_layout.take() {
            if horizontal {
                session.set_layout(Box::new(pdfcore::layout::HorizontalLayout));
            } else {
                session.set_layout(Box::new(pdfcore::layout::VerticalLayout));
            }
            session.handle(ViewerCommand::RequestVisible, &mut self.events);
        }
        self.apply_and_pump(&ctx, &mut session);
        let after_input = frame_start.elapsed();

        // 检测"缩放/旋转刚刚变过"：连续缩放期间不提交渲染，只显示旧图拉伸（见 ZOOM_PREVIEW_WINDOW）
        let zoom_now = session.state().zoom;
        let rotation_now = session.state().user_rotation;
        if (zoom_now - self.runtime.last_zoom).abs() > f32::EPSILON
            || rotation_now != self.runtime.last_rotation
        {
            self.runtime.last_zoom = zoom_now;
            self.runtime.last_rotation = rotation_now;
            self.runtime.preview_until = Some(self.runtime.clock.now() + ZOOM_PREVIEW_WINDOW);
        }
        let previewing = self.previewing();

        self.runtime.last_convert_ms = 0.0;
        self.runtime.last_upload_ms = 0.0;
        // 拖动期间**暂缓**转换与上传：把"新页进入"那一帧的逐像素开销挪到松手之后，
        // 拖动本身只需保证画面跟着走（未就绪的区域显示旧图或白纸）。
        let dragging = self.interaction.drag.is_some();
        let uploaded = self.ensure_textures(&ctx, &mut session, !dragging);
        let after_textures = frame_start.elapsed();
        if uploaded > 0 {
            // 本帧上传过 → 继续重绘，把"松手后补齐"的过程走完（拖动期间暂缓的上传会在这里补上）
            ctx.request_repaint();
        }

        if self.fullscreen {
            // 指针靠近窗口顶端才显示顶栏；离开顶栏区域即隐藏（显示区域本身不变）
            let pointer_y = ctx.pointer_hover_pos().map(|position| position.y);
            match pointer_y {
                Some(y) if y < 6.0 => self.reveal_toolbar = true,
                Some(y) if y > 120.0 => self.reveal_toolbar = false,
                _ => {}
            }
        }
        self.draw_toolbar(ui, &session);
        self.draw_message_log(ui);
        // F11 切换全屏
        if ctx.input(|input| input.key_pressed(Key::F11)) {
            self.toggle_fullscreen(&ctx);
        }
        self.draw_sidebar(ui, &mut session);
        self.draw_status(ui);
        self.draw_canvas(ui, &mut session, shortcuts);
        let after_draw = frame_start.elapsed();

        // 每帧耗时分解：拖动期间（或单帧明显慢时）打印，用来定位"不跟手"到底花在哪
        if self.runtime.diag.enabled() {
            let total_ms = after_draw.as_secs_f64() * 1000.0;
            if self.interaction.drag.is_some() || total_ms > 25.0 {
                self.runtime.diag.line(format!(
                    "[帧] 总={:.1}ms 输入+pump={:.1}ms 纹理={:.1}ms(转换={:.1} 上传={:.1}) 绘制={:.1}ms 纹理数={} 命中={} 可见页={} 大纲={} 在飞={}",
                    total_ms,
                    after_input.as_secs_f64() * 1000.0,
                    (after_textures - after_input).as_secs_f64() * 1000.0,
                    self.runtime.last_convert_ms,
                    self.runtime.last_upload_ms,
                    (after_draw - after_textures).as_secs_f64() * 1000.0,
                    self.textures.len(),
                    self.hits.len(),
                    self.visible.len(),
                    self.navigation
                        .as_ref()
                        .map(|navigation| outline_node_count(&navigation.outline))
                        .unwrap_or(0),
                    session.pending_renders()
                ));
            }
        }

        let pending = if previewing {
            // 预览窗口内**不请求渲染**：把这一串中间比例的钱省下来，只画最终那一次。
            // 会话在 set_zoom 里已经 cancel_all，所以队列此刻是空的，不会白等。
            0
        } else {
            session.handle(ViewerCommand::RequestVisible, &mut self.events);
            self.events.clear();
            session.pending_renders()
        };
        self.session = Some(session);

        // 预览窗口结束后必须自己醒一次，去请求最终比例的渲染
        if previewing {
            if let Some(deadline) = self.runtime.preview_until {
                ctx.request_repaint_after(
                    deadline.saturating_duration_since(self.runtime.clock.now()),
                );
            }
        } else if pending > 0 {
            ctx.request_repaint();
        }
        self.draw_password_prompt(&ctx);
        self.draw_note_dialog(&ctx);
        self.draw_custom_dialog(&ctx);
        self.draw_edit_dialogs(&ctx);
        self.draw_external_link_dialog(&ctx);
        // 样式/视图改动不抢在拖动中写盘：指针空闲时再落一次。
        // 这里**不要**再 remember_document_view：刚打开新文档时视图还在等两帧恢复，
        // 此时记下来会把"第 1 页"写进设置，反而把上次位置覆盖掉。
        if self.settings_dirty && !ctx.input(|input| input.pointer.any_down()) {
            self.flush_settings(Some(&ctx));
        }
        // Ctrl+S 同样要等 session 放回；这是它之前“按了没反应”的根因。
        if std::mem::take(&mut self.save_flow.pending_save) {
            self.save_all();
            ctx.request_repaint();
        }
        // 菜单里请求的"打开另一个文件"放在最后：此时 `self.session` 已经放回，
        // 打开新文档不会被旧 session 覆盖，也不会把新文件的阅读状态写坏。
        if let Some(path) = self.pending_open.take() {
            self.open(&path, None);
            ctx.request_repaint();
        }
    }

    /// 把当前状态消息写入历史（最多 100 条；连续相同文本不重复）。
    pub(super) fn record_message(&mut self) {
        if self.message.is_empty() || self.message == self.runtime.last_logged_message {
            return;
        }
        let text = self.message.clone();
        self.push_message_log(&text);
        self.runtime.last_logged_message = text;
    }

    /// 直接追加一条历史（例如 qpdf 检查结果），不影响当前状态栏消息。
    pub(super) fn push_message_log(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        let at = crate::view::format_local_clock(unix_now());
        self.runtime
            .messages
            .push_back(super::state::MessageLogEntry {
                at,
                text: text.to_string(),
            });
        if self.runtime.messages.len() > 100 {
            self.runtime.messages.pop_front();
        }
    }

    /// 右侧消息历史侧栏（可关闭；滚动回看最近 100 条）。
    pub(super) fn draw_message_log(&mut self, ui: &mut egui::Ui) {
        if !self.runtime.show_messages {
            return;
        }
        egui::Panel::right("message-log")
            .resizable(true)
            .exact_size(320.0)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.strong("消息记录");
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("清空").clicked() {
                            self.runtime.messages.clear();
                            self.runtime.last_logged_message.clear();
                        }
                        if ui.small_button("关闭").clicked() {
                            self.runtime.show_messages = false;
                        }
                    });
                });
                ui.separator();
                if self.runtime.messages.is_empty() {
                    ui.weak("暂无消息");
                    return;
                }
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        for entry in &self.runtime.messages {
                            ui.horizontal_wrapped(|ui| {
                                ui.weak(&entry.at);
                                ui.label(&entry.text);
                            });
                        }
                    });
            });
    }
}
