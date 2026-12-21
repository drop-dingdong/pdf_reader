//! 使用真实子进程计时，逐页核对修改与未修改的外部注释。
use super::*;
use std::time::Instant;

#[test]
#[ignore = "手动运行批量正文保存计时，需要 PDF_READER_WRITEBACK_EXE"]
fn batch_body_save() {
    let _guard = crate::pdfium_test_lock();
    backend_pdfium::pdfium().unwrap();
    assert!(std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some());
    let source = Sample::BatchNotes.pdf_bytes();
    let dir = Scratch::new();
    for count in [1, 10, 100] {
        let path = dir.0.join(format!("notes-{count}.pdf"));
        fs::write(&path, &source).unwrap();
        let mut app = reader();
        app.open(&path, None);
        assert_eq!(app.annotations.len(), 100);
        let mut slots: Vec<_> = app
            .annotations
            .iter()
            .map(|a| (a.page, a.id, a.pdf_ref.unwrap()))
            .collect();
        slots.sort_by_key(|s| s.0);
        for (page, id, _) in slots.iter().take(count) {
            assert!(app.commit_body_edit(
                FloatOwner::Annotation(*id),
                &format!("第 {} 页的新正文", page.display_number())
            ));
        }
        assert_eq!(app.pdf_ref_changes().0.len(), count);
        let start = Instant::now();
        app.save_in_place_now().unwrap();
        let elapsed = start.elapsed();
        assert!(!app.is_dirty());
        let bytes = fs::read(&path).unwrap();
        assert!(bytes.starts_with(&source));
        // 再从磁盘打开，避免使用刚刚提交的内存值来验证自身。
        app.open(&path, None);
        assert!(app.error.is_none());
        assert_eq!(app.annotations.len(), 100);
        let mut seen = std::collections::BTreeSet::new();
        for a in app.annotations.iter() {
            assert!(seen.insert(a.page));
            let i = a.page.get() as usize;
            assert_eq!(a.pdf_ref, Some(slots[i].2));
            let expected = if i < count {
                format!("第 {} 页的新正文", i + 1)
            } else {
                format!("note {}", i + 1)
            };
            assert_eq!(a.body.as_deref(), Some(expected.as_str()));
        }
        eprintln!(
            "SAVE count={count} total_us={} input={} added={}",
            elapsed.as_micros(),
            source.len(),
            bytes.len() - source.len()
        );
    }
}

#[test]
fn one_missing_body_rolls_back_the_batch_and_allows_retry() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let path = Sample::BatchNotes.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&path, None);
    add_text_preview(&mut app, "笔记");
    app.save_in_place_now().unwrap();
    let notes = persist::sidecar_path(&path);
    let disk = || (fs::read(&path).unwrap(), fs::read(&notes).unwrap());
    let before = disk();
    let mut targets: Vec<_> = app
        .annotations
        .iter()
        .filter(|a| matches!(a.page.get(), 0 | 49 | 99))
        .map(|a| (a.page, a.id, a.pdf_ref.unwrap()))
        .collect();
    targets.sort_by_key(|s| s.0);
    assert_eq!(targets.len(), 3);
    for &(page, id, _) in &targets {
        assert!(app.commit_body_edit(FloatOwner::Annotation(id), &format!("new {}", page.get())));
    }
    // 模拟中间一条被漏写。即使页数、注释数与对象号均正确，也必须整批回滚。
    let reference = targets[1].2;
    let original = app
        .annotation_pdf
        .opened_pdf_bodies
        .insert(reference, Some("new 49".into()))
        .unwrap();
    assert_eq!(app.pdf_ref_changes().0.len(), 2);
    let err = app.save_in_place_now().unwrap_err();
    assert!(err.contains("正文不一致"), "{err}");
    assert_eq!(disk(), before);
    assert!(app.is_dirty());
    app.annotation_pdf
        .opened_pdf_bodies
        .insert(reference, original);
    assert_eq!(app.pdf_ref_changes().0.len(), 3);
    app.save_in_place_now().unwrap();
    assert!(!app.is_dirty());
    app.open(&path, None);
    assert!(app.error.is_none());
    assert_eq!(app.annotations.len(), 100);
    for (page, _, reference) in targets {
        let saved = app.annotations.iter().find(|a| a.page == page).unwrap();
        assert_eq!(saved.pdf_ref, Some(reference));
        assert_eq!(saved.body, Some(format!("new {}", page.get())));
    }
    // 完成重开核对后才报告，避免依赖缺失或用例被过滤时误判写回成功。
    if let Some(dir) = std::env::var_os("PDF_READER_CHECK_DIR") {
        fs::write(PathBuf::from(dir).join("writeback.ok"), b"ok").unwrap();
    }
}
