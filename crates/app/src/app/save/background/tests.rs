use super::*;
use crate::app::replay::samples::Sample;
use crate::app::test_support::{
    add_text_preview, click, close, drop_pdf, finish_saving, frame, reader, Scratch,
};
use crate::clock::Clock;
use std::fs;

fn labels(app: &mut PdfReaderApp, ctx: &egui::Context) -> String {
    let output = ctx.run_ui(Default::default(), |ui| app.frame(ui));
    let mut text = String::new();
    for shape in &output.shapes {
        if let egui::Shape::Text(t) = &shape.shape {
            text.push_str(t.galley.text());
        }
    }
    output.drop_without_applying_deltas();
    text
}

#[test]
fn saving_blocks_input_and_defers_close_until_notes_commit() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&pdf);
    let clock = Clock::manual();
    let mut app =
        PdfReaderApp::new_headless(clock.clone(), crate::diag::diagnostics_for_tests(), None);
    let ctx = egui::Context::default();
    app.open(&pdf, None);
    let token = app.document_load_token;
    add_text_preview(&mut app, "后台笔记");
    let (notify, stages) = mpsc::channel();
    let mut op = Operation::new(DocumentAction::Notes, Some(notify));
    let job = app
        .prepare_save(
            pdf.clone(),
            SavePlan::InPlace(app.in_place_writes()),
            false,
            &mut op,
        )
        .unwrap()
        .unwrap();
    let (release, gate) = mpsc::channel();
    let worker = thread::spawn(move || {
        gate.recv_timeout(Duration::from_secs(10)).unwrap();
        Completion::run(job, op)
    });
    app.saving = Some(SaveTask {
        origin: SaveOrigin::Quick,
        target: pdf.clone(),
        action: DocumentAction::Notes,
        remember: None,
        started: clock.now(),
        stages,
        stage: Stage::Prepare,
        worker: Some(worker),
        close: false,
    });
    clock.advance(Duration::from_millis(199));
    assert!(!labels(&mut app, &ctx).contains("保存自定义数据"));
    clock.advance(Duration::from_millis(1));
    labels(&mut app, &ctx);
    assert!(labels(&mut app, &ctx).contains("保存自定义数据"));
    let mut hidden = close();
    hidden
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .minimized = Some(true);
    let output = ctx.run_logic(&hidden, |ctx| app.guard_save_close(ctx));
    let commands = &output.viewport_commands[&egui::ViewportId::ROOT];
    assert!(commands.contains(&egui::ViewportCommand::CancelClose));
    assert!(commands.contains(&egui::ViewportCommand::RequestPaintWhileHidden));
    let mut input = close();
    input.dropped_files = drop_pdf(&dir.0.join("other.pdf")).dropped_files;
    for key in [egui::Key::S, egui::Key::Z, egui::Key::Escape] {
        input.events.push(egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        });
    }
    assert!(frame(&mut app, &ctx, input));
    assert!(frame(&mut app, &ctx, close()));
    assert!(app.saving.as_ref().unwrap().close);
    assert!(app.pending_open.is_none() && app.opening.is_none());
    assert!(app.is_dirty() && !app.save_flow.closing_after_decision);
    assert!(app.save_in_place_now().is_err() && !notes.exists());
    release.send(()).unwrap();
    finish_saving(&mut app, &ctx);
    assert!(app.save_flow.closing_after_decision && !app.is_dirty());
    assert_eq!(token, app.document_load_token);
    assert!(fs::read_to_string(notes).unwrap().contains("后台笔记"));
}

#[test]
fn failed_save_on_close_retains_edits_and_retry() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&pdf, None);
    add_text_preview(&mut app, "重试");
    let notes = persist::sidecar_path(&pdf);
    fs::write(&notes, "external").unwrap();
    app.quick_save(Some(&ctx));
    assert!(frame(&mut app, &ctx, close()));
    if app.saving.is_some() {
        finish_saving(&mut app, &ctx);
    }
    assert!(app.message.contains("外部"), "{}", app.message);
    assert!(!app.save_flow.closing_after_decision && app.is_dirty());
    assert_eq!(fs::read_to_string(&notes).unwrap(), "external");
    fs::remove_file(&notes).unwrap();
    app.quick_save(Some(&ctx));
    finish_saving(&mut app, &ctx);
    assert!(!app.save_flow.closing_after_decision && !app.is_dirty());
    assert!(fs::read_to_string(notes).unwrap().contains("重试"));
}

#[test]
fn close_after_background_copy_without_notes_still_requires_a_decision() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&pdf, None);
    add_text_preview(&mut app, "仅在内存");
    app.open_save_as_dialog();
    let target = PathBuf::from(app.save_flow.save_as.as_ref().unwrap());
    app.save_flow.copy_options.write_target = false;
    app.save_flow.copy_options.write_original = false;
    click(&mut app, &ctx, "保存副本并切换");
    assert_eq!(app.document_path.as_ref(), Some(&pdf));
    assert!(app.saving.is_some());
    assert!(frame(&mut app, &ctx, close()));
    if app.saving.is_some() {
        finish_saving(&mut app, &ctx);
    }
    assert_eq!(app.document_path.as_ref(), Some(&target));
    assert!(app.changes().data && !app.save_flow.closing_after_decision);
    assert!(matches!(
        app.save_flow.pending_action,
        Some(PendingAction {
            kind: PendingActionKind::Quit
        })
    ));
    assert!(!persist::sidecar_path(&target).exists());
    click(&mut app, &ctx, "取消");
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("仅在内存"));
}
