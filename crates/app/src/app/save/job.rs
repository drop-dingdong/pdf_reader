//! 保存任务只有自有值及只读文档句柄，不持有窗口或纹理。
use super::*;
use document::PdfSource;
use std::collections::HashMap;
use std::result::Result;

struct PdfJob {
    edits: pdf::PdfEdits,
    removed: originals::RemovedSnapshot,
    reopen: document::Reopen,
    cache: Option<document::DocumentCache>,
}

pub(super) struct SaveJob {
    source: PathBuf,
    target: PathBuf,
    plan: SavePlan,
    opened: OpenedDocument,
    snapshot: PdfSource,
    backup_before_inplace: bool,
    sidecar_base: SidecarState,
    notes: Option<persist::SavedData>,
    pdf_job: Option<PdfJob>,
}

pub(super) enum Saved {
    Notes {
        data: String,
        message: String,
    },
    Pdf {
        document: Box<document::VerifiedSave>,
        removed: HashMap<AnnotationId, state::RemovedOriginal>,
        message: String,
    },
}

impl PdfReaderApp {
    pub(super) fn prepare_save(
        &mut self,
        target: PathBuf,
        plan: SavePlan,
        plaintext_confirmed: bool,
        op: &mut Operation,
    ) -> Result<Option<SaveJob>, String> {
        op.enter(Stage::Prepare);
        let Some(source) = self.document_path.clone() else {
            return Err("没有打开的文档".to_string());
        };
        let opened = self.session.as_ref().ok_or("没有打开的文档")?.opened();
        op.counts(opened.page_count(), self.annotations.len());
        if let Some(message) = self.draft_save_blocker() {
            return Err(message.into());
        }
        if self.sidecar_prompt.is_some() {
            return Err("请先完成数据文件的选择".into());
        }
        let in_place = !matches!(plan, SavePlan::Copy(_));
        if !plan.writes_pdf() && !plan.writes_source_data() {
            self.message = "无改动：没有需要写入的内容".to_string();
            return Ok(None);
        }
        if opened.document.info().has_signatures && self.changes().pdf {
            return Err("文档包含数字签名，不能写入 PDF 注释".to_string());
        }
        if self.annotation_pdf.annotations_disabled && self.changes().pdf {
            return Err(self.annotation_pdf.version_warning());
        }
        if self.annotation_pdf.index_error.is_some() && self.changes().pdf {
            return Err(
                "注释对象索引不完整，PDF 注释写回已禁用；请修复原文件或重新导出 PDF".to_string(),
            );
        }
        if opened.document.info().encrypted {
            // 密码只用来打开文档。数据文件使用当前会话和原始加密字节的指纹。
            if plan.writes_pdf() || !in_place || target != source || !plan.writes_source_data() {
                return Err("加密文档只允许保存独立数据文件，不能写入或另存 PDF".into());
            }
            if !plaintext_confirmed && !self.plaintext_allowed() {
                return Err("保存前请确认自定义数据将以明文写入 JSON".into());
            }
        }
        let snapshot = self
            .pdf_source
            .as_ref()
            .ok_or("缺少打开时的 PDF 快照，已停止保存")?;

        let snapshot = snapshot.clone();
        let opened = opened.clone();
        let notes =
            (plan.writes_source_data() || plan.writes_target_data()).then(|| self.custom_data());
        let pdf_job = if plan.writes_pdf() {
            Some(PdfJob {
                edits: self.pdf_edits()?,
                removed: self.removed_snapshot(),
                cache: self.document_cache.clone(),
                reopen: document::Reopen {
                    identity: self.save_identity(),
                    wait: Box::new(self.pause_for_document_read()),
                },
            })
        } else {
            None
        };
        Ok(Some(SaveJob {
            source,
            target,
            plan,
            opened,
            snapshot,
            backup_before_inplace: self.backup_before_inplace,
            sidecar_base: self.sidecar_base.clone(),
            notes,
            pdf_job,
        }))
    }

    pub(super) fn install_save(&mut self, saved: Saved, op: &mut Operation) {
        match saved {
            Saved::Notes { data, message } => {
                self.sidecar_base = SidecarState::Loaded(data);
                self.save_point.data_saved(self.data_fingerprint());
                self.last_preview_resize = None;
                self.last_dest_resize = None;
                self.message = message;
            }
            Saved::Pdf {
                document,
                removed,
                message,
            } => {
                op.enter(Stage::Install);
                document.install(self);
                self.annotation_pdf.removed = removed;
                self.render.first_paint = op.first_paint();
                self.message = message;
            }
        }
    }
}

impl SaveJob {
    pub(super) fn run(self, op: &mut Operation, log: &mut Vec<String>) -> Result<Saved, String> {
        let Self {
            source,
            target,
            plan,
            opened,
            snapshot,
            backup_before_inplace,
            sidecar_base,
            notes,
            pdf_job,
        } = self;
        let opened = &opened;
        let in_place = !matches!(plan, SavePlan::Copy(_));
        let write_source = plan.writes_source_data();
        if matches!(plan.overwrite(), Overwrite::Unconfirmed) && target.exists() {
            return Err(format!("目标已存在，未覆盖：{}", target.display()));
        }
        if let Some(parent) = target.parent() {
            if !parent.as_os_str().is_empty() && !parent.is_dir() {
                return Err(format!("目标目录不存在：{}", parent.display()));
            }
        }
        if in_place || write_source {
            snapshot.verify(&source)?;
        }
        let source_guard = (in_place || write_source).then_some((source.as_path(), &snapshot));
        let source_data = persist::sidecar_path(&source);
        let target_data = persist::sidecar_path(&target);
        if !in_place
            && (same_file(&target, &source)
                || same_file(&target, &source_data)
                || same_file(&target_data, &source)
                || same_file(&target_data, &source_data))
        {
            return Err("另存为路径与原 PDF 或数据文件重叠，请换一个路径".into());
        }
        // PDF 与同名 JSON 共用一把锁。同步原件的另存需要两把锁，均只尝试一次，
        // 避免两个窗口交叉另存时互相等待。句柄一直持有到重开或回滚结束。
        let _target_lock = target::lock_document(&target)?;
        let _source_lock = (!in_place && write_source)
            .then(|| target::lock_document(&source))
            .transpose()?;
        if let Overwrite::Copy(version) = plan.overwrite() {
            version.verify(&target)?;
        }
        let keep_backup = in_place && backup_before_inplace;
        let rebuild = matches!(plan, SavePlan::Rebuild);
        let backup_original_notes = keep_backup || rebuild || sidecar_base.relinking();
        let mut files = Vec::new();
        let mut source_base = if rebuild {
            let SidecarState::Skipped(original) = &sidecar_base else {
                return Err("只能重新建立已明确跳过的数据文件".into());
            };
            Some(original.clone())
        } else if write_source {
            sidecar_base
                .baseline()
                .map(|text| text.map(str::to_owned))
                .map_err(|error| {
                    if opened.document.info().encrypted {
                        format!("{error}。已保护原数据文件。")
                    } else {
                        format!("{error}。已保护原数据文件，请另存为新路径并只写新数据文件。")
                    }
                })?
        } else {
            None
        };
        // 仅写笔记，或另存时同步原路径。原 PDF 的内容保持不变。
        if write_source && !(in_place && plan.writes_pdf()) {
            op.enter(Stage::SourceNotes);
            let data = sidecar::encode(notes.as_ref().ok_or("缺少笔记快照")?, opened, &snapshot)?;
            files.push(StagedFile::notes(
                &source_data,
                source_base.take(),
                &data,
                backup_original_notes,
            )?);
            if !plan.writes_pdf() {
                let (backups, ()) = commit(files, source_guard, op, |_| snapshot.verify(&source))?;
                let action = if rebuild {
                    "已重新建立数据文件"
                } else {
                    "已保存自定义数据"
                };
                let message = format!(
                    "{action}：{}{}",
                    source_data.display(),
                    backup_note(&backups)
                );
                return Ok(Saved::Notes { data, message });
            }
        }
        let mut pdf = StagedFile::pdf(&target, plan.overwrite(), keep_backup)?;
        // 已绑定的原存档必须同步刷新，不能让外部新建或受保护的 JSON 留给修改后的 PDF。
        if in_place
            && !write_source
            && (sidecar_base.baseline().is_err() || read_sidecar(&source_data)?.is_some())
        {
            return Err(
                "原数据文件受保护或已被外部新建，不能单独替换 PDF。请另存到新路径。".into(),
            );
        }
        op.enter(Stage::Snapshot);
        let PdfJob {
            edits,
            removed,
            reopen,
            cache,
        } = pdf_job.ok_or("缺少 PDF 写回快照")?;
        let removed = removed.capture(&snapshot.bytes)?;
        let pages = opened
            .document
            .page_geometries()
            .map_err(|e| e.to_string())?;
        let (new_count, updated, deleted) = edits.counts();
        let expected = edits.stage(&mut pdf, &snapshot, opened.page_count(), in_place, op)?;
        op.enter(Stage::PrepareFiles);
        // 即使只改了注释，增量写回也会改变 PDF 指纹。最终字节确定后再生成配套 JSON。
        let data = if plan.writes_target_data() {
            let target_base = if in_place {
                source_base
            } else {
                sidecar::copy_base(
                    &target,
                    matches!(plan.overwrite(), Overwrite::Copy(_)),
                    opened,
                    &expected,
                )?
            };
            let text = sidecar::encode(notes.as_ref().ok_or("缺少笔记快照")?, opened, &expected)?;
            files.push(StagedFile::notes(
                &target_data,
                target_base,
                &text,
                in_place && backup_original_notes,
            )?);
            text
        } else {
            if !in_place {
                if let Some(text) = read_sidecar(&target_data)? {
                    let loaded = document::parse_sidecar(&text, opened, &expected)
                        .map_err(|e| format!("不能保留与副本不匹配的数据文件，请换新路径。{e}"))?;
                    if loaded.pdf_sha256.is_none() {
                        return Err(
                            "目标已有无指纹的旧存档，无法确认与副本配套，请换新路径。".into()
                        );
                    }
                }
            }
            String::new()
        };
        check::check_staged_pdf(
            log,
            &expected.bytes,
            if in_place {
                "原地写入"
            } else {
                "另存为"
            },
        )?;
        pdf.expect_bytes(expected.bytes.clone());
        files.push(pdf);
        let (backups, document) = commit(files, source_guard, op, |op| {
            if !in_place && write_source {
                snapshot.verify(&source)?;
            }
            reopen
                .read(&target, plan, &data, expected, pages, op)
                .map_err(|e| format!("无法重开 {}：{e}", target.display()))
        })?;
        // 提交与身份核验均已成功。缓存写入不参与文件提交或回滚。
        if let Some(cache) = cache {
            document.publish_cache(&cache, in_place.then_some(&snapshot), op);
        }
        let message;
        if in_place {
            let backup_note = backup_note(&backups);
            if write_source {
                let sidecar = persist::sidecar_path(&target);
                message = format!(
                    "已保存：注释 → PDF（新增 {new_count}、更新 {updated}、删除 {deleted}；{backup_note}），自定义数据 → {}",
                    sidecar.display()
                );
            } else {
                message = format!(
                    "已写入 PDF：新增 {new_count}、更新 {updated}、删除 {deleted} 条注释：{}{backup_note}",
                    target.display()
                );
            }
        } else {
            message = format!(
                "已另存为并切换到：{}（原 PDF 未改动）{}",
                target.display(),
                backup_note(&backups)
            );
        }
        Ok(Saved::Pdf {
            document: Box::new(document),
            removed,
            message,
        })
    }
}

fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
    // 源文件被移走后，仍须识别通过相对路径或目录别名指回原位置的“副本”。
    fn resolved(path: &std::path::Path) -> Option<PathBuf> {
        let full = std::path::absolute(path).ok()?;
        full.canonicalize()
            .ok()
            .or_else(|| Some(full.parent()?.canonicalize().ok()?.join(full.file_name()?)))
    }
    a == b || matches!((resolved(a),resolved(b)),(Some(x),Some(y)) if x == y)
}

fn backup_note(paths: &[PathBuf]) -> String {
    if paths.is_empty() {
        return String::new();
    }
    format!(
        "（备份：{}）",
        paths
            .iter()
            .map(|p| p.display().to_string())
            .collect::<Vec<_>>()
            .join("、")
    )
}

#[cfg(test)]
#[test]
fn failed_worker_identity_check_restores_both_files() {
    use crate::app::{
        replay::samples::Sample,
        test_support::{add_text_preview, reader, Scratch},
    };
    use std::fs;

    let _guard = crate::pdfium_test_lock();
    if backend_pdfium::pdfium().is_err() || std::env::var_os("PDF_READER_WRITEBACK_EXE").is_none() {
        return;
    }
    let dir = Scratch::new();
    let pdf = Sample::A4.write(&dir.0).unwrap();
    let notes = persist::sidecar_path(&pdf);
    let mut app = reader();
    app.open(&pdf, None);
    add_text_preview(&mut app, "已保存");
    app.save_in_place_now().unwrap();
    let original = (fs::read(&pdf).unwrap(), fs::read(&notes).unwrap());
    let identity = app.save_identity();
    add_text_preview(&mut app, "未保存");
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    let mut op = Operation::new(DocumentAction::Save, None);
    let mut job = app
        .prepare_save(
            pdf.clone(),
            SavePlan::InPlace(app.in_place_writes()),
            false,
            &mut op,
        )
        .unwrap()
        .unwrap();
    // 用早一版的身份快照触发替换之后的读回错误。
    job.pdf_job.as_mut().unwrap().reopen.identity = identity;
    let err = std::thread::spawn(move || job.run(&mut op, &mut Vec::new()).err())
        .join()
        .unwrap()
        .unwrap();
    assert!(err.contains("注释数量"), "{err}");
    assert_eq!(
        (fs::read(&pdf).unwrap(), fs::read(&notes).unwrap()),
        original
    );
    assert!(app.changes().data && app.changes().pdf);
    app.save_in_place_now().unwrap();
    assert!(!app.is_dirty());
}
