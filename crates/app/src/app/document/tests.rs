use super::*;
use crate::app::{
    replay::samples::Sample,
    test_support::{add_text_preview, reader, Scratch},
};
use std::fs;

fn set_image(app: &PdfReaderApp) {
    let image = crate::image_store::ImageRef {
        record_id: "sample".into(),
        revision: 1,
    };
    app.markdown.images.insert(&image, Arc::from([1, 2, 3]));
}

#[test]
fn rapid_switch_keeps_each_files_position_and_drops_stale_work() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Strip.write(&dir.0).unwrap();
    let mut app = reader();
    app.settings
        .remember_document(crate::settings::DocumentState {
            path: settings_key(&a),
            page: 2,
            zoom: 1.75,
            horizontal: true,
            horizontal_scroll: true,
            anchor: Some([1540.0, 0.0]),
            opened_at: 1,
        });
    app.open(&a, None);
    let first = app.document_load_token;
    assert!(app.horizontal_layout && app.pending_view_restore.is_some());
    let pages = &app.session.as_ref().unwrap().layout().placements;
    assert!(pages[1].rect.x > pages[0].rect.x);
    app.commands.push(ViewerCommand::SetZoom(3.0));
    app.commands
        .push(ViewerCommand::GoToPage(PageIndex::new(2)));
    app.events
        .push(SessionEvent::CurrentPageChanged(PageIndex::new(2)));
    app.pending_layout = Some(true);
    app.enter_ink_mode();
    app.interaction.drag = Some(Drag::Ink(InkStroke::start(
        PageIndex::FIRST,
        2.0,
        Point::new(1.0, 1.0),
    )));
    app.context_annotation = Some(AnnotationId(1));
    app.search_input = "old".into();
    app.annotation_search = "old".into();
    app.runtime.last_visible.push(PageIndex::new(2));
    app.runtime.preview_until = Some(app.runtime.clock.now());
    app.markdown.hover_key = Some(PreviewKey {
        page: PageIndex::FIRST,
        id: 0,
    });
    app.render
        .band_since
        .insert(PageIndex::FIRST, (1000, app.runtime.clock.now()));
    app.page_edit = Some("3".into());
    app.save_flow.pending_save = true;
    set_image(&app);
    app.open(&b, None);
    assert_ne!(first, app.document_load_token);
    assert!(!app.horizontal_layout);
    assert!(app.pending_view_restore.is_none() && app.pending_layout.is_none());
    assert!(app.commands.is_empty() && app.events.is_empty());
    assert!(app.interaction.drag.is_none() && app.interaction.previous_tool().is_none());
    assert!(app.context_annotation.is_none() && app.page_edit.is_none());
    assert!(app.search_input.is_empty() && app.annotation_search.is_empty());
    assert!(app.runtime.last_visible.is_empty() && app.runtime.preview_until.is_none());
    assert!(app.markdown.hover_key.is_none() && app.markdown.images.is_empty());
    assert!(app.render.band_since.is_empty() && !app.save_flow.pending_save);
    assert_eq!(app.session.as_ref().unwrap().page_count(), 1);
    // A 的恢复还没执行，立即切回也不能把第 1 页覆盖到阅读记录里。
    app.open(&a, None);
    let ctx = egui::Context::default();
    for _ in 0..3 {
        app.apply_pending_view_restore(&ctx);
    }
    assert!(matches!(app.commands.as_slice(), [
        ViewerCommand::GoToPage(page), ViewerCommand::SetZoom(zoom), ViewerCommand::SetScroll(scroll)
    ] if page.get() == 2 && *zoom == 1.75 && scroll.x == 1540.0));
}

#[test]
fn invalid_pdf_and_failed_verification_leave_the_old_session_editable() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Rotated.write(&dir.0).unwrap();
    let bad = dir.0.join("bad.pdf");
    fs::write(&bad, "not a pdf").unwrap();
    let mut app = reader();
    app.open(&a, None);
    let token = app.document_load_token;
    add_text_preview(&mut app, "原笔记");
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    app.search_input = "保留搜索".into();
    set_image(&app);
    app.open(&bad, None);
    assert!(app.error.is_some());
    let missing_notes = SavePlan::Copy(CopyOptions::default());
    let no_notes = SavePlan::Copy(CopyOptions {
        write_original: false,
        write_target: false,
        overwrite: Overwrite::Unconfirmed,
    });
    assert!(app
        .reopen_after_save(&b, no_notes, "", PdfSource::read(&b).unwrap())
        .unwrap_err()
        .to_string()
        .contains("页数"));
    let resized = dir.0.join("resized.pdf");
    fs::write(
        &resized,
        backend_pdfium::fixtures::many_page_pdf(3, 350.0, 460.0),
    )
    .unwrap();
    assert!(app
        .reopen_after_save(&resized, no_notes, "", PdfSource::read(&resized).unwrap())
        .unwrap_err()
        .to_string()
        .contains("页面尺寸"));
    assert!(app
        .reopen_after_save(&a, missing_notes, "{}", PdfSource::read(&a).unwrap())
        .unwrap_err()
        .to_string()
        .contains("数据文件"));
    assert!(app
        .reopen_after_save(&a, no_notes, "", PdfSource::read(&a).unwrap())
        .unwrap_err()
        .to_string()
        .contains("注释数量"));
    assert_eq!(app.document_path.as_ref(), Some(&a));
    assert_eq!(token, app.document_load_token);
    assert_eq!(app.search_input, "保留搜索");
    assert_eq!(app.markdown.images.len(), 1);
    assert_eq!(app.annotations.len(), 1);
    assert_eq!(
        app.changes(),
        Changes {
            pdf: true,
            data: true
        }
    );
    app.undo_edit();
    assert_eq!(
        app.changes(),
        Changes {
            pdf: false,
            data: true
        }
    );
    app.save_in_place_now().unwrap();
    app.open(&b, None);
    assert!(app.history.is_empty() && app.custom_previews.is_empty());
    assert!(!app.is_dirty());
    app.open(&a, None);
    assert_eq!(app.custom_previews[0].text.as_deref(), Some("原笔记"));
}

#[test]
fn save_and_reopen_retains_preview_identity_rotation_and_undo() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = dir.0.join("copy.pdf");
    let mut app = reader();
    app.open(&a, None);
    add_text_preview(&mut app, "甲");
    let id = app.custom_previews[0].image_id.clone();
    let next = app.next_preview_id.clone();
    let token = app.document_load_token;
    app.horizontal_layout = true;
    app.horizontal_scroll = true;
    let session = app.session.as_mut().unwrap();
    session.handle(ViewerCommand::RotateClockwise, &mut Vec::new());
    session.handle(ViewerCommand::SetZoom(1.5), &mut Vec::new());
    set_image(&app);
    app.switch_tool(Tool::Select);
    app.enter_ink_mode();
    app.interaction.drag = Some(Drag::Ink(InkStroke::start(
        PageIndex::FIRST,
        2.0,
        Point::new(1.0, 1.0),
    )));
    app.save_as_to(
        b.clone(),
        CopyOptions {
            write_original: false,
            ..Default::default()
        },
    )
    .unwrap();
    assert_ne!(token, app.document_load_token);
    assert!(app.interaction.drag.is_none());
    assert_eq!(app.interaction.tool(), Tool::Ink);
    assert!(app.interaction.escape().is_some());
    assert_eq!(app.interaction.tool(), Tool::Select);
    assert_eq!(app.settings.document(&settings_key(&a)).unwrap().zoom, 1.5);
    assert_eq!(app.document_path.as_ref(), Some(&b));
    for path in [&a, &b] {
        let state = app.settings.document(&settings_key(path)).unwrap();
        assert!(state.horizontal && state.horizontal_scroll);
    }
    app.horizontal_scroll = false;
    app.remember_document_view();
    assert!(
        app.settings
            .document(&settings_key(&a))
            .unwrap()
            .horizontal_scroll
    );
    assert!(
        !app.settings
            .document(&settings_key(&b))
            .unwrap()
            .horizontal_scroll
    );
    assert_eq!(app.markdown.images.len(), 1);
    assert_eq!(app.custom_previews[0].image_id, id);
    assert_eq!(app.next_preview_id, next);
    assert!(!app.is_dirty());
    let session = app.session.as_ref().unwrap();
    assert_eq!(session.state().user_rotation, Rotation::Clockwise90);
    let pages = &session.layout().placements;
    assert!(pages[1].rect.x > pages[0].rect.x);
    app.remember_document_view();
    assert_eq!(app.settings.document(&settings_key(&b)).unwrap().zoom, 1.5);
    app.undo_edit();
    assert!(app.custom_previews.is_empty() && app.changes().data);
    app.redo_edit();
    assert_eq!(app.custom_previews[0].image_id, id);
    assert!(!app.is_dirty());
}

#[test]
fn preview_outside_the_document_protects_the_whole_sidecar() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let path = Sample::Preview.write(&dir.0).unwrap();
    let sidecar = persist::sidecar_path(&path);
    let invalid = fs::read_to_string(&sidecar)
        .unwrap()
        .replace("\"page\": 0", "\"page\": 3");
    fs::write(&sidecar, &invalid).unwrap();
    let mut app = reader();
    app.open(&path, None);
    assert!(app.session.is_some() && app.sidecar_base.baseline().is_err());
    assert!(app.custom_previews.is_empty() && !app.is_dirty());
    add_text_preview(&mut app, "另存");
    assert!(app.save_in_place_now().is_err());
    assert_eq!(fs::read_to_string(&sidecar).unwrap(), invalid);
}

#[test]
fn frame_switch_replaces_queued_view_commands_before_dispatch() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Many.write(&dir.0).unwrap();
    let mut app = reader();
    let ctx = egui::Context::default();
    let frame = |app: &mut PdfReaderApp| {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(850.0, 600.0),
            )),
            ..Default::default()
        };
        ctx.run_ui(input, |ui| app.frame(ui))
            .drop_without_applying_deltas();
    };
    app.settings
        .remember_document(crate::settings::DocumentState {
            path: settings_key(&a),
            page: 2,
            zoom: 1.5,
            horizontal: true,
            horizontal_scroll: true,
            anchor: None,
            opened_at: 1,
        });
    app.open(&a, None);
    frame(&mut app);
    frame(&mut app);
    // 恰在 A 的延迟跳页即将执行时切到 B。
    app.request_open(b.clone());
    frame(&mut app);
    assert!(app.opening.is_some());
    assert_eq!(app.document_path.as_ref(), Some(&a));
    crate::app::test_support::finish_opening(&mut app, &ctx);
    frame(&mut app);
    assert_eq!(app.document_path.as_ref(), Some(&b));
    let state = app.session.as_ref().unwrap().state();
    assert_eq!(state.current_page, PageIndex::FIRST);
    assert_eq!(state.zoom, 1.0);
    app.request_open(a.clone());
    frame(&mut app);
    crate::app::test_support::finish_opening(&mut app, &ctx);
    for _ in 0..5 {
        frame(&mut app);
    }
    let session = app.session.as_ref().unwrap();
    assert_eq!(app.document_path.as_ref(), Some(&a));
    assert_eq!(session.state().current_page, PageIndex::new(2));
    assert_eq!(session.state().zoom, 1.5);
    assert!(session.viewport().scroll.x > 0.0);
}

#[test]
fn switching_documents_forgets_decoded_internal_images_in_the_same_context() {
    use crate::image_store::{encode_png, ImageRef};
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let a = Sample::A4.write(&dir.0).unwrap();
    let b = Sample::Many.write(&dir.0).unwrap();
    let mut app = reader();
    let ctx = egui::Context::default();
    let uri = "pd-img://shared?rev=1";
    let image = ImageRef {
        record_id: "shared".into(),
        revision: 1,
    };
    let load = || {
        let start = std::time::Instant::now();
        loop {
            let poll = ctx.try_load_texture(
                uri,
                egui::TextureOptions::LINEAR,
                egui::load::SizeHint::Width(2),
            );
            if !matches!(poll, Ok(egui::load::TexturePoll::Pending { .. })) {
                break poll;
            }
            assert!(start.elapsed().as_secs() < 5, "PNG 解码超时");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    };
    app.open(&a, None);
    app.ensure_image_loaders(&ctx);
    let png = encode_png(&egui::ColorImage::filled([2, 2], egui::Color32::RED)).unwrap();
    app.markdown.images.insert(&image, png);
    assert!(matches!(load(), Ok(egui::load::TexturePoll::Ready { .. })));
    // PNG 淘汰后，egui 仍持有已解码的纹理，不能靠遍历 PNG 缓存清理它。
    for revision in 0..40 {
        app.markdown.images.insert(
            &ImageRef {
                record_id: "other".into(),
                revision,
            },
            Arc::from([1, 2, 3]),
        );
    }
    assert!(app.markdown.images.get(&image).is_none());
    assert!(app.markdown.images.available(&image));
    app.open(&dir.0.join("missing.pdf"), None);
    app.ensure_image_loaders(&ctx);
    assert!(matches!(load(), Ok(egui::load::TexturePoll::Ready { .. })));
    app.open(&b, None);
    assert!(app.error.is_none());
    app.ensure_image_loaders(&ctx);
    assert!(app.markdown.images.is_empty());
    assert!(load().is_err(), "新文档不能命中上一文档相同 URI 的纹理");
    let png = encode_png(&egui::ColorImage::filled([3, 4], egui::Color32::BLUE)).unwrap();
    app.markdown.images.insert(&image, png);
    let Ok(egui::load::TexturePoll::Ready { texture }) = load() else {
        panic!("新文档未加载自己的图片")
    };
    assert_eq!(texture.size, egui::vec2(3.0, 4.0));
    app.markdown.images.retain_displayed(&Default::default());
    app.markdown.images.flush_invalidated(&ctx);
    assert!(ctx.tex_manager().read().meta(texture.id).is_none());
    assert!(app.markdown.images.get(&image).is_some());
}

#[test]
fn strict_sidecar_validates_links_and_mark_pairing_before_restore() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&pdf);
    let valid = r#"{
        "version":5,
        "links":[[{"rect":[1,2,3,4],"dest":{"kind":"page","page":1,"offset":[11.1,20.2]}}],[],[]],
        "dest_marks":[[],[{"point":[11,20],"rect":[0,0,20,20],"body":[100,100],"scale":1,"image_id":"dest-a","image_revision":0}],[]],
        "custom_previews":[]
    }"#;
    let mut app = reader();
    for invalid in [
        valid.replace(r#""page":1"#, r#""page":3"#),
        valid.replace("],[],[]", "],[]"),
        valid.replace("[11,20]", "[12,20]"),
        valid.replace("}],[]]", "}]]"),
    ] {
        fs::write(&notes, &invalid).unwrap();
        app.open(&pdf, None);
        assert!(app.sidecar_base.baseline().is_err(), "{invalid}");
        assert!(!app.is_dirty());
        assert!(app
            .dest_marks
            .iter()
            .flatten()
            .all(|m| m.image_id != "dest-a"));
        assert_eq!(fs::read_to_string(&notes).unwrap(), invalid);
    }
    fs::write(&notes, valid).unwrap();
    app.open(&pdf, None);
    assert_eq!(app.dest_marks[1][0].image_id, "dest-a");
    add_text_preview(&mut app, "保存并读回");
    app.save_in_place_now().unwrap();
    app.open(&pdf, None);
    assert_eq!(app.dest_marks[1][0].image_id, "dest-a");
    assert_eq!(app.custom_previews.len(), 1);
}

#[test]
fn failed_readback_is_readonly_on_open_and_fatal_after_save() {
    let read = |after_save| {
        prepare::check_annotations(
            1,
            &[],
            Ok(vec![Ok(vec![])]),
            Err("无法加载注释".into()),
            after_save,
        )
    };
    let (data, index) = read(false).unwrap();
    let mut app = reader();
    app.merge_readback(&data, &index, vec![]);
    app.describe_open("test", 0, false);
    assert!(app.message.contains("注释读取失败") && app.message.contains("只读"));
    assert!(!app.annotation_page_writable(PageIndex::FIRST));
    assert!(!app.add_note_annotation(PageIndex::FIRST, Rect::new(1., 1., 18., 18.), "blocked"));
    assert!(!app.history.can_undo());
    assert!(read(true).is_err());
}

#[test]
fn empty_page_losing_its_index_cannot_replace_the_session() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let mut candidate = app
        .prepare_document(
            &pdf,
            LoadRequest::Open { password: None },
            &mut Operation::new(DocumentAction::Open, None),
        )
        .unwrap();
    assert!(app.verify_saved_annotations(&candidate).is_ok());
    candidate.ref_pages.as_mut().unwrap()[1] = Err("计数失败".into());
    let error = app.verify_saved_annotations(&candidate).unwrap_err();
    assert!(error.to_string().contains("第 2 页"));
    assert!(app.annotation_page_writable(PageIndex::new(1)));
    assert!(!app.annotation_page_writable(PageIndex::new(3)));
}

mod transitions;

#[test]
fn candidate_with_broken_reply_is_rejected_even_when_both_bodies_match() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("thread.pdf");
    fs::write(
        &pdf,
        include_bytes!("../../../../../test_samples/annotation-restyle-before.pdf"),
    )
    .unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let mut candidate = app
        .prepare_document(
            &pdf,
            LoadRequest::Open { password: None },
            &mut Operation::new(DocumentAction::Open, None),
        )
        .unwrap();
    assert!(app.verify_saved_annotations(&candidate).is_ok());
    let entry = candidate.ref_pages.as_mut().unwrap()[0]
        .as_mut()
        .unwrap()
        .iter_mut()
        .find(|e| e.reply_to.is_some())
        .unwrap();
    entry.reply_to = None;
    assert!(app
        .verify_saved_annotations(&candidate)
        .unwrap_err()
        .to_string()
        .contains("回复关系"));
}

#[test]
fn pdf_version_controls_edits_across_switch_and_real_save() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let low = dir.0.join("low.pdf");
    let upgraded = dir.0.join("upgraded.pdf");
    let original = include_bytes!("../../../../../test_samples/version-header.pdf");
    let raised = include_bytes!("../../../../../test_samples/version-catalog.pdf");
    assert!(raised.starts_with(original));
    fs::write(&low, original).unwrap();
    fs::write(&upgraded, raised).unwrap();
    let mut app = reader();
    app.open(&low, None);
    assert_eq!(app.annotation_pdf.version.unwrap().label(), "1.4");
    assert!(app.message.contains("低于 1.5"), "{}", app.message);
    let id = app.annotations.iter().next().unwrap().id;
    let note = |app: &mut PdfReaderApp| {
        app.add_note_annotation(PageIndex::FIRST, Rect::new(72., 240., 18., 18.), "new")
    };
    assert!(!note(&mut app));
    assert!(!app.delete_annotation(id));
    assert!(app.commit_reply(id, "blocked").is_err());
    assert!(!app.is_dirty());
    add_text_preview(&mut app, "reader data");
    app.save_in_place_now().unwrap();
    assert_eq!(fs::read(&low).unwrap(), original);
    app.open(&upgraded, None);
    assert_eq!(app.annotation_pdf.version.unwrap().label(), "1.7");
    assert!(note(&mut app));
    if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some() {
        app.save_in_place_now().unwrap();
        assert!(fs::read(&upgraded).unwrap().starts_with(raised));
        assert_eq!(app.annotation_pdf.version.unwrap().label(), "1.7");
        assert!(app.annotation_page_writable(PageIndex::FIRST));
        assert_eq!(app.annotations.len(), 2);
        assert_eq!(
            app.annotations.get(id).unwrap().body.as_deref(),
            Some("Original note")
        );
    } else {
        app.undo_edit();
    }
    app.open(&low, None);
    assert_eq!(app.custom_previews.len(), 1);
    assert!(!note(&mut app));
    assert!(!app.is_dirty());
}

#[test]
fn low_pdf_version_preserves_duplicate_markers_without_repairing_the_source() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let low = dir.0.join("duplicate.pdf");
    let copy = dir.0.join("copy.pdf");
    let bytes = String::from_utf8(backend_pdfium::fixtures::batch_notes_pdf())
        .unwrap()
        .replacen("%PDF-1.5", "%PDF-1.4", 1)
        .replace("(external-1)", "(pd-fr:1234)")
        .replace("(external-2)", "(pd-fr:1234)");
    fs::write(&low, &bytes).unwrap();
    let mut app = reader();
    app.open(&low, None);
    assert_eq!(app.annotations.len(), 100);
    assert!(app.annotations.get(AnnotationId(1234)).is_some());
    assert!(!app.annotation_pdf.repair_needed && !app.is_dirty());
    assert!(app.pdf_ref_changes().1.is_empty());
    app.save_as_to(copy.clone(), CopyOptions::default())
        .unwrap();
    assert_eq!(app.annotations.len(), 100);
    assert!(!app.is_dirty());
    assert_eq!(fs::read(low).unwrap(), bytes.as_bytes());
    assert_eq!(fs::read(copy).unwrap(), bytes.as_bytes());
}

#[test]
fn unknown_pdf_version_keeps_a_readable_document_read_only() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("unknown.pdf");
    let mut bytes = include_bytes!("../../../../../test_samples/version-header.pdf").to_vec();
    bytes[7] = b'9';
    fs::write(&pdf, &bytes).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    assert_eq!(app.annotations.len(), 1);
    assert!(app.annotation_pdf.version.is_none());
    assert!(app.message.contains("无法确认 PDF 版本"), "{}", app.message);
    assert!(!app.annotation_page_writable(PageIndex::FIRST));
    assert!(!app.is_dirty());
    // 即使其他入口设置了修复标记，提交前也必须拒绝写回。
    app.annotation_pdf.repair_needed = true;
    assert!(app
        .save_in_place_now()
        .unwrap_err()
        .contains("无法确认 PDF 版本"));
    assert_eq!(fs::read(pdf).unwrap(), bytes);
}
