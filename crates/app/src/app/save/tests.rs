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
    let dir = Scratch::new();
    let mut app = reader();
    app.document_path = Some(dir.0.join("original.pdf"));
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    app.mark_pdf_saved();
    let token = app.document_load_token;
    app.open(&dir.0.join("missing.pdf"), None);
    assert!(app.error.is_some());
    assert_eq!(token, app.document_load_token);
    assert!(app.history.can_undo());
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    assert!(app.pdf_dirty);
    app.undo_edit();
    assert!(!app.pdf_dirty);
    assert_eq!(app.annotations.iter().count(), 1);
}

#[test]
fn save_as_failure_keeps_session_and_retry_writes_a_reopenable_copy() {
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
    app.save_in_place_now(false).unwrap(); // v2 → v5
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
    assert!(app.data_dirty);
    fs::create_dir(&dest).unwrap();
    assert!(app.save_as_to(copy.clone(), true, true, true).is_err());
    assert_eq!(fs::read(&copy).unwrap(), old_pdf);
    assert_eq!(fs::read(&notes).unwrap(), original);
    assert_eq!(app.document_path.as_ref(), Some(&pdf));
    assert!(app.session.is_some() && app.history.can_undo() && app.data_dirty);
    fs::remove_dir(&dest).unwrap();

    // 同长度外部修改也必须识别。另存为只写新文件，不能覆盖外部编辑。
    let changed = String::from_utf8(original)
        .unwrap()
        .replace("回放预览", "外部修改");
    fs::write(&notes, &changed).unwrap();
    assert!(app.save_in_place_now(false).is_err());
    assert!(app.data_dirty);
    app.open_save_as_dialog();
    assert!(!app.save_flow.save_as_write_original);
    app.save_as_to(copy.clone(), false, true, true).unwrap();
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
        app.data_dirty = true;
        assert!(app.save_in_place_now(true).is_err());
        assert_eq!(fs::read_to_string(&notes).unwrap(), bad);
        app.open(&copy, None);
        assert!(app.save_as_to(pdf.clone(), false, true, true).is_err());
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
