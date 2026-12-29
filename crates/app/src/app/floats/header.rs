//! 标题、状态与按钮各占自己的区域。悬停复用标题栏的响应，图标不截获拖动。
use super::*;
use annotate::AnnotationStatus;

pub(super) struct Header {
    pub(super) primary_x: f32,
    pub(super) link_x: f32,
    pub(super) goto_x: f32,
    pub(super) text: egui::Rect,
    pub(super) badge: Option<egui::Rect>,
}

impl Header {
    pub(super) fn new(
        rect: egui::Rect,
        primary: bool,
        link: bool,
        goto: bool,
        annotation: bool,
        status: bool,
    ) -> Self {
        let step = if annotation && rect.width() < 200.0 {
            21.0
        } else {
            26.0
        };
        let close_x = rect.right() - 13.0;
        let primary_x = close_x - step;
        let link_x = if primary { primary_x - step } else { primary_x };
        let goto_x = if link { link_x - step } else { link_x };
        let first = if goto {
            goto_x
        } else if link {
            link_x
        } else if primary {
            primary_x
        } else {
            close_x
        };
        let badge = status.then(|| {
            egui::Rect::from_center_size(
                egui::pos2(first - step, rect.center().y),
                EVec2::splat(18.0),
            )
        });
        let mut text = rect;
        text.min.x += 7.0;
        text.max.x = badge.map_or(first - 9.0, |b| b.left()) - 4.0;
        Self {
            primary_x,
            link_x,
            goto_x,
            text,
            badge,
        }
    }

    pub(super) fn paint(
        &self,
        app: &mut PdfReaderApp,
        ui: &egui::Ui,
        window: usize,
        title: egui::Response,
        status: Option<AnnotationStatus>,
        highlighted: bool,
    ) {
        let palette = float_palette(app.dark_mode);
        let color = if highlighted {
            Color32::WHITE
        } else {
            palette.title_text
        };
        let value = &app.floats[window].title;
        let annotation = match app.floats[window].owner {
            FloatOwner::Annotation(id) => Some(id),
            _ => None,
        };
        let painter = ui.painter().with_clip_rect(self.text);
        let layout = |s: &str| {
            painter.layout_job(overflow_layout(
                s,
                egui::FontId::proportional(13.0),
                color,
                self.text.width(),
                1,
            ))
        };
        let mut galley = layout(value);
        if annotation.is_some() && galley.elided {
            // 最小宽度下先保留完整类型，页码和完整 ID 始终可悬停查看。
            if let Some((kind, _)) = value.split_once(" · ") {
                galley = layout(kind);
            }
        }
        painter.galley(
            egui::pos2(
                self.text.left(),
                self.text.center().y - galley.size().y * 0.5,
            ),
            galley,
            color,
        );
        let Some(id) = annotation else { return };
        let pos = title.hover_pos();
        if pos.is_some_and(|p| self.text.contains(p)) {
            title.float_hint(format!("{value}\n注释 ID：{}", id.get()));
        } else if let (Some(badge), Some(status)) = (self.badge, status) {
            if pos.is_some_and(|p| badge.contains(p)) {
                title.float_hint(status.tooltip);
            }
        }
        if let (Some(badge), Some(status)) = (self.badge, status) {
            let icon_color = if highlighted {
                Color32::WHITE
            } else if status.icon == icons::Icon::Warning {
                palette.warning
            } else {
                palette.icon
            };
            app.paint_icon(ui, status.icon, badge.center(), 14.0, icon_color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::test_support::{reader, Scratch};

    #[test]
    fn annotation_header_reserves_space_for_actions_at_minimum_width() {
        for width in [FLOAT_MIN_SIZE.x, 199.0, 200.0, 280.0] {
            for mask in 0..16 {
                let rect = egui::Rect::from_min_size(
                    egui::pos2(5.0, 5.0),
                    egui::vec2(width, FLOAT_TITLE_HEIGHT),
                );
                let header = Header::new(
                    rect,
                    mask & 1 != 0,
                    mask & 2 != 0,
                    mask & 4 != 0,
                    true,
                    mask & 8 != 0,
                );
                assert!(header.text.width() >= 39.0);
                let mut right = rect.right() - 13.0;
                for (bit, center) in [
                    (1, header.primary_x),
                    (2, header.link_x),
                    (4, header.goto_x),
                ] {
                    if mask & bit != 0 {
                        assert!(center + 18.0 <= right);
                        right = center;
                    }
                }
                if let Some(badge) = header.badge {
                    assert!(badge.right() <= right - 9.0);
                    right = badge.center().x;
                }
                assert!(header.text.right() <= right - 9.0);
            }
        }
    }

    fn hover_text(app: &mut PdfReaderApp, pos: egui::Pos2) -> Vec<(String, Color32)> {
        let ctx = egui::Context::default();
        let canvas = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850.0, 600.0));
        let mut texts = vec![];
        for frame in 0..10 {
            let input = egui::RawInput {
                screen_rect: Some(canvas),
                time: Some(frame as f64 * 0.2),
                events: if frame == 1 {
                    vec![egui::Event::PointerMoved(pos)]
                } else {
                    Vec::new()
                },
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| app.draw_floats(ui, canvas));
            texts.clear();
            for shape in &out.shapes {
                if let egui::Shape::Text(t) = &shape.shape {
                    texts.push((
                        t.galley.text().to_owned(),
                        t.galley.job.sections[0].format.color,
                    ));
                }
            }
            out.drop_without_applying_deltas();
        }
        texts
    }

    #[test]
    fn annotation_header_tooltips_keep_full_id_and_explain_permissions() {
        let _guard = crate::pdfium_test_lock();
        if backend_pdfium::pdfium().is_err() {
            return;
        }
        let dir = Scratch::new();
        let pdf = dir.0.join("sidebar.pdf");
        std::fs::write(
            &pdf,
            include_bytes!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../test_samples/annotation-sidebar.pdf"
            )),
        )
        .unwrap();
        let mut app = reader();
        app.open(&pdf, None);
        let at = egui::pos2(75.0, 80.0);
        let base = 1_700_000_000_000_000u64;
        for (i, reason) in [
            (1, "只读"),
            (2, "禁止删除"),
            (3, "正文锁定"),
            (4, "只读"),
            (5, "富文本"),
        ] {
            let id = AnnotationId(base + i);
            let status = app
                .annotation_status(app.annotations.get(id).unwrap())
                .unwrap();
            assert_eq!(status.label, reason);
            app.open_annotation_note(id, at);
            app.floats[0].rect = egui::Rect::from_min_size(at, FLOAT_MIN_SIZE);
            let header = Header::new(
                egui::Rect::from_min_size(at, egui::vec2(FLOAT_MIN_SIZE.x, FLOAT_TITLE_HEIGHT)),
                i == 2,
                true,
                true,
                true,
                true,
            );
            let texts = hover_text(&mut app, header.badge.unwrap().center());
            assert!(
                texts.iter().any(|(t, _)| t == status.tooltip),
                "{i} {texts:?}"
            );
            assert!(texts
                .iter()
                .all(|(t, _)| !t.contains(&id.get().to_string())));
            if i == 5 {
                assert!(status.tooltip.contains("纯文字"));
                assert_eq!(app.floats[0].title, "便签 · 第 1 页");
                let texts = hover_text(&mut app, header.text.center());
                assert!(
                    texts.iter().any(|(t, _)| t.contains(&id.get().to_string())),
                    "{texts:?}"
                );
                assert_eq!(
                    app.annotation_link_uri(id).unwrap(),
                    format!("pd-float://annotation/0/{}", id.get())
                );
            }
            app.close_float(app.floats[0].id);
        }
        let plain = app
            .annotations
            .iter()
            .find(|a| a.body.as_deref() == Some("A plain comment"))
            .unwrap();
        assert_eq!(annotate::annotation_title(plain), "便签 · 第 2 页");
        assert!(app.annotation_status(plain).is_none());
        assert_eq!(plain.id.get(), base + 6);
        let broken = app
            .annotations
            .iter()
            .find(|a| matches!(app.rich_preview(a.id), Some(RichPreview::Unavailable)))
            .unwrap()
            .id;
        assert_eq!(
            app.annotation_status(app.annotations.get(broken).unwrap())
                .unwrap()
                .icon,
            icons::Icon::Warning
        );
        app.open_annotation_note(broken, at);
        app.floats[0].rect = egui::Rect::from_min_size(at, FLOAT_MIN_SIZE);
        for dark in [true, false] {
            app.dark_mode = dark;
            let texts = hover_text(&mut app, egui::pos2(600.0, 30.0));
            assert!(
                texts
                    .iter()
                    .any(|(t, c)| t == "无法读取富文本" && *c == float_palette(dark).warning),
                "{texts:?}"
            );
            assert!(texts.iter().any(|(t, _)| t.contains("原文仍在 PDF 中")));
        }
        app.annotation_pdf.annotations_disabled = true;
        let status = app
            .annotation_status(app.annotations.get(broken).unwrap())
            .unwrap();
        assert_eq!(status.label, "只读");
        assert_eq!(status.icon, icons::Icon::Warning);
        assert!(status.tooltip.contains("只读"));
        assert!(!app.changes().pdf);
    }

    #[test]
    fn float_hint_contrasts_with_clicked_menu_in_both_themes() {
        // 弹层带阴影时，egui 会将阴影和背景组成一个 Shape::Vec。
        fn background(shape: &egui::Shape, center: egui::Pos2) -> Option<Color32> {
            match shape {
                egui::Shape::Vec(shapes) => shapes.iter().rev().find_map(|s| background(s, center)),
                egui::Shape::Rect(r) if r.rect.contains(center) && r.fill.a() == 255 => {
                    Some(r.fill)
                }
                _ => None,
            }
        }
        for theme in [egui::Theme::Light, egui::Theme::Dark] {
            let ctx = egui::Context::default();
            ctx.set_theme(theme);
            let mut cursor = egui::Pos2::ZERO;
            let mut hint_fill = None;
            for step in 0..18 {
                let mut events = vec![];
                if step == 1 {
                    events.push(egui::Event::PointerMoved(cursor));
                }
                if matches!(step, 10 | 11) {
                    events.push(egui::Event::PointerButton {
                        pos: cursor,
                        button: egui::PointerButton::Primary,
                        pressed: step == 10,
                        modifiers: Default::default(),
                    });
                }
                let out = ctx.run_ui(
                    egui::RawInput {
                        events,
                        screen_rect: Some(egui::Rect::from_min_size(
                            egui::Pos2::ZERO,
                            egui::vec2(850., 600.),
                        )),
                        time: Some(step as f64 * 0.2),
                        ..Default::default()
                    },
                    |ui| {
                        let button = ui.button("⋯").float_hint("Hover hint");
                        cursor = button.rect.center();
                        egui::Popup::menu(&button).show(|ui| {
                            ui.label("Click menu");
                        });
                    },
                );
                if step == 9 || step == 17 {
                    let label = if step == 9 {
                        "Hover hint"
                    } else {
                        "Click menu"
                    };
                    let text = out
                        .shapes
                        .iter()
                        .find_map(|s| match &s.shape {
                            egui::Shape::Text(t) if t.galley.text() == label => Some(t),
                            _ => None,
                        })
                        .expect(label);
                    let center = text.pos + text.galley.size() * 0.5;
                    let fill = out
                        .shapes
                        .iter()
                        .rev()
                        .find_map(|s| background(&s.shape, center))
                        .expect("背景色");
                    if step == 9 {
                        let ink = text.galley.job.sections[0].format.color;
                        assert!((fill.intensity() - ink.intensity()).abs() > 0.5);
                        hint_fill = Some(fill);
                    } else {
                        assert_eq!(fill, ctx.global_style().visuals.window_fill());
                        assert!((fill.intensity() - hint_fill.unwrap().intensity()).abs() > 0.5);
                        assert!(
                            (float_palette(theme == egui::Theme::Dark).bg.intensity()
                                - hint_fill.unwrap().intensity())
                            .abs()
                                > 0.5
                        );
                    }
                }
                out.drop_without_applying_deltas();
            }
        }
    }
}
