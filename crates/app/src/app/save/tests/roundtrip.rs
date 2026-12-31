use super::*;
use pdfcore::annotation::{Annotation, AnnotationKind};

fn check_saved(app: &PdfReaderApp, expected: &[Annotation]) {
    assert_eq!(app.annotations.len(), expected.len());
    let mut references = std::collections::BTreeSet::new();
    for old in expected {
        let saved = app.annotations.get(old.id).unwrap();
        assert!(references.insert(saved.pdf_ref.unwrap()));
        assert_eq!(saved.page, old.page);
        assert_eq!(saved.kind, old.kind);
        assert_eq!(saved.color, old.color, "{:?}", old.kind);
        assert!(
            (saved.opacity - old.opacity).abs() < 0.00051,
            "{:?} opacity {} -> {}",
            old.kind,
            old.opacity,
            saved.opacity
        );
        assert_eq!(saved.body, old.body);
        assert_eq!(saved.author, old.author);
        assert_eq!(saved.created, old.created);
        assert_eq!(saved.modified, old.modified);
    }
}

#[test]
fn five_kinds_keep_properties_across_save_edit_and_reopen() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    for (name, bytes, page) in [
        ("rotated", Sample::Rotated.pdf_bytes(), PageIndex::new(1)),
        (
            "offset",
            backend_pdfium::fixtures::offset_media_box_pdf(),
            PageIndex::FIRST,
        ),
    ] {
        let pdf = dir.0.join(format!("{name}.pdf"));
        fs::write(&pdf, bytes).unwrap();
        let mut app = reader();
        app.open(&pdf, None);
        let quads = vec![
            Rect::new(10.25, 30.5, 65.5, 12.),
            Rect::new(10., 12., 22., 12.),
        ];
        let kinds = [
            AnnotationKind::Highlight {
                quads: quads.clone(),
            },
            AnnotationKind::Underline {
                quads: quads.clone(),
            },
            AnnotationKind::StrikeOut { quads },
            AnnotationKind::Ink {
                points: vec![
                    Point::new(18., 51.),
                    Point::new(23.5, 61.25),
                    Point::new(45., 52.),
                ],
                width: 3.25,
            },
            AnnotationKind::Note {
                rect: Rect::new(78.25, 60., 18., 18.),
            },
        ];
        for (index, kind) in kinds.into_iter().enumerate() {
            assert!(app.add_annotation_styled(page, kind, [37, 125, 179], 0.675));
            let id = app
                .annotations
                .iter()
                .map(|a| a.id)
                .max_by_key(|i| i.get())
                .unwrap();
            assert!(app.commit_body_edit(
                FloatOwner::Annotation(id),
                &format!("第{index}条\n中文 🖋 (a)")
            ));
            let a = app.annotations.get_mut(id).unwrap();
            a.author = Some("作者 (甲)".into());
            a.created = Some(1_700_000_000 + index as i64);
            a.modified = Some(1_700_000_300 + index as i64);
        }
        let initial: Vec<_> = app.annotations.iter().cloned().collect();
        app.save_in_place_now().unwrap();
        check_saved(&app, &initial);
        app.open(&pdf, None);
        check_saved(&app, &initial);
        for old in &initial {
            assert!(app.commit_body_edit(FloatOwner::Annotation(old.id), "修改后"));
        }
        let edited: Vec<_> = app.annotations.iter().cloned().collect();
        app.save_in_place_now().unwrap();
        check_saved(&app, &edited);
        for old in &edited {
            assert_eq!(app.annotations.get(old.id).unwrap().pdf_ref, old.pdf_ref);
            assert!(app.recolor_annotation(old.id, [234, 84, 17]));
        }
        // 移动使用页面空间的差值，旋转页和非零原点页均不能额外转换一次。
        let ink = &edited[3];
        app.commit_ink_move(InkMove {
            id: ink.id,
            page,
            start: ink.kind.ink().unwrap().0[0],
            delta: Vec2::new(-1.25, 8.5),
        });
        assert_eq!(
            app.annotations.get(ink.id).unwrap().kind.ink().unwrap().0[0],
            Point::new(16.75, 59.5)
        );
        let styled: Vec<_> = app.annotations.iter().cloned().collect();
        let copy = dir.0.join(format!("{name}-copy.pdf"));
        app.save_as_to(copy.clone(), CopyOptions::default())
            .unwrap();
        app.open(&copy, None);
        check_saved(&app, &styled);
        for old in &edited {
            assert_eq!(app.annotations.get(old.id).unwrap().pdf_ref, old.pdf_ref);
        }
    }
}

#[test]
fn external_ink_uses_border_style_width() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::Annotations.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let ink = app
        .annotations
        .iter()
        .find(|a| a.kind.ink().is_some())
        .unwrap();
    assert!(
        matches!(ink.kind, AnnotationKind::Ink { width: 4.0, .. }),
        "{:?}",
        ink.kind
    );
}

#[test]
fn unchanged_body_and_id_cannot_hide_missing_style_or_geometry_updates() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    add_text_preview(&mut app, "副本");
    app.save_in_place_now().unwrap();
    let old = app.annotations.iter().next().unwrap().clone();
    let notes = persist::sidecar_path(&pdf);
    let initial = (fs::read(&pdf).unwrap(), fs::read(&notes).unwrap());
    assert!(app.restyle_annotation(old.id, Some([25, 100, 150]), Some(0.75), Some(3.0)));
    // 模拟错误地把当前样式当作已保存，导致差分遗漏。另一条新增注释使读回照常执行。
    let baseline = app
        .annotation_pdf
        .styles
        .insert(
            old.id,
            state::SavedStyle::of(app.annotations.get(old.id).unwrap()),
        )
        .unwrap();
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    let error = app.save_in_place_now().unwrap_err();
    assert!(error.contains("几何、样式"), "{error}");
    assert_eq!(
        (fs::read(&pdf).unwrap(), fs::read(&notes).unwrap()),
        initial
    );
    assert!(app.is_dirty());
    app.annotation_pdf.styles.insert(old.id, baseline);
    app.save_in_place_now().unwrap();
    assert_eq!(app.annotations.get(old.id).unwrap().color, [25, 100, 150]);
}

#[test]
fn body_edits_preserve_linked_objects_and_retire_only_edited_rich_text() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = dir.0.join("linked.pdf");
    fs::write(&pdf, backend_pdfium::fixtures::linked_annotations_pdf()).unwrap();
    let mut app = reader();
    app.open(&pdf, None);
    let parent = AnnotationId(42);
    let reply = AnnotationId(43);
    let inline = app
        .annotations
        .iter()
        .find(|a| a.body.as_deref() == Some("inline"))
        .unwrap()
        .id;
    let entries = || {
        backend_pdfium::pdf_index::page_annotations(&fs::read(&pdf).unwrap())
            .unwrap()
            .remove(0)
    };
    let before = entries();
    assert!(before[0].rich_text && before[3].rich_text);
    assert_eq!(before[0].popup, before[1].reference);
    assert_eq!(before[2].reply_to, before[0].reference);
    assert!(!app.recolor_annotation(parent, [5, 6, 7]));
    assert!(!app.recolor_annotation(reply, [5, 6, 7]));
    assert!(app.commit_body_edit(FloatOwner::Annotation(parent), "新正文"));
    app.save_in_place_now().unwrap();
    let after = entries();
    assert!(!after[0].rich_text && after[3].rich_text);
    assert_eq!(after[0].reference, before[0].reference);
    assert_eq!(after[0].popup, before[1].reference);
    assert_eq!(after[2].reply_to, before[0].reference);
    assert!(app.commit_body_edit(FloatOwner::Annotation(inline), ""));
    app.save_in_place_now().unwrap();
    assert!(!entries()[3].rich_text);
    let saved = fs::read(&pdf).unwrap();
    assert!(!app.delete_annotation(parent));
    assert!(!app.is_dirty());
    assert_eq!(saved, fs::read(&pdf).unwrap());
    assert!(app.delete_annotation(reply));
    assert!(app.delete_annotation(parent));
    app.save_in_place_now().unwrap();
    assert_eq!(entries().len(), 1);
    app.undo_edit();
    app.undo_edit();
    app.save_in_place_now().unwrap();
    let restored = entries();
    assert_eq!(restored.len(), 4);
    assert!(restored
        .iter()
        .any(|a| a.reference == before[0].reference && a.popup == before[1].reference));
    assert!(restored
        .iter()
        .any(|a| a.reference == before[2].reference && a.reply_to == before[0].reference));
}

#[test]
fn edit_real_reader_samples_preserves_identity_author_and_creation_date() {
    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    for file in ["adobe.pdf", "foxit.pdf", "okular.pdf"] {
        let path = dir.0.join(file);
        let mut bytes = fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../backend-pdfium/tests/fixtures/s6b")
                .join(file),
        )
        .unwrap();
        // Foxit 和 Okular 样本是 1.4，应用按版本策略只读。只调整测试副本的等长头部，
        // 保留对象、交叉引用和页内链接，以便走真实 GUI 保存流程。
        if bytes.starts_with(b"%PDF-1.4") {
            bytes[7] = b'5';
        }
        fs::write(&path, bytes).unwrap();
        let mut app = reader();
        app.open(&path, None);
        let old = app
            .annotations
            .iter()
            .find(|a| matches!(a.kind, AnnotationKind::Highlight { .. }))
            .unwrap()
            .clone();
        assert_eq!(
            app.annotation_pdf.rich_text.contains(&old.id),
            file != "okular.pdf"
        );
        assert!(
            app.commit_body_edit(FloatOwner::Annotation(old.id), "修改后 (A) 🖋"),
            "{file} {}",
            app.message
        );
        let modified = app.annotations.get(old.id).unwrap().modified;
        app.save_in_place_now().unwrap();
        app.open(&path, None);
        let new = app
            .annotations
            .iter()
            .find(|a| a.pdf_ref == old.pdf_ref)
            .unwrap();
        assert_eq!(new.modified, modified);
        assert_eq!(new.created, old.created);
        assert_eq!(new.author, old.author);
        assert_eq!(new.body.as_deref(), Some("修改后 (A) 🖋"));
        assert!(!app.annotation_pdf.rich_text.contains(&new.id));
    }
}

// 默认使用真实引擎生成的固定样本。独立检查脚本传入本次新生成的临时目录，
// 仅向该目录新建结果文件。用户的源 PDF 和存档永远不会作为写入目标。
#[test]
fn edit_after_external_roundtrip() {
    let _guard = crate::pdfium_test_lock();
    let live = std::env::var_os("PDF_READER_ROUNDTRIP_DIR").map(std::path::PathBuf::from);
    if live.is_none()
        && (backend_pdfium::pdfium().is_err()
            || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none())
    {
        return;
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let (source, original) = match &live {
        Some(dir) => (dir.clone(), dir.join("original.pdf")),
        None => (
            root.join("tests/fixtures/roundtrip"),
            root.join("../../test_samples/annotation-roundtrip.pdf"),
        ),
    };
    let scratch = Scratch::new();
    let sample = scratch.0.join("original.pdf");
    fs::copy(original, &sample).unwrap();
    let mut baseline = reader();
    baseline.open(&sample, None);
    assert_eq!(baseline.annotations.len(), 5);
    for engine in ["poppler", "mupdf"] {
        let dir = Scratch::new();
        let file = dir.0.join("external.pdf");
        fs::copy(source.join(format!("{engine}.pdf")), &file).unwrap();
        let mut app = reader();
        app.open(&file, None);
        assert!(app.error.is_none(), "{engine} {:?}", app.error);
        assert!(
            app.annotation_page_writable(PageIndex::FIRST),
            "{engine} {}",
            app.message
        );
        let count = if engine == "mupdf" { 6 } else { 5 };
        assert_eq!(app.annotations.len(), count);
        let mut expected = Vec::new();
        for i in 1..=5 {
            let id = AnnotationId(1_700_000_000_000_000 + i);
            let original = baseline.annotations.get(id).unwrap();
            assert_eq!(original.body, Some(format!("Original {i:02}")));
            let old = app.annotations.get(id).unwrap();
            assert!(old.pdf_ref.is_some());
            assert_eq!(old.page, original.page);
            assert_eq!(old.color, original.color);
            assert!((old.opacity - original.opacity).abs() < 0.00051);
            // MuPDF 会将便签图标从 20 点调整到 18 点。核对中心点，回写后再严格比较。
            if let (AnnotationKind::Note { rect: a }, AnnotationKind::Note { rect: b }) =
                (&old.kind, &original.kind)
            {
                assert_eq!(a.x + a.width / 2., b.x + b.width / 2.);
                assert_eq!(a.y + a.height / 2., b.y + b.height / 2.);
            } else {
                assert_eq!(old.kind, original.kind, "{engine} #{i}");
            }
            assert_eq!(old.body, Some(format!("External {i:02} 中文")));
            assert_eq!(old.created, Some(1_700_000_000 + i as i64));
            if engine == "mupdf" {
                assert_eq!(old.modified, Some(1_730_424_600)); // 2024-11-01 09:30 UTC+8
            } else {
                assert!(old.modified.is_some());
            }
            // 部分 Poppler-GLib 版本只将墨迹作为 Annot 暴露，无法设置作者。
            if i == 4 && engine == "poppler" {
                assert!(matches!(
                    old.author.as_deref(),
                    Some("PDF Reader" | "Editor 04")
                ));
            } else {
                assert_eq!(old.author, Some(format!("Editor {i:02}")));
            }
            if i == 1 {
                assert_eq!(app.annotation_access(old).restyle, engine == "poppler");
                assert_eq!(
                    app.annotation_pdf.rich_text.contains(&id),
                    engine == "mupdf"
                );
            }
            assert!(
                app.commit_body_edit(FloatOwner::Annotation(id), &format!("Reader {i:02} 回写"))
            );
            expected.push(app.annotations.get(id).unwrap().clone());
        }
        app.save_in_place_now().unwrap();
        assert!(!app.is_dirty());
        let mut reopened = reader();
        reopened.open(&file, None);
        assert!(reopened.error.is_none());
        assert_eq!(reopened.annotations.len(), count);
        assert!(reopened.annotation_pdf.rich_text.is_empty());
        assert_eq!(
            reopened
                .annotation_access(reopened.annotations.get(expected[0].id).unwrap())
                .restyle,
            engine == "poppler"
        );
        for a in &expected {
            assert_eq!(reopened.annotations.get(a.id), Some(a), "{engine}");
        }
        if engine == "mupdf" {
            assert!(reopened
                .annotations
                .iter()
                .any(|a| a.body.as_deref() == Some("Reply 01")));
        }
        if let Some(output) = &live {
            use std::io::Write;
            let mut out = fs::File::create_new(output.join(format!("{engine}-saved.pdf"))).unwrap();
            out.write_all(&fs::read(&file).unwrap()).unwrap();
        }
    }
}

/// 由 scripts/check-annotation-restyle.py 提供后端实验输出。另取副本走正式保存流程作对照。
#[test]
#[ignore = "需要先生成样式实验样本，见 scripts/check-annotation-restyle.py"]
fn reopen_restyle_probe() {
    let _guard = crate::pdfium_test_lock();
    backend_pdfium::pdfium().unwrap();
    let dir = std::path::PathBuf::from(std::env::var_os("PDF_READER_RESTYLE_DIR").unwrap());
    let open = |name: &str| {
        let mut app = reader();
        app.open(&dir.join(format!("{name}.pdf")), None);
        assert!(app.error.is_none(), "{name} {:?}", app.error);
        assert!(
            app.annotation_page_writable(PageIndex::FIRST),
            "{name} {}",
            app.message
        );
        assert_eq!(app.annotations.len(), 6);
        app
    };
    let source = open("source");
    let id = |n| AnnotationId(1_700_000_000_000_000u64 + n);
    assert!(source.annotation_pdf.rich_text.contains(&id(1)));
    assert!(source.annotation_pdf.linked_ids.contains(&id(1)));
    assert!(source.annotation_pdf.linked_ids.contains(&id(5)));
    assert!(!source.annotation_deletable(id(6)));
    for name in ["color", "opacity", "thin", "thick", "combined"] {
        let app = open(name);
        assert_eq!(
            app.annotation_pdf.rich_text,
            source.annotation_pdf.rich_text
        );
        assert_eq!(
            app.annotation_pdf.linked_ids,
            source.annotation_pdf.linked_ids
        );
        for n in 1..=6 {
            let old = source.annotations.get(id(n)).unwrap();
            let a = app.annotations.get(id(n)).unwrap();
            assert_eq!(a.pdf_ref, old.pdf_ref);
            assert_eq!(a.body, old.body);
            assert_eq!(a.author, old.author);
            assert_eq!(a.created, old.created);
            assert_eq!(
                app.annotation_protection(id(n)),
                source.annotation_protection(id(n))
            );
            let color = if matches!(name, "color" | "combined") && n <= 5 {
                [255, 0, 255]
            } else {
                old.color
            };
            let opacity = if matches!(name, "opacity" | "combined") && n <= 5 {
                0.25
            } else {
                old.opacity
            };
            assert_eq!(a.color, color, "{name} #{n}");
            assert!(
                (a.opacity - opacity).abs() < 0.00051,
                "{name} #{n} {}",
                a.opacity
            );
            let mut kind = old.kind.clone();
            if let AnnotationKind::Ink { width, .. } = &mut kind {
                match name {
                    "thin" => *width = 1.,
                    "thick" | "combined" => *width = 6.,
                    _ => {}
                }
            }
            assert_eq!(a.kind, kind);
        }
    }
    // 与同色、同透明度的实验行逐像素对比，且只更新父项和普通回复。
    let linked = dir.join("linked.pdf");
    assert!(!linked.exists());
    fs::copy(dir.join("source.pdf"), &linked).unwrap();
    let mut thread = open("linked");
    assert!(thread.restyle_annotation(id(1), Some([255, 0, 255]), Some(0.25), None));
    assert!(thread.recolor_annotation(id(5), [255, 0, 255]));
    thread.save_in_place_now().unwrap();
    assert!(thread.annotation_pdf.rich_text.contains(&id(1)));
    assert_eq!(
        thread.annotation_pdf.linked_ids,
        source.annotation_pdf.linked_ids
    );
    drop(thread);
    let control = dir.join("current.pdf");
    assert!(!control.exists());
    fs::copy(dir.join("source.pdf"), &control).unwrap();
    let mut current = open("current");
    assert!(current.recolor_annotation(id(2), [255, 0, 255]));
    current.save_in_place_now().unwrap();
    // 经真实写回子进程连续切换颜色和线宽，供独立引擎核对整理前后的结果。
    for i in 0..10 {
        let color = if i % 2 == 0 {
            [15, 117, 200]
        } else {
            [255, 0, 255]
        };
        assert!(current.recolor_annotation(id(2), color));
        assert!(current.restyle_annotation(
            id(4),
            Some(color),
            None,
            Some(if i % 2 == 0 { 1.0 } else { 6.0 })
        ));
        current.save_in_place_now().unwrap();
    }
    drop(current);
    assert_eq!(
        open("current").annotations.get(id(2)).unwrap().color,
        [255, 0, 255]
    );
}
