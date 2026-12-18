use super::Draft;
use crate::app::{
    replay::samples::Sample,
    test_support::{add_text_preview, reader, Scratch},
    *,
};

#[derive(Debug)]
struct DropPath(PathBuf);

impl egui::DroppedFile for DropPath {
    fn path(&self) -> &std::path::Path {
        &self.0
    }

    fn bytes(&self) -> std::result::Result<Vec<u8>, String> {
        unreachable!("本地拖放使用路径")
    }
}

fn preview(kind: CustomKind) -> CustomDialog {
    CustomDialog {
        kind,
        page: PageIndex::FIRST,
        point: Point::new(30.0, 80.0),
        title: "新标题".into(),
        content: String::new(),
    }
}

fn note() -> NoteDraft {
    NoteDraft {
        page: PageIndex::FIRST,
        rect: Rect::new(10.0, 20.0, 18.0, 18.0),
        text: "新便签".into(),
    }
}

fn frame(app: &mut PdfReaderApp, ctx: &egui::Context, input: egui::RawInput) -> bool {
    let output = ctx.run_ui(input, |ui| app.frame(ui));
    let stopped = output.viewport_output.values().any(|v| {
        v.commands
            .iter()
            .any(|cmd| matches!(cmd, egui::ViewportCommand::CancelClose))
    });
    output.drop_without_applying_deltas();
    stopped
}

fn escape() -> egui::RawInput {
    egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    }
}

fn drop_pdf(path: &std::path::Path) -> egui::RawInput {
    egui::RawInput {
        dropped_files: vec![Arc::new(DropPath(path.to_owned()))],
        ..Default::default()
    }
}

fn close() -> egui::RawInput {
    let mut input = egui::RawInput::default();
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    input
}

#[test]
fn drop_and_close_preserve_each_draft_until_a_decision() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Strip.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&a, None);
    add_text_preview(&mut app, "旧正文");
    app.save_in_place_now().unwrap();
    let key = app.custom_previews[0].key();
    let ctx = egui::Context::default();
    for kind in [
        Draft::Note,
        Draft::TextPreview,
        Draft::ImageTitle,
        Draft::PreviewTitle,
        Draft::Body,
    ] {
        match kind {
            Draft::Note => app.note_dialog = Some(note()),
            Draft::TextPreview => {
                app.custom_dialog = Some(CustomDialog {
                    content: "只有正文".into(),
                    title: String::new(),
                    ..preview(CustomKind::Text)
                })
            }
            Draft::ImageTitle => app.custom_dialog = Some(preview(CustomKind::Image)),
            Draft::PreviewTitle => app.editing_title = Some((key, "新标题".into())),
            Draft::Body => {
                app.open_body_editor(FloatOwner::Custom(key), "新正文".into(), None, &ctx)
            }
        }
        frame(&mut app, &ctx, Default::default());
        assert!(frame(&mut app, &ctx, close()), "{kind:?}必须阻止关闭");
        assert!(matches!(
            app.save_flow.pending_edit_action,
            Some(EditDiscardAction::Quit)
        ));
        frame(&mut app, &ctx, escape());
        assert!(app.save_flow.pending_edit_action.is_none());
        frame(&mut app, &ctx, drop_pdf(&b));
        assert!(
            matches!(&app.save_flow.pending_edit_action, Some(EditDiscardAction::Open(p)) if p == &b)
        );
        frame(&mut app, &ctx, drop_pdf(&dir.0.join("other.pdf")));
        assert!(
            matches!(&app.save_flow.pending_edit_action, Some(EditDiscardAction::Open(p)) if p == &b)
        );
        frame(&mut app, &ctx, escape());
        assert!(app.save_flow.pending_edit_action.is_none() && app.pending_open.is_none());
        assert_eq!(app.document_path.as_ref(), Some(&a));
        assert!(app.save_in_place_now().is_err());
        let copy = dir.0.join("copy.pdf");
        assert!(app
            .save_as_to(copy.clone(), CopyOptions::default())
            .is_err());
        assert!(!copy.exists() && !app.is_dirty());
        match kind {
            Draft::Note => assert_eq!(app.note_dialog.take().unwrap().text, "新便签"),
            Draft::TextPreview => assert_eq!(app.custom_dialog.take().unwrap().content, "只有正文"),
            Draft::ImageTitle => assert_eq!(app.custom_dialog.take().unwrap().title, "新标题"),
            Draft::PreviewTitle => assert_eq!(app.editing_title.take().unwrap().1, "新标题"),
            Draft::Body => {
                assert!(app.body_edit_dirty());
                app.editing_body = None;
            }
        }
    }
}

#[test]
fn a_rejected_note_is_not_reported_as_an_added_annotation() {
    let mut app = reader();
    app.annotation_pdf.page_index.insert(0, false);
    let draft = note();
    assert!(!app.add_note_annotation(draft.page, draft.rect, &draft.text));
    assert!(app.annotations.is_empty() && !app.history.can_undo());
}

#[test]
fn a_failed_note_commit_halts_the_switch_and_can_be_retried_once() {
    let mut app = reader();
    let ctx = egui::Context::default();
    app.annotation_pdf.page_index.insert(0, false);
    app.note_dialog = Some(note());
    let b = PathBuf::from("B.pdf");
    app.request_open(b.clone());
    app.resolve_edit_action(true, &ctx);
    assert!(app.pending_open.is_none() && app.save_flow.pending_action.is_none());
    assert!(app.save_flow.pending_edit_action.is_none());
    assert_eq!(app.note_dialog.as_ref().unwrap().text, "新便签");
    assert!(app.message.contains("只读") && !app.history.can_undo());
    app.annotation_pdf.page_index.insert(0, true);
    app.request_open(b.clone());
    app.resolve_edit_action(true, &ctx);
    assert!(app.note_dialog.is_none() && app.changes().pdf);
    assert_eq!(app.history.len(), 1);
    assert_eq!(
        app.annotations.iter().next().unwrap().body.as_deref(),
        Some("新便签")
    );
    assert!(
        matches!(app.save_flow.pending_action,Some(PendingAction{kind:PendingActionKind::Open(p)}) if p==b)
    );
}

#[test]
fn title_and_body_are_resolved_separately_before_document_save() {
    let mut app = reader();
    let ctx = egui::Context::default();
    add_text_preview(&mut app, "原正文");
    let key = app.custom_previews[0].key();
    app.reset_save_point(false);
    app.open_body_editor(FloatOwner::Custom(key), "保留正文".into(), None, &ctx);
    app.editing_title = Some((key, String::new()));
    assert!(app.defer_document_action(PendingActionKind::Quit));
    app.resolve_edit_action(true, &ctx);
    assert!(app.custom_previews[&key].title.is_empty());
    assert!(app.body_edit_dirty() && app.save_flow.pending_action.is_none());
    assert!(matches!(
        app.save_flow.pending_edit_action,
        Some(EditDiscardAction::Quit)
    ));
    app.resolve_edit_action(true, &ctx);
    assert_eq!(app.custom_previews[&key].text.as_deref(), Some("保留正文"));
    assert!(matches!(
        app.save_flow.pending_action,
        Some(PendingAction {
            kind: PendingActionKind::Quit
        })
    ));
    assert!(!app.save_flow.closing_after_decision);
    app.save_flow.pending_action = None;
    app.undo_edit();
    assert_eq!(app.custom_previews[&key].text.as_deref(), Some("原正文"));
    app.undo_edit();
    assert!(!app.is_dirty());
}

#[test]
fn incomplete_image_cannot_be_submitted_or_discard_a_background_body() {
    let mut app = reader();
    let ctx = egui::Context::default();
    add_text_preview(&mut app, "原文");
    let key = app.custom_previews[0].key();
    app.open_body_editor(FloatOwner::Custom(key), "草稿".into(), None, &ctx);
    app.custom_dialog = Some(preview(CustomKind::Image));
    app.request_open("B.pdf".into());
    app.resolve_edit_action(true, &ctx);
    assert!(app.save_flow.pending_edit_action.is_none());
    assert_eq!(app.custom_dialog.as_ref().unwrap().title, "新标题");
    app.request_open("B.pdf".into());
    app.resolve_edit_action(false, &ctx);
    assert!(app.custom_dialog.is_none() && app.body_edit_dirty());
    assert_eq!(app.custom_previews.len(), 1);
    assert!(!app.interaction.capturing());
    assert!(matches!(
        app.save_flow.pending_edit_action,
        Some(EditDiscardAction::Open(_))
    ));
    app.resolve_edit_action(false, &ctx);
    assert_eq!(app.custom_previews[&key].text.as_deref(), Some("原文"));
    assert!(app.save_flow.pending_action.is_some() && app.pending_open.is_none());
}

#[test]
fn empty_and_unchanged_inputs_do_not_prompt() {
    let mut app = reader();
    app.note_dialog = Some(NoteDraft {
        text: String::new(),
        ..note()
    });
    assert!(app.uncommitted_draft().is_none());
    app.note_dialog = None;
    app.custom_dialog = Some(CustomDialog {
        title: String::new(),
        ..preview(CustomKind::Text)
    });
    assert!(app.uncommitted_draft().is_none());
    app.custom_dialog = None;
    add_text_preview(&mut app, "原文");
    app.reset_save_point(false);
    let item = &app.custom_previews[0];
    app.editing_title = Some((item.key(), item.title.clone()));
    app.request_open("B.pdf".into());
    assert!(app.pending_open.is_some());
    assert!(app.save_flow.pending_edit_action.is_none());
}

// 点击实际绘制出的按钮，覆盖草稿确认框到文档保存框的跨帧切换。
fn click(app: &mut PdfReaderApp, ctx: &egui::Context, label: &str) {
    let mut button = None;
    for _ in 0..3 {
        let output = ctx.run_ui(Default::default(), |ui| app.frame(ui));
        button = output.shapes.iter().find_map(|item| match &item.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() * 0.5),
            _ => None,
        });
        output.drop_without_applying_deltas();
    }
    let pos = button.unwrap_or_else(|| panic!("找不到按钮 {label}"));
    for pressed in [true, false] {
        frame(
            app,
            ctx,
            egui::RawInput {
                events: vec![
                    egui::Event::PointerMoved(pos),
                    egui::Event::PointerButton {
                        pos,
                        button: egui::PointerButton::Primary,
                        pressed,
                        modifiers: egui::Modifiers::NONE,
                    },
                ],
                ..Default::default()
            },
        );
    }
}

#[test]
fn submitting_a_new_preview_then_saving_reopens_exactly_one_copy() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Strip.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&a, None);
    let ctx = egui::Context::default();
    app.custom_dialog = Some(CustomDialog {
        content: "正文".into(),
        ..preview(CustomKind::Text)
    });
    frame(&mut app, &ctx, drop_pdf(&b));
    click(&mut app, &ctx, "取消");
    assert_eq!(app.custom_dialog.as_ref().unwrap().content, "正文");
    frame(&mut app, &ctx, drop_pdf(&b));
    click(&mut app, &ctx, "提交并继续");
    assert!(app.custom_dialog.is_none() && app.changes().data);
    assert!(app.pending_open.is_none() && app.save_flow.pending_action.is_some());
    assert_eq!(app.history.len(), 1);
    click(&mut app, &ctx, "保存并继续");
    frame(&mut app, &ctx, Default::default());
    assert_eq!(app.document_path.as_ref(), Some(&b));
    frame(&mut app, &ctx, drop_pdf(&a));
    assert_eq!(app.custom_previews.len(), 1);
    assert_eq!(app.custom_previews[0].title, "新标题");
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("正文"));
}
