use super::*;
use crate::app::{
    replay::samples::Sample,
    test_support::{add_text_preview, reader, Scratch},
};
use std::fs;

fn with_mismatch(test: impl FnOnce(&mut PdfReaderApp, &Path, &Path, &str)) {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Preview.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&pdf);
    let mut app = reader();
    app.open(&pdf, None);
    add_text_preview(&mut app, "已有笔记");
    app.save_in_place_now().unwrap();
    let original = fs::read_to_string(&notes).unwrap();
    let mut bytes = fs::read(&pdf).unwrap();
    let index = bytes.windows(6).position(|s| s == b"Page 1").unwrap();
    bytes[index + 5] = b'9';
    fs::write(&pdf, bytes).unwrap();
    let mut app = reader();
    app.backup_before_inplace = false;
    test(&mut app, &pdf, &notes, &original);
}

fn backups(notes: &Path) -> Vec<String> {
    fs::read_dir(notes.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|f| f.file_name().to_string_lossy().contains(".json.bak-"))
        .map(|f| fs::read_to_string(f.path()).unwrap())
        .collect()
}

fn prompt_frame(app: &mut PdfReaderApp, ctx: &egui::Context, key: Option<egui::Key>) -> String {
    let mut input = egui::RawInput::default();
    if let Some(key) = key {
        for pressed in [true, false] {
            input.events.push(egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            });
        }
    }
    let output = ctx.run_ui(input, |ui| app.frame(ui));
    let mut labels = String::new();
    for item in &output.shapes {
        if let egui::Shape::Text(text) = &item.shape {
            labels.push_str(text.galley.text());
        }
    }
    output.drop_without_applying_deltas();
    labels
}

#[test]
fn relink_cancel_and_stale_choices_preserve_previous_session() {
    with_mismatch(|app, pdf, notes, original| {
        let other = Sample::A4.write(pdf.parent().unwrap()).unwrap();
        app.open(&other, None);
        add_text_preview(app, "仍在编辑");
        let token = app.document_load_token;
        app.open(pdf, None);
        assert!(app.save_in_place_now().is_err());
        let ctx = egui::Context::default();
        for _ in 0..2 {
            prompt_frame(app, &ctx, None);
        }
        let labels = prompt_frame(app, &ctx, None);
        assert!(labels.contains("文字预览 1 个，图片预览 1 个"), "{labels}");
        prompt_frame(app, &ctx, Some(egui::Key::Escape));
        assert!(app.sidecar_prompt.is_none());
        assert_eq!(fs::read_to_string(notes).unwrap(), original);
        app.open(pdf, None);
        fs::write(notes, format!("{original}\n")).unwrap();
        app.resolve_sidecar(Decision::Load);
        assert!(app.error.as_ref().unwrap().contains("确认期间"));
        app.open(pdf, None);
        fs::write(pdf, b"changed").unwrap();
        app.skip_sidecar();
        assert!(app.error.as_ref().unwrap().contains("确认期间"));
        assert_eq!(app.document_load_token, token);
        assert_eq!(app.document_path.as_ref(), Some(&other));
        assert!(app.is_dirty() && app.history.can_undo());
        assert_eq!(app.custom_previews[0].text.as_deref(), Some("仍在编辑"));
        app.undo_edit();
        assert!(!app.is_dirty());
    });
}

#[test]
fn relink_backs_up_once_only_after_explicit_save() {
    with_mismatch(|app, pdf, notes, original| {
        app.open(pdf, None);
        assert!(app.session.is_none());
        app.resolve_sidecar(Decision::Load);
        assert_eq!(app.custom_previews.len(), 2);
        add_text_preview(app, "撤销");
        app.undo_edit();
        assert!(app.changes().data && !app.changes().pdf);
        assert_eq!(fs::read_to_string(notes).unwrap(), original);
        assert!(backups(notes).is_empty());
        let bytes = fs::read(pdf).unwrap();
        fs::write(pdf, b"changed").unwrap();
        assert!(app.save_in_place_now().is_err());
        fs::write(pdf, &bytes).unwrap();
        fs::write(notes, format!("{original}\n")).unwrap();
        assert!(app.save_in_place_now().is_err());
        assert!(app.sidecar_base.relinking() && app.is_dirty());
        assert_eq!(fs::read_to_string(notes).unwrap(), format!("{original}\n"));
        assert!(backups(notes).is_empty());
        fs::write(notes, original).unwrap();
        app.save_in_place_now().unwrap();
        assert_eq!(backups(notes), [original]);
        assert!(!app.is_dirty() && !app.sidecar_base.relinking());
        assert_eq!(fs::read(pdf).unwrap(), bytes);
        app.open(pdf, None);
        assert!(app.sidecar_prompt.is_none() && !app.is_dirty());
        assert_eq!(app.custom_previews[1].text.as_deref(), Some("已有笔记"));
        add_text_preview(app, "正常编辑");
        app.save_in_place_now().unwrap();
        assert_eq!(backups(notes), [original]);
    });
}

#[test]
fn relink_copy_backs_up_only_when_syncing_original() {
    for sync in [false, true] {
        with_mismatch(|app, pdf, notes, original| {
            app.open(pdf, None);
            app.resolve_sidecar(Decision::Load);
            app.open_save_as_dialog();
            let mut options = app.save_flow.copy_options;
            assert!(!options.write_original && options.write_target);
            options.write_original = sync;
            let target = pdf.with_file_name("copy.pdf");
            app.save_as_to(target.clone(), options).unwrap();
            assert!(!app.is_dirty() && !app.sidecar_base.relinking());
            assert_eq!(app.document_path.as_ref(), Some(&target));
            assert_eq!(app.custom_previews.len(), 2);
            if sync {
                assert_eq!(backups(notes), [original]);
                assert_eq!(
                    fs::read(notes).unwrap(),
                    fs::read(persist::sidecar_path(&target)).unwrap()
                );
            } else {
                assert!(backups(notes).is_empty());
                assert_eq!(fs::read_to_string(notes).unwrap(), original);
            }
        });
    }
}

#[test]
fn relink_default_skip_requires_separate_rebuild_and_preserves_pdf_edits() {
    with_mismatch(|app, pdf, notes, original| {
        let bytes = fs::read(pdf).unwrap();
        app.open(pdf, None);
        let ctx = egui::Context::default();
        for _ in 0..3 {
            prompt_frame(app, &ctx, None);
        }
        prompt_frame(app, &ctx, Some(egui::Key::Enter));
        assert!(app.sidecar_base.skipped() && !app.is_dirty());
        assert!(app.custom_previews.is_empty());
        add_text_preview(app, "新笔记");
        app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
        assert!(app.save_in_place_now().is_err());
        app.request_rebuild();
        app.resolve_sidecar(Decision::Cancel);
        assert_eq!(fs::read_to_string(notes).unwrap(), original);
        app.request_rebuild();
        fs::write(notes, "changed").unwrap();
        app.resolve_sidecar(Decision::Rebuild);
        assert_eq!(fs::read_to_string(notes).unwrap(), "changed");
        assert!(app.sidecar_base.skipped() && app.changes().data);
        fs::write(notes, original).unwrap();
        app.request_rebuild();
        app.resolve_sidecar(Decision::Rebuild);
        assert_eq!(backups(notes), [original]);
        assert_eq!(fs::read(pdf).unwrap(), bytes);
        assert!(app.changes().pdf && !app.changes().data);
        assert!(app.rebuild_sidecar().is_err());
        let loaded = persist::load(&fs::read_to_string(notes).unwrap()).unwrap();
        assert_eq!(loaded.data.custom_previews.len(), 1);
        assert_eq!(loaded.data.custom_texts[0].text.as_deref(), Some("新笔记"));
        assert_eq!(loaded.pdf_sha256, Some(persist::PdfSha256::compute(&bytes)));
    });
}

#[test]
fn relink_never_bypasses_page_validation() {
    with_mismatch(|app, pdf, notes, original| {
        let invalid = original.replace("\"page\": 0", "\"page\": 99");
        assert_ne!(original, invalid);
        fs::write(notes, &invalid).unwrap();
        app.open(pdf, None);
        assert!(app.session.is_some() && app.sidecar_prompt.is_none());
        assert!(app.message.contains("页码"));
        assert!(app.custom_previews.is_empty());
        app.request_rebuild();
        assert!(app.sidecar_prompt.is_none() && app.rebuild_sidecar().is_err());
        assert_eq!(fs::read_to_string(notes).unwrap(), invalid);
    });
}

#[test]
fn relink_and_annotation_writeback_bind_to_final_pdf_and_keep_old_notes() {
    // 单元测试进程无法处理 --writeback，需要显式提供 app 可执行文件。
    if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    with_mismatch(|app, pdf, notes, original| {
        let before = fs::read(pdf).unwrap();
        app.open(pdf, None);
        app.resolve_sidecar(Decision::Load);
        app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
        app.save_in_place_now().unwrap();
        let after = fs::read(pdf).unwrap();
        assert_ne!(before, after);
        assert_eq!(backups(notes), [original]);
        let loaded = persist::load(&fs::read_to_string(notes).unwrap()).unwrap();
        assert_eq!(loaded.pdf_sha256, Some(persist::PdfSha256::compute(&after)));
        app.open(pdf, None);
        assert!(app.sidecar_prompt.is_none() && !app.is_dirty());
        assert_eq!(app.annotations.len(), 1);
        assert_eq!(app.custom_previews.len(), 2);
    });
}
