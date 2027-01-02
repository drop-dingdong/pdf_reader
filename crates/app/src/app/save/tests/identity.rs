use super::*;
use std::path::Path;

fn with_annotations(test: impl FnOnce(&mut PdfReaderApp, &Path)) {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Annotations.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert_eq!(app.annotations.len(), 3);
    test(&mut app, &pdf);
}

fn id_for(app: &PdfReaderApp, text: &str) -> AnnotationId {
    app.annotations
        .iter()
        .find(|a| a.body.as_deref() == Some(text))
        .unwrap()
        .id
}

#[test]
fn inline_body_survives_new_ink_save_undo_and_redo() {
    with_annotations(|app, pdf| {
        let beta = id_for(app, "beta");
        let access = app.annotation_access(app.annotations.get(beta).unwrap());
        assert!(access.inline && !access.readonly && !access.restyle);
        app.open_annotation_note(beta, egui::pos2(360.0, 180.0));
        let window = app.floats[0].id;
        assert!(app.commit_body_edit(FloatOwner::Annotation(beta), "新正文"));
        app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
        app.save_in_place_now().unwrap();
        assert_eq!(id_for(app, "新正文"), beta);
        app.undo_edit();
        app.undo_edit();
        assert_eq!(id_for(app, "beta"), beta);
        assert_eq!(app.annotations.len(), 3);
        app.save_in_place_now().unwrap();
        app.redo_edit();
        app.redo_edit();
        assert_eq!(id_for(app, "新正文"), beta);
        app.save_in_place_now().unwrap();
        assert_eq!(app.floats[0].id, window);
        assert_eq!(app.floats[0].owner, FloatOwner::Annotation(beta));
        app.open(pdf, None);
        assert!(app.floats.is_empty());
        assert_eq!(app.annotations.len(), 4);
        assert!(app
            .annotation_pdf
            .inline_refs
            .contains_key(&id_for(app, "新正文")));
    });
}

#[test]
fn inline_delete_rebinds_survivors_and_restores_original_dictionary() {
    with_annotations(|app, pdf| {
        let a = id_for(app, "alpha");
        let b = id_for(app, "beta");
        assert!(app.commit_body_edit(FloatOwner::Annotation(b), "edited"));
        assert!(app.delete_annotation(a));
        app.save_in_place_now().unwrap();
        assert_eq!(id_for(app, "edited"), b);
        app.undo_edit();
        app.undo_edit();
        assert_eq!(id_for(app, "alpha"), a);
        assert_eq!(id_for(app, "beta"), b);
        assert!(app.commit_body_edit(FloatOwner::Annotation(a), "restored"));
        app.save_in_place_now().unwrap();
        assert_eq!(id_for(app, "restored"), a);
        assert_eq!(id_for(app, "beta"), b);
        assert_eq!(app.annotation_pdf.inline_refs.len(), 2);
        app.open(pdf, None);
        assert!(app
            .annotation_pdf
            .inline_refs
            .contains_key(&id_for(app, "restored")));
        assert!(app
            .annotation_pdf
            .inline_refs
            .contains_key(&id_for(app, "beta")));
    });
}

#[test]
fn multipath_delete_restore_uses_original_across_copy_and_repeated_saves() {
    with_annotations(|app, pdf| {
        let id = id_for(app, "two strokes");
        let original = app.annotations.get(id).unwrap().clone();
        assert_eq!(original.ink_strokes().count(), 2);
        assert!(!app.annotation_access(&original).move_ink);
        assert!(app.delete_annotation(id));
        app.save_in_place_now().unwrap();
        assert_eq!(app.annotations.len(), 2);
        app.undo_edit();
        assert_eq!(app.annotations.get(id).unwrap().ink_strokes().count(), 2);
        assert!(app.annotation_pdf.external_ids.contains(&id));
        let copy = pdf.with_file_name("copy.pdf");
        app.save_as_to(copy.clone(), CopyOptions::default())
            .unwrap();
        assert_eq!(app.annotations.get(id), Some(&original));
        app.redo_edit();
        app.save_in_place_now().unwrap();
        assert!(app.annotations.get(id).is_none());
        app.undo_edit();
        assert!(app.commit_body_edit(FloatOwner::Annotation(id), "edited"));
        app.save_in_place_now().unwrap();
        app.open(&copy, None);
        let restored = app.annotations.get(id_for(app, "edited")).unwrap();
        assert_eq!(restored.pdf_ref, original.pdf_ref);
        assert_eq!(restored.author, original.author);
        assert!(restored.ink_strokes().eq(original.ink_strokes()));
        assert!(app.annotation_pdf.external_ids.contains(&restored.id));
        app.open(pdf, None);
        assert_eq!(app.annotations.len(), 2);
        assert!(app.annotation_pdf.removed.is_empty());
    });
}

#[test]
fn read_only_and_missing_annotations_cannot_create_history() {
    let mut app = reader();
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    let annotation = app.annotations.iter().next().unwrap().clone();
    let id = annotation.id;
    let owner = FloatOwner::Annotation(id);
    app.history.clear();
    assert!(!app.apply_edit(AppEdit::AddAnnotation { annotation }, true));
    app.annotation_pdf.page_index.insert(0, false);
    assert!(!app.delete_annotation(id));
    assert!(!app.recolor_annotation(id, [0; 3]));
    app.open_body_editor(owner, String::new(), None, &egui::Context::default());
    assert!(app.editing_body.is_none());
    assert!(!app.commit_body_edit(owner, "blocked"));
    app.annotation_pdf.page_index.clear();
    app.annotations.remove(id);
    assert!(!app.apply_edit(
        AppEdit::SetBody {
            id,
            page: PageIndex::FIRST,
            before: None,
            after: Some("missing".into()),
        },
        true
    ));
    assert!(!app.history.can_undo());
}

#[test]
fn mixed_deletes_and_inline_update_use_original_positions() {
    with_annotations(|app, pdf| {
        let first = id_for(app, "alpha");
        let ink = id_for(app, "two strokes");
        let last = id_for(app, "beta");
        assert!(app.delete_annotation(first));
        assert!(app.delete_annotation(ink));
        assert!(app.commit_body_edit(FloatOwner::Annotation(last), "only survivor"));
        app.save_in_place_now().unwrap();
        assert_eq!(id_for(app, "only survivor"), last);
        assert_eq!(app.annotations.len(), 1);
        for _ in 0..3 {
            app.undo_edit();
        }
        app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
        app.save_in_place_now().unwrap();
        assert_eq!(id_for(app, "alpha"), first);
        assert_eq!(id_for(app, "two strokes"), ink);
        assert_eq!(id_for(app, "beta"), last);
        app.open(pdf, None);
        assert_eq!(app.annotations.len(), 4);
        assert_eq!(app.annotation_pdf.inline_refs.len(), 2);
    });
}

#[test]
fn mismatched_readback_rolls_back_without_losing_edits_or_history() {
    with_annotations(|app, pdf| {
        let before = fs::read(pdf).unwrap();
        let beta = id_for(app, "beta");
        assert!(app.commit_body_edit(FloatOwner::Annotation(beta), "edited"));
        // 模拟正文更新漏写，保存后的条数、标识和对象引用仍然完全相同。
        let location = app.annotation_pdf.inline_refs[&beta];
        app.annotation_pdf
            .opened_inline_bodies
            .insert(location, Some("edited".into()));
        app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
        let error = app.save_in_place_now().unwrap_err();
        assert!(error.contains("外部注释"), "{error}");
        assert_eq!(fs::read(pdf).unwrap(), before);
        assert!(app.is_dirty());
        assert_eq!(id_for(app, "edited"), beta);
        app.undo_edit();
        app.undo_edit();
        assert_eq!(id_for(app, "beta"), beta);
    });
}

#[test]
fn single_stroke_export_cannot_truncate_a_multipath_original() {
    let mut app = reader();
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    let id = app.annotations.iter().next().unwrap().id;
    let ink = app.annotations.get_mut(id).unwrap();
    // 模拟需要重建的重复标记。单笔写回任务没有表达附加路径的字段。
    ink.extra_ink_strokes
        .push(vec![Point::new(1.0, 5.0), Point::new(3.0, 5.0)]);
    assert!(app.export_items().is_err());
    let access = app.annotation_access(app.annotations.get(id).unwrap());
    assert!(!access.move_ink && !access.restyle);
}

#[test]
fn escaped_contents_clear_and_update_in_inline_and_indirect_annotations() {
    with_annotations(|app, pdf| {
        let a = id_for(app, "alpha");
        let ink = id_for(app, "two strokes");
        assert!(app.commit_body_edit(FloatOwner::Annotation(a), ""));
        assert!(app.commit_body_edit(FloatOwner::Annotation(ink), ""));
        app.save_in_place_now().unwrap();
        for id in [a, ink] {
            assert_eq!(app.annotations.get(id).unwrap().body, None);
        }
        assert!(app.commit_body_edit(FloatOwner::Annotation(a), "内联\n第二行"));
        assert!(app.commit_body_edit(FloatOwner::Annotation(ink), "墨迹 🖋"));
        app.save_in_place_now().unwrap();
        app.open(pdf, None);
        assert!(app
            .annotation_pdf
            .inline_refs
            .contains_key(&id_for(app, "内联\n第二行")));
        assert!(app
            .annotations
            .get(id_for(app, "墨迹 🖋"))
            .unwrap()
            .pdf_ref
            .is_some());
    });
}

#[test]
fn missing_owned_body_update_rolls_back_both_files_and_can_retry() {
    with_annotations(|app, pdf| {
        assert!(app.add_note_annotation(
            PageIndex::FIRST,
            Rect::new(40.0, 40.0, 18.0, 18.0),
            "old"
        ));
        add_text_preview(app, "preview");
        app.save_in_place_now().unwrap();
        let notes = persist::sidecar_path(pdf);
        let before = (fs::read(pdf).unwrap(), fs::read(&notes).unwrap());
        let id = id_for(app, "old");
        app.open_annotation_note(id, egui::pos2(300.0, 180.0));
        let window = app.floats[0].id;
        let reference = app.annotations.get(id).unwrap().pdf_ref.unwrap();
        assert!(app.commit_body_edit(FloatOwner::Annotation(id), "new"));
        // 模拟正文差分遗漏，条数与 ID 仍全部一致。
        app.annotation_pdf
            .opened_pdf_bodies
            .insert(reference, Some("new".into()));
        app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
        let err = app.save_in_place_now().unwrap_err();
        assert!(err.contains("正文不一致"), "{err}");
        assert_eq!((fs::read(pdf).unwrap(), fs::read(&notes).unwrap()), before);
        assert!(app.is_dirty());
        assert_eq!(id_for(app, "new"), id);
        assert_eq!(app.floats[0].id, window);
        app.annotation_pdf
            .opened_pdf_bodies
            .insert(reference, Some("old".into()));
        app.save_in_place_now().unwrap();
        assert!(!app.is_dirty());
        assert_eq!(id_for(app, "new"), id);
        assert_eq!(app.floats[0].id, window);
    });
}

#[test]
fn ctrl_s_reloads_pdf_without_losing_float_layout_or_owners() {
    use crate::app::test_support::frame;
    with_annotations(|app, pdf| {
        let ctx = egui::Context::default();
        let before = fs::read(pdf).unwrap();
        let beta = id_for(app, "beta");
        let owner = FloatOwner::Annotation(beta);
        app.markdown_floats = true;
        app.open_annotation_note(beta, egui::pos2(350.0, 250.0));
        let id = app.floats[0].id;
        add_text_preview(app, "preview");
        app.activate_custom_preview(app.custom_previews[0].key(), None);
        app.add_test_float();
        let image = ctx.load_texture(
            "snapshot",
            egui::ColorImage::filled([2, 2], egui::Color32::RED),
            Default::default(),
        );
        app.floats[2].content = FloatContent::Image(image.clone());
        assert!(app.commit_body_edit(owner, "changed"));
        for _ in 0..2 {
            frame(app, &ctx, Default::default());
        }
        let layout = |app: &PdfReaderApp| {
            app.floats
                .iter()
                .map(|w| (w.id, w.owner, w.origin, w.rect, w.body))
                .collect::<Vec<_>>()
        };
        let original = layout(app);
        let next = app.next_float_id;
        assert_eq!(original.len(), 3);
        assert!(app.markdown.viewports.contains_key(&id));
        frame(
            app,
            &ctx,
            egui::RawInput {
                events: vec![egui::Event::Key {
                    key: egui::Key::S,
                    physical_key: None,
                    pressed: true,
                    repeat: false,
                    modifiers: egui::Modifiers::CTRL,
                }],
                ..Default::default()
            },
        );
        assert!(app.is_dirty());
        crate::app::test_support::finish_saving(app, &ctx);
        assert!(!app.is_dirty(), "{} {:?}", app.message, app.error);
        assert_ne!(fs::read(pdf).unwrap(), before);
        assert!(app.markdown.viewports.contains_key(&id));
        frame(app, &ctx, Default::default());
        assert_eq!(layout(app), original);
        assert_eq!(app.next_float_id, next);
        assert!(matches!(&app.floats[2].content, FloatContent::Image(t) if t.id()==image.id()));
        app.open_annotation_note(beta, egui::Pos2::ZERO);
        assert_eq!(app.floats.len(), 3);
        assert_eq!(app.floats[2].id, id);
        assert!(app.commit_body_edit(owner, "updated"));
        app.save_in_place_now().unwrap();
        frame(app, &ctx, Default::default());
        assert!(matches!(&app.floats[2].content, FloatContent::Text(t) if t=="updated"));
        assert!(app.delete_annotation(beta));
        app.save_in_place_now().unwrap();
        assert_eq!(app.floats.len(), 2);
        assert!(!app.floats.iter().any(|w| w.owner == owner));
        app.save_as_to(pdf.with_file_name("copy.pdf"), CopyOptions::default())
            .unwrap();
        assert!(app.floats.is_empty() && app.markdown.viewports.is_empty());
        assert_eq!(app.next_float_id, 1);
    });
}

#[test]
fn unreadable_note_is_protected_while_empty_page_can_save() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::AnnotationIndex.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert!(app.session.is_some() && app.annotations.is_empty());
    assert!(app.message.contains("1 页注释"), "{}", app.message);
    let rect = Rect::new(40.0, 40.0, 18.0, 18.0);
    assert!(!app.add_note_annotation(PageIndex::FIRST, rect, "blocked"));
    assert!(!app.is_dirty());
    app.enter_note_mode();
    let session = app.session.take().unwrap();
    app.render.visible = vec![PageIndex::FIRST, PageIndex::new(1)];
    for page in [PageIndex::FIRST, PageIndex::new(1)] {
        app.finish_point_selection(&session, session.placement(page).unwrap().rect.center());
        if page == PageIndex::FIRST {
            assert!(app.note_dialog.is_none() && app.message.contains("只读"));
        }
    }
    app.session = Some(session);
    let note = app.note_dialog.as_mut().unwrap();
    assert_eq!(note.page, PageIndex::new(1));
    note.text = "accepted".into();
    assert!(app.commit_note_draft());
    if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    app.save_in_place_now().unwrap();
    app.open(&pdf, None);
    assert!(!app.annotation_page_writable(PageIndex::FIRST));
    assert!(app.annotation_page_writable(PageIndex::new(1)));
    assert_eq!(
        app.annotations.get(id_for(&app, "accepted")).unwrap().page,
        PageIndex::new(1)
    );
    let bytes = fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(&Sample::AnnotationIndex.pdf_bytes()));
    let entries = backend_pdfium::pdf_index::page_annotations(&bytes).unwrap();
    assert_eq!(entries[0][0].reference.unwrap().num, 5);
    assert_eq!(entries[1].len(), 1);
}

#[test]
fn broken_page_index_does_not_block_independent_incremental_edit() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("partial.pdf");
    // 制造两个等价的顶层键，保持交叉引用偏移不变。
    let source = String::from_utf8(Sample::AnnotationIndex.pdf_bytes()).unwrap();
    let changed = source.replacen("/Resources << >> /Annots", "/Ann#6fts []     /Annots", 1);
    assert_eq!(source.len(), changed.len());
    fs::write(&pdf, &changed).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert!(!app.annotation_page_writable(PageIndex::FIRST));
    assert!(app.add_note_annotation(
        PageIndex::new(1),
        Rect::new(40., 40., 18., 18.),
        "independent"
    ));
    app.save_in_place_now().unwrap();
    let bytes = fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(changed.as_bytes()));
    let pages = backend_pdfium::pdf_index::annotation_index(&bytes).unwrap();
    assert!(pages[0].as_ref().unwrap_err().contains("重复"));
    assert_eq!(pages[1].as_ref().unwrap().len(), 1);
    assert_eq!(app.annotations.len(), 1);
}

#[test]
fn restored_ink_survives_trimming_and_discarding_redo_before_save() {
    with_annotations(|app, pdf| {
        let id = id_for(app, "two strokes");
        let original = app.annotations.get(id).unwrap().clone();
        app.history.set_cap(1);
        add_text_preview(app, "saved");
        assert!(app.delete_annotation(id));
        assert_eq!(app.history.dropped(), 1);
        app.save_in_place_now().unwrap();
        assert!(!app.is_dirty());
        app.undo_edit();
        assert_eq!(
            app.changes(),
            Changes {
                pdf: true,
                data: false
            }
        );
        app.redo_edit();
        assert!(!app.is_dirty());
        app.undo_edit();
        // 删除命令已经离开历史，但恢复的外部注释仍须按原件写回。
        add_text_preview(app, "branch");
        assert!(!app.history.can_redo());
        assert_eq!(
            app.changes(),
            Changes {
                pdf: true,
                data: true
            }
        );
        app.save_in_place_now().unwrap();
        app.open(pdf, None);
        assert!(app.error.is_none());
        assert_eq!(app.custom_previews.len(), 2);
        let restored = app.annotations.get(id_for(app, "two strokes")).unwrap();
        assert_eq!(restored.pdf_ref, original.pdf_ref);
        assert!(restored.ink_strokes().eq(original.ink_strokes()));
        assert!(!app.is_dirty());
    });
}

#[test]
fn linearized_adobe_survives_repeated_in_place_edits() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let path = dir.0.join("adobe.pdf");
    let original = include_bytes!("../../../../../backend-pdfium/tests/fixtures/s6b/adobe.pdf");
    fs::write(&path, original).unwrap();
    let mut app = reader();
    app.open(&path, None);
    assert_eq!(app.annotations.len(), 5);
    let id = id_for(&app, "highlight");
    for i in 1..=6 {
        let y = 400. - 20. * i as f32;
        assert!(app.annotate_ink(
            PageIndex::FIRST,
            &[Point::new(30., y), Point::new(70., y + 10.)],
            2.
        ));
        app.save_in_place_now().unwrap();
        assert_eq!(app.annotations.len(), 5 + i);
        assert_eq!(id_for(&app, "highlight"), id);
        assert!(app.annotation_page_writable(PageIndex::FIRST));
    }
    assert!(app.commit_body_edit(FloatOwner::Annotation(id), "外部高亮"));
    app.save_in_place_now().unwrap();
    assert!(app.delete_annotation(id));
    app.save_in_place_now().unwrap();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    app.open(&path, None);
    assert_eq!(app.annotations.len(), 11);
    let restored = id_for(&app, "外部高亮");
    assert_eq!(app.annotations.get(restored).unwrap().color, [255, 98, 0]);
    assert!(fs::read(path).unwrap().starts_with(original));
}

#[test]
fn highlight_chart_preserves_both_sources_after_edits() {
    use pdfcore::annotation::AnnotationKind;

    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let path = dir.0.join("chart.pdf");
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../test_samples/highlight-colors.pdf"),
        &path,
    )
    .unwrap();
    let mut app = reader();
    app.open(&path, None);
    let verify = |app: &PdfReaderApp| {
        let mut counts = [0usize; 3];
        for a in app.annotations.on_page(PageIndex::FIRST) {
            assert!(matches!(a.kind, AnnotationKind::Highlight { .. }));
            assert_eq!(a.color, [255, 255, 0]);
            let external = app.annotation_pdf.external_ids.contains(&a.id);
            match (external, a.opacity) {
                (true, 1.) => counts[0] += 1,
                (false, 1.) => counts[1] += 1,
                (false, 0.5) => counts[2] += 1,
                other => panic!("非预期样式 {other:?}"),
            }
        }
        assert_eq!(counts, [8; 3]);
        assert!(!app.changes().pdf);
    };
    verify(&app);
    let page = PageIndex::new(1);
    assert!(app.annotation_page_writable(page));
    let point = Point::new(180., 140.);
    assert!(app.annotate_ink(page, &[Point::new(150., 140.), Point::new(260., 140.)], 3.0));
    let ink = app.annotations.on_page(page).next().unwrap().id;
    let (_, pure_blue) = MARKUP_COLORS[1][3];
    assert!(app.add_annotation_styled(
        page,
        AnnotationKind::Highlight {
            quads: vec![Rect::new(140., 130., 150., 25.)]
        },
        pure_blue,
        1.
    ));
    app.show_annotations = true;
    app.render.visible = vec![page];
    let session = app.session.as_ref().unwrap();
    let hit = session.placement(page).unwrap().page_to_content(point);
    assert_eq!(app.annotation_at(session, hit), Some(ink));
    app.show_annotations = false;
    assert_eq!(app.annotation_at(session, hit), None);
    app.show_annotations = true;
    if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    app.save_in_place_now().unwrap();
    app.open(&path, None);
    verify(&app);
    let blue = app
        .annotations
        .on_page(page)
        .find(|a| matches!(a.kind, AnnotationKind::Highlight { .. }))
        .unwrap();
    assert_eq!(blue.color, [0, 0, 255]);
    assert_eq!(blue.opacity, 1.);
}
