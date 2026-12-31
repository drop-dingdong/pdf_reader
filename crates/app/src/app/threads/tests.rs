use super::*;
use crate::app::test_support::{reader, Scratch};
use std::fs;

const PDF: &[u8] = include_bytes!("../../../../../test_samples/annotation-restyle-before.pdf");
const ROOT: AnnotationId = AnnotationId(1_700_000_000_000_001);
const NOTE: AnnotationId = AnnotationId(1_700_000_000_000_005);

fn with_pdf(bytes: &[u8], run: impl FnOnce(&mut PdfReaderApp)) {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let path = dir.0.join("thread.pdf");
    fs::write(&path, bytes).unwrap();
    let mut app = reader();
    app.open(&path, None);
    assert!(app.error.is_none(), "{:?}", app.error);
    app.render.visible = vec![PageIndex::FIRST];
    run(&mut app);
}

fn check_hit(app: &PdfReaderApp, reply: AnnotationId, expected: Option<AnnotationId>) {
    let session = app.session.as_ref().unwrap();
    let placement = session.placement(PageIndex::FIRST).unwrap();
    let bounds = |id| app.annotations.get(id).unwrap().bounds().unwrap();
    let point = placement.page_to_content(bounds(reply).center());
    assert_eq!(app.annotation_at(session, point), expected);
    assert_eq!(
        app.annotation_at(
            session,
            badge(placement, app.annotations.get(ROOT).unwrap(), 1)
                .unwrap()
                .center()
        ),
        Some(ROOT)
    );
}

fn texts(app: &mut PdfReaderApp, sidebar: bool) -> Vec<String> {
    let ctx = egui::Context::default();
    let mut labels = Vec::new();
    for _ in 0..3 {
        let out = ctx.run_ui(Default::default(), |ui| {
            if sidebar {
                ui.set_width(350.);
                let mut session = app.session.take().unwrap();
                app.draw_annotation_list(ui, &mut session);
                app.session = Some(session);
            } else {
                app.draw_floats(
                    ui,
                    egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850., 600.)),
                );
            }
        });
        labels.clear();
        for s in &out.shapes {
            if let egui::Shape::Text(t) = &s.shape {
                labels.push(t.galley.text().to_owned());
            }
        }
        out.drop_without_applying_deltas();
    }
    labels
}

#[test]
fn separated_reply_hidden_on_page_searchable_and_linked_in_one_window() {
    with_pdf(PDF, |app| {
        assert_eq!(app.threads.group(ROOT), [ROOT, NOTE]);
        check_hit(app, NOTE, None);
        assert!(!texts(app, true).iter().any(|t| t.contains("External 05")));
        app.annotation_search = "External 05".into();
        app.collapsed_annotation_pages.insert(0);
        let labels = texts(app, true);
        for term in ["External 01", "External 05", "匹配 1 条"] {
            assert!(labels.iter().any(|t| t.contains(term)), "{labels:?}");
        }
        assert!(!labels.iter().any(|t| t.contains("External 02")));
        app.open_annotation_note(ROOT, egui::pos2(20., 20.));
        app.threads.folded.insert(ROOT);
        let link = app.annotation_link_uri(NOTE).unwrap();
        app.follow_float_link(&link);
        assert_eq!(app.floats.len(), 1);
        assert_eq!(app.floats[0].owner, FloatOwner::Annotation(ROOT));
        assert_eq!(app.threads.scroll_to, Some(NOTE));
        assert!(app.threads.expanded.contains(&ROOT));
        for md in [true, false] {
            app.markdown_floats = md;
            let labels = texts(app, false);
            assert!(
                labels.iter().any(|t| t.contains("External 05")),
                "{labels:?}"
            );
            assert!(
                labels.iter().any(|t| t.contains("External 01")),
                "{labels:?}"
            );
            assert!(app.threads.scroll_to.is_none());
        }
        assert!(!app.is_dirty());
        assert_eq!(fs::read(app.document_path.as_ref().unwrap()).unwrap(), PDF);
    });
}

#[test]
fn reply_draft_and_undo_stay_bound_to_the_child() {
    with_pdf(PDF, |app| {
        let owner = FloatOwner::Annotation(NOTE);
        app.open_annotation_note(NOTE, egui::Pos2::ZERO);
        let window = app.floats[0].id;
        app.open_body_editor(owner, "回复草稿".into(), None, &egui::Context::default());
        app.close_float(window);
        assert_eq!(app.floats.len(), 1);
        assert!(matches!(
            app.save_flow.pending_edit_action,
            Some(EditDiscardAction::CloseFloat(_))
        ));
        app.save_flow.pending_edit_action = None;
        assert!(app.save_body_draft());
        assert_eq!(app.body_source(owner), Some("回复草稿"));
        assert_eq!(
            app.body_source(FloatOwner::Annotation(ROOT)),
            Some("External 01 中文")
        );
        app.undo_edit();
        assert_eq!(app.body_source(owner), Some("External 05 中文"));
        assert!(app.delete_annotation(NOTE));
        assert!(app.threads.group(ROOT).is_empty());
        assert_eq!(app.floats.len(), 1);
        if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some() {
            app.save_in_place_now().unwrap();
        }
        app.undo_edit();
        assert_eq!(app.threads.group(ROOT), [ROOT, NOTE]);
        if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some() {
            app.save_in_place_now().unwrap();
        }
        assert_eq!(app.threads.root(NOTE), ROOT);
        assert_eq!(app.floats[0].id, window);
    });
}

#[test]
fn nested_geometry_stays_visible_and_cycles_or_missing_parents_fall_back() {
    with_pdf(PDF, |app| {
        let ink = AnnotationId(ROOT.get() + 3);
        app.threads.parents.insert(ink, ROOT);
        app.threads.parents.insert(NOTE, ink);
        app.threads.rebuild(&app.annotations);
        assert_eq!(app.threads.group(ROOT), [ROOT, ink, NOTE]);
        assert_eq!(app.threads.node(NOTE).unwrap().depth, 2);
        assert_eq!(app.threads.anchor(ink), ink);
        assert_eq!(app.threads.anchor(NOTE), ink);
        app.threads.folded.extend([ROOT, ink]);
        app.open_annotation_note(NOTE, egui::Pos2::ZERO);
        assert!(app.threads.folded.is_empty());
        for parent in [NOTE, AnnotationId(999)] {
            app.threads.parents.insert(ROOT, parent);
            app.threads.rebuild(&app.annotations);
            assert!(app.threads.group(ROOT).is_empty());
            assert_eq!(app.threads.anchor(NOTE), NOTE);
        }
    });
}

#[test]
fn grouped_notes_are_not_replies() {
    let mut bytes = PDF.to_vec();
    let key = b"/Subj(Review) /IRT 37 0 R /RT /R";
    let at = bytes.windows(key.len()).rposition(|v| v == key).unwrap();
    bytes[at..at + key.len()].copy_from_slice(b"/Subj(Ok) /IRT 37 0 R /RT /Group");
    with_pdf(&bytes, |app| {
        assert!(app.threads.group(ROOT).is_empty());
        assert!(app.commit_reply(ROOT, "no").is_err());
        assert!(app.commit_reply(NOTE, "no").is_err());
        assert_eq!(app.threads.anchor(NOTE), NOTE);
    });
}

#[test]
fn external_default_reply_uses_the_same_thread() {
    let bytes = include_bytes!("../../../tests/fixtures/roundtrip/mupdf.pdf");
    with_pdf(bytes, |app| {
        let id = app
            .annotations
            .iter()
            .find(|a| a.body.as_deref() == Some("Reply 01"))
            .unwrap()
            .id;
        assert_eq!(app.threads.group(ROOT), [ROOT, id]);
        assert_eq!(app.threads.anchor(NOTE), NOTE);
        assert!(app.annotation_link_uri(id).is_none());
        app.allow_external_annotation_links = true;
        app.follow_float_link(&app.annotation_link_uri(id).unwrap());
        assert_eq!(app.threads.scroll_to, Some(id));
        assert_eq!(app.thread_owner(0), Some(ROOT));
    });
}

// 可选本地 Acrobat 返存件。只在临时副本上读取，不随仓库分发。
#[test]
#[ignore = "需要 PDF_READER_ACROBAT_THREAD 指向带有「保留回复」的往返样本"]
fn overlapping_acrobat_reply() {
    let bytes = fs::read(std::env::var_os("PDF_READER_ACROBAT_THREAD").unwrap()).unwrap();
    with_pdf(&bytes, |app| {
        let reply = app
            .annotations
            .iter()
            .find(|a| a.body.as_deref() == Some("保留回复"))
            .unwrap()
            .id;
        assert_eq!(app.threads.group(ROOT), [ROOT, reply]);
        check_hit(app, reply, Some(ROOT));
        assert_eq!(app.threads.anchor(NOTE), NOTE);
        app.open_annotation_note(reply, egui::pos2(20., 20.));
        let labels = texts(app, false);
        for term in ["保留回复", "本地01"] {
            assert!(labels.iter().any(|t| t.contains(term)), "{labels:?}");
        }
        assert_eq!(
            fs::read(app.document_path.as_ref().unwrap()).unwrap(),
            bytes
        );
    });
}

#[test]
fn thread_buttons_and_double_click_target_the_reply() {
    with_pdf(PDF, |app| {
        let ctx = egui::Context::default();
        let canvas = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850., 600.));
        app.open_annotation_note(ROOT, egui::pos2(30., 40.));
        let mut time = 0.;
        let mut copied = Vec::new();
        let mut frame = |app: &mut PdfReaderApp, events| {
            time += 0.04;
            let input = egui::RawInput {
                screen_rect: Some(canvas),
                events,
                time: Some(time),
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                app.canvas_layer = ui.layer_id();
                app.draw_floats(ui, canvas);
                app.detect_body_double_click(ui);
            });
            for command in &out.platform_output.commands {
                if let egui::OutputCommand::CopyText(text) = command {
                    copied.push(text.clone());
                }
            }
            let mut labels = HashMap::new();
            let mut actions = Vec::new();
            for s in &out.shapes {
                if let egui::Shape::Mesh(mesh) = &s.shape {
                    let rect = mesh.calc_bounds();
                    if rect.top() > app.floats[0].rect.top() + crate::view::FLOAT_TITLE_HEIGHT {
                        actions.push(rect.center());
                    }
                }
                if let egui::Shape::Text(t) = &s.shape {
                    let p = t.pos + t.galley.size() * 0.5;
                    if s.clip_rect.contains(p) {
                        labels.insert(t.galley.text().to_owned(), p);
                    }
                }
            }
            actions.sort_by(|a, b| a.x.total_cmp(&b.x));
            for (name, pos) in ["铅笔", "链接", "更多"].into_iter().zip(actions) {
                labels.insert(name.to_owned(), pos);
            }
            out.drop_without_applying_deltas();
            labels
        };
        let mut click = |app: &mut PdfReaderApp, target: &str, times| {
            for _ in 0..9 {
                frame(app, vec![]);
            }
            let labels = frame(app, vec![]);
            let pos = *labels
                .get(target)
                .or_else(|| {
                    labels
                        .iter()
                        .find(|(t, _)| t.contains(target))
                        .map(|(_, pos)| pos)
                })
                .unwrap_or_else(|| panic!("{target} {labels:?}"));
            for _ in 0..times {
                for pressed in [true, false] {
                    frame(
                        app,
                        vec![
                            egui::Event::PointerMoved(pos),
                            egui::Event::PointerButton {
                                pos,
                                button: egui::PointerButton::Primary,
                                pressed,
                                modifiers: Default::default(),
                            },
                        ],
                    );
                }
            }
        };
        click(app, "1 条回复", 1);
        assert!(app.threads.folded.contains(&ROOT));
        click(app, "1 条回复", 1);
        assert!(!app.threads.folded.contains(&ROOT));
        click(app, "回复", 1);
        assert!(app.replying());
        assert_eq!(app.body_edit_owner(), Some(FloatOwner::Annotation(NOTE)));
        app.editing_body = None;
        click(app, "链接", 1);
        click(app, "铅笔", 1);
        assert_eq!(app.body_edit_owner(), Some(FloatOwner::Annotation(NOTE)));
        app.editing_body = None;
        app.markdown_floats = false;
        // 上一组操作距双击需超过 egui 的连击判定时间。
        click(app, "External 05", 2);
        assert_eq!(app.body_edit_owner(), Some(FloatOwner::Annotation(NOTE)));
        app.editing_body = None;
        app.floats.clear();
        let other = AnnotationId(ROOT.get() + 1);
        app.open_annotation_note(other, egui::pos2(30., 40.));
        click(app, "回复", 1);
        assert!(app.replying());
        assert_eq!(app.body_edit_owner(), Some(FloatOwner::Annotation(other)));
        assert_eq!(copied, [app.annotation_link_uri(NOTE).unwrap()]);
        assert!(!app.is_dirty());
    });
}

#[test]
fn nested_pdf_scrolls_to_linked_reply_and_keeps_other_marks_independent() {
    let bytes = include_bytes!("../../../../../test_samples/annotation-threads.pdf");
    with_pdf(bytes, |app| {
        let [root, first, second, third, last, line, note] =
            [1, 2, 3, 4, 5, 6, 7].map(|i| AnnotationId(1_700_000_000_000_100 + i));
        assert_eq!(
            app.threads.group(root),
            [root, first, second, third, last, line]
        );
        assert_eq!(app.threads.node(last).unwrap().depth, 4);
        assert_eq!(app.threads.anchor(last), root);
        assert_eq!(app.threads.anchor(line), line);
        assert_eq!(app.threads.root(note), note);
        app.annotation_search = "Boundary check".into();
        let sidebar = texts(app, true);
        assert!(
            sidebar.iter().any(|t| t.contains("Boundary check")),
            "{sidebar:?}"
        );
        assert!(!sidebar.iter().any(|t| t.contains("Independent note")));
        app.markdown_floats = true;
        app.open_annotation_note(root, egui::pos2(40., 40.));
        app.threads.folded.insert(first);
        assert_eq!(
            app.threads.displayed(root).collect::<Vec<_>>(),
            [root, first, line]
        );
        let uri = app.annotation_link_uri(last).unwrap();
        assert!(app
            .body_source(FloatOwner::Annotation(root))
            .unwrap()
            .contains(&uri));
        app.follow_float_link(&uri);
        assert!(app.threads.folded.is_empty());
        assert_eq!(app.floats.len(), 1);
        let ctx = egui::Context::default();
        let mut visible = false;
        for i in 0..15 {
            let out = ctx.run_ui(
                egui::RawInput {
                    time: Some(i as f64 * 0.05),
                    ..Default::default()
                },
                |ui| {
                    app.draw_floats(
                        ui,
                        egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850., 600.)),
                    );
                },
            );
            visible=out.shapes.iter().any(|shape|matches!(&shape.shape,egui::Shape::Text(t)
                if t.galley.text().contains("Boundary check") && shape.clip_rect.contains(t.pos+t.galley.size()*0.5)));
            out.drop_without_applying_deltas();
        }
        assert!(visible, "链接应把深层回复滚动到可视范围");
        app.open_annotation_note(note, egui::pos2(50., 50.));
        assert_eq!(app.floats.len(), 2);
        assert!(!app.is_dirty());
    });
}

#[test]
fn thread_layout_stays_within_viewport() {
    with_pdf(
        include_bytes!("../../../../../test_samples/annotation-threads.pdf"),
        |app| {
            let ctx = egui::Context::default();
            let canvas = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850., 1900.));
            app.open_annotation_note(AnnotationId(1_700_000_000_000_101), egui::pos2(30., 40.));
            app.annotations
                .get_mut(AnnotationId(1_700_000_000_000_106))
                .unwrap()
                .author = Some("Sam with an unusually long name ".repeat(4));
            // 增大按钮内边距，复现窄预留宽度被撑开后右边界逐条漂移。
            for width in [360., 160., 220., 480.] {
                for md in [true, false] {
                    app.markdown_floats = md;
                    app.floats[0].rect.set_width(width);
                    app.floats[0].rect.set_height(1800.);
                    for i in 0..4 {
                        let out = ctx.run_ui(
                            egui::RawInput {
                                screen_rect: Some(canvas),
                                ..Default::default()
                            },
                            |ui| {
                                ui.spacing_mut().button_padding.x = 11.;
                                app.draw_floats(ui, canvas)
                            },
                        );
                        if i == 3 {
                            let area = floats::float_body_rect(app.floats[0].rect)
                                .shrink2(egui::vec2(8., 7.));
                            let mut icons = Vec::new();
                            let mut authors = Vec::new();
                            let mut last_body = false;
                            for shape in &out.shapes {
                                match &shape.shape {
                                    egui::Shape::Text(t) if t.pos.y > area.top() => {
                                        let text = t.galley.text();
                                        assert!(
                                            t.pos.x + t.galley.size().x <= area.right() + 0.5,
                                            "宽 {width}，Markdown {md}，正文越界 {text}"
                                        );
                                        if text.starts_with("Sam") {
                                            assert!(t.galley.elided);
                                            assert!(
                                                t.pos.x + t.galley.size().x <= area.right() - 64.
                                            );
                                        }
                                        if matches!(text, "Lin" | "Alex") || text.starts_with("Sam")
                                        {
                                            authors.push(t.pos.x);
                                        }
                                        last_body |= text.contains("Boundary check");
                                    }
                                    egui::Shape::Mesh(mesh)
                                        if mesh.calc_bounds().top() > area.top() =>
                                    {
                                        let rect = mesh.calc_bounds();
                                        assert!(area.contains_rect(rect));
                                        icons.push(rect.center().x);
                                    }
                                    _ => {}
                                }
                            }
                            assert!(last_body);
                            assert_eq!(authors.len(), 6);
                            assert_eq!(authors[3], authors[4]);
                            assert!((authors[0] - area.left() - 18.).abs() < 1.);
                            assert_eq!(icons.len(), 15);
                            for row in icons.as_chunks::<3>().0 {
                                assert_eq!(row, &icons[..3]);
                            }
                        }
                        out.drop_without_applying_deltas();
                    }
                }
            }
        },
    )
}

#[test]
fn separated_and_sibling_replies_survive_an_independent_note_edit() {
    const SEPARATED: &[u8] =
        include_bytes!("../../../../../test_samples/annotation-threads-separated.pdf");
    const SIBLINGS: &[u8] =
        include_bytes!("../../../../../test_samples/annotation-threads-siblings.pdf");
    let [root, first, second, third, last, line, note] =
        [1, 2, 3, 4, 5, 6, 7].map(|i| AnnotationId(1_700_000_000_000_100 + i));
    for (sample, parent) in [(SEPARATED, second), (SIBLINGS, root)] {
        with_pdf(sample, |app| {
            let check = |app: &PdfReaderApp| {
                assert_eq!(
                    app.threads.group(root),
                    [root, first, second, third, last, line]
                );
                for (id, p) in [
                    (first, root),
                    (second, first),
                    (third, parent),
                    (last, third),
                    (line, root),
                ] {
                    assert_eq!(app.threads.node(id).unwrap().parent, Some(p));
                }
                assert!(app.threads.node(note).is_none());
            };
            check(app);
            let owner = FloatOwner::Annotation(note);
            assert!(app.commit_body_edit(owner, "Checked"));
            if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some() {
                app.save_in_place_now().unwrap();
                let mut reopened = reader();
                reopened.open(app.document_path.as_ref().unwrap(), None);
                assert!(reopened.error.is_none(), "{:?}", reopened.error);
                assert_eq!(reopened.body_source(owner), Some("Checked"));
                check(&reopened);
            }
        });
    }
}

#[test]
fn same_save_branches_survive_undo_save_redo_and_compaction() {
    with_pdf(PDF, |app| {
        assert!(app.add_note_annotation(PageIndex::FIRST, Rect::new(50., 50., 18., 18.), "root"));
        let root = app.annotations.iter().last().unwrap().id;
        app.open_annotation_note(root, egui::Pos2::ZERO);
        let window = app.floats[0].id;
        let first = app.commit_reply(root, "第一层").unwrap();
        assert_eq!(app.floats[0].id, window);
        assert!(app.floats[0].rect.height() > 150.);
        let second = app.commit_reply(first, "第二层\n& <>").unwrap();
        let sibling = app.commit_reply(root, "另一支").unwrap();
        assert_eq!(app.floats.len(), 1);
        assert!(!app.delete_annotation(first));
        assert!(!app.delete_annotation(root));
        let check = |app: &PdfReaderApp| {
            for (child, parent) in [(first, root), (second, first), (sibling, root)] {
                assert_eq!(app.threads.node(child).unwrap().parent, Some(parent));
                assert_eq!(app.threads.root(child), root);
            }
            assert_eq!(
                app.annotations.get(second).unwrap().body.as_deref(),
                Some("第二层\n& <>")
            );
        };
        check(app);
        if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
            return;
        }
        let path = app.document_path.clone().unwrap();
        let copy = path.with_file_name("copy.pdf");
        app.save_as_to(copy.clone(), CopyOptions::default())
            .unwrap();
        assert_eq!(fs::read(path).unwrap(), PDF);
        check(app);
        app.undo_edit();
        app.redo_edit();
        check(app);
        assert!(app.export_items().unwrap().is_empty());
        for _ in 0..4 {
            app.undo_edit();
        }
        assert!(app.annotations.get(root).is_none());
        app.save_in_place_now().unwrap();
        for _ in 0..4 {
            app.redo_edit();
        }
        check(app);
        app.save_in_place_now().unwrap();
        check(app);
        let compact = backend_pdfium::pdf_compact::compact(&fs::read(&copy).unwrap()).unwrap();
        let file = copy.with_file_name("compact.pdf");
        fs::write(&file, compact.bytes).unwrap();
        let mut reopened = reader();
        reopened.open(&file, None);
        check(&reopened);
    });
}

#[test]
fn reply_to_external_reply_reopens_with_correct_parent() {
    with_pdf(
        include_bytes!("../../../tests/fixtures/roundtrip/mupdf.pdf"),
        |app| {
            let find = |app: &PdfReaderApp| {
                app.annotations
                    .iter()
                    .find(|a| a.body.as_deref() == Some("Reply 01"))
                    .unwrap()
                    .id
            };
            let parent = find(app);
            let child = app.commit_reply(parent, "新回复").unwrap();
            assert_eq!(app.threads.root(child), ROOT);
            if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
                return;
            }
            app.save_in_place_now().unwrap();
            let mut reopened = reader();
            reopened.open(app.document_path.as_ref().unwrap(), None);
            assert_eq!(reopened.threads.parent(child), Some(find(&reopened)));
            assert_eq!(reopened.threads.root(child), ROOT);
            app.undo_edit();
            app.save_in_place_now().unwrap();
            app.redo_edit();
            app.save_in_place_now().unwrap();
            assert_eq!(app.threads.parent(child), Some(parent));
        },
    );
}

#[test]
fn replies_require_nonempty_text_and_unlocked_parent_but_leave_rich_text_intact() {
    with_pdf(
        include_bytes!("../../../../../test_samples/annotation-permissions.pdf"),
        |app| {
            for i in 0..4 {
                assert!(app
                    .commit_reply(AnnotationId(ROOT.get() + i), "hi")
                    .is_err());
            }
            assert!(app.commit_reply(NOTE, " \n ").is_err());
            assert!(!app.is_dirty());
            let old = app.annotations.get(NOTE).unwrap().body.clone();
            let child = app.commit_reply(NOTE, "ok").unwrap();
            assert_eq!(app.threads.root(child), NOTE);
            if std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some() {
                app.save_in_place_now().unwrap();
                assert_eq!(app.annotations.get(NOTE).unwrap().body, old);
                assert_eq!(app.threads.parent(child), Some(NOTE));
            }
        },
    );
}

#[test]
fn annotation_menu_shows_the_reason_on_the_disabled_action_only() {
    with_pdf(PDF, |app| {
        let ctx = egui::Context::default();
        let mut frame = |id, frame, events| {
            let input = egui::RawInput {
                time: Some(frame as f64 * 0.2),
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| {
                ui.set_width(240.);
                app.annotation_context_menu(ui, id, annotate::MenuOrigin::Sidebar);
            });
            let mut labels = HashMap::new();
            for s in &out.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    labels.insert(t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5);
                }
            }
            out.drop_without_applying_deltas();
            labels
        };
        let row = frame(ROOT, 0, vec![]);
        assert!(row.contains_key("跳到位置"));
        let pos = row["删除注释（存在下级回复）"];
        assert!(row.contains_key("回复") && row.contains_key("编辑正文"));
        let why = "该注释还有回复，请先删除下级回复";
        assert!(!row.contains_key(why) && !row.contains_key("仍可编辑正文"));
        for i in 1..10 {
            let labels = frame(
                ROOT,
                i,
                if i == 1 {
                    vec![egui::Event::PointerMoved(pos)]
                } else {
                    vec![]
                },
            );
            if i == 9 {
                assert!(labels.contains_key(why), "{labels:?}");
            }
        }
        for (i, pressed) in [(10, true), (11, false)] {
            frame(
                ROOT,
                i,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }],
            );
        }
        let row = frame(NOTE, 12, vec![egui::Event::PointerGone]);
        assert!(row.contains_key("删除注释（可撤销）"));
        let pos = row["编辑正文"];
        frame(NOTE, 13, vec![egui::Event::PointerMoved(pos)]);
        for (i, pressed) in [(14, true), (15, false)] {
            frame(
                NOTE,
                i,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }],
            );
        }
        assert_eq!(app.body_edit_owner(), Some(FloatOwner::Annotation(NOTE)));
        assert!(!app.replying());
        assert!(!app.is_dirty());
        assert_eq!(app.threads.group(ROOT), [ROOT, NOTE]);
    });
}

#[test]
fn annotation_menu_distinguishes_body_lock_from_delete_lock() {
    with_pdf(
        include_bytes!("../../../../../test_samples/annotation-permissions.pdf"),
        |app| {
            let ctx = egui::Context::default();
            for (offset, body, delete) in [
                (0, "编辑正文（只读）", "删除注释（只读）"),
                (1, "编辑正文", "删除注释（已锁定）"),
                (2, "编辑正文（正文锁定）", "删除注释（可撤销）"),
                (4, "编辑正文（富文本）", "删除注释（可撤销）"),
            ] {
                let id = AnnotationId(ROOT.get() + offset);
                let out = ctx.run_ui(Default::default(), |ui| {
                    app.annotation_context_menu(ui, id, annotate::MenuOrigin::Sidebar)
                });
                let labels: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Text(t) => Some(t.galley.text()),
                        _ => None,
                    })
                    .collect();
                for label in [
                    body,
                    delete,
                    if offset == 4 {
                        "回复"
                    } else {
                        "回复（只读或锁定）"
                    },
                ] {
                    assert!(labels.contains(&label), "{labels:?}");
                }
                out.drop_without_applying_deltas();
            }
            assert!(!app.is_dirty());
        },
    );
}

#[test]
fn canvas_annotation_menu_omits_jump_and_accepts_click_at_right_edge() {
    with_pdf(PDF, |app| {
        let ctx = egui::Context::default();
        app.context_annotation = Some(ROOT);
        app.context_menu_pos = Some(egui::pos2(32., 48.));
        let mut frame = |i, events| {
            let input = egui::RawInput {
                time: Some(i as f64 * 0.1),
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| app.draw_annotation_context_menu(ui.ctx()));
            let mut labels = HashMap::new();
            for s in &out.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    labels.insert(
                        t.galley.text().to_owned(),
                        egui::Rect::from_min_size(t.pos, t.galley.size()),
                    );
                }
            }
            out.drop_without_applying_deltas();
            labels
        };
        frame(0, vec![]);
        frame(1, vec![]);
        let labels = frame(2, vec![]);
        assert!(!labels.contains_key("跳到位置"));
        let rect = egui::AreaState::load(&ctx, egui::Id::unique("annotation-context-menu"))
            .unwrap()
            .rect();
        let reply = labels["回复"];
        assert!((reply.left() - labels["编辑正文"].left()).abs() < 1.);
        let pos = egui::pos2(rect.right() - 13., reply.center().y);
        assert!(pos.x > reply.right() + 40.);
        frame(3, vec![egui::Event::PointerMoved(pos)]);
        for (i, pressed) in [(4, true), (5, false)] {
            frame(
                i,
                vec![egui::Event::PointerButton {
                    pos,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: Default::default(),
                }],
            );
        }
        assert!(app.replying());
        assert_eq!(app.body_edit_owner(), Some(FloatOwner::Annotation(ROOT)));
        assert!(app.context_annotation.is_none());
        assert!(!app.is_dirty());
    });
}

#[test]
fn annotation_status_switches_together_after_replies_and_undo() {
    with_pdf(
        include_bytes!("../../../../../test_samples/highlight-colors.pdf"),
        |app| {
            let ctx = egui::Context::default();
            let count = |app: &mut PdfReaderApp, width| {
                let mut session = app.session.take().unwrap();
                let out = ctx.run_ui(Default::default(), |ui| {
                    ui.set_width(width);
                    app.draw_annotation_list(ui, &mut session);
                });
                let badges = out.shapes.iter().filter(|s| {
                    matches!(&s.shape, egui::Shape::Text(t) if t.galley.text() == "禁止删除")
                }).count();
                out.drop_without_applying_deltas();
                app.session = Some(session);
                badges
            };
            app.seed_ink_strokes(PageIndex::FIRST, 1, 2.);
            let root = app.annotations.iter().last().unwrap().id;
            assert_eq!(count(app, 320.), 0);
            let first = app.commit_reply(root, "first").unwrap();
            app.threads.expanded.insert(root);
            assert_eq!(count(app, 320.), 1);
            app.undo_edit();
            assert_eq!(count(app, 320.), 0);
            app.redo_edit();
            let second = app.commit_reply(first, "second").unwrap();
            app.commit_reply(second, "third").unwrap();
            app.threads.expanded.extend([root, first, second]);
            for view in [AnnotationListView::ByPage, AnnotationListView::Recent] {
                app.annotation_view = view;
                let mut switched = false;
                for width in (140..=260).step_by(4) {
                    let badges = count(app, width as f32);
                    assert!(
                        badges == 3 || (!switched && badges == 0),
                        "{view:?} {width} {badges}"
                    );
                    switched |= badges == 3;
                }
                assert!(switched);
            }
        },
    );
}

#[test]
fn evicted_and_abandoned_replies_release_only_unreachable_edges() {
    let mut app = reader();
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.);
    let root = app.annotations.iter().next().unwrap().id;
    let parent = app.commit_reply(root, "permanent").unwrap();
    app.history.set_cap(4096);
    for _ in 0..100 {
        let leaf = app.commit_reply(parent, "transient").unwrap();
        assert!(app.delete_annotation(leaf));
    }
    assert!(app.history.dropped() > 100);
    assert!(app.threads.parents.len() <= 1 + app.history.len());
    assert_eq!(app.threads.parent(parent), Some(root));
    app.undo_edit();
    let restored = *app.threads.group(root).last().unwrap();
    assert_eq!(app.threads.parent(restored), Some(parent));
    app.redo_edit();
    assert_eq!(app.threads.parent(restored), Some(parent));
    app.undo_edit();
    app.undo_edit();
    assert!(app.annotations.get(restored).is_none());
    let new = app.commit_reply(parent, "replacement").unwrap();
    assert_eq!(app.threads.parent(restored), None);
    assert_eq!(app.threads.group(root), [root, parent, new]);
}

#[test]
fn long_thread_jumps_remeasure_the_destination_and_filter_tracks_undo() {
    with_pdf(&backend_pdfium::fixtures::long_thread_pdf(), |app| {
        let root = AnnotationId(1_700_000_000_000_000);
        let last = AnnotationId(root.0 + 1000);
        let prev = AnnotationId(last.0 - 1);
        assert!(app.apply_edit(
            AppEdit::SetBody {
                id: prev,
                page: PageIndex::FIRST,
                before: app.annotations.get(prev).unwrap().body.clone(),
                after: Some("long text ".repeat(150))
            },
            true
        ));
        let ctx = egui::Context::default();
        let mut tick = 0;
        let mut visible = |app: &mut PdfReaderApp, needle: &str| {
            let mut found = false;
            for _ in 0..4 {
                tick += 1;
                let output = ctx.run_ui(
                    egui::RawInput {
                        time: Some(tick as f64 * 0.05),
                        ..Default::default()
                    },
                    |ui| {
                        app.draw_floats(
                            ui,
                            egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(850., 600.)),
                        );
                    },
                );
                found=output.shapes.iter().any(|s|matches!(&s.shape,egui::Shape::Text(t)
                    if t.galley.text().contains(needle) && s.clip_rect.contains(t.pos+t.galley.size()*0.5)));
                output.drop_without_applying_deltas();
            }
            found
        };
        app.open_annotation_note(root, egui::pos2(20., 20.));
        assert!(visible(app, "Post-0000"));
        assert!(app.threads.heights.len() < 15);
        for (width, md) in [(180., false), (420., true)] {
            app.floats[0].rect.set_width(width);
            app.markdown_floats = md;
            app.threads.folded.insert(AnnotationId(root.0 + 981));
            app.open_annotation_note(last, egui::Pos2::ZERO);
            assert!(visible(app, "Post-1000"), "width {width}");
            app.open_annotation_note(root, egui::Pos2::ZERO);
            assert!(visible(app, "Post-0000"));
        }
        assert!(app.threads.heights.len() < 50);
        app.annotation_search = "Post-1000".into();
        assert!(texts(app, true).iter().any(|s| s == "匹配 1 条"));
        assert!(app.delete_annotation(last));
        assert!(texts(app, true).iter().any(|s| s.contains("没有匹配")));
        app.undo_edit();
        assert!(texts(app, true).iter().any(|s| s == "匹配 1 条"));
    });
}

#[test]
fn opacity_menu_respects_permissions_and_replies_in_all_views() {
    use annotate::MenuOrigin::*;
    with_pdf(PDF, |app| {
        let ctx = egui::Context::default();
        // 高亮、下划线、删除线、墨迹、回复便签、锁定的下划线。
        for offset in 0..6 {
            let id = AnnotationId(ROOT.get() + offset);
            assert!(app.annotations.get(id).is_some());
            for origin in [Sidebar, Thread, Canvas] {
                let out = ctx.run_ui(Default::default(), |ui| {
                    app.annotation_context_menu(ui, id, origin)
                });
                let shown = out.shapes.iter().any(|s| {
                    matches!(&s.shape, egui::Shape::Text(t) if t.galley.text().contains("不透明度"))
                });
                assert_eq!(shown, offset < 4, "{id:?}");
                out.drop_without_applying_deltas();
            }
        }
        assert!(!app.is_dirty());
    });
}

const STANDALONE: &[u8] = include_bytes!("../../../../../test_samples/annotation-roundtrip.pdf");

#[test]
fn opacity_menu_shows_loaded_and_edited_values() {
    with_pdf(STANDALONE, |app| {
        let ctx = egui::Context::default();
        let check = |app: &mut PdfReaderApp, id, expected: &str| {
            let out = ctx.run_ui(Default::default(), |ui| {
                app.annotation_context_menu(ui, id, annotate::MenuOrigin::Sidebar);
            });
            assert!(
                out.shapes
                    .iter()
                    .any(|s| matches!(&s.shape, egui::Shape::Text(t)
                if t.galley.text().contains(&format!("不透明度  {expected}%")))),
                "{id:?}"
            );
            out.drop_without_applying_deltas();
        };
        check(app, ROOT, "67.5");
        for i in 1..=4 {
            check(app, AnnotationId(ROOT.get() + i), "100");
        }
        assert!(!app.is_dirty());
        assert!(app.restyle_annotation(NOTE, None, Some(0.35), None));
        check(app, NOTE, "35");
        app.undo_edit();
        check(app, NOTE, "100");
        assert!(!app.is_dirty());
    });
}

#[test]
fn canvas_opacity_submenu_changes_only_the_chosen_value() {
    with_pdf(STANDALONE, |app| {
        let ctx = egui::Context::default();
        app.context_annotation = Some(NOTE);
        app.context_menu_pos = Some(egui::pos2(32., 48.));
        let mut frame = |events| {
            let input = egui::RawInput {
                events,
                ..Default::default()
            };
            let out = ctx.run_ui(input, |ui| app.draw_annotation_context_menu(ui.ctx()));
            let mut labels = HashMap::new();
            for s in &out.shapes {
                if let egui::Shape::Text(t) = &s.shape {
                    labels.insert(t.galley.text().to_owned(), t.pos + t.galley.size() * 0.5);
                }
            }
            if let Some(selected) = labels.get("100%") {
                let checks: Vec<_> = out
                    .shapes
                    .iter()
                    .filter_map(|s| match &s.shape {
                        egui::Shape::Path(line)
                            if line.points.len() == 3 && line.stroke.width == 1.7 =>
                        {
                            Some(line.points[0])
                        }
                        _ => None,
                    })
                    .collect();
                assert_eq!(checks.len(), 1);
                assert!(checks[0].x < selected.x && (checks[0].y - selected.y).abs() < 2.);
            }
            out.drop_without_applying_deltas();
            labels
        };
        let click = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        frame(vec![]);
        frame(vec![]);
        let pos = frame(vec![])["不透明度  100%"];
        frame(vec![egui::Event::PointerMoved(pos)]);
        frame(vec![click(pos, true)]);
        frame(vec![click(pos, false)]);
        frame(vec![]);
        let labels = frame(vec![]);
        assert!(!labels.keys().any(|label| label.starts_with("当前值")));
        for preset in ["20%", "35%", "50%", "75%", "100%"] {
            assert!(labels.contains_key(preset), "{labels:?}");
        }
        let choice = labels["35%"];
        frame(vec![egui::Event::PointerMoved(choice)]);
        frame(vec![click(choice, true)]);
        frame(vec![click(choice, false)]);
        assert_eq!(app.annotations.get(NOTE).unwrap().opacity, 0.35);
        assert_eq!(app.annotations.get(ROOT).unwrap().opacity, 0.675);
        assert!(app.context_annotation.is_none());
        app.undo_edit();
        assert!(!app.is_dirty());
    });
}
