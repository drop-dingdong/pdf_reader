use super::*;
use crate::app::{
    replay::samples::Sample,
    test_support::{add_text_preview, click, finish_saving, reader, Scratch},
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
        click(app, &ctx, "备份并重新建立");
        finish_saving(app, &ctx);
        assert_eq!(fs::read_to_string(notes).unwrap(), "changed");
        assert!(app.sidecar_base.skipped() && app.changes().data);
        fs::write(notes, original).unwrap();
        app.request_rebuild();
        click(app, &ctx, "备份并重新建立");
        finish_saving(app, &ctx);
        assert_eq!(backups(notes), [original]);
        assert_eq!(fs::read(pdf).unwrap(), bytes);
        assert!(app.changes().pdf && !app.changes().data);
        assert!(app.save_confirmed(SavePlan::Rebuild).is_err());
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
        assert!(app.sidecar_prompt.is_none() && app.save_confirmed(SavePlan::Rebuild).is_err());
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

const ENCRYPTED_PDF: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test_samples/annotation-encrypted.pdf"
));
const ENCRYPTED_NOTES: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test_samples/encrypted-preview.json"
));

fn with_encrypted(notes: Option<&str>, test: impl FnOnce(&mut PdfReaderApp, &Path, &Path)) {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("book.pdf");
    let path = persist::sidecar_path(&pdf);
    fs::write(&pdf, ENCRYPTED_PDF).unwrap();
    if let Some(notes) = notes {
        fs::write(&path, notes).unwrap();
    }
    let mut app = reader();
    app.open(&pdf, Some("reader"));
    assert!(app.error.is_none(), "{:?}", app.error);
    test(&mut app, &pdf, &path);
    assert_eq!(fs::read(pdf).unwrap(), ENCRYPTED_PDF);
}

#[test]
fn encrypted_previews_persist_after_consent_without_modifying_pdf() {
    with_encrypted(Some(ENCRYPTED_NOTES), |app, pdf, notes| {
        assert_eq!(app.custom_previews.len(), 2, "{}", app.message);
        assert!(!app.annotation_page_writable(PageIndex::FIRST));
        let text = app.custom_previews[0].key();
        let image = app.custom_previews[1].key();
        let page = PageIndex::FIRST;
        assert_eq!(app.link_marks[0][0], Some((page, 0)));
        let ctx = egui::Context::default();
        for kind in [CustomKind::Text, CustomKind::Image] {
            app.enter_pin(kind);
            assert_eq!(app.interaction.pin(), Some(kind));
        }
        for target in [
            CaptureTarget::Custom(image),
            CaptureTarget::DestMark(page, 0),
        ] {
            app.enter_capture(CaptureState {
                rect: None,
                anchor: None,
                target,
            });
            assert!(app.interaction.capturing());
            app.interaction.resume_reading();
        }
        app.activate_custom_preview(text, None);
        app.follow_float_link("pd-float://preview/custom-encrypted");
        assert_eq!(app.floats[1].custom_key(), Some(image));
        let owner = FloatOwner::Custom(text);
        app.open_body_editor(owner, "改后正文".into(), None, &ctx);
        assert!(app.save_body_draft());
        assert_eq!(app.body_source(owner), Some("改后正文"));
        app.editing_title = Some((image, "新标题".into()));
        assert!(app.commit_preview_title());
        app.add_test_float();
        app.floats[2].origin = Some((page, 0));
        let size = egui::vec2(420., 190.);
        for window in &mut app.floats {
            window.body = size;
        }
        let mut input = egui::RawInput::default();
        input.events.push(egui::Event::Key {
            key: egui::Key::S,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: egui::Modifiers::CTRL,
        });
        crate::app::test_support::frame(app, &ctx, input);
        assert!(app.save_flow.pending_in_place && app.is_dirty());
        assert!(app.save_in_place_now().unwrap_err().contains("明文"));
        click(app, &ctx, "以后不再提示");
        click(app, &ctx, "取消");
        assert!(app.needs_plaintext_warning() && !app.save_flow.remember_plaintext);
        assert_eq!(fs::read_to_string(notes).unwrap(), ENCRYPTED_NOTES);
        app.save_all();
        click(app, &ctx, "继续保存");
        finish_saving(app, &ctx);
        assert!(
            !app.is_dirty() && !app.needs_plaintext_warning(),
            "{:?}",
            app.save_flow.in_place_error
        );
        assert_eq!(app.floats.len(), 3);
        app.delete_custom_preview(image);
        app.undo_edit();
        assert!(!app.is_dirty());
        add_text_preview(app, "继续记录");
        app.save_all();
        assert!(!app.is_dirty() && !app.save_flow.pending_in_place);
        app.open(pdf, Some("reader"));
        assert!(app.needs_plaintext_warning());
        assert_eq!(app.custom_previews.len(), 3);
        assert_eq!(app.body_source(owner), Some("改后正文"));
        assert_eq!(app.custom_previews[1].title, "新标题");
        assert_eq!(app.custom_previews[1].body_size, size);
        assert_eq!(app.dest_marks[0][0].body_size, size);
        app.open_save_as_dialog();
        assert!(app.save_flow.save_as.is_none());
        let copy = pdf.with_file_name("copy.pdf");
        assert!(app
            .save_as_to(copy.clone(), CopyOptions::default())
            .is_err());
        assert!(!copy.exists());
    });
}

#[test]
fn encrypted_first_save_on_switch_warns_and_remembers_only_after_success() {
    with_encrypted(None, |app, pdf, notes| {
        let ctx = egui::Context::default();
        let other = Sample::A4.write(pdf.parent().unwrap()).unwrap();
        app.save_all();
        assert!(!app.save_flow.pending_in_place && !notes.exists());
        add_text_preview(app, "切换前的笔记");
        app.request_open(other.clone());
        prompt_frame(app, &ctx, None);
        let labels = prompt_frame(app, &ctx, None);
        assert!(
            labels.contains("明文保存") && !labels.contains("另存为"),
            "{labels}"
        );
        click(app, &ctx, "以后不再提示");
        fs::write(notes, "external").unwrap();
        click(app, &ctx, "保存并继续");
        finish_saving(app, &ctx);
        assert!(app.is_dirty() && app.needs_plaintext_warning());
        assert_eq!(app.document_path.as_deref(), Some(pdf));
        assert_eq!(fs::read_to_string(notes).unwrap(), "external");
        fs::remove_file(notes).unwrap();
        click(app, &ctx, "以后不再提示");
        click(app, &ctx, "保存并继续");
        finish_saving(app, &ctx);
        prompt_frame(app, &ctx, None);
        assert!(app.opening.is_some());
        assert_eq!(app.document_path.as_deref(), Some(pdf));
        crate::app::test_support::finish_opening(app, &ctx);
        assert_eq!(app.document_path.as_ref(), Some(&other));
        assert!(app.settings.save.skip_plaintext_warning);
        assert!(!app.settings.to_json().contains("\"reader\""));
        assert!(!fs::read_to_string(notes).unwrap().contains("\"reader\""));
        app.open(pdf, Some("reader"));
        assert!(!app.needs_plaintext_warning());
        assert_eq!(app.custom_previews[0].text.as_deref(), Some("切换前的笔记"));
        add_text_preview(app, "检测外部冲突");
        let old = fs::read(notes).unwrap();
        fs::write(pdf, b"replacement").unwrap();
        app.save_all();
        assert!(app.is_dirty() && !app.message.contains("另存为"));
        assert_eq!(fs::read(notes).unwrap(), old);
        fs::write(pdf, ENCRYPTED_PDF).unwrap();
        app.save_all();
        assert!(!app.is_dirty());
    });
}

#[test]
fn encrypted_migration_relink_and_rebuild_require_plaintext_consent() {
    let legacy = ENCRYPTED_NOTES
        .lines()
        .filter(|s| !s.contains("pdf_sha256"))
        .collect::<Vec<_>>()
        .join("\n")
        .replace("\"version\": 6", "\"version\": 5");
    with_encrypted(Some(&legacy), |app, _, notes| {
        assert!(app.is_dirty() && app.message.contains("没有 PDF 指纹"));
        app.save_all();
        assert_eq!(fs::read_to_string(notes).unwrap(), legacy);
        let ctx = egui::Context::default();
        click(app, &ctx, "继续保存");
        finish_saving(app, &ctx);
        let loaded = persist::load(&fs::read_to_string(notes).unwrap()).unwrap();
        assert_eq!(
            loaded.pdf_sha256,
            Some(persist::PdfSha256::compute(ENCRYPTED_PDF))
        );
    });
    let mismatch = persist::load(ENCRYPTED_NOTES)
        .unwrap()
        .data
        .to_json(&persist::PdfSha256::compute(b"other"));
    for decision in [Decision::Load, Decision::Skip] {
        with_encrypted(Some(&mismatch), |app, pdf, notes| {
            assert!(app.sidecar_prompt.is_some());
            app.resolve_sidecar(decision);
            let ctx = egui::Context::default();
            let expected = if matches!(decision, Decision::Load) {
                assert!(app.sidecar_base.relinking() && app.is_dirty());
                app.save_all();
                click(app, &ctx, "继续保存");
                finish_saving(app, &ctx);
                2
            } else {
                assert!(app.sidecar_base.skipped() && !app.is_dirty());
                add_text_preview(app, "重建后");
                app.request_rebuild();
                prompt_frame(app, &ctx, None);
                assert!(prompt_frame(app, &ctx, None).contains("明文保存"));
                click(app, &ctx, "取消");
                assert!(backups(notes).is_empty() && app.is_dirty());
                app.save_all();
                click(app, &ctx, "备份并重新建立");
                finish_saving(app, &ctx);
                1
            };
            assert_eq!(backups(notes), [mismatch.as_str()]);
            assert!(!app.is_dirty());
            app.open(pdf, Some("reader"));
            assert!(app.sidecar_prompt.is_none());
            assert_eq!(app.custom_previews.len(), expected);
        });
    }
}

#[test]
fn encrypted_broken_sidecar_protects_notes_without_a_save_as_escape() {
    with_encrypted(Some("{"), |app, _, notes| {
        assert!(app.message.contains("已保护") && !app.message.contains("另存为"));
        app.enter_pin(CustomKind::Text);
        assert!(app.interaction.pin().is_none());
        add_text_preview(app, "不可写");
        app.request_rebuild();
        assert!(!app.is_dirty() && app.sidecar_prompt.is_none());
        assert!(app.custom_previews.is_empty());
        assert_eq!(fs::read_to_string(notes).unwrap(), "{");
    });
}

#[test]
fn encrypted_close_requires_explicit_rebuild_after_skipping_notes() {
    let mismatch = persist::load(ENCRYPTED_NOTES)
        .unwrap()
        .data
        .to_json(&persist::PdfSha256::compute(b"other"));
    with_encrypted(Some(&mismatch), |app, _, notes| {
        app.skip_sidecar();
        add_text_preview(app, "关闭前的笔记");
        let ctx = egui::Context::default();
        assert!(app.defer_document_action(PendingActionKind::Quit));
        prompt_frame(app, &ctx, None);
        let labels = prompt_frame(app, &ctx, None);
        assert!(
            labels.contains("明文保存") && labels.contains("备份并重建后继续"),
            "{labels}"
        );
        prompt_frame(app, &ctx, Some(egui::Key::Escape));
        assert!(app.is_dirty() && app.save_flow.pending_action.is_none());
        assert_eq!(fs::read_to_string(notes).unwrap(), mismatch);
        assert!(app.defer_document_action(PendingActionKind::Quit));
        click(app, &ctx, "备份并重建后继续");
        finish_saving(app, &ctx);
        assert!(!app.is_dirty() && app.save_flow.closing_after_decision);
        assert_eq!(backups(notes), [mismatch.as_str()]);
        assert!(fs::read_to_string(notes).unwrap().contains("关闭前的笔记"));
    });
}
