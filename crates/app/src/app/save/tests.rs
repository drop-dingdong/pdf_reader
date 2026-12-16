use super::*;
use crate::app::replay::samples::Sample;
use std::fs;

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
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

fn reader() -> PdfReaderApp {
    PdfReaderApp::new_headless(
        crate::clock::Clock::system(),
        crate::diag::diagnostics_for_tests(),
        None,
    )
}

#[test]
fn failed_open_preserves_saved_revision_and_undo() {
    let _guard = crate::pdfium_test_lock();
    let dir = Scratch::new();
    let mut app = reader();
    app.document_path = Some(dir.0.join("original.pdf"));
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    app.reset_save_point(false);
    let token = app.document_load_token;
    app.open(&dir.0.join("missing.pdf"), None);
    assert!(app.error.is_some());
    assert_eq!(token, app.document_load_token);
    assert!(app.history.can_undo());
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    assert!(app.changes().pdf);
    app.undo_edit();
    assert!(!app.changes().pdf);
    assert_eq!(app.annotations.iter().count(), 1);
}

#[test]
fn save_as_failure_keeps_session_and_retry_writes_a_reopenable_copy() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Preview.write(&dir.0).unwrap();
    let copy = Sample::Many.write(&dir.0).unwrap();
    let old_pdf = fs::read(&copy).unwrap();
    let notes = persist::sidecar_path(&pdf);
    let dest = persist::sidecar_path(&copy);
    let mut app = reader();
    app.open(&pdf, None);
    app.save_in_place_now().unwrap(); // v2 → v5
    let original = fs::read(&notes).unwrap();
    let before = app.custom_previews[0].clone();
    let mut after = before.clone();
    after.rect.x += 25.0;
    let x = after.rect.x;
    app.apply_edit(
        AppEdit::ReplacePreview {
            key: PreviewKey {
                page: before.page,
                id: before.id,
            },
            before: Arc::new(before),
            after: Arc::new(after),
        },
        true,
    );
    assert!(app.changes().data);
    fs::create_dir(&dest).unwrap();
    assert!(app
        .save_as_to(
            copy.clone(),
            CopyOptions {
                overwrite: true,
                ..Default::default()
            }
        )
        .is_err());
    assert_eq!(fs::read(&copy).unwrap(), old_pdf);
    assert_eq!(fs::read(&notes).unwrap(), original);
    assert_eq!(app.document_path.as_ref(), Some(&pdf));
    assert!(app.session.is_some() && app.history.can_undo() && app.changes().data);
    fs::remove_dir(&dest).unwrap();

    // 同长度外部修改也必须识别。另存为只写新文件，不能覆盖外部编辑。
    let changed = String::from_utf8(original)
        .unwrap()
        .replace("回放预览", "外部修改");
    fs::write(&notes, &changed).unwrap();
    assert!(app.save_in_place_now().is_err());
    assert!(app.changes().data);
    app.open_save_as_dialog();
    assert!(!app.save_flow.copy_options.write_original);
    app.save_as_to(
        copy.clone(),
        CopyOptions {
            write_original: false,
            overwrite: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(!app.is_dirty());
    assert_eq!(fs::read_to_string(&notes).unwrap(), changed);
    assert_eq!(app.document_path.as_ref(), Some(&copy));
    app.open(&copy, None);
    assert_eq!(app.custom_previews[0].rect.x, x);
    assert_eq!(app.custom_previews[0].title, "回放预览");
    assert!(!app.is_dirty());

    for bad in ["{bad", r#"{"version":99}"#] {
        fs::write(&notes, bad).unwrap();
        app.open(&pdf, None);
        assert!(app.sidecar_base.is_err());
        add_text_preview(&mut app, "不能覆盖损坏存档");
        assert!(app
            .save_as_to(
                pdf.clone(),
                CopyOptions {
                    overwrite: true,
                    ..Default::default()
                }
            )
            .is_err());
        assert_eq!(fs::read_to_string(&notes).unwrap(), bad);
        app.open(&copy, None);
        assert!(app
            .save_as_to(
                pdf.clone(),
                CopyOptions {
                    write_original: false,
                    overwrite: true,
                    ..Default::default()
                }
            )
            .is_err());
        assert_eq!(fs::read_to_string(&notes).unwrap(), bad);
    }
}

#[test]
fn rollback_restores_existing_and_removes_new_files_if_reopen_fails() {
    let dir = Scratch::new();
    let old = dir.0.join("old");
    let new = dir.0.join("new");
    fs::write(&old, "before").unwrap();
    let a = StagedFile::notes(&old, Some("before".into()), "after", true).unwrap();
    let b = StagedFile::notes(&new, None, "created", false).unwrap();
    let result = commit(vec![a, b], || {
        assert_eq!(fs::read_to_string(&old).unwrap(), "after");
        assert!(new.exists());
        Err("重开失败".into())
    });
    assert_eq!(result.unwrap_err(), "重开失败");
    assert!(!new.exists());
    assert_eq!(fs::read_to_string(&old).unwrap(), "before");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn missing_second_stage_never_deletes_target_or_commits_first_file() {
    let dir = Scratch::new();
    let a = dir.0.join("a");
    let b = dir.0.join("b");
    fs::write(&a, "old").unwrap();
    fs::write(&b, "pdf").unwrap();
    let first = StagedFile::notes(&a, Some("old".into()), "modified", false).unwrap();
    let second = StagedFile::pdf(&b, true, false).unwrap();
    assert!(commit(vec![first, second], || panic!("不得重开")).is_err());
    assert_eq!(fs::read_to_string(a).unwrap(), "old");
    assert_eq!(fs::read_to_string(b).unwrap(), "pdf");
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 2);
}

#[test]
fn notes_are_rechecked_before_commit_and_backup_keeps_old_contents() {
    let dir = Scratch::new();
    let path = dir.0.join("data");
    let staged = StagedFile::notes(&path, None, "local", false).unwrap();
    fs::write(&path, "external").unwrap();
    assert!(commit(vec![staged], || Ok(())).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    let staged = StagedFile::notes(&path, Some("external".into()), "local", true).unwrap();
    let backups = commit(vec![staged], || Ok(())).unwrap();
    assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "external");
    assert_eq!(fs::read_to_string(&path).unwrap(), "local");
    fs::remove_file(&path).unwrap();
    assert!(StagedFile::notes(&path, Some("local".into()), "new", false).is_err());
}

#[test]
fn rollback_preserves_recovery_copy_if_another_writer_changed_the_target() {
    let dir = Scratch::new();
    let target = dir.0.join("notes");
    fs::write(&target, "before").unwrap();
    let staged = StagedFile::notes(&target, Some("before".into()), "saved", false).unwrap();
    let error = commit(vec![staged], || {
        fs::write(&target, "external change").unwrap();
        Err("重开失败".into())
    })
    .unwrap_err();
    assert_eq!(fs::read_to_string(&target).unwrap(), "external change");
    let backup = fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|path| path != &target)
        .unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), "before");
    assert!(error.contains(&backup.display().to_string()));
}

fn add_text_preview(app: &mut PdfReaderApp, text: &str) {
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

#[test]
fn damaged_source_rejects_ctrl_s_but_copy_recovers_new_preview() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&source);
    let target = dir.0.join("recovered.pdf");
    fs::write(&notes, "{bad").unwrap();
    let mut app = reader();
    app.open(&source, None);
    assert!(app.message.contains("已保护原数据文件"));
    add_text_preview(&mut app, "测试数据123");
    app.save_all();
    assert!(app.message.contains("已保护原数据文件"));
    assert!(app.changes().data && !app.changes().pdf);
    assert_eq!(fs::read_to_string(&notes).unwrap(), "{bad");
    app.open_save_as_dialog();
    let options = app.save_flow.copy_options;
    assert!(!options.write_original && options.write_target);
    app.save_as_to(target.clone(), options).unwrap();
    assert!(!app.is_dirty());
    assert_eq!(fs::read_to_string(&notes).unwrap(), "{bad");
    let mut reopened = reader();
    reopened.open(&target, None);
    assert_eq!(
        reopened.custom_previews[0].text.as_deref(),
        Some("测试数据123")
    );
    assert!(!reopened.is_dirty());
}

#[test]
fn copy_options_and_pending_switch_follow_the_written_notes() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let ctx = egui::Context::default();
    for write_original in [false, true] {
        for write_target in [false, true] {
            let dir = Scratch::new();
            let pdf = Sample::A4.write(&dir.0).unwrap();
            let copy = dir.0.join("copy.pdf");
            let next = dir.0.join("next.pdf");
            let mut app = reader();
            app.open(&pdf, None);
            add_text_preview(&mut app, "待保存");
            app.request_open(next.clone());
            assert!(app.save_flow.pending_action.is_some());
            app.save_as_to(
                copy.clone(),
                CopyOptions {
                    write_original,
                    write_target,
                    overwrite: false,
                },
            )
            .unwrap();
            assert_eq!(persist::sidecar_path(&pdf).exists(), write_original);
            assert_eq!(persist::sidecar_path(&copy).exists(), write_target);
            assert_eq!(
                app.changes(),
                Changes {
                    pdf: false,
                    data: !write_target
                }
            );
            app.resume_after_save(&ctx);
            if !write_target {
                assert!(app.pending_open.is_none());
                assert!(app.save_flow.pending_action_error.is_some());
                assert!(app.save_flow.pending_action.is_some());
                app.save_in_place_now().unwrap();
                app.resume_after_save(&ctx);
            }
            assert_eq!(app.pending_open, Some(next));
            assert!(app.save_flow.pending_action.is_none());
            assert!(!app.is_dirty());
            let mut reopened = reader();
            reopened.open(&copy, None);
            assert_eq!(reopened.custom_previews[0].text.as_deref(), Some("待保存"));
        }
    }
}

#[test]
fn repair_only_change_warns_on_close_and_rejects_external_pdf_conflict() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    app.annotation_pdf.repair_needed = true;
    app.save_flow.pending_action = Some(PendingAction {
        kind: PendingActionKind::Quit,
    });
    // 变更时间戳和文件长度，不改写 PDFium 正在读取的原文件。
    fs::rename(&pdf, dir.0.join("before.pdf")).unwrap();
    fs::write(&pdf, "external").unwrap();
    let ctx = egui::Context::default();
    let mut shown = false;
    for _ in 0..3 {
        let output = ctx.run_ui(Default::default(), |_| app.draw_pending_action_dialog(&ctx));
        shown |= output.shapes.iter().any(|item| {
            matches!(&item.shape, egui::Shape::Text(t)
            if t.galley.text().contains("原 PDF 已被其他程序修改"))
        });
        output.drop_without_applying_deltas();
    }
    assert!(shown, "自动修复注释也会写 PDF，关闭前必须提示外部冲突");
    assert!(app.save_in_place_now().is_err());
    assert!(app.changes().pdf);
    assert_eq!(fs::read_to_string(&pdf).unwrap(), "external");
}

#[test]
fn closing_after_copy_without_notes_waits_for_save_and_preserves_backup() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Preview.write(&dir.0).unwrap();
    let copy = dir.0.join("copy.pdf");
    let notes = persist::sidecar_path(&pdf);
    let mut app = reader();
    app.open(&pdf, None);
    assert!(app.changes().data, "旧版存档待迁移");
    app.backup_before_inplace = true;
    let original = fs::read(&notes).unwrap();
    app.save_in_place_now().unwrap();
    let backup = fs::read_dir(&dir.0)
        .unwrap()
        .filter_map(|entry| entry.ok())
        .find(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with("preview.pdf.json.bak-")
        })
        .expect("启用备份后应保留原 JSON");
    assert_eq!(fs::read(backup.path()).unwrap(), original);
    assert!(!app.is_dirty());
    add_text_preview(&mut app, "关闭前的笔记");
    app.save_flow.pending_action = Some(PendingAction {
        kind: PendingActionKind::Quit,
    });
    app.save_as_to(
        copy.clone(),
        CopyOptions {
            write_original: false,
            write_target: false,
            overwrite: false,
        },
    )
    .unwrap();
    let ctx = egui::Context::default();
    let output = ctx.run_ui(Default::default(), |_| {
        app.resume_after_save(&ctx);
        assert!(app.save_flow.pending_action.is_some());
        assert!(!app.save_flow.closing_after_decision);
        app.save_in_place_now().unwrap();
        app.resume_after_save(&ctx);
    });
    output.drop_without_applying_deltas();
    assert!(app.save_flow.closing_after_decision);
    let mut reopened = reader();
    reopened.open(&copy, None);
    assert_eq!(
        reopened.custom_previews.last().unwrap().text.as_deref(),
        Some("关闭前的笔记")
    );
}

#[test]
fn save_dialog_offers_copy_choices_only_for_a_different_path() {
    fn labels(app: &mut PdfReaderApp, ctx: &egui::Context) -> String {
        let mut labels = String::new();
        for _ in 0..3 {
            let output = ctx.run_ui(Default::default(), |_| app.draw_save_as_dialog(ctx));
            labels.clear();
            for item in &output.shapes {
                if let egui::Shape::Text(text) = &item.shape {
                    labels.push_str(text.galley.text());
                }
            }
            output.drop_without_applying_deltas();
        }
        labels
    }

    let dir = Scratch::new();
    let mut app = reader();
    let ctx = egui::Context::default();
    let pdf = dir.0.join("original.pdf");
    app.document_path = Some(pdf.clone());
    add_text_preview(&mut app, "待保存");
    app.open_save_as_dialog_at(pdf);
    let same_path = labels(&mut app, &ctx);
    assert!(same_path.contains("原地保存"));
    assert!(same_path.contains("original.pdf.json"));
    assert!(!same_path.contains("写入新 PDF 的数据文件"));
    app.save_flow.save_as = Some(dir.0.join("copy").to_string_lossy().into_owned());
    let copy = labels(&mut app, &ctx);
    assert!(copy.contains("写入原 PDF 的数据文件"));
    assert!(copy.contains("写入新 PDF 的数据文件"));
    assert!(copy.contains("copy.pdf.json"));
    assert!(copy.contains("保存副本并切换"));
}
