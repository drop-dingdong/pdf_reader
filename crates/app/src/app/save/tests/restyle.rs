use super::*;

const SOURCE: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test_samples/annotation-restyle-before.pdf"
));

fn id(n: u64) -> AnnotationId {
    AnnotationId(1_700_000_000_000_000 + n)
}

fn refs(data: &[u8]) -> Vec<backend_pdfium::pdf_index::PdfObjectRef> {
    backend_pdfium::pdf_index::page_annotations(data).unwrap()[0]
        .iter()
        .map(|a| a.reference.unwrap())
        .collect()
}

#[test]
fn style_and_body_share_identity_through_undo_restore_and_compact() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("styled.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert!(!app.recolor_annotation(id(6), [0; 3]));
    assert!(!app.is_dirty());
    let line = id(2);
    let initial = app.annotations.get(line).unwrap().clone();
    assert!(app.recolor_annotation(line, [255, 0, 255]));
    assert!(app.commit_body_edit(FloatOwner::Annotation(line), "修改正文"));
    assert_eq!(
        app.annotation_change_summary(),
        "注释：新增 0、更新 1、删除 0 条"
    );
    app.save_in_place_now().unwrap();
    assert_eq!(refs(&fs::read(&pdf).unwrap()), refs(SOURCE));
    assert!(!app.is_dirty());
    assert_eq!(app.annotations.get(line).unwrap().color, [255, 0, 255]);
    app.undo_edit();
    assert_eq!(app.annotations.get(line).unwrap().body, initial.body);
    app.undo_edit();
    assert_eq!(app.annotations.get(line).unwrap().color, initial.color);
    app.save_in_place_now().unwrap();
    app.redo_edit();
    app.redo_edit();
    app.save_in_place_now().unwrap();
    let saved = app.annotations.get(line).unwrap();
    assert_eq!(saved.pdf_ref, initial.pdf_ref);
    assert_eq!(saved.body.as_deref(), Some("修改正文"));
    assert_eq!(saved.color, [255, 0, 255]);
    assert_eq!(refs(&fs::read(&pdf).unwrap()), refs(SOURCE));
    // 删除前尚未保存的样式也必须能恢复。
    assert!(app.recolor_annotation(line, [1, 2, 3]));
    assert!(app.delete_annotation(line));
    app.save_in_place_now().unwrap();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(line).unwrap().pdf_ref, initial.pdf_ref);
    assert_eq!(app.annotations.get(line).unwrap().color, [1, 2, 3]);
    app.undo_edit();
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(line).unwrap().color, [255, 0, 255]);

    let bytes = fs::read(&pdf).unwrap();
    let compact = backend_pdfium::pdf_compact::compact(&bytes).unwrap();
    assert!(compact.bytes.len() < bytes.len());
    assert_eq!(refs(&compact.bytes), refs(&bytes));
    let copy = dir.0.join("compact.pdf");
    fs::write(&copy, &compact.bytes).unwrap();
    app.open(&copy, None);
    assert!(app.recolor_annotation(line, [5, 45, 150]));
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(line).unwrap().pdf_ref, initial.pdf_ref);
    assert_eq!(
        app.annotations.get(line).unwrap().body.as_deref(),
        Some("修改正文")
    );
    assert_eq!(app.annotations.get(id(6)).unwrap().color, initial.color);
}

#[test]
fn style_only_copy_preserves_source_and_highlight_opacity() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let source = dir.0.join("source.pdf");
    let copy = dir.0.join("copy.pdf");
    let bytes = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test_samples/annotation-roundtrip.pdf"
    ));
    fs::write(&source, bytes).unwrap();
    let mut app = reader();
    app.open(&source, None);
    let old = app.annotations.get(id(4)).unwrap().clone();
    assert!(app.restyle_annotation(id(1), None, Some(0.5), None));
    assert!(app.restyle_annotation(id(4), Some([25, 100, 150]), None, Some(6.)));
    app.save_as_to(copy.clone(), CopyOptions::default())
        .unwrap();
    assert_eq!(fs::read(&source).unwrap(), bytes);
    assert_eq!(refs(&fs::read(&copy).unwrap()), refs(bytes));
    assert_eq!(app.annotations.get(id(1)).unwrap().opacity, 0.5);
    assert_eq!(
        app.annotations.get(id(4)).unwrap().kind.ink().unwrap().1,
        6.
    );
    app.undo_edit();
    app.save_in_place_now().unwrap();
    let restored = app.annotations.get(id(4)).unwrap();
    assert_eq!(
        (restored.pdf_ref, restored.color, &restored.kind),
        (old.pdf_ref, old.color, &old.kind)
    );
    app.redo_edit();
    app.save_in_place_now().unwrap();
    assert_eq!(
        app.annotations.get(id(4)).unwrap().kind.ink().unwrap().1,
        6.
    );
}

#[test]
fn foreign_appearance_with_own_id_cannot_be_rebuilt() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("foreign.pdf");
    fs::write(
        &pdf,
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/roundtrip/mupdf.pdf"
        )),
    )
    .unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    for n in 1..=5 {
        assert!(app.annotations.get(id(n)).is_some());
        assert!(!app.recolor_annotation(id(n), [255, 0, 255]));
        assert!(!app.restyle_annotation(id(n), None, Some(0.35), None));
    }
    assert!(!app.is_dirty() && !app.history.can_undo());
}

#[test]
fn ink_move_roundtrip_preserves_identity_metadata_and_undo() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("original.pdf");
    let copy = dir.0.join("translated.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ink = id(4);
    let before = app.annotations.get(ink).unwrap().clone();
    let drag = |dx, dy| InkMove {
        id: ink,
        page: before.page,
        start: before.kind.ink().unwrap().0[0],
        delta: Vec2::new(dx, dy),
    };
    app.commit_ink_move(drag(0.001, -0.002));
    assert!(!app.is_dirty());
    app.commit_ink_move(drag(8.254, -11.501));
    let moved = app.annotations.get(ink).unwrap().kind.clone();
    assert_eq!(app.style_changes()[0].ink_delta, Some([825, -1150]));
    app.save_as_to(copy.clone(), CopyOptions::default())
        .unwrap();
    assert_eq!(fs::read(&pdf).unwrap(), SOURCE);
    let check = |app: &PdfReaderApp| {
        let saved = app.annotations.get(ink).unwrap();
        assert_eq!(saved.pdf_ref, before.pdf_ref);
        assert_eq!(saved.author, before.author);
        assert_eq!(saved.created, before.created);
        assert_eq!(refs(&fs::read(&copy).unwrap()), refs(SOURCE));
        assert!(app.style_changes().is_empty());
    };
    check(&app);
    assert_eq!(app.annotations.get(ink).unwrap().body, before.body);
    assert_eq!(app.annotations.get(ink).unwrap().kind, moved);
    if let Some(output) = std::env::var_os("PDF_READER_RESTYLE_DIR") {
        fs::copy(&copy, std::path::Path::new(&output).join("translated.pdf")).unwrap();
    }
    app.undo_edit();
    app.save_in_place_now().unwrap();
    check(&app);
    assert_eq!(app.annotations.get(ink).unwrap().kind, before.kind);
    app.redo_edit();
    assert!(app.restyle_annotation(ink, Some([10, 60, 90]), Some(0.5), Some(5.)));
    assert!(app.commit_body_edit(FloatOwner::Annotation(ink), "移动后修改"));
    assert_eq!(
        app.annotation_change_summary(),
        "注释：新增 0、更新 1、删除 0 条"
    );
    app.save_in_place_now().unwrap();
    app.open(&copy, None);
    check(&app);
    let saved = app.annotations.get(ink).unwrap();
    assert_eq!(saved.kind.ink().unwrap(), (moved.ink().unwrap().0, 5.));
    assert_eq!(saved.body.as_deref(), Some("移动后修改"));
    assert_eq!(saved.color, [10, 60, 90]);
    assert_eq!(saved.opacity, 0.5);
}

#[test]
fn ink_move_then_reply_keeps_parent_through_history() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("reply.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ink = id(4);
    let before = app.annotations.get(ink).unwrap().clone();
    app.commit_ink_move(InkMove {
        id: ink,
        page: before.page,
        start: before.kind.ink().unwrap().0[0],
        delta: Vec2::new(4., 8.),
    });
    let moved = app.annotations.get(ink).unwrap().kind.clone();
    assert_ne!(before.kind, moved);
    let reply = app.commit_reply(ink, "移动后回复").unwrap();
    app.save_in_place_now().unwrap();
    let verify = |app: &PdfReaderApp| {
        let parent = app.annotations.get(ink).unwrap();
        assert_eq!(parent.pdf_ref, before.pdf_ref);
        assert_eq!(parent.kind, moved);
        assert!(!app.annotation_access(parent).move_ink);
        assert_eq!(app.threads.parent(reply), Some(ink));
    };
    verify(&app);
    app.undo_edit();
    app.undo_edit();
    assert_eq!(app.annotations.get(ink).unwrap().kind, before.kind);
    app.save_in_place_now().unwrap();
    app.redo_edit();
    app.redo_edit();
    app.save_in_place_now().unwrap();
    app.open(&pdf, None);
    verify(&app);
}

#[test]
fn undo_deletion_of_moved_ink_keeps_the_new_geometry() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("moved.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let before = app.annotations.get(id(4)).unwrap().clone();
    app.commit_ink_move(InkMove {
        id: before.id,
        page: before.page,
        start: before.kind.ink().unwrap().0[0],
        delta: Vec2::new(8., 0.),
    });
    let moved = app.annotations.get(id(4)).unwrap().kind.clone();
    assert_ne!(before.kind, moved);
    assert!(app.delete_annotation(id(4)));
    app.save_in_place_now().unwrap();
    app.undo_edit();
    // 尚未重新保存恢复的原件时，仍能继续撤销和重做平移。
    app.undo_edit();
    assert_eq!(app.annotations.get(id(4)).unwrap().kind, before.kind);
    app.redo_edit();
    app.save_in_place_now().unwrap();
    app.open(&pdf, None);
    let restored = app.annotations.get(id(4)).unwrap();
    assert_eq!(restored.kind, moved);
    assert_eq!(restored.pdf_ref, before.pdf_ref);
    assert_eq!(restored.body, before.body);
}

#[test]
fn parent_and_reply_restyle_independently_across_saves() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("thread.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let parent = id(1);
    let reply = id(5);
    let old = app.annotations.get(parent).unwrap().clone();
    let note = app.annotations.get(reply).unwrap().clone();
    let verify = |app: &PdfReaderApp| {
        let bytes = fs::read(&pdf).unwrap();
        let pages = backend_pdfium::pdf_index::page_annotations(&bytes).unwrap();
        let entries = &pages[0];
        assert_eq!(refs(&bytes), refs(SOURCE));
        assert!(entries[0].rich_text && entries[0].editable_style && entries[4].editable_style);
        assert_eq!(entries[0].popup, entries[5].reference);
        assert_eq!(entries[4].reply_to, entries[0].reference);
        assert!(app.annotation_pdf.rich_text.contains(&parent));
        assert_eq!(app.annotations.get(parent).unwrap().body, old.body);
        assert_eq!(app.annotations.get(reply).unwrap().body, note.body);
        assert!(!app.is_dirty());
    };
    assert!(app.restyle_annotation(parent, Some([255, 0, 0]), Some(0.5), None));
    app.save_in_place_now().unwrap();
    verify(&app);
    assert_eq!(app.annotations.get(reply).unwrap().color, note.color);
    assert!(app.recolor_annotation(reply, [0, 0, 255]));
    app.save_in_place_now().unwrap();
    verify(&app);
    app.undo_edit();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    verify(&app);
    assert_eq!(app.annotations.get(parent).unwrap().color, old.color);
    assert_eq!(app.annotations.get(parent).unwrap().opacity, old.opacity);
    assert_eq!(app.annotations.get(reply).unwrap().color, note.color);
    app.redo_edit();
    app.redo_edit();
    app.save_in_place_now().unwrap();
    verify(&app);
    assert_eq!(app.annotations.get(reply).unwrap().color, [0, 0, 255]);
    assert_eq!(app.annotations.get(parent).unwrap().opacity, 0.5);
    // 在进入历史前拒绝删除父项，保留待写样式。
    let saved = fs::read(&pdf).unwrap();
    assert!(app.recolor_annotation(reply, [0, 255, 0]));
    assert!(!app.delete_annotation(parent));
    assert_eq!(fs::read(&pdf).unwrap(), saved);
    app.save_in_place_now().unwrap();
    app.open(&pdf, None);
    verify(&app);
    assert_eq!(app.annotations.get(reply).unwrap().color, [0, 255, 0]);
}

#[test]
fn rich_ink_style_never_authorizes_move_or_triggers_body_cleanup() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("rich-ink.pdf");
    // 为 04 墨迹加入等长的富文本字段，保持交叉引用表偏移不变。
    let mut bytes = SOURCE.to_vec();
    let key = b"/Subj(Review)";
    let offset = bytes
        .windows(key.len())
        .enumerate()
        .filter(|(_, s)| *s == key)
        .nth(3)
        .unwrap()
        .0;
    bytes[offset..offset + key.len()].copy_from_slice(b"/RC(<b>x</b>)");
    fs::write(&pdf, &bytes).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ink = id(4);
    let old = app.annotations.get(ink).unwrap().clone();
    assert!(app.annotation_pdf.rich_text.contains(&ink));
    let access = app.annotation_access(&old);
    assert!(access.restyle && !access.move_ink);
    assert!(app.restyle_annotation(ink, Some([3, 5, 7]), None, Some(6.)));
    assert!(app.delete_annotation(ink));
    app.save_in_place_now().unwrap();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    assert!(app.annotation_pdf.rich_text.contains(&ink));
    let saved = app.annotations.get(ink).unwrap();
    assert_eq!(saved.pdf_ref, old.pdf_ref);
    assert_eq!(saved.body, old.body);
    assert_eq!(saved.kind.ink().unwrap().1, 6.);
    assert!(!app.annotation_access(saved).move_ink);
    // 同批明确修改正文时，只有该条富文本退为普通正文。
    assert!(app.recolor_annotation(ink, [1, 2, 3]));
    assert!(app.commit_body_edit(FloatOwner::Annotation(ink), "新普通正文"));
    app.save_in_place_now().unwrap();
    assert!(!app.annotation_pdf.rich_text.contains(&ink));
    assert!(app.annotation_pdf.rich_text.contains(&id(1)));
    let saved = app.annotations.get(ink).unwrap();
    assert_eq!(saved.pdf_ref, old.pdf_ref);
    assert_eq!(saved.color, [1, 2, 3]);
    assert_eq!(saved.body.as_deref(), Some("新普通正文"));
}

/// 直接走样式命令和写回子进程，额外核对菜单未开放的回复便签。
#[test]
fn non_highlight_opacity_roundtrip() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let standalone = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../test_samples/annotation-roundtrip.pdf"
    ));
    let targets = [id(2), id(3), id(4), id(5)];
    for (name, bytes) in [("standalone", standalone.as_slice()), ("thread", SOURCE)] {
        let pdf = dir.0.join(format!("{name}.pdf"));
        fs::write(&pdf, bytes).unwrap();
        let mut app = reader();
        app.open(&pdf, None);
        assert!(app.error.is_none());
        let original: Vec<_> = app.annotations.iter().cloned().collect();
        let check = |doc: &PdfReaderApp, alpha: f32| {
            assert!(!doc.is_dirty());
            assert_eq!(doc.annotations.len(), original.len());
            assert_eq!(
                doc.threads.parent(id(5)),
                (name == "thread").then_some(id(1))
            );
            for old in &original {
                let a = doc.annotations.get(old.id).unwrap();
                assert_eq!(a.pdf_ref, old.pdf_ref);
                assert_eq!(a.page, old.page);
                assert_eq!(a.kind, old.kind);
                assert_eq!(a.color, old.color);
                assert_eq!(a.author, old.author);
                assert_eq!(a.body, old.body);
                assert_eq!(a.created, old.created);
                let expected = if targets.contains(&a.id) {
                    alpha
                } else {
                    old.opacity
                };
                assert!(
                    (a.opacity - expected).abs() < 0.00051,
                    "{name} {:?} {} != {expected}",
                    a.id,
                    a.opacity
                );
            }
        };
        check(&app, 1.);
        if name == "thread" {
            assert!(!app.restyle_annotation(id(6), None, Some(0.2), None));
            assert!(!app.history.can_undo() && !app.is_dirty());
        }
        for percent in [20, 35, 50, 75, 100] {
            let alpha = percent as f32 / 100.;
            for target in targets {
                assert!(
                    app.restyle_annotation(target, None, Some(alpha), None),
                    "{name} {target:?} {percent} {}",
                    app.message
                );
            }
            app.save_in_place_now().unwrap();
            check(&app, alpha);
            let mut reopened = reader();
            reopened.open(&pdf, None);
            check(&reopened, alpha);
            assert_eq!(refs(&fs::read(&pdf).unwrap()), refs(bytes));
            for target in targets {
                assert!(!reopened.restyle_annotation(target, None, Some(alpha), None));
            }
            assert!(!reopened.history.can_undo() && !reopened.is_dirty());
            if let Some(folder) = std::env::var_os("PDF_READER_OPACITY_DIR") {
                let out = std::path::PathBuf::from(folder).join(format!("{name}-{percent}.pdf"));
                let mut file = fs::File::create_new(out).unwrap();
                std::io::copy(&mut fs::File::open(&pdf).unwrap(), &mut file).unwrap();
            }
        }
        for _ in targets {
            app.undo_edit();
        }
        app.save_in_place_now().unwrap();
        check(&app, 0.75);
        for _ in targets {
            app.redo_edit();
        }
        app.save_in_place_now().unwrap();
        check(&app, 1.);
    }
}

#[test]
fn nested_replies_do_not_strand_earlier_ink_or_style_history() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("nested-history.pdf");
    fs::write(&pdf, SOURCE).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ink = id(4);
    let original = app.annotations.get(ink).unwrap().clone();
    app.commit_ink_move(InkMove {
        id: ink,
        page: original.page,
        start: original.kind.ink().unwrap().0[0],
        delta: Vec2::new(8., -10.),
    });
    let moved = app.annotations.get(ink).unwrap().kind.clone();
    assert_ne!(moved, original.kind);
    assert!(app.recolor_annotation(ink, [90, 30, 25]));
    let first = app.commit_reply(ink, "第一层").unwrap();
    let second = app.commit_reply(first, "第二层").unwrap();
    app.save_in_place_now().unwrap();
    let check = |app: &PdfReaderApp| {
        let current = app.annotations.get(ink).unwrap();
        assert_eq!(current.pdf_ref, original.pdf_ref);
        assert_eq!(current.kind, moved);
        assert_eq!(current.color, [90, 30, 25]);
        assert_eq!(app.threads.node(second).unwrap().parent, Some(first));
        assert_eq!(app.threads.node(first).unwrap().parent, Some(ink));
        assert!(!app.annotation_access(current).move_ink);
        assert!(!app.annotation_access(current).restyle);
    };
    check(&app);
    for _ in 0..4 {
        app.undo_edit();
    }
    assert_eq!(
        app.annotations.get(ink).unwrap().color,
        original.color,
        "{}",
        app.message
    );
    assert_eq!(app.annotations.get(ink).unwrap().kind, original.kind);
    assert!(app.annotations.get(first).is_none() && app.annotations.get(second).is_none());
    app.save_in_place_now().unwrap();
    assert_eq!(refs(&fs::read(&pdf).unwrap()), refs(SOURCE));
    for _ in 0..4 {
        app.redo_edit();
    }
    app.save_in_place_now().unwrap();
    app.open(&pdf, None);
    check(&app);
}
