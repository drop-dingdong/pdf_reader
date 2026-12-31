//! 画布、侧栏和讨论串按同一套权限展示操作。禁用原因附在对应按钮上。
use super::*;
use crate::app::floats::FloatHint;

fn action(ui: &mut egui::Ui, title: &str, blocked: Option<Restriction>) -> bool {
    if let Some(Restriction { short, detail }) = blocked {
        ui.add_enabled(false, egui::Button::new(format!("{title}（{short}）")))
            .float_hint(detail);
        false
    } else {
        ui.button(title).clicked()
    }
}

/// 用单个矢量勾标识当前档位，保留统一的文字起点和悬停反馈。
fn opacity_choice(ui: &mut egui::Ui, level: u8, selected: bool) -> bool {
    let mark = egui::Atom::paint(egui::vec2(12., 12.), move |ui, args| {
        if selected {
            let c = args.rect.center();
            ui.painter().add(egui::Shape::line(
                vec![
                    c + egui::vec2(-5., 0.),
                    c + egui::vec2(-1.5, 3.5),
                    c + egui::vec2(5., -4.),
                ],
                egui::Stroke::new(1.7, args.fallback_text_color),
            ));
        }
    });
    ui.button((mark, format!("{level}%"))).clicked()
}

impl PdfReaderApp {
    fn close_annotation_menu(&mut self, ui: &mut egui::Ui) {
        self.context_annotation = None;
        self.context_menu_pos = None;
        ui.close();
    }

    pub(in crate::app) fn annotation_context_menu(
        &mut self,
        ui: &mut egui::Ui,
        id: AnnotationId,
        origin: MenuOrigin,
    ) {
        let Some(annotation) = self.annotations.get(id) else {
            return;
        };
        let access = self.annotation_access(annotation);
        let current = annotation.color;
        let current_opacity = annotation.clamped_opacity();
        let current_width = annotation.kind.ink().map(|(_, width)| width);
        let supports_opacity = match annotation.kind {
            AnnotationKind::Note { .. } => !self.threads.involved(id),
            AnnotationKind::Ink { .. } => annotation.extra_ink_strokes.is_empty(),
            AnnotationKind::Highlight { .. }
            | AnnotationKind::Underline { .. }
            | AnnotationKind::StrikeOut { .. } => true,
        };
        let owner = FloatOwner::Annotation(id);
        let edit = access.body_error.or_else(|| {
            self.editing_body
                .as_ref()
                .map(|_| Restriction::new("编辑中", "请先结束当前编辑"))
        });
        let delete = access.delete_error.or_else(|| {
            (self.body_edit_owner() == Some(owner) && self.body_edit_dirty()).then_some(
                Restriction::new("草稿未提交", "请先提交或取消当前草稿，再删除该条目"),
            )
        });

        // Popup 默认去掉按钮底色，恢复与画布右键菜单相同的局部主题。
        let style = ui.ctx().global_style();
        ui.visuals_mut().widgets.inactive = style.visuals.widgets.inactive;
        ui.spacing_mut().button_padding = style.spacing.button_padding;
        ui.set_min_width(160.);
        if !matches!(origin, MenuOrigin::Canvas) && ui.button("跳到位置").clicked() {
            self.jump_to_annotation(id);
            self.close_annotation_menu(ui);
            return;
        }
        let uri = self.annotation_link_uri(id);
        let no_link = uri.is_none().then_some(Restriction::new(
            "外部注释",
            "外部注释默认不可引用（可在 ? 中开启跨会话外部注释链接）",
        ));
        if action(ui, "复制引用链接", no_link) {
            if let Some(uri) = uri {
                ui.ctx().copy_text(uri);
                self.message = "已复制注释引用链接，可粘到正文".to_string();
            }
            self.close_annotation_menu(ui);
            return;
        }
        ui.separator();
        if action(ui, "回复", self.reply_restriction(id)) {
            self.open_reply_editor(id, ui.ctx());
            self.close_annotation_menu(ui);
            return;
        }
        if action(ui, "编辑正文", edit) {
            if let Some(text) = self.body_source(owner).map(str::to_owned) {
                self.open_body_editor(owner, text, None, ui.ctx());
            }
            self.close_annotation_menu(ui);
            return;
        }
        if access.restyle {
            ui.separator();
            ui.menu_button("颜色", |ui| {
                for (name, rgb) in MARKUP_COLORS.into_iter().flatten() {
                    if color_swatch(ui, name, rgb, current == rgb).clicked()
                        && self.recolor_annotation(id, rgb)
                    {
                        self.close_annotation_menu(ui);
                    }
                }
            });
            if supports_opacity {
                let percent = egui::emath::format_with_decimals_in_range(
                    f64::from(current_opacity) * 100.,
                    0..=3,
                );
                ui.menu_button(format!("不透明度  {percent}%"), |ui| {
                    for level in [20, 35, 50, 75, 100] {
                        let value = level as f32 / 100.;
                        let selected = (current_opacity - value).abs() <= f32::EPSILON;
                        if opacity_choice(ui, level, selected)
                            && (selected || self.restyle_annotation(id, None, Some(value), None))
                        {
                            self.close_annotation_menu(ui);
                        }
                    }
                });
            }
            if access.move_ink
                && ui
                    .button("移动（拖动）")
                    .on_hover_text("选中后直接拖动这条墨迹；Esc 取消")
                    .clicked()
            {
                self.arm_ink_move(id);
                self.close_annotation_menu(ui);
            }
            if let Some(width) = current_width {
                ui.menu_button("线宽", |ui| {
                    for value in [1.0f32, 1.5, 2.0, 3.0, 4.0, 6.0] {
                        let selected = (width - value).abs() < 0.01;
                        if ui
                            .selectable_label(selected, format!("{value:.1} pt"))
                            .clicked()
                            && self.restyle_annotation(id, None, None, Some(value))
                        {
                            self.close_annotation_menu(ui);
                        }
                    }
                });
            }
        }
        ui.separator();
        let title = if delete.is_some() {
            "删除注释"
        } else {
            "删除注释（可撤销）"
        };
        if action(ui, title, delete) {
            self.delete_annotation(id);
            self.close_annotation_menu(ui);
        }
    }
}
