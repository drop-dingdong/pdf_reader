//! 保存前从会话一次性提取编辑。暂存、子进程写回和增量验证不再借用窗口。
use super::*;
use crate::export::{ExportItem, RefUpdate};
use backend_pdfium::pdf_patch::{InlineChanges, RemovedAnnotation, StyleUpdate};
use pdfcore::annotation::PdfObjectRef;

pub(super) struct PdfEdits {
    items: Vec<ExportItem>,
    ref_updates: Vec<RefUpdate>,
    ref_deletes: Vec<PdfObjectRef>,
    restored: Vec<RemovedAnnotation>,
    inline: InlineChanges,
    styles: Vec<StyleUpdate>,
}

impl PdfReaderApp {
    pub(super) fn pdf_edits(&self) -> std::result::Result<PdfEdits, String> {
        let (mut ref_updates, ref_deletes) = self.pdf_ref_changes();
        let restored = self.restored_entries(&mut ref_updates)?;
        let (inline_updates, inline_deletes) = self.inline_changes();
        let inline = backend_pdfium::pdf_patch::InlineChanges {
            updates: inline_updates,
            deletes: inline_deletes,
        };
        let items = self.export_items()?;
        let styles = self.style_changes();
        Ok(PdfEdits {
            items,
            ref_updates,
            ref_deletes,
            restored,
            inline,
            styles,
        })
    }
}

impl PdfEdits {
    pub(super) fn counts(&self) -> (usize, usize, usize) {
        (
            self.items.len() + self.restored.len(),
            PdfReaderApp::update_count(&self.ref_updates, &self.styles) + self.inline.updates.len(),
            self.ref_deletes.len() + self.inline.deletes.len(),
        )
    }

    pub(super) fn stage(
        self,
        pdf: &mut StagedFile,
        snapshot: &document::PdfSource,
        pages: u32,
        in_place: bool,
        op: &mut Operation,
    ) -> std::result::Result<document::PdfSource, String> {
        let Self {
            items,
            ref_updates,
            ref_deletes,
            restored,
            inline,
            styles,
        } = self;
        // 即使原路径已经被替换，写回子进程和纯复制也只能使用本次打开的字节。
        let restored_bytes = (!restored.is_empty())
            .then(|| backend_pdfium::pdf_patch::restore_annotations(&snapshot.bytes, &restored))
            .transpose()?;
        let source_bytes = restored_bytes.as_deref().unwrap_or(&snapshot.bytes);
        pdf.write_pdf(source_bytes)?;
        let expected = if !in_place
            && restored.is_empty()
            && items.is_empty()
            && styles.is_empty()
            && ref_updates.is_empty()
            && ref_deletes.is_empty()
            && inline.is_empty()
        {
            snapshot.clone()
        } else {
            let output = crate::export::stage_with_styles(
                pdf.path(),
                &items,
                &ref_updates,
                &ref_deletes,
                &inline,
                &styles,
                // 撤销删除可能先追加恢复对象，此时要按新输入重新统计。
                if restored_bytes.is_none() {
                    snapshot.writeback_counts()
                } else {
                    None
                },
                pages,
                Some(op),
            )?;
            op.enter(Stage::Incremental);
            pdf.use_temporary(output)?;
            let written = document::PdfSource::read(pdf.path())
                .map_err(|e| format!("无法读取暂存 PDF：{e}"))?;
            let reference =
                |r: pdfcore::annotation::PdfObjectRef| backend_pdfium::pdf_index::PdfObjectRef {
                    num: r.num,
                    gen: r.gen,
                };
            let base = if styles.is_empty() {
                &*snapshot.bytes
            } else {
                if restored_bytes.is_some() {
                    backend_pdfium::pdf_patch::verify_incremental(
                        &snapshot.bytes,
                        source_bytes,
                        &[],
                        &[],
                        &Default::default(),
                    )?;
                }
                backend_pdfium::pdf_patch::verify_style_prefix(
                    source_bytes,
                    &written.bytes,
                    &styles,
                )?
            };
            backend_pdfium::pdf_patch::verify_incremental(
                base,
                &written.bytes,
                &ref_updates
                    .iter()
                    .map(|u| reference(u.reference))
                    .collect::<Vec<_>>(),
                &ref_deletes
                    .iter()
                    .copied()
                    .map(reference)
                    .collect::<Vec<_>>(),
                &inline,
            )
            .map_err(|error| format!("PDF 增量校验失败，已停止保存（{error}）"))?;
            written
        };
        Ok(expected)
    }
}
