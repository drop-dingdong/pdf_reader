use super::*;
use std::path::Path;

fn overwrite(path: &Path) -> CopyOptions {
    CopyOptions {
        overwrite: Overwrite::Copy(CopyVersion::capture(path).unwrap()),
        ..Default::default()
    }
}

fn replace_preserving_stamp(path: &Path, bytes: &[u8]) {
    let stamp = pdf_file_stamp(path).unwrap();
    fs::write(path, bytes).unwrap();
    fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(stamp.modified.unwrap())
        .unwrap();
    assert_eq!(pdf_file_stamp(path).unwrap(), stamp);
}

#[test]
fn confirmation_tracks_both_paths_and_distinguishes_empty_from_missing() {
    let dir = Scratch::new();
    let pdf = dir.0.join("a.pdf");
    let other = dir.0.join("b.pdf");
    fs::write(&pdf, b"same").unwrap();
    fs::write(&other, b"same").unwrap();
    let before = CopyVersion::capture(&pdf).unwrap();
    assert!(before.verify(&other).is_err());
    let json = persist::sidecar_path(&pdf);
    fs::write(&json, b"").unwrap();
    assert!(before.verify(&pdf).is_err());
    let with_notes = CopyVersion::capture(&pdf).unwrap();
    fs::remove_file(&json).unwrap();
    assert!(with_notes.verify(&pdf).is_err());
    before.verify(&pdf).unwrap();
    fs::remove_file(&pdf).unwrap();
    assert!(before.verify(&pdf).is_err());
    let absent = CopyVersion::capture(&pdf).unwrap();
    fs::write(&pdf, b"new").unwrap();
    assert!(absent.verify(&pdf).is_err());
}

#[test]
fn changed_copy_after_confirmation_preserves_all_files_and_edits() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let target = Sample::Preview.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&target);
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "待保存");
    let token = app.document_load_token;
    let options = overwrite(&target);
    let mut replacement = fs::read(&target).unwrap();
    let pos = replacement.windows(6).position(|w| w == b"Page 1").unwrap();
    replacement[pos + 5] = b'9';
    replace_preserving_stamp(&target, &replacement);
    assert!(app
        .save_as_to(target.clone(), options)
        .unwrap_err()
        .contains("目标 PDF 已变化"));
    let options = overwrite(&target);
    let edited = fs::read_to_string(&notes)
        .unwrap()
        .replace("回放预览", "外部修改");
    replace_preserving_stamp(&notes, edited.as_bytes());
    for write_target in [true, false] {
        let options = CopyOptions {
            write_target,
            ..options
        };
        assert!(app
            .save_as_to(target.clone(), options)
            .unwrap_err()
            .contains("目标数据文件已变化"));
    }
    assert_eq!(fs::read(&target).unwrap(), replacement);
    assert_eq!(fs::read_to_string(&notes).unwrap(), edited);
    assert!(!persist::sidecar_path(&source).exists());
    assert_eq!(app.document_load_token, token);
    assert!(app.is_dirty() && app.history.can_undo());
    app.save_as_to(target.clone(), overwrite(&target)).unwrap();
    assert_eq!(app.document_path.as_ref(), Some(&target));
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("待保存"));
    assert!(!app.is_dirty());
}

#[test]
fn changed_copy_during_staging_stops_before_first_install() {
    let dir = Scratch::new();
    let target = dir.0.join("out.pdf");
    fs::write(&target, b"old").unwrap();
    let original_notes = dir.0.join("source.pdf.json");
    for change_pdf in [true, false] {
        let confirmation = CopyVersion::capture(&target).unwrap();
        let data = StagedFile::notes(&original_notes, None, "pending", false).unwrap();
        let mut pdf = StagedFile::pdf(&target, Overwrite::Copy(confirmation), false).unwrap();
        pdf.write_pdf(b"copy").unwrap();
        if change_pdf {
            replace_preserving_stamp(&target, b"new");
        } else {
            fs::write(persist::sidecar_path(&target), "external").unwrap();
        }
        let error = commit(vec![data, pdf], None, || panic!("不得重开")).unwrap_err();
        assert!(error.contains("确认覆盖后"));
        assert!(!original_notes.exists());
        assert_eq!(fs::read(&target).unwrap(), b"new");
    }
}

#[test]
fn concurrent_save_rejects_another_process_and_allows_retry() {
    // 子进程使用同一测试入口。父进程在整个子进程运行期间持有锁，无需用延时模拟竞争。
    const CHILD: &str = "PDF_READER_TEST_LOCKED_PDF";
    if let Some(path) = std::env::var_os(CHILD) {
        let error = target::lock_document(Path::new(&path)).unwrap_err();
        assert!(error.contains("另一个阅读器正在保存"));
        return;
    }
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let copy = dir.0.join("copy.pdf");
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "未保存的笔记");
    let lock = target::lock_document(&source).unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .arg("--exact")
        .arg(
            concat!(
                module_path!(),
                "::concurrent_save_rejects_another_process_and_allows_retry"
            )
            .split_once("::")
            .unwrap()
            .1,
        )
        .env(CHILD, &source)
        .output()
        .unwrap();
    let output = String::from_utf8_lossy(&result.stdout);
    assert!(
        result.status.success() && output.contains("1 passed"),
        "{output}"
    );
    assert!(app
        .save_in_place_now()
        .unwrap_err()
        .contains("另一个阅读器"));
    assert!(app
        .save_as_to(copy.clone(), CopyOptions::default())
        .unwrap_err()
        .contains("另一个阅读器"));
    assert!(app.is_dirty() && app.history.can_undo());
    assert!(!copy.exists() && !persist::sidecar_path(&source).exists());
    // 未拿到第二把锁时，已取得的目标锁也必须立即释放。
    let copy_lock = target::lock_document(&copy).unwrap();
    assert!(app
        .save_as_to(
            copy.clone(),
            CopyOptions {
                write_original: false,
                ..Default::default()
            }
        )
        .is_err());
    drop(copy_lock);
    drop(lock);
    app.save_in_place_now().unwrap();
    assert!(!app.is_dirty());
    add_text_preview(&mut app, "只保存到新路径");
    let _busy = target::lock_document(&source).unwrap();
    app.save_as_to(
        copy.clone(),
        CopyOptions {
            write_original: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(app.document_path.as_ref(), Some(&copy));
    assert_eq!(app.custom_previews.len(), 2);
}

#[test]
fn save_dialog_invalidates_stale_confirmation_and_keeps_path_for_retry() {
    fn click(app: &mut PdfReaderApp, ctx: &egui::Context, label: &str) {
        let mut pos = None;
        for _ in 0..3 {
            let output = ctx.run_ui(Default::default(), |_| app.draw_save_as_dialog(ctx));
            pos = output.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text().starts_with(label) => {
                    Some(t.visual_bounding_rect().center())
                }
                _ => None,
            });
            output.drop_without_applying_deltas();
        }
        let pos = pos.unwrap_or_else(|| panic!("未找到 {label}"));
        let event = |pressed| egui::Event::PointerButton {
            pos,
            pressed,
            button: egui::PointerButton::Primary,
            modifiers: egui::Modifiers::NONE,
        };
        let input = egui::RawInput {
            events: vec![egui::Event::PointerMoved(pos), event(true), event(false)],
            ..Default::default()
        };
        ctx.run_ui(input, |_| app.draw_save_as_dialog(ctx))
            .drop_without_applying_deltas();
    }

    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let source = Sample::A4.write(&dir.0).unwrap();
    let target = Sample::Many.write(&dir.0).unwrap();
    let ctx = egui::Context::default();
    let mut app = reader();
    app.open(&source, None);
    add_text_preview(&mut app, "保留这条编辑");
    app.open_save_as_dialog();
    app.save_flow.save_as = Some(target.display().to_string());
    click(&mut app, &ctx, "目标已存在");
    assert!(matches!(
        app.save_flow.copy_options.overwrite,
        Overwrite::Copy(_)
    ));
    fs::copy(&source, &target).unwrap();
    click(&mut app, &ctx, "保存副本并切换");
    crate::app::test_support::finish_saving(&mut app, &ctx);
    assert!(app
        .save_flow
        .save_as_error
        .as_ref()
        .unwrap()
        .contains("目标 PDF 已变化"));
    assert!(matches!(
        app.save_flow.copy_options.overwrite,
        Overwrite::Unconfirmed
    ));
    assert_eq!(app.save_flow.save_as, Some(target.display().to_string()));
    assert!(app.is_dirty());
    click(&mut app, &ctx, "目标已存在");
    click(&mut app, &ctx, "保存副本并切换");
    crate::app::test_support::finish_saving(&mut app, &ctx);
    assert!(app.save_flow.save_as.is_none());
    assert_eq!(app.document_path.as_ref(), Some(&target));
    assert!(!app.is_dirty());
}

#[test]
#[cfg(unix)]
fn directory_aliases_share_a_lock_across_file_replacement() {
    let dir = Scratch::new();
    let real = dir.0.join("real");
    fs::create_dir(&real).unwrap();
    let alias = dir.0.join("alias");
    std::os::unix::fs::symlink(&real, &alias).unwrap();
    let pdf = real.join("test.pdf");
    let other_path = alias.join("test.pdf");
    let lock = target::lock_document(&pdf).unwrap();
    assert!(target::lock_document(&other_path).is_err());
    fs::write(&pdf, b"old").unwrap();
    let staged = real.join("new.pdf");
    fs::write(&staged, b"new").unwrap();
    fs::rename(staged, &pdf).unwrap();
    assert!(target::lock_document(&other_path).is_err());
    assert!(target::lock_document(&real.join("independent.pdf")).is_ok());
    drop(lock);
    assert!(target::lock_document(&other_path).is_ok());
}
