use super::*;
use crate::app::test_support::{add_text_preview, reader};

#[test]
fn draft_follows_preview_when_an_earlier_row_disappears() {
    let mut app = reader();
    for text in ["A", "B", "C"] {
        add_text_preview(&mut app, text);
    }
    let ctx = egui::Context::default();
    app.open_body_editor(
        FloatOwner::Custom(app.custom_previews[1].key()),
        "修改 B".into(),
        None,
        &ctx,
    );
    app.delete_custom_preview(app.custom_previews[0].key());
    assert!(app.save_body_draft());
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("修改 B"));
    assert_eq!(app.custom_previews[1].text.as_deref(), Some("C"));
}

#[test]
fn dirty_owner_survives_delete_history_and_cancelled_close() {
    let mut app = reader();
    let ctx = egui::Context::default();
    add_text_preview(&mut app, "B");
    let key = app.custom_previews[0].key();
    app.activate_custom_preview(key, None);
    let id = app.floats[0].id;
    let owner = FloatOwner::Custom(key);
    app.open_body_editor(owner, "草稿".into(), None, &ctx);
    app.delete_custom_preview(key);
    assert!(app.editing_body.as_ref().unwrap().error.is_some());
    app.undo_edit();
    assert!(!app.history.can_redo());
    assert_eq!(app.body_source(owner), Some("B"));
    app.close_float(id);
    assert!(
        matches!(app.save_flow.pending_edit_action, Some(EditDiscardAction::CloseFloat(target)) if target == id)
    );
    let input = egui::RawInput {
        events: vec![egui::Event::Key {
            key: egui::Key::Escape,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::NONE,
        }],
        ..Default::default()
    };
    ctx.run_ui(input, |ui| app.draw_edit_dialogs(ui.ctx()))
        .drop_without_applying_deltas();
    assert!(app.save_flow.pending_edit_action.is_none());
    assert_eq!(app.editing_body.as_ref().unwrap().text, "草稿");
    assert_eq!(app.floats.len(), 1);
    app.close_float(id);
    app.resolve_edit_action(true, &ctx);
    assert!(app.floats.is_empty());
    assert_eq!(app.body_source(owner), Some("草稿"));
    app.open_body_editor(owner, "草稿".into(), None, &ctx);
    app.delete_custom_preview(key);
    assert!(app.editing_body.is_none());
    assert!(app.custom_previews.is_empty());
    app.undo_edit();
    assert_eq!(app.body_source(owner), Some("草稿"));
}

#[test]
fn read_only_annotation_keeps_draft_and_aborts_pending_open() {
    let mut app = reader();
    let ctx = egui::Context::default();
    assert!(app.add_note_annotation(PageIndex::FIRST, Rect::new(0.0, 0.0, 18.0, 18.0), "原文"));
    let id = app.annotations.iter().next().unwrap().id;
    let owner = FloatOwner::Annotation(id);
    app.open_body_editor(owner, "修改".into(), None, &ctx);
    assert!(!app.delete_annotation(id));
    app.annotation_pdf.page_index.insert(0, false);
    app.request_open(PathBuf::from("other.pdf"));
    assert!(matches!(
        app.save_flow.pending_edit_action,
        Some(EditDiscardAction::Open(_))
    ));
    app.resolve_edit_action(true, &ctx);
    assert!(app.pending_open.is_none() && app.save_flow.pending_action.is_none());
    assert!(app.save_flow.pending_edit_action.is_none());
    let draft = app.editing_body.as_ref().unwrap();
    assert_eq!(draft.text, "修改");
    assert!(draft.error.as_ref().unwrap().contains("只读"));
    assert_eq!(app.body_source(owner), Some("原文"));
    assert_eq!(app.history.len(), 1);
    app.annotation_pdf.page_index.insert(0, true);
    assert!(app.save_body_draft());
    assert_eq!(app.body_source(owner), Some("修改"));
    app.annotation_pdf.page_index.insert(0, false);
    app.undo_edit();
    assert!(!app.history.can_redo());
    assert_eq!(app.body_source(owner), Some("修改"));
    app.annotation_pdf.page_index.insert(0, true);
    app.undo_edit();
    assert_eq!(app.body_source(owner), Some("原文"));
    app.annotation_pdf.page_index.insert(0, false);
    app.redo_edit();
    assert!(app.history.can_redo());
    assert_eq!(app.body_source(owner), Some("原文"));
}

#[test]
fn preview_link_follows_edited_record_through_history_save_and_reopen() {
    use crate::app::{replay::samples::Sample, test_support::Scratch};
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let path = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&path, None);
    assert!(app.error.is_none());
    for text in ["A", "B", "C"] {
        add_text_preview(&mut app, text);
    }
    let key = app.custom_previews[1].key();
    let link = app.preview_link_uri(key).unwrap();
    app.follow_float_link(&link);
    let id = app.floats[0].id;
    let ctx = egui::Context::default();
    app.open_body_editor(FloatOwner::Custom(key), "B1".into(), None, &ctx);
    app.delete_custom_preview(app.custom_previews[0].key());
    assert!(app.save_body_draft());
    app.undo_edit();
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("B"));
    app.undo_edit();
    assert_eq!(app.custom_previews[1].key(), key);
    app.redo_edit();
    app.redo_edit();
    app.follow_float_link(&link);
    assert_eq!(app.floats.len(), 1);
    assert_eq!(app.floats[0].id, id);
    app.save_in_place_now().unwrap();
    app.open(&path, None);
    assert!(app.error.is_none());
    assert_eq!(app.custom_previews.len(), 2);
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("B1"));
    assert_eq!(app.custom_previews[1].text.as_deref(), Some("C"));
    app.follow_float_link(&link);
    assert_eq!(
        app.floats[0].custom_key(),
        Some(app.custom_previews[0].key())
    );
    assert!(matches!(&app.floats[0].content, FloatContent::Text(text) if text == "B1"));
}

#[test]
fn reply_draft_never_overwrites_its_parent_or_inserts_a_placeholder() {
    let mut app = reader();
    let ctx = egui::Context::default();
    assert!(app.add_note_annotation(PageIndex::FIRST, Rect::new(0., 0., 18., 18.), "原文"));
    let parent = app.annotations.iter().next().unwrap().id;
    app.annotation_pdf.encrypted = true;
    app.open_reply_editor(parent, &ctx);
    assert!(!app.replying());
    app.annotation_pdf.encrypted = false;
    app.open_reply_editor(parent, &ctx);
    assert!(!app.body_edit_dirty());
    assert!(!app.save_body_draft());
    assert_eq!(app.history.len(), 1);
    app.editing_body.as_mut().unwrap().text = "原文".into();
    assert!(app.body_edit_dirty());
    assert!(!app.delete_annotation(parent));
    app.annotation_pdf.page_index.insert(0, false);
    app.request_open(PathBuf::from("other.pdf"));
    app.resolve_edit_action(true, &ctx);
    assert!(app.pending_open.is_none() && app.replying());
    assert_eq!(app.editing_body.as_ref().unwrap().text, "原文");
    app.annotation_pdf.page_index.insert(0, true);
    assert!(app.save_body_draft());
    assert_eq!(app.history.len(), 2);
    assert_eq!(app.threads.group(parent).len(), 2);
    app.undo_edit();
    assert!(app.threads.group(parent).is_empty());
    assert_eq!(
        app.body_source(FloatOwner::Annotation(parent)),
        Some("原文")
    );
}
