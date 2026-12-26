//! 把 PDF 里"直接内联"的注释字典外置成独立对象（增量更新）。
//!
//! PDFium 的 `FPDFPage_CreateAnnot` 新建的注释会被保存成 `/Annots [ <<…>> <<…>> ]`
//! —— 直接字典、没有对象号。Okular（Poppler）能读、能编辑，但**保存时会把修改丢掉**：
//! 它的注释对象带着 `Ref`，直接字典没有 Ref。Adobe/Okular 自己写的注释都是独立对象。
//!
//! 这里在 PDFium 输出之后追加一段**经典增量更新**：
//!
//! ```text
//! <新注释对象…>
//! <同一个页对象（/Annots 换成引用）>
//! xref（每个对象一个子段）
//! trailer <</Size … /Root … /Prev <原 startxref>>>
//! startxref …
//! %%EOF
//! ```
//!
use crate::pdf_index::{ObjectIndex, PdfObjectRef};
use crate::pdf_patch::{annots_entries, append_xref, replace_annots};

/// 全量写回后将 PDFium 生成的内联注释外置，也使用同一编号和 xref 规则。
pub(crate) fn externalize_annotations(pdf: &[u8]) -> Result<Option<Vec<u8>>, String> {
    let index = ObjectIndex::new(pdf);
    let mut trailer = index.trailer()?;
    let mut out = Vec::new();
    let mut entries = Vec::new();
    for page in index.page_objects()? {
        let (mut raw, range) = annots_entries(&index, page.dict)?;
        if !raw.iter().any(|entry| entry.starts_with(b"<<")) {
            continue;
        }
        if out.is_empty() {
            out.extend_from_slice(pdf);
            out.push(b'\n');
        }
        for item in raw.iter_mut().filter(|entry| entry.starts_with(b"<<")) {
            let num = trailer.allocate()?;
            entries.push((PdfObjectRef { num, gen: 0 }, out.len()));
            out.extend_from_slice(format!("{num} 0 obj\n").as_bytes());
            out.extend_from_slice(item);
            out.extend_from_slice(b"\nendobj\n");
            *item = format!("{num} 0 R").into_bytes();
        }
        let dict = replace_annots(page.dict, range, &raw)?;
        let r = page.reference;
        entries.push((r, out.len()));
        out.extend_from_slice(format!("{} {} obj\n", r.num, r.gen).as_bytes());
        out.extend_from_slice(&dict);
        out.extend_from_slice(b"\nendobj\n");
    }
    if entries.is_empty() {
        return Ok(None);
    }
    append_xref(trailer, out, entries).map(Some)
}
