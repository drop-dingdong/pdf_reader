use super::*;
use crate::app::replay::samples::Sample;
use crate::app::test_support::{add_text_preview, click, finish_opening, frame, reader, Scratch};
use crate::clock::Clock;

fn key(key: egui::Key, modifiers: egui::Modifiers) -> egui::RawInput {
    egui::RawInput {
        events: vec![egui::Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }],
        ..Default::default()
    }
}

fn labels(app: &mut PdfReaderApp, ctx: &egui::Context) -> String {
    let output = ctx.run_ui(Default::default(), |ui| app.frame(ui));
    let mut labels = String::new();
    for shape in &output.shapes {
        if let egui::Shape::Text(t) = &shape.shape {
            labels.push_str(t.galley.text());
        }
    }
    output.drop_without_applying_deltas();
    labels
}

fn wait_until_ready(app: &PdfReaderApp) {
    let task = app.opening.as_ref().unwrap();
    let start = Instant::now();
    while !task.worker.as_ref().unwrap().is_finished() {
        assert!(start.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(1));
    }
}

#[test]
fn waiting_frames_are_modal_before_and_after_the_spinner_delay() {
    let clock = Clock::manual();
    let mut app =
        PdfReaderApp::new_headless(clock.clone(), crate::diag::diagnostics_for_tests(), None);
    let ctx = egui::Context::default();
    let (ready, ready_rx) = mpsc::channel();
    let (release, gate) = mpsc::channel();
    app.opening = Some(
        OpenTask::spawn("slow.pdf".into(), clock.now(), move |_, op, _| {
            op.enter(Stage::ScanWithAnnotations);
            ready.send(thread::current().id()).unwrap();
            let _ = gate.recv_timeout(Duration::from_secs(10));
            Err(CoreError::Cancelled)
        })
        .unwrap(),
    );
    assert_ne!(
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        thread::current().id()
    );
    app.request_open("other.pdf".into());
    assert!(app.pending_open.is_none());
    clock.advance(Duration::from_millis(199));
    assert!(!labels(&mut app, &ctx).contains("打开 PDF"));
    clock.advance(Duration::from_millis(1));
    // egui 首次显示 Area 时会先测量大小。
    labels(&mut app, &ctx);
    let visible = labels(&mut app, &ctx);
    assert!(
        visible.contains("正在解析页面") && visible.contains("slow.pdf"),
        "{visible}"
    );
    click(&mut app, &ctx, "取消打开");
    assert!(app.opening.as_ref().unwrap().control.cancelled());
    release.send(()).unwrap();
    finish_opening(&mut app, &ctx);
    assert!(app.error.is_none() && app.session.is_none());
    assert!(app.message.contains("已取消"));
}

#[test]
fn initial_path_waits_for_a_frame_and_stale_results_cannot_install() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let path = Sample::A4.write(&dir.0).unwrap();
    let ctx = egui::Context::default();
    let mut app = PdfReaderApp::with_clock(
        Clock::manual(),
        crate::diag::diagnostics_for_tests(),
        Some(path.clone()),
        Default::default(),
        None,
        None,
    );
    assert!(app.opening.is_none() && app.session.is_none());
    frame(&mut app, &ctx, Default::default());
    wait_until_ready(&app);
    assert!(app.session.is_none());
    std::fs::write(&path, b"changed").unwrap();
    finish_opening(&mut app, &ctx);
    assert!(app.session.is_none() && app.error.as_ref().unwrap().contains("已变化"));
    Sample::A4.write_to(&path).unwrap();
    app.request_open(path.clone());
    frame(&mut app, &ctx, Default::default());
    wait_until_ready(&app);
    frame(&mut app, &ctx, key(egui::Key::F, egui::Modifiers::COMMAND));
    assert_eq!(app.document_path.as_ref(), Some(&path));
    assert!(!app.search_open && app.opening.is_none() && app.error.is_none());
}

#[test]
fn failed_cancelled_and_closed_switches_protect_unsaved_edits() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Many.write(&dir.0).unwrap();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&a, None);
    let token = app.document_load_token;
    add_text_preview(&mut app, "保留旧笔记");
    app.request_open(dir.0.join("missing.pdf"));
    assert!(app.opening.is_none() && app.save_flow.pending_action.is_some());
    click(&mut app, &ctx, "不保存");
    finish_opening(&mut app, &ctx);
    assert!(app.error.as_ref().unwrap().contains("文件不存在"));
    app.start_open(b.clone(), None, &ctx);
    assert!(app.save_in_place_now().is_err());
    // 即使结果已经送达，取消仍优先。等待帧的 Ctrl+S 也不能作用到旧文档。
    wait_until_ready(&app);
    let mut cancel = key(egui::Key::Escape, egui::Modifiers::NONE);
    cancel
        .events
        .extend(key(egui::Key::S, egui::Modifiers::COMMAND).events);
    frame(&mut app, &ctx, cancel);
    assert!(app.opening.is_none());
    assert_eq!(app.document_load_token, token);
    assert!(!persist::sidecar_path(&a).exists());
    app.start_open(b, None, &ctx);
    let mut input = egui::RawInput::default();
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    assert!(frame(&mut app, &ctx, input));
    finish_opening(&mut app, &ctx);
    assert!(matches!(
        app.save_flow.pending_action,
        Some(PendingAction {
            kind: PendingActionKind::Quit
        })
    ));
    assert_eq!(app.document_path.as_ref(), Some(&a));
    assert!(app.is_dirty() && app.history.can_undo());
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("保留旧笔记"));
}

#[test]
fn password_retry_uses_the_same_background_path() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let encrypted = dir.0.join("encrypted.pdf");
    std::fs::write(
        &encrypted,
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../test_samples/annotation-encrypted.pdf"
        )),
    )
    .unwrap();
    let mut app = reader();
    let ctx = egui::Context::default();
    app.open(&a, None);
    app.start_open(encrypted.clone(), None, &ctx);
    finish_opening(&mut app, &ctx);
    assert_eq!(app.password_for.as_ref(), Some(&encrypted));
    app.password_input = "wrong".into();
    click(&mut app, &ctx, "打开");
    finish_opening(&mut app, &ctx);
    assert!(app.password_input.is_empty() && app.password_for.is_some());
    assert!(labels(&mut app, &ctx).contains("密码错误"));
    assert_eq!(app.document_path.as_ref(), Some(&a));
    app.password_input = "reader".into();
    click(&mut app, &ctx, "打开");
    finish_opening(&mut app, &ctx);
    assert!(app.password_input.is_empty() && app.password_for.is_none());
    assert_eq!(app.document_path.as_ref(), Some(&encrypted));
    assert!(app.annotation_pdf.encrypted);
}
