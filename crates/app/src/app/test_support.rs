use super::*;
use std::fs;

pub(super) struct Scratch(pub(super) PathBuf);

impl Scratch {
    pub(super) fn new() -> Self {
        let path = crate::export::staging_path_for(
            &std::env::temp_dir().join(format!("save-{}", std::process::id())),
        );
        fs::create_dir(&path).unwrap();
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

pub(super) fn reader() -> PdfReaderApp {
    PdfReaderApp::new_headless(
        crate::clock::Clock::system(),
        crate::diag::diagnostics_for_tests(),
        None,
    )
}

pub(super) fn add_text_preview(app: &mut PdfReaderApp, text: &str) {
    let page = PageIndex::FIRST;
    let id = app.allocate_preview_id(page);
    let point = Point::new(40.0, 60.0);
    app.apply_edit(
        AppEdit::AddPreview {
            key: PreviewKey { page, id },
            position: app.custom_previews.len(),
            preview: Arc::new(CustomPreview {
                id,
                page,
                point,
                rect: crate::view::zero_rect_at(point),
                kind: CustomKind::Text,
                title: "保存测试".to_owned(),
                text: Some(text.to_owned()),
                fallback: None,
                body_size: DEFAULT_CUSTOM_TEXT_BODY,
                scale: 1.0,
                image_id: new_image_id("preview"),
                image_revision: 0,
            }),
        },
        true,
    );
}

pub(super) fn frame(app: &mut PdfReaderApp, ctx: &egui::Context, input: egui::RawInput) -> bool {
    let output = ctx.run_ui(input, |ui| app.frame(ui));
    let stopped = output.viewport_output.values().any(|v| {
        v.commands
            .iter()
            .any(|cmd| matches!(cmd, egui::ViewportCommand::CancelClose))
    });
    output.drop_without_applying_deltas();
    stopped
}

// 在连续帧中点击实际绘制的按钮或菜单项。
pub(super) fn click(app: &mut PdfReaderApp, ctx: &egui::Context, label: &str) {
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

/// 只驱动等待帧，完成后不再向新会话提交输入。
pub(super) fn finish_opening(app: &mut PdfReaderApp, ctx: &egui::Context) {
    let start = std::time::Instant::now();
    while app.opening.is_some() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(10),
            "后台打开超时"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
        frame(app, ctx, Default::default());
    }
}

pub(super) fn finish_saving(app: &mut PdfReaderApp, ctx: &egui::Context) {
    assert!(app.saving.is_some(), "界面未启动后台保存");
    let start = std::time::Instant::now();
    while app.saving.is_some() {
        assert!(
            start.elapsed() < std::time::Duration::from_secs(30),
            "后台保存超时"
        );
        std::thread::sleep(std::time::Duration::from_millis(1));
        frame(app, ctx, Default::default());
    }
}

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

pub(super) fn drop_pdf(path: &std::path::Path) -> egui::RawInput {
    egui::RawInput {
        dropped_files: vec![Arc::new(DropPath(path.to_owned()))],
        ..Default::default()
    }
}

pub(super) fn close() -> egui::RawInput {
    let mut input = egui::RawInput::default();
    input
        .viewports
        .get_mut(&egui::ViewportId::ROOT)
        .unwrap()
        .events
        .push(egui::ViewportEvent::Close);
    input
}
