//! 一次打开或写回共用的阶段通知。只传固定枚举和计数，不能携带路径、口令或正文。
use std::fmt::Write as _;
use std::sync::mpsc::Sender;
use std::time::Instant;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Open,
    Save,
    SaveAs,
    Notes,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Ok,
    Failed,
    Cancelled,
    Password,
    Relink,
    Unchanged,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stage {
    Prepare,
    SourceNotes,
    Snapshot,
    Writer,
    Smoke,
    Incremental,
    PrepareFiles,
    Commit,
    Rollback,
    Source,
    Pdfium,
    SearchWait,
    RenderWait,
    CacheRead,
    CacheWrite,
    ScanWithAnnotations,
    Session,
    Index,
    Sidecar,
    MatchIndex,
    Validate,
    Verify,
    Handoff,
    Identity,
    Install,
}

struct Timing {
    start: Instant,
    last: Instant,
    durations: Vec<(Stage, std::time::Duration)>,
}

/// 随渲染会话清空，只记录首次提交可见页内容到 egui 的时间。
pub(crate) struct FirstPaint {
    action: Action,
    start: Instant,
    installed: Instant,
}

impl FirstPaint {
    pub fn record(self) {
        use std::io::Write;
        let now = Instant::now();
        let _ = writeln!(
            std::io::stderr().lock(),
            "[timing] op={:?} first_content_ms={:.3} after_install_ms={:.3}",
            self.action,
            (now - self.start).as_secs_f64() * 1000.,
            (now - self.installed).as_secs_f64() * 1000.
        );
    }
}

pub(crate) struct Operation {
    action: Action,
    notify: Option<Sender<Stage>>,
    timing: Option<Timing>,
    stage: Option<Stage>,
    counts: Option<(u32, usize)>,
    combined_scan: Option<bool>,
    skipped_pages: Option<usize>,
}

impl Operation {
    pub fn new(action: Action, notify: Option<Sender<Stage>>) -> Self {
        Self::with_timing(
            action,
            notify,
            std::env::var_os("PDF_READER_TIMING").as_deref() == Some("1".as_ref()),
        )
    }

    fn with_timing(action: Action, notify: Option<Sender<Stage>>, enabled: bool) -> Self {
        Self {
            action,
            notify,
            timing: enabled.then(|| {
                let start = Instant::now();
                Timing {
                    start,
                    last: start,
                    durations: Vec::with_capacity(20),
                }
            }),
            stage: None,
            counts: None,
            combined_scan: None,
            skipped_pages: None,
        }
    }

    #[cfg(test)]
    pub fn skipped_pages(&self) -> Option<usize> {
        self.skipped_pages
    }

    pub fn record_cache(&mut self, skipped: usize) {
        self.skipped_pages = Some(skipped);
    }

    pub fn record_scan(&mut self, combined: bool) {
        self.combined_scan = Some(combined);
    }

    pub fn counts(&mut self, pages: u32, annotations: usize) {
        self.counts = Some((pages, annotations));
    }

    /// 在耗时操作开始前通知。接收方退出不能中断提交或回滚。
    pub fn enter(&mut self, next: Stage) {
        if let (Some(timing), Some(previous)) = (&mut self.timing, self.stage) {
            let now = Instant::now();
            timing.durations.push((previous, now - timing.last));
            timing.last = now;
        }
        #[cfg(test)]
        self.benchmark_boundary(next);
        self.stage = Some(next);
        if let Some(tx) = &self.notify {
            let _ = tx.send(next);
        }
    }

    // 基准按阶段终点采样，跨版本比较由脚本合并扫描与匹配时间。
    // 仅测试二进制采集线程 CPU 时间，产品诊断只读单调时钟。
    #[cfg(test)]
    fn benchmark_boundary(&self, next: Stage) {
        use crate::app::load_benchmark::mark;
        match next {
            Stage::Writer => mark("before_writer"),
            Stage::Smoke => mark("writer"),
            Stage::Incremental => mark("smoke"),
            Stage::Source if self.stage == Some(Stage::Commit) => mark("before_reopen"),
            Stage::Pdfium => mark("source"),
            Stage::Session => mark("scan"),
            Stage::Index => mark("session"),
            Stage::Sidecar => mark("index"),
            Stage::SearchWait => mark("pdfium"),
            Stage::RenderWait => mark("search_wait"),
            Stage::ScanWithAnnotations => mark("render_wait"),
            Stage::MatchIndex => mark("sidecar"),
            Stage::Validate => mark("match_index"),
            Stage::Verify => mark("validate"),
            Stage::Identity => mark("verify"),
            Stage::Install => {
                if self.stage == Some(Stage::Verify) {
                    mark("verify");
                }
                mark("identity");
            }
            _ => {}
        }
    }

    pub fn first_paint(&self) -> Option<FirstPaint> {
        self.timing.as_ref().map(|t| FirstPaint {
            action: self.action,
            start: t.start,
            installed: Instant::now(),
        })
    }

    pub fn finish(self, outcome: Outcome) {
        #[cfg(test)]
        if self.stage == Some(Stage::Install) {
            crate::app::load_benchmark::mark("install");
        }
        if let Some(line) = self.report(outcome) {
            // 诊断输出失败（例如管道已关闭）不能影响文档操作。
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(), "{line}");
        }
    }

    fn report(self, outcome: Outcome) -> Option<String> {
        let mut timing = self.timing?;
        let end = Instant::now();
        if let Some(stage) = self.stage {
            timing.durations.push((stage, end - timing.last));
        }
        let ms = |duration: std::time::Duration| duration.as_secs_f64() * 1000.;
        let mut line = format!(
            "[timing] op={:?} status={outcome:?} total_ms={:.3}",
            self.action,
            ms(end - timing.start)
        );
        if let Some((pages, annotations)) = self.counts {
            write!(line, " pages={pages} annotations={annotations}").unwrap();
        }
        if let Some(skipped) = self.skipped_pages {
            let state = if skipped > 0 { "hit" } else { "miss" };
            write!(line, " cache={state} skipped_pages={skipped}").unwrap();
        }
        if self.skipped_pages.is_some_and(|n| n > 0) {
            line.push_str(" scan=cached");
        } else if let Some(combined) = self.combined_scan {
            line.push_str(if combined {
                " scan=combined"
            } else {
                " scan=separate"
            });
        }
        for (stage, duration) in timing.durations {
            write!(line, " {stage:?}_ms={:.3}", ms(duration)).unwrap();
        }
        Some(line)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn disabled_timing_still_notifies_and_disconnect_is_harmless() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut op = Operation::with_timing(Action::Save, Some(tx), false);
        op.enter(Stage::Writer);
        assert_eq!(rx.try_recv().unwrap(), Stage::Writer);
        drop(rx);
        op.enter(Stage::Smoke);
        assert!(op.report(Outcome::Ok).is_none());
    }

    #[test]
    fn fallback_scan_has_one_duration_and_explicit_mode() {
        let mut op = Operation::with_timing(Action::Open, None, true);
        op.enter(Stage::ScanWithAnnotations);
        op.record_scan(false);
        op.enter(Stage::Session);
        let line = op.report(Outcome::Ok).unwrap();
        assert!(line.contains(" scan=separate "));
        assert_eq!(line.matches(" ScanWithAnnotations_ms=").count(), 1);
    }

    #[test]
    fn failure_includes_current_stage_and_only_fixed_fields() {
        let mut op = Operation::with_timing(Action::SaveAs, None, true);
        op.enter(Stage::Prepare);
        op.enter(Stage::Writer);
        op.counts(7, 42);
        let line = op.report(Outcome::Failed).unwrap();
        let keys: Vec<_> = line
            .split_whitespace()
            .map(|s| s.split('=').next().unwrap())
            .collect();
        assert_eq!(
            keys,
            [
                "[timing]",
                "op",
                "status",
                "total_ms",
                "pages",
                "annotations",
                "Prepare_ms",
                "Writer_ms"
            ]
        );
        assert!(line.contains("op=SaveAs status=Failed"));
        assert!(line.contains("pages=7 annotations=42"));
    }
}
