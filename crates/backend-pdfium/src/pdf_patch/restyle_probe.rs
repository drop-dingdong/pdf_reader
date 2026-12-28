//! 只对仓库固定样本做实验，不提供任意 PDF 的写入入口。见 scripts/check-annotation-restyle.py。
use super::*;
use crate::pdf_compact::{object_body_start, Entry, Parsed};
use pdfcore::prelude::{Point, Rect};

const POPPLER: &[u8] = include_bytes!("../../../app/tests/fixtures/roundtrip/poppler.pdf");
const MUPDF: &[u8] = include_bytes!("../../../app/tests/fixtures/roundtrip/mupdf.pdf");
const BASE: u64 = 1_700_000_000_000_000;

fn emit(out: &mut Vec<u8>, entries: &mut Vec<(PdfObjectRef, usize)>, r: PdfObjectRef, dict: &[u8]) {
    entries.push((r, out.len()));
    out.extend_from_slice(format!("{} {} obj\n", r.num, r.gen).as_bytes());
    out.extend_from_slice(dict);
    out.extend_from_slice(b"\nendobj\n");
}

// 为 Poppler 往返样本补上回复、富文本、嵌套同名字段和共享外观的锁定条目。
fn enriched() -> Vec<u8> {
    let index = ObjectIndex::new(POPPLER);
    let mut trailer = index.trailer().unwrap();
    let mut out = POPPLER.to_vec();
    out.push(b'\n');
    let mut entries = vec![];
    let pages = index.page_objects().unwrap();
    let page = &pages[0];
    for a in page
        .annots
        .as_ref()
        .unwrap()
        .iter()
        .filter(|a| a.marker.is_some())
    {
        let r = a.reference.unwrap();
        let dict = index.dict(r).unwrap();
        let mut next = dict[..dict.len() - 2].to_vec();
        next.extend_from_slice(
            b" /VendorData <</C[0 0 0]/CA 0.123/M(keep)/AP(untouched)>> /Subj(Review)",
        );
        match a.marker.unwrap() - BASE {
            1 => {
                assert_eq!(r.num, 37);
                let rc = utf16_hex(
                    r#"<body xmlns="http://www.w3.org/1999/xhtml"><p>External 01 <b>中文</b></p></body>"#,
                );
                next.extend_from_slice(format!(" /RC <{rc}>").as_bytes());
            }
            5 => next.extend_from_slice(b" /IRT 37 0 R /RT /R"),
            _ => {}
        }
        next.extend_from_slice(b">>");
        emit(&mut out, &mut entries, r, &next);
    }
    let locked = PdfObjectRef {
        num: trailer.allocate().unwrap(),
        gen: 0,
    };
    emit(
        &mut out,
        &mut entries,
        locked,
        b"<</Type/Annot/Subtype/Underline/Rect[252 45.85 380.94 65]\
        /QuadPoints[252 65 380.94 65 252 49 380.94 49]/C[.059 .459 .784]/CA 1/F 132\
        /NM(pd-fr:1700000000000006)/Contents(Locked)/AP<</N 39 0 R>>/P 4 0 R>>",
    );
    emit(
        &mut out,
        &mut entries,
        page.reference,
        &append_annots(&index, page.dict, &[locked]).unwrap(),
    );
    append_xref(trailer, out, entries).unwrap()
}

// 固定样本中的三条路径。先用正式生成器重建并逐字节核对原 Form，
// 再以相同几何生成新 Form。此处不尝试由 /NM 猜测外部阅读器的绘图指令。
fn form(n: u64, color: [u8; 3], width: f32) -> (Rect, String) {
    match n {
        2 => (
            Rect::new(252., 391.85, 128.94, 19.15),
            crate::appearance::lines(&[Rect::new(252., 395., 128.94, 16.)], false, color, true),
        ),
        3 => (
            Rect::new(252., 299., 154.72, 16.),
            crate::appearance::lines(&[Rect::new(252., 299., 154.72, 16.)], true, color, true),
        ),
        4 => {
            let points = [
                (252., 206.),
                (270., 195.),
                (298., 224.),
                (315., 206.),
                (376., 206.),
                (399., 215.),
            ]
            .map(|(x, y)| Point::new(x, y));
            (
                Rect::new(
                    252. - width / 2.,
                    195. - width / 2.,
                    147. + width,
                    29. + width,
                ),
                crate::appearance::ink(&points, width, color),
            )
        }
        _ => unreachable!(),
    }
}

fn value<'a>(dict: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    Some(&dict[field_range(dict, key).ok()??])
}

fn ink_width(dict: &[u8]) -> Option<f32> {
    if field_range(dict, b"BS").ok()?.is_some() {
        return None;
    }
    let raw = std::str::from_utf8(value(dict, b"Border")?).ok()?;
    let numbers = raw
        .strip_prefix('[')?
        .strip_suffix(']')?
        .split_whitespace()
        .collect::<Vec<_>>();
    let ["0", "0", w] = numbers.as_slice() else {
        return None;
    };
    w.parse::<f32>().ok().filter(|w| w.is_finite() && *w > 0.)
}

// 核对当前引用所指向的整个未压缩 Form。历史修订里有相同字节也不能通过。
fn known_form(index: &ObjectIndex<'_>, a: &crate::pdf_index::PageAnnot) -> Option<()> {
    let n = a.marker?.checked_sub(BASE)?;
    let dict = index.dict(a.reference?)?;
    let ap = field_range(dict, b"AP").ok()?;
    if matches!(n, 1 | 5) {
        return ap.is_none().then_some(());
    }
    let ap = &dict[ap?];
    if fields(ap).ok()?.len() != 1 || !(2..=4).contains(&n) {
        return None;
    }
    let r = entry_ref(value(ap, b"N")?)?;
    let pdf = index.bytes();
    let directory = Parsed::parse(pdf).ok()?;
    let Entry::InFile { gen, offset } = *directory.entries.get(&r.num)? else {
        return None;
    };
    if gen != r.gen {
        return None;
    }
    let start = object_body_start(pdf, r.num, r.gen, offset).ok()?;
    let alpha = std::str::from_utf8(value(dict, b"CA")?)
        .ok()?
        .parse()
        .ok()?;
    let width = if n == 4 { ink_width(dict)? } else { 0. };
    let (bbox, content) = form(n, a.color?, width);
    let mut expected = vec![];
    append_form(&mut expected, &mut vec![], r.num, bbox, alpha, &content);
    let header = format!("{} 0 obj\n", r.num);
    let expected = expected.strip_prefix(header.as_bytes())?;
    pdf.get(start..)?.starts_with(expected).then_some(())
}

fn replace(dict: &mut Vec<u8>, key: &[u8], value: &str) {
    let range = field_range(dict, key).unwrap().unwrap();
    dict.splice(range, value.bytes());
}

#[derive(Clone, Copy, PartialEq)]
enum Change {
    Color,
    Opacity,
    Width(u8),
    DictionaryOnly,
}

fn revise(pdf: &[u8], change: Change) -> Vec<u8> {
    let index = ObjectIndex::new(pdf);
    let mut trailer = index.trailer().unwrap();
    let mut out = pdf.to_vec();
    out.push(b'\n');
    let mut entries = vec![];
    let page = &index.page_objects().unwrap()[0];
    for a in page.annots.as_ref().unwrap() {
        let Some(id) = a.marker else { continue };
        let n = id - BASE;
        if !a.protection.can_rebuild() || matches!(change, Change::Width(_)) && n != 4 {
            continue;
        }
        let r = a.reference.unwrap();
        let mut dict = index.dict(r).unwrap().to_vec();
        let mut color = a.color.unwrap();
        let mut alpha = std::str::from_utf8(value(&dict, b"CA").unwrap())
            .unwrap()
            .parse()
            .unwrap();
        if change != Change::DictionaryOnly {
            known_form(&index, a).expect("样本外观已变化");
        }
        let mut width = if n == 4 && change != Change::DictionaryOnly {
            ink_width(&dict).unwrap()
        } else {
            0.
        };
        match change {
            Change::Color | Change::DictionaryOnly => {
                color = [255, 0, 255];
                replace(&mut dict, b"C", "[1 0 1]");
            }
            Change::Opacity => {
                alpha = 0.25;
                replace(&mut dict, b"CA", "0.25");
            }
            Change::Width(w) => {
                width = f32::from(w);
                replace(&mut dict, b"Border", &format!("[0 0 {w}]"));
            }
        }
        replace(&mut dict, b"M", "(D:20300101000000Z)");
        if change != Change::DictionaryOnly && (2..=4).contains(&n) {
            let (bbox, content) = form(n, color, width);
            let num = trailer.allocate().unwrap();
            append_form(&mut out, &mut entries, num, bbox, alpha, &content);
            replace(&mut dict, b"AP", &format!("<</N {num} 0 R>>"));
            if n == 4 && matches!(change, Change::Width(_)) {
                replace(
                    &mut dict,
                    b"Rect",
                    &format!(
                        "[{} {} {} {}]",
                        bbox.x,
                        bbox.y,
                        bbox.x + bbox.width,
                        bbox.y + bbox.height
                    ),
                );
            }
        }
        emit(&mut out, &mut entries, r, &dict);
    }
    append_xref(trailer, out, entries).unwrap()
}

fn export(name: &str, data: &[u8]) {
    if let Some(dir) = std::env::var_os("PDF_READER_RESTYLE_DIR") {
        let path = std::path::Path::new(&dir).join(format!("{name}.pdf"));
        let mut file = std::fs::File::create_new(path).unwrap();
        std::io::Write::write_all(&mut file, data).unwrap();
    }
}

#[test]
fn original_objects_and_shared_forms() {
    let source = enriched();
    export("source", &source);
    let index = ObjectIndex::new(&source);
    let before = &index.page_objects().unwrap()[0];
    let refs = |page: &crate::pdf_index::PageObject<'_>| {
        page.annots
            .as_ref()
            .unwrap()
            .iter()
            .map(|a| a.reference.unwrap())
            .collect::<Vec<_>>()
    };
    assert_eq!(refs(before).len(), 7);
    for (name, change) in [
        ("color", Change::Color),
        ("opacity", Change::Opacity),
        ("thin", Change::Width(1)),
        ("thick", Change::Width(6)),
        ("dictionary", Change::DictionaryOnly),
    ] {
        let result = revise(&source, change);
        assert!(result.starts_with(&source));
        let updated = ObjectIndex::new(&result);
        let after = &updated.page_objects().unwrap()[0];
        assert_eq!(before.dict, after.dict);
        assert_eq!(refs(before), refs(after));
        for a in before.annots.as_ref().unwrap() {
            let r = a.reference.unwrap();
            let old = index.dict(r).unwrap();
            let new = updated.dict(r).unwrap();
            let Some(id) = a.marker else {
                assert_eq!(old, new);
                continue;
            };
            let n = id - BASE;
            if n == 6 || matches!(change, Change::Width(_)) && n != 4 {
                assert_eq!(old, new);
                continue;
            }
            let mut changed = vec![b"M".as_slice()];
            match change {
                Change::Color | Change::DictionaryOnly => changed.push(b"C"),
                Change::Opacity => changed.push(b"CA"),
                Change::Width(_) => changed.extend([b"Border".as_slice(), b"Rect"]),
            }
            if change != Change::DictionaryOnly && (2..=4).contains(&n) {
                changed.push(b"AP");
            }
            for f in fields(old).unwrap() {
                let key = f.key;
                let range = field_range(new, key).unwrap().unwrap();
                assert_eq!(
                    old[f.value] != new[range],
                    changed.contains(&key),
                    "{name} {n} {key:?}"
                );
            }
            assert_eq!(fields(old).unwrap().len(), fields(new).unwrap().len());
        }
        // 正式版尚未授权修改样式。实验不能顺带放宽提交前校验。
        assert!(verify_incremental(&source, &result, &[], &[], &InlineChanges::default()).is_err());
        export(name, &result);
    }
    let combined = revise(
        &revise(&revise(&source, Change::Color), Change::Opacity),
        Change::Width(6),
    );
    export("combined", &combined);
    let reversed = revise(
        &revise(&revise(&source, Change::Width(6)), Change::Opacity),
        Change::Color,
    );
    for result in [&combined, &reversed] {
        let final_index = ObjectIndex::new(result);
        for a in final_index.page_objects().unwrap()[0]
            .annots
            .as_ref()
            .unwrap()
        {
            if a.marker.is_some_and(|id| id > BASE && id <= BASE + 5) {
                let dict = final_index.dict(a.reference.unwrap()).unwrap();
                assert_eq!(a.color, Some([255, 0, 255]));
                assert_eq!(value(dict, b"CA"), Some(b"0.25".as_slice()));
                if a.subtype == Some(15) {
                    assert_eq!(ink_width(dict), Some(6.));
                }
                assert!(known_form(&final_index, a).is_some());
            }
        }
    }
    let foreign = ObjectIndex::new(MUPDF);
    let mut checked = 0;
    for a in foreign.page_objects().unwrap()[0].annots.as_ref().unwrap() {
        if a.marker.is_some() {
            assert!(known_form(&foreign, a).is_none());
            checked += 1;
        }
    }
    assert_eq!(checked, 5);
    export("foreign-dictionary", &revise(MUPDF, Change::DictionaryOnly));
}
