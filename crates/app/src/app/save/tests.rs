mod batch;
mod identity;
mod integrity;
mod permissions;
mod restyle;
use super::*;
use crate::app::replay::samples::Sample;
use std::fs;

use crate::app::test_support::{add_text_preview, reader, Scratch};

fn commit(
    files: Vec<StagedFile>,
    source: Option<(&std::path::Path, &document::PdfSource)>,
    reopen: impl FnOnce() -> std::result::Result<(), String>,
) -> std::result::Result<Vec<PathBuf>, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    let mut op = Operation::new(DocumentAction::Save, Some(tx));
    let mut failed_reopen = false;
    let result = transaction::commit(files, source, &mut op, |_| {
        let result = reopen();
        failed_reopen = result.is_err();
        result
    });
    let stages = rx.try_iter().collect::<Vec<_>>();
    assert_eq!(stages.first(), Some(&Stage::Commit));
    if failed_reopen {
        assert_eq!(stages.last(), Some(&Stage::Rollback));
    }
    result.map(|(paths, ())| paths)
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
    app.save_in_place_now().unwrap(); // v2 → v6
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
    let confirmation = CopyVersion::capture(&copy).unwrap();
    fs::create_dir(&dest).unwrap();
    assert!(CopyVersion::capture(&copy).is_err());
    assert!(app
        .save_as_to(
            copy.clone(),
            CopyOptions {
                overwrite: Overwrite::Copy(confirmation),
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
            overwrite: Overwrite::Copy(CopyVersion::capture(&copy).unwrap()),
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
        assert!(app.sidecar_base.baseline().is_err());
        add_text_preview(&mut app, "不能覆盖损坏存档");
        assert!(app
            .save_as_to(
                pdf.clone(),
                CopyOptions {
                    overwrite: Overwrite::Original,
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
                    overwrite: Overwrite::Copy(CopyVersion::capture(&pdf).unwrap()),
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
    let result = commit(vec![a, b], None, || {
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
    let second = StagedFile::pdf(&b, Overwrite::Original, false).unwrap();
    assert!(commit(vec![first, second], None, || panic!("不得重开")).is_err());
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
    assert!(commit(vec![staged], None, || Ok(())).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "external");
    let staged = StagedFile::notes(&path, Some("external".into()), "local", true).unwrap();
    let backups = commit(vec![staged], None, || Ok(())).unwrap();
    assert_eq!(fs::read_to_string(&backups[0]).unwrap(), "external");
    assert_eq!(fs::read_to_string(&path).unwrap(), "local");
    fs::remove_file(&path).unwrap();
    assert!(StagedFile::notes(&path, Some("local".into()), "new", false).is_err());
}

#[test]
fn source_change_during_staging_does_not_install_notes() {
    let dir = Scratch::new();
    let source = dir.0.join("a.pdf");
    let notes = persist::sidecar_path(&source);
    fs::write(&source, b"original").unwrap();
    let snapshot = document::PdfSource::read(&source).unwrap();
    let staged = StagedFile::notes(&notes, None, "new", false).unwrap();
    fs::write(&source, b"replaced").unwrap();
    assert!(commit(vec![staged], Some((&source, &snapshot)), || panic!()).is_err());
    assert!(!notes.exists());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn rollback_preserves_recovery_copy_if_another_writer_changed_the_target() {
    let dir = Scratch::new();
    let target = dir.0.join("notes");
    fs::write(&target, "before").unwrap();
    let staged = StagedFile::notes(&target, Some("before".into()), "saved", false).unwrap();
    let error = commit(vec![staged], None, || {
        let stamp = pdf_file_stamp(&target).unwrap();
        fs::write(&target, "other").unwrap();
        fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(stamp.modified.unwrap())
            .unwrap();
        assert_eq!(pdf_file_stamp(&target).unwrap(), stamp);
        Err("重开失败".into())
    })
    .unwrap_err();
    assert_eq!(fs::read_to_string(&target).unwrap(), "other");
    let backup = fs::read_dir(&dir.0)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|path| path != &target)
        .unwrap();
    assert_eq!(fs::read_to_string(&backup).unwrap(), "before");
    assert!(error.contains(&backup.display().to_string()));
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
                    overwrite: Overwrite::Unconfirmed,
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
        assert!(!output.shapes.iter().any(|item| {
            matches!(&item.shape, egui::Shape::Text(t)
            if matches!(t.galley.text(), "覆盖保存…" | "保存并继续"))
        }));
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
            overwrite: Overwrite::Unconfirmed,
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
        reopened
            .custom_previews
            .values()
            .last()
            .unwrap()
            .text
            .as_deref(),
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
    app.save_flow.save_as = Some(pdf.display().to_string());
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

#[test]
fn timestamp_change_alone_allows_notes_and_reopen_rejects_another_pdf() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&a, None);
    let stamp = pdf_file_stamp(&a).unwrap();
    fs::File::options()
        .write(true)
        .open(&a)
        .unwrap()
        .set_modified(stamp.modified.unwrap() - std::time::Duration::from_secs(60))
        .unwrap();
    assert_ne!(pdf_file_stamp(&a).unwrap(), stamp);
    assert!(!app.pdf_conflict());
    add_text_preview(&mut app, "时间戳变化");
    app.save_in_place_now().unwrap();
    assert!(!app.is_dirty());

    // 暂存结果合法，但在接管会话之前目标被换成了另一份内容。
    let target = dir.0.join("replaced.pdf");
    fs::write(
        &target,
        backend_pdfium::fixtures::many_page_pdf(3, 350.0, 460.0),
    )
    .unwrap();
    let plan = SavePlan::Copy(CopyOptions {
        write_original: false,
        write_target: false,
        overwrite: Overwrite::Unconfirmed,
    });
    let error = app
        .reopen_after_save(&target, plan, "", document::PdfSource::read(&a).unwrap())
        .unwrap_err();
    assert!(error.to_string().contains("读取期间 PDF 发生变化"));
    assert_eq!(app.document_path.as_ref(), Some(&a));
    assert_eq!(app.custom_previews.len(), 1);
}

#[test]
fn same_stamp_replacement_blocks_notes_and_same_path_override() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&a);
    let mut app = reader();
    app.open(&a, None);
    add_text_preview(&mut app, "已保存");
    app.save_in_place_now().unwrap();
    let saved = fs::read(&notes).unwrap();
    add_text_preview(&mut app, "未保存");
    let original = fs::read(&a).unwrap();
    let stamp = pdf_file_stamp(&a).unwrap();
    let mut other = original.clone();
    let start = other.windows(6).position(|s| s == b"Page 1").unwrap();
    other[start + 5] = b'9';
    fs::write(&a, &other).unwrap();
    fs::File::options()
        .write(true)
        .open(&a)
        .unwrap()
        .set_modified(stamp.modified.unwrap())
        .unwrap();
    assert_eq!(pdf_file_stamp(&a).unwrap(), stamp);
    assert!(app.save_in_place_now().is_err());
    let compact = dir.0.join("compact.pdf");
    assert!(app
        .perform_compact(compact.clone())
        .unwrap_err()
        .contains("已被其他程序修改"));
    assert!(!compact.exists());
    assert!(app
        .save_as_to(
            a.clone(),
            CopyOptions {
                overwrite: Overwrite::Original,
                ..Default::default()
            }
        )
        .is_err());
    assert!(app
        .save_as_to(dir.0.join("unsafe.pdf"), CopyOptions::default())
        .is_err());
    assert_eq!(fs::read(&notes).unwrap(), saved);
    assert_eq!(fs::read(&a).unwrap(), other);
    assert!(app.is_dirty() && app.history.can_undo());
    assert!(app
        .session
        .as_mut()
        .unwrap()
        .page_text(PageIndex::FIRST)
        .unwrap()
        .text
        .contains("Page 1"));
    app.open_save_as_dialog();
    assert!(!app.save_flow.copy_options.write_original);
    let copy = dir.0.join("safe.pdf");
    app.save_as_to(copy.clone(), app.save_flow.copy_options)
        .unwrap();
    assert_eq!(fs::read(&copy).unwrap(), original);
    assert_eq!(fs::read(&notes).unwrap(), saved);
    assert!(!app.is_dirty());
    add_text_preview(&mut app, "副本新增");
    app.save_in_place_now().unwrap();
    let mut reopened = reader();
    reopened.open(&copy, None);
    assert_eq!(reopened.custom_previews.len(), 3);
    assert_eq!(reopened.custom_previews[1].text.as_deref(), Some("未保存"));
}

#[test]
fn missing_or_replaced_source_can_only_save_the_opened_pdf_to_a_separate_copy() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    for missing in [false, true] {
        let dir = Scratch::new();
        let a = Sample::A4.write(&dir.0).unwrap();
        let original = fs::read(&a).unwrap();
        let mut app = reader();
        app.open(&a, None);
        add_text_preview(&mut app, "原文笔记");
        fs::rename(&a, dir.0.join("moved.pdf")).unwrap();
        let other = backend_pdfium::fixtures::many_page_pdf(3, 350.0, 460.0);
        if !missing {
            fs::write(&a, &other).unwrap();
        }
        let copy = dir.0.join("recovery.pdf");
        app.save_as_to(
            copy.clone(),
            CopyOptions {
                write_original: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(fs::read(&copy).unwrap(), original);
        assert_eq!(app.document_path.as_ref(), Some(&copy));
        assert!(!persist::sidecar_path(&a).exists());
        assert_eq!(fs::read(&a).ok(), (!missing).then_some(other));
        assert!(fs::read_to_string(persist::sidecar_path(&copy))
            .unwrap()
            .contains("原文笔记"));
    }
}

#[test]
fn strict_sidecar_protects_unknown_data_on_open_and_copy() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let target = Sample::Many.write(&dir.0).unwrap();
    let original_target = fs::read(&target).unwrap();
    let notes = persist::sidecar_path(&source);
    let target_notes = persist::sidecar_path(&target);
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "不能部分读入");
    app.save_in_place_now().unwrap();
    let bad = fs::read_to_string(&notes)
        .unwrap()
        .replace("\"title\":", "\"future_body\": 42, \"title\":");
    fs::write(&notes, &bad).unwrap();
    app.open(&source, None);
    assert!(app.message.contains("future_body") && app.sidecar_base.baseline().is_err());
    assert!(app.custom_previews.is_empty() && !app.is_dirty());
    add_text_preview(&mut app, "新笔记");
    assert!(app.save_in_place_now().is_err());
    app.open_save_as_dialog();
    assert!(!app.save_flow.copy_options.write_original);
    for invalid in [
        &bad[..],
        r#"{"version":2,"custom_images":[{"page":120,"point":[0,0],"rect":[1,2,3,4],"body":[4,5]}]}"#,
    ] {
        fs::write(&target_notes, invalid).unwrap();
        let options = CopyOptions {
            overwrite: Overwrite::Copy(CopyVersion::capture(&target).unwrap()),
            ..app.save_flow.copy_options
        };
        assert!(app.save_as_to(target.clone(), options).is_err());
        assert_eq!(fs::read_to_string(&target_notes).unwrap(), invalid);
        assert_eq!(fs::read(&target).unwrap(), original_target);
        assert!(app.is_dirty() && app.history.can_undo());
    }
    let copy = dir.0.join("safe.pdf");
    app.save_as_to(copy.clone(), app.save_flow.copy_options)
        .unwrap();
    app.open(&copy, None);
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("新笔记"));
    assert_eq!(fs::read_to_string(&notes).unwrap(), bad);
}

#[test]
fn strict_sidecar_blocks_unreadable_output_before_json_only_save() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "第一条");
    app.save_in_place_now().unwrap();
    let path = persist::sidecar_path(&source);
    let old = fs::read(&path).unwrap();
    add_text_preview(&mut app, "第二条");
    app.custom_previews[1].scale = f32::NAN;
    assert!(app.save_in_place_now().is_err());
    assert_eq!(fs::read(&path).unwrap(), old);
    assert!(app.is_dirty());
    app.custom_previews[1].scale = 1.0;
    app.save_in_place_now().unwrap();
    app.open(&source, None);
    assert_eq!(app.custom_previews.len(), 2);
}

#[test]
fn strict_sidecar_checks_existing_copy_against_its_own_page_count() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let target = Sample::Many.write(&dir.0).unwrap();
    let old = r#"{"version":2,"custom_images":[{"page":119,"point":[0,0],"rect":[1,2,3,4],"body":[4,5]}]}"#;
    fs::write(persist::sidecar_path(&target), old).unwrap();
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "覆盖已确认的副本");
    app.save_as_to(
        target.clone(),
        CopyOptions {
            overwrite: Overwrite::Copy(CopyVersion::capture(&target).unwrap()),
            write_original: false,
            write_target: true,
        },
    )
    .unwrap();
    app.open(&target, None);
    assert_eq!(app.session.as_ref().unwrap().page_count(), 3);
    assert_eq!(
        app.custom_previews[0].text.as_deref(),
        Some("覆盖已确认的副本")
    );
}

#[test]
#[cfg(unix)]
fn strict_sidecar_dangling_symlink_is_not_a_missing_file() {
    let dir = Scratch::new();
    let notes = dir.0.join("a.pdf.json");
    assert_eq!(read_sidecar(&notes).unwrap(), None);
    std::os::unix::fs::symlink(dir.0.join("missing.json"), &notes).unwrap();
    assert!(read_sidecar(&notes).is_err());
    assert!(notes.is_symlink());
}

#[test]
fn bound_sidecar_follows_renames_but_rejects_same_shape_replacement() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "仅属于原文");
    app.save_in_place_now().unwrap();
    let renamed = dir.0.join("renamed.pdf");
    let notes = persist::sidecar_path(&renamed);
    fs::rename(&source, &renamed).unwrap();
    fs::rename(persist::sidecar_path(&source), &notes).unwrap();
    app.open(&renamed, None);
    assert_eq!(app.custom_previews.len(), 1);
    assert!(!app.is_dirty());
    let saved = fs::read(&notes).unwrap();
    let original = fs::read(&renamed).unwrap();
    let mut other = original.clone();
    let index = other.windows(6).position(|s| s == b"Page 1").unwrap();
    other[index + 5] = b'9';
    fs::write(&renamed, &other).unwrap();
    app.open(&renamed, None);
    assert!(app.sidecar_prompt.is_some());
    app.skip_sidecar();
    assert!(
        app.custom_previews.is_empty(),
        "不能把同页数同尺寸的另一份 PDF 当作原文"
    );
    assert!(app.message.contains("指纹") && app.sidecar_base.baseline().is_err());
    assert!(!app.is_dirty());
    add_text_preview(&mut app, "新文笔记");
    assert!(app.save_in_place_now().is_err());
    app.open_save_as_dialog();
    assert!(!app.save_flow.copy_options.write_original);
    let recovery = dir.0.join("recovery.pdf");
    app.save_as_to(recovery.clone(), app.save_flow.copy_options)
        .unwrap();
    app.open(&recovery, None);
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("新文笔记"));
    assert_eq!(fs::read(&notes).unwrap(), saved);
    assert_eq!(fs::read(&renamed).unwrap(), other);
    fs::write(&renamed, original).unwrap();
    app.open(&renamed, None);
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("仅属于原文"));
}

#[test]
fn bound_sidecar_prevents_overwriting_a_mismatched_target() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let target = dir.0.join("target.pdf");
    let target_bytes = backend_pdfium::fixtures::many_page_pdf(3, 350.0, 460.0);
    fs::write(&target, &target_bytes).unwrap();
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "原文笔记");
    app.save_in_place_now().unwrap();
    let old = fs::read(persist::sidecar_path(&source)).unwrap();
    fs::write(persist::sidecar_path(&target), &old).unwrap();
    add_text_preview(&mut app, "新笔记");
    let options = CopyOptions {
        overwrite: Overwrite::Copy(CopyVersion::capture(&target).unwrap()),
        ..Default::default()
    };
    assert!(app.save_as_to(target.clone(), options).is_err());
    assert_eq!(fs::read(&target).unwrap(), target_bytes);
    assert_eq!(fs::read(persist::sidecar_path(&source)).unwrap(), old);
    assert_eq!(fs::read(persist::sidecar_path(&target)).unwrap(), old);
    assert!(app.is_dirty() && app.history.can_undo());
}

#[test]
fn bound_sidecar_does_not_leave_notes_with_a_different_pdf_when_target_write_is_off() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let other = Sample::Many.write(&dir.0).unwrap();
    let target_bytes = fs::read(&other).unwrap();
    let mut app = reader();
    app.open(&other, None);
    add_text_preview(&mut app, "目标原有的笔记");
    app.save_in_place_now().unwrap();
    let notes = persist::sidecar_path(&other);
    let old = fs::read(&notes).unwrap();
    app.open(&source, None);
    add_text_preview(&mut app, "新的笔记");
    let options = CopyOptions {
        overwrite: Overwrite::Copy(CopyVersion::capture(&other).unwrap()),
        write_original: true,
        write_target: false,
    };
    assert!(app.save_as_to(other.clone(), options).is_err());
    assert_eq!(fs::read(&other).unwrap(), target_bytes);
    assert_eq!(fs::read(&notes).unwrap(), old);
    assert!(!persist::sidecar_path(&source).exists());
    assert!(app.is_dirty());
    app.save_as_to(
        other.clone(),
        CopyOptions {
            write_target: true,
            ..options
        },
    )
    .unwrap();
    app.open(&other, None);
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("新的笔记"));
    assert!(!app.is_dirty());
}

#[test]
fn bound_sidecar_migrates_v5_only_when_saved_and_preserves_record_ids() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&source);
    let old = r#"{"version":5,"links":[],"dest_marks":[],"custom_previews":[{"kind":"text","page":0,"point":[10,20],"rect":[10,20,0,0],"body":[300,200],"title":"旧笔记","text":"正文","scale":1,"image_id":"preview-old","image_revision":0}]}"#;
    fs::write(&notes, old).unwrap();
    let mut app = reader();
    app.open(&source, None);
    assert!(app.changes().data && app.message.contains("指纹"));
    assert_eq!(fs::read_to_string(&notes).unwrap(), old);
    app.save_in_place_now().unwrap();
    let saved = fs::read_to_string(&notes).unwrap();
    let loaded = persist::load(&saved).unwrap();
    assert_eq!(
        loaded.pdf_sha256,
        Some(persist::PdfSha256::compute(&fs::read(&source).unwrap()))
    );
    app.open(&source, None);
    assert_eq!(app.custom_previews[0].image_id, "preview-old");
    assert!(!app.is_dirty());
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    assert!(app.changes().pdf && !app.changes().data);
    assert!(app.in_place_writes().data);
    app.undo_edit();
    assert!(!app.in_place_writes().any());
}

mod conflicts;
mod roundtrip;

#[test]
#[cfg(panic = "unwind")]
fn reopen_panic_rolls_back_before_worker_cleanup() {
    let dir = Scratch::new();
    let path = dir.0.join("notes.json");
    fs::write(&path, "old").unwrap();
    let staged = StagedFile::notes(&path, Some("old".into()), "new", false).unwrap();
    let result = commit(vec![staged], None, || panic!("模拟重开任务异常"));
    assert!(result.unwrap_err().contains("异常"));
    assert_eq!(fs::read_to_string(path).unwrap(), "old");
}
