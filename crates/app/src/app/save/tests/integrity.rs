use super::*;

#[test]
fn changed_staged_notes_abort_entire_save_as_before_install() {
    let dir = Scratch::new();
    let source = dir.0.join("original.pdf.json");
    let target = dir.0.join("copy.pdf");
    let notes = persist::sidecar_path(&target);
    fs::write(&source, "original").unwrap();
    let first = StagedFile::notes(&source, Some("original".into()), "updated", true).unwrap();
    let second = StagedFile::notes(&notes, None, "updated", false).unwrap();
    let mut pdf = StagedFile::pdf(&target, Overwrite::Unconfirmed, false).unwrap();
    pdf.write_pdf(b"copy").unwrap();
    pdf.expect_bytes(Arc::from(&b"copy"[..]));
    let mtime = fs::metadata(first.path()).unwrap().modified().unwrap();
    fs::write(first.path(), "altered").unwrap();
    fs::File::options()
        .write(true)
        .open(first.path())
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    let error = commit(vec![first, second, pdf], None, || panic!("不得重开")).unwrap_err();
    assert!(error.contains("暂存文件"), "{error}");
    assert_eq!(fs::read(&source).unwrap(), b"original");
    assert!(!target.exists() && !notes.exists());
    assert_eq!(fs::read_dir(&dir.0).unwrap().count(), 1);
}

#[test]
fn changed_pdf_stage_is_rejected_even_without_reopen() {
    let dir = Scratch::new();
    let target = dir.0.join("out.pdf");
    fs::write(&target, "old").unwrap();
    let mut pdf = StagedFile::pdf(&target, Overwrite::Original, false).unwrap();
    pdf.write_pdf(b"copy").unwrap();
    pdf.expect_bytes(Arc::from(&b"copy"[..]));
    fs::write(pdf.path(), "oops").unwrap();
    assert!(commit(vec![pdf], None, || panic!("不得重开")).is_err());
    assert_eq!(fs::read(target).unwrap(), b"old");
}

#[cfg(unix)]
#[test]
fn staging_rejects_replaced_files_and_links_with_identical_contents() {
    use std::os::unix::fs::symlink;
    let dir = Scratch::new();
    let target = dir.0.join("notes");
    let other = dir.0.join("other");
    fs::write(&other, "new").unwrap();
    for variant in 0..3 {
        let staged = StagedFile::notes(&target, None, "new", false).unwrap();
        fs::remove_file(staged.path()).unwrap();
        match variant {
            0 => fs::write(staged.path(), "new").unwrap(),
            1 => symlink(&other, staged.path()).unwrap(),
            _ => fs::hard_link(&other, staged.path()).unwrap(),
        }
        assert!(commit(vec![staged], None, || panic!("不得重开")).is_err());
        assert!(!target.exists());
        assert_eq!(fs::read(&other).unwrap(), b"new");
    }
}

#[cfg(unix)]
#[test]
fn permissions_preserved_on_pdf_notes_backups_and_new_copy() {
    use std::os::unix::fs::PermissionsExt;
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Preview.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&pdf);
    fs::set_permissions(&pdf, fs::Permissions::from_mode(0o600)).unwrap();
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o640)).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    app.backup_before_inplace = true;
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    app.save_in_place_now().unwrap();
    let files: Vec<_> = fs::read_dir(&dir.0).unwrap().map(|p| p.unwrap()).collect();
    assert_eq!(files.len(), 4);
    for file in files {
        let mode = if file.file_name().to_string_lossy().contains(".json") {
            0o640
        } else {
            0o600
        };
        assert_eq!(
            file.metadata().unwrap().permissions().mode() & 0o777,
            mode,
            "{file:?}"
        );
    }
    let copy = dir.0.join("copy.pdf");
    app.save_as_to(copy.clone(), CopyOptions::default())
        .unwrap();
    for path in [&copy, &persist::sidecar_path(&copy)] {
        assert_eq!(fs::metadata(path).unwrap().permissions().mode() & 0o077, 0);
    }
}

#[cfg(unix)]
#[test]
fn private_stages_and_exclusive_creation_protect_existing_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new();
    let notes = dir.0.join("notes");
    let staged = StagedFile::notes(&notes, None, "draft", false).unwrap();
    let path = staged.path();
    for file in [path, path.parent().unwrap()] {
        assert_eq!(fs::metadata(file).unwrap().permissions().mode() & 0o077, 0);
    }
    assert!(crate::private_file::write(path, b"overwrite").is_err());
    assert_eq!(fs::read(path).unwrap(), b"draft");
}

#[cfg(unix)]
#[test]
fn failed_commit_restores_original_access_mode() {
    use std::os::unix::fs::PermissionsExt;
    let dir = Scratch::new();
    let notes = dir.0.join("notes");
    fs::write(&notes, b"old").unwrap();
    fs::set_permissions(&notes, fs::Permissions::from_mode(0o640)).unwrap();
    let staged = StagedFile::notes(&notes, Some("old".into()), "new", true).unwrap();
    assert!(commit(vec![staged], None, || Err("重开失败".into())).is_err());
    assert_eq!(fs::read(&notes).unwrap(), b"old");
    assert_eq!(
        fs::metadata(&notes).unwrap().permissions().mode() & 0o777,
        0o640
    );
}
