//! 文档保存点和写入选择。只依赖编辑历史的修订号和自定义数据的指纹。
//! 文件系统检查、临时文件与提交由 save 模块负责。

use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Changes {
    pub pdf: bool,
    pub data: bool,
}

impl Changes {
    pub fn any(self) -> bool {
        self.pdf || self.data
    }
}

#[derive(Default)]
pub(super) struct SavePoint {
    pdf_revision: u64,
    // 迁移或切换到未写入笔记的副本时，当前内容没有对应的磁盘版本。
    saved_data: Option<u64>,
    current_data: u64,
}

impl SavePoint {
    pub fn opened(pdf_revision: u64, fingerprint: u64, pending_data: bool) -> Self {
        Self {
            pdf_revision,
            saved_data: (!pending_data).then_some(fingerprint),
            current_data: fingerprint,
        }
    }

    pub fn data_changed(&mut self, fingerprint: u64) {
        self.current_data = fingerprint;
    }

    pub fn data_saved(&mut self, fingerprint: u64) {
        self.current_data = fingerprint;
        self.saved_data = Some(fingerprint);
    }

    pub fn changes(&self, revision: u64, repair_needed: bool) -> Changes {
        Changes {
            pdf: repair_needed || self.pdf_revision != revision,
            data: self.saved_data != Some(self.current_data),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Overwrite {
    Unconfirmed,
    Original,
    Copy(super::save::CopyVersion),
}

#[derive(Clone, Copy, Debug)]
pub(super) struct CopyOptions {
    pub write_original: bool,
    pub write_target: bool,
    pub overwrite: Overwrite,
}

impl Default for CopyOptions {
    fn default() -> Self {
        Self {
            write_original: true,
            write_target: true,
            overwrite: Overwrite::Unconfirmed,
        }
    }
}

/// 同路径覆盖沿用原地保存规则，不能用副本选项跳过待保存的笔记。
#[derive(Clone, Copy, Debug)]
pub(super) enum SavePlan {
    InPlace(Changes),
    /// 仅在跳过旧笔记并二次确认后，备份并重建原 JSON。
    Rebuild,
    Copy(CopyOptions),
}

impl SavePlan {
    pub fn for_target(
        source: &Path,
        target: &Path,
        changes: Changes,
        options: CopyOptions,
    ) -> Result<Self, String> {
        if source != target {
            if matches!(options.overwrite, Overwrite::Original) {
                return Err("原路径确认不能用于覆盖副本".into());
            }
            return Ok(Self::Copy(options));
        }
        if !matches!(options.overwrite, Overwrite::Original) {
            return Err("目标与原文件相同；确认覆盖后才能写回原文件".into());
        }
        Ok(Self::InPlace(changes))
    }

    pub fn writes_pdf(self) -> bool {
        match self {
            Self::InPlace(changes) => changes.pdf,
            Self::Rebuild => false,
            Self::Copy(_) => true,
        }
    }

    pub fn writes_source_data(self) -> bool {
        match self {
            Self::InPlace(changes) => changes.data,
            Self::Rebuild => true,
            Self::Copy(options) => options.write_original,
        }
    }

    /// 保存成功后，当前文档对应的 JSON 是否已写入并需要读回校验。
    pub fn writes_target_data(self) -> bool {
        match self {
            Self::InPlace(changes) => changes.data,
            Self::Rebuild => true,
            Self::Copy(options) => options.write_target,
        }
    }

    pub fn overwrite(self) -> Overwrite {
        match self {
            Self::InPlace(_) | Self::Rebuild => Overwrite::Original,
            Self::Copy(options) => options.overwrite,
        }
    }
}

/// 「另存为」的提示位；条件集中在这里，便于按真值表测试。
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct SaveAsWarnings {
    /// 新文件不会写入数据文件。
    pub(super) new_missing_data: bool,
    /// 未保存数据未归档到新文件（但原文件已写）。
    pub(super) unsaved_new: bool,
    /// 两个数据文件都不写。
    pub(super) no_data_file: bool,
    /// 新文件写了，但原数据文件不更新。
    pub(super) original_stale: bool,
}

impl CopyOptions {
    pub fn warnings(self, data_dirty: bool, has_custom_data: bool) -> SaveAsWarnings {
        let Self {
            write_original,
            write_target,
            ..
        } = self;
        SaveAsWarnings {
            new_missing_data: !write_target && has_custom_data,
            unsaved_new: data_dirty && !write_target && write_original,
            no_data_file: data_dirty && !write_original && !write_target,
            original_stale: data_dirty && !write_original && write_target,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_save_never_advances_pdf_revision_or_clears_repairs() {
        let mut point = SavePoint::opened(7, 42, false);
        assert!(!point.changes(7, false).any());
        point.data_changed(43);
        assert_eq!(
            point.changes(8, false),
            Changes {
                pdf: true,
                data: true
            }
        );
        point.data_changed(42);
        assert!(!point.changes(7, false).any());
        point.data_saved(43);
        assert_eq!(
            point.changes(8, false),
            Changes {
                pdf: true,
                data: false
            }
        );
        assert!(point.changes(7, true).pdf);
        assert!(!point.changes(7, false).any());
    }

    #[test]
    fn same_path_requires_confirmation_and_uses_actual_changes() {
        let path = Path::new("source.pdf");
        for pdf in [false, true] {
            for data in [false, true] {
                let changes = Changes { pdf, data };
                assert!(SavePlan::for_target(path, path, changes, CopyOptions::default()).is_err());
                let options = CopyOptions {
                    overwrite: Overwrite::Original,
                    write_original: !data,
                    write_target: !data,
                };
                let plan = SavePlan::for_target(path, path, changes, options).unwrap();
                assert_eq!(plan.writes_pdf(), pdf);
                assert_eq!(plan.writes_source_data(), data);
                assert_eq!(plan.writes_target_data(), data);
            }
        }
    }

    #[test]
    fn save_as_warning_truth_table() {
        let table = |write_original, write_target, dirty| {
            CopyOptions {
                write_original,
                write_target,
                overwrite: Overwrite::Unconfirmed,
            }
            .warnings(dirty, true)
        };
        assert_eq!(
            table(false, false, false),
            SaveAsWarnings {
                new_missing_data: true,
                ..Default::default()
            }
        );
        assert_eq!(table(false, true, false), SaveAsWarnings::default());
        assert_eq!(
            table(true, false, false),
            SaveAsWarnings {
                new_missing_data: true,
                ..Default::default()
            }
        );
        assert_eq!(table(true, true, false), SaveAsWarnings::default());
        assert_eq!(
            table(false, false, true),
            SaveAsWarnings {
                new_missing_data: true,
                no_data_file: true,
                ..Default::default()
            }
        );
        assert_eq!(
            table(false, true, true),
            SaveAsWarnings {
                original_stale: true,
                ..Default::default()
            }
        );
        assert_eq!(
            table(true, false, true),
            SaveAsWarnings {
                new_missing_data: true,
                unsaved_new: true,
                ..Default::default()
            }
        );
        assert_eq!(table(true, true, true), SaveAsWarnings::default());
    }
}
