use super::*;

const PDF: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test_samples/annotation-permissions.pdf"
));

#[test]
fn permissions_survive_body_change_and_undo_across_saves() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("permissions.pdf");
    fs::write(&pdf, PDF).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert_eq!(app.annotations.len(), 5);
    let [readonly, locked, contents, both, rich] =
        [1, 2, 3, 4, 5].map(|i| AnnotationId(1_700_000_000_000_000 + i));
    for id in [readonly, locked, contents, both, rich] {
        let access = app.annotation_access(app.annotations.get(id).unwrap());
        assert_eq!(access.readonly, id == readonly || id == both);
        assert!(!access.restyle && !access.move_ink);
        assert!(!app.recolor_annotation(id, [0; 3]));
        if id != locked {
            let owner = FloatOwner::Annotation(id);
            app.open_body_editor(owner, String::new(), None, &egui::Context::default());
            assert!(app.editing_body.is_none());
            assert!(!app.commit_body_edit(owner, "blocked"));
        }
        if id != contents && id != rich {
            assert!(!app.delete_annotation(id));
        }
    }
    assert!(app.annotation_protection(rich).rich_only());
    assert!(!app.changes().pdf && !app.history.can_undo());
    assert!(app.commit_body_edit(FloatOwner::Annotation(locked), "新正文"));
    app.undo_edit();
    assert_eq!(
        app.annotations.get(locked).unwrap().body.as_deref(),
        Some("Original 02")
    );
    app.redo_edit();
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    assert!(app.delete_annotation(contents));
    assert!(app.delete_annotation(rich));
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.len(), 4);
    assert!(!app.delete_annotation(locked));
    app.undo_edit();
    app.undo_edit();
    assert!(app.annotation_protection(rich).rich_only());
    for id in [contents, rich] {
        assert!(!app.commit_body_edit(FloatOwner::Annotation(id), "blocked"));
    }
    app.save_in_place_now().unwrap();
    let mut reopened = reader();
    reopened.open(&pdf, None);
    assert_eq!(reopened.annotations.len(), 6);
    assert_eq!(
        reopened.annotations.get(locked).unwrap().body.as_deref(),
        Some("新正文")
    );
    assert!(!reopened.delete_annotation(locked));
    assert!(reopened.annotation_protection(rich).rich_only());
    assert!(!reopened.annotation_body_editable(contents));
    let index = backend_pdfium::pdf_index::page_annotations(&fs::read(&pdf).unwrap()).unwrap();
    for original in &backend_pdfium::pdf_index::page_annotations(PDF).unwrap()[0] {
        let current = index[0]
            .iter()
            .find(|e| e.reference == original.reference)
            .unwrap();
        assert_eq!(current.protection, original.protection);
        assert_eq!(current.rich_text, original.rich_text);
    }
}

const SIDEBAR_PDF: &[u8] = include_bytes!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../test_samples/annotation-sidebar.pdf"
));

#[test]
fn rich_preview_is_searchable_but_never_written_as_contents() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("sidebar.pdf");
    fs::write(&pdf, SIDEBAR_PDF).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert_eq!(app.annotations.len(), 9);
    let rich = AnnotationId(1_700_000_000_000_005);
    let note = app.annotations.get(rich).unwrap();
    assert!(note.body.is_none());
    assert!(app.annotation_matches_query(note, "second line: 中文测试"));
    assert!(!app.annotation_matches_query(note, "<body"));
    let preview = app.rich_preview(rich).unwrap().display().to_string();
    assert!(preview.starts_with("Protected note & more\nSecond line: 中文测试\n**literal** $x$"));
    let mixed = app
        .annotations
        .iter()
        .find(|a| a.body.as_deref() == Some("Use this plain text"))
        .unwrap();
    assert!(app.annotation_body_editable(mixed.id));
    assert!(!app.annotation_matches_query(mixed, "hidden copy"));
    let stream = app
        .annotations
        .iter()
        .find(|a| app.annotation_matches_query(a, "stream example"))
        .unwrap()
        .id;
    assert!(app
        .rich_preview(stream)
        .unwrap()
        .display()
        .contains("中文数据流 & more."));
    let broken = app
        .annotations
        .iter()
        .find(|a| matches!(app.rich_preview(a.id), Some(RichPreview::Unavailable)))
        .unwrap()
        .id;
    assert!(!app.annotation_matches_query(app.annotations.get(broken).unwrap(), "无法读取"));
    for id in [stream, broken, rich] {
        assert!(!app.annotation_body_editable(id));
        assert!(app.annotation_deletable(id));
    }
    app.open_annotation_note(rich, egui::pos2(360.0, 180.0));
    let ctx = egui::Context::default();
    for enabled in [true, false] {
        app.markdown_floats = enabled;
        crate::app::test_support::frame(&mut app, &ctx, Default::default());
        let window = &app.floats[0];
        assert!(matches!(&window.content, FloatContent::Rich(p) if p.display() == preview));
        assert!(!app.markdown.prepared.contains_key(&window.id));
    }
    app.export_annotation_summary();
    let md = fs::read_to_string(dir.0.join("sidebar.annotations.md")).unwrap();
    assert!(md.contains("Second line: 中文测试"));
    assert!(md.contains(r"\*\*literal\*\* \$x\$"));
    assert!(md.contains("Stream example"));
    assert!(!md.contains("Hidden copy") && !md.contains("<body"));
    assert!(!app.changes().pdf);
    assert!(app.delete_annotation(rich));
    assert!(app.delete_annotation(stream));
    app.save_in_place_now().unwrap();
    app.undo_edit();
    app.undo_edit();
    assert_eq!(app.rich_preview(rich).unwrap().display(), preview);
    assert!(app
        .rich_preview(stream)
        .unwrap()
        .display()
        .starts_with("Stream example"));
    app.save_in_place_now().unwrap();
    let mut reopened = reader();
    reopened.open(&pdf, None);
    assert_eq!(reopened.rich_preview(rich).unwrap().display(), preview);
    assert!(reopened.annotations.get(rich).unwrap().body.is_none());
    assert!(reopened
        .annotations
        .iter()
        .any(|a| reopened.annotation_matches_query(a, "stream example") && a.body.is_none()));
    assert_eq!(reopened.annotations.len(), 9);
}

#[test]
fn annotation_columns_align_in_both_views_and_keep_the_menu_clear() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("columns.pdf");
    fs::write(&pdf, SIDEBAR_PDF).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let mut session = app.session.take().unwrap();
    let ctx = egui::Context::default();
    for view in [AnnotationListView::ByPage, AnnotationListView::Recent] {
        app.annotation_view = view;
        for width in [140.0, 244.0, 480.0] {
            let draw = |ui: &mut egui::Ui| {
                ui.set_width(width);
                app.draw_annotation_list(ui, &mut session);
            };
            let output = ctx.run_ui(Default::default(), draw);
            let mut bodies = vec![];
            let mut ends = vec![];
            let mut untagged = vec![];
            let mut badges = vec![];
            for shape in &output.shapes {
                let egui::Shape::Text(t) = &shape.shape else {
                    continue;
                };
                let text = t.galley.text();
                if [
                    "Original 02",
                    "Original 03",
                    "Original 04",
                    "Protected note & more",
                    "A long comment that should end with an ellipsis in a narrow sidebar.",
                    "Stream example",
                    "无法读取富文本",
                ]
                .contains(&text)
                {
                    bodies.push(t.pos.x);
                    ends.push(shape.clip_rect.max.x);
                    assert!(
                        shape.clip_rect.max.x <= width - 24.0,
                        "{text} {:?}",
                        shape.clip_rect
                    );
                }
                if matches!(text, "Use this plain text" | "A plain comment") {
                    untagged.push(shape.clip_rect.max.x);
                }
                if ["禁止删除", "正文锁定", "只读", "富文本"].contains(&text) {
                    badges.push(t.pos.x + t.galley.size().x);
                }
            }
            output.drop_without_applying_deltas();
            assert_eq!(bodies.len(), 7, "{view:?} {width} {bodies:?}");
            assert!(bodies.iter().all(|x| (x - bodies[0]).abs() < 0.5));
            assert!(ends.iter().all(|x| (x - ends[0]).abs() < 0.5), "{ends:?}");
            assert_eq!(untagged.len(), 2);
            assert!(untagged.iter().all(|x| *x > ends[0] + 12.));
            if width > 200.0 {
                assert_eq!(badges.len(), 7, "{view:?} {width} {badges:?}");
                assert!(badges.iter().all(|x| (x - badges[0]).abs() < 1.0));
            } else {
                assert!(badges.is_empty());
            }
            // 只剩“只读”，仍按文档中存在的四字状态留位。
            app.annotation_search = "original 04".into();
            let filtered = ctx.run_ui(Default::default(), |ui| {
                ui.set_width(width);
                app.draw_annotation_list(ui, &mut session);
            });
            // 搜索框也会绘制输入内容，使用小写查询区分两处文本。
            let end = filtered.shapes.iter().find_map(|s| match &s.shape {
                egui::Shape::Text(t) if t.galley.text() == "Original 04" => Some(s.clip_rect.max.x),
                _ => None,
            });
            filtered.drop_without_applying_deltas();
            assert_eq!(end, Some(ends[0]), "{view:?} {width}");
            app.annotation_search.clear();
        }
    }
}

fn check_readonly_pdf(bytes: &[u8], password: Option<&str>, reason: &str) {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("protected.pdf");
    fs::write(&pdf, bytes).unwrap();
    let mut app = reader();
    app.open(&pdf, password);
    assert!(app.error.is_none(), "{:?}", app.error);
    let a = app.annotations.iter().next().unwrap();
    assert_eq!(a.body.as_deref(), Some("Original note"));
    let id = a.id;
    assert!(!app.annotation_page_writable(a.page), "{}", app.message);
    assert!(app.message.contains(reason), "{}", app.message);
    let access = app.annotation_access(a);
    assert!(access.readonly && !access.move_ink && !access.restyle);
    assert!(!app.commit_body_edit(FloatOwner::Annotation(id), "edit"));
    assert!(app.commit_reply(id, "reply").is_err());
    assert!(!app.delete_annotation(id));
    app.enter_note_mode();
    assert!(!app.interaction.note());
    app.enter_ink_mode();
    assert_ne!(app.interaction.tool(), Tool::Ink);
    app.toggle_markup_tool(MarkupTool::Highlight);
    assert!(app.interaction.markup().is_none());
    assert!(!app.add_note_annotation(PageIndex::FIRST, Rect::new(0., 0., 18., 18.), "new"));
    assert!(!app.is_dirty() && !app.history.can_undo());
    assert_eq!(fs::read(&pdf).unwrap(), bytes);
    assert!(app.pdf_ref_changes().1.is_empty());
    if app.annotation_pdf.has_signatures {
        assert_eq!(app.annotations.len(), 2);
        let copy = dir.0.join("unchanged.pdf");
        app.save_as_to(copy.clone(), CopyOptions::default())
            .unwrap();
        assert_eq!(fs::read(&copy).unwrap(), bytes);
        assert!(!app.annotation_page_writable(PageIndex::FIRST));
    }
    let normal = Sample::A4.write(&dir.0).unwrap();
    app.open(&normal, None);
    assert!(app.add_note_annotation(PageIndex::FIRST, Rect::new(0., 0., 18., 18.), "new"));
}

#[test]
fn encrypted_pdf_rejects_annotation_edits_before_save() {
    check_readonly_pdf(
        include_bytes!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../test_samples/annotation-encrypted.pdf"
        )),
        Some("reader"),
        "加密",
    );
}

#[test]
fn signed_pdf_rejects_annotation_edits_before_save() {
    check_readonly_pdf(
        &backend_pdfium::fixtures::signature_field_pdf(),
        None,
        "签名",
    );
}

#[test]
fn signed_pdf_still_saves_independent_previews() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("signed.pdf");
    let bytes = backend_pdfium::fixtures::signature_field_pdf();
    fs::write(&pdf, &bytes).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert!(app.annotation_pdf.has_signatures);
    assert!(app.save_blocker().is_none());
    add_text_preview(&mut app, "独立笔记");
    assert!(app.changes().data && !app.changes().pdf);
    app.save_in_place_now().unwrap();
    assert_eq!(fs::read(&pdf).unwrap(), bytes);
    app.open(&pdf, None);
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("独立笔记"));
    assert!(!app.is_dirty() && !app.annotation_page_writable(PageIndex::FIRST));
}
