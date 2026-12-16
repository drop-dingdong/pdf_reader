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
                snapshot: None,
                body_size: DEFAULT_CUSTOM_TEXT_BODY,
                scale: 1.0,
                image_id: new_image_id("preview"),
                image_revision: 0,
            }),
        },
        true,
    );
}
