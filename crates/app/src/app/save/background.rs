//! 窗口独占一次保存。后台不等待界面确认，即使最小化也能完成提交或回滚。
use super::*;
use job::{SaveJob, Saved};
use std::result::Result;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Clone, Copy)]
pub(in crate::app) enum SaveOrigin {
    Quick,
    Confirm,
    BeforeAction,
    Copy,
    Rebuild,
}

struct Completion {
    op: Operation,
    result: Result<Saved, String>,
    log: Vec<String>,
}

impl Completion {
    fn run(job: SaveJob, mut op: Operation) -> Self {
        let mut log = Vec::new();
        let result = job.run(&mut op, &mut log);
        Self { op, result, log }
    }

    fn install(mut self, app: &mut PdfReaderApp) -> Result<(), String> {
        for line in self.log {
            app.push_message_log(&line);
        }
        match self.result {
            Ok(saved) => {
                app.install_save(saved, &mut self.op);
                self.op.finish(Outcome::Ok);
                Ok(())
            }
            Err(error) => {
                self.op.finish(Outcome::Failed);
                Err(error)
            }
        }
    }
}

pub(in crate::app) struct SaveTask {
    origin: SaveOrigin,
    target: PathBuf,
    action: DocumentAction,
    remember: Option<bool>,
    started: Instant,
    stages: Receiver<Stage>,
    stage: Stage,
    worker: Option<JoinHandle<Completion>>,
    close: bool,
}

impl Drop for SaveTask {
    fn drop(&mut self) {
        // 保存不能取消。先等事务结束，再允许宿主释放原 PDFium 会话。
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl SaveTask {
    fn draw(&mut self, ctx: &egui::Context, now: Instant) {
        if let Some(stage) = self.stages.try_iter().last() {
            self.stage = stage;
        }
        if now.duration_since(self.started) < Duration::from_millis(200) {
            return;
        }
        egui::Modal::new(egui::Id::unique("saving-document")).show(ctx, |ui| {
            ui.set_width(300.0_f32.min((ctx.content_rect().width() - 48.0).max(120.0)));
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(20.0));
                ui.heading(match self.action {
                    DocumentAction::SaveAs => "另存为 PDF",
                    DocumentAction::Notes => "保存自定义数据",
                    _ => "保存 PDF",
                });
            });
            ui.add_space(6.0);
            if let Some(name) = self.target.file_name() {
                ui.add(egui::Label::new(name.to_string_lossy()).truncate());
            }
            ui.label(match self.stage {
                Stage::SourceNotes => "正在写入自定义数据…",
                Stage::Writer => "正在写入 PDF 注释…",
                Stage::Smoke | Stage::Incremental => "正在检查写入结果…",
                Stage::PrepareFiles => "正在准备目标文件…",
                Stage::Commit => "正在核对并提交文件…",
                Stage::Rollback => "正在回滚文件…",
                Stage::Source | Stage::Pdfium => "正在重开保存的 PDF…",
                Stage::SearchWait | Stage::RenderWait => "正在等待原文档的任务结束…",
                Stage::ScanWithAnnotations => "正在读回页面、链接和注释…",
                Stage::Session
                | Stage::Index
                | Stage::Sidecar
                | Stage::MatchIndex
                | Stage::Validate
                | Stage::Verify
                | Stage::Identity => "正在核对保存后的文档…",
                Stage::Handoff | Stage::Install => "正在更新阅读视图…",
                _ => "正在准备保存…",
            });
            ui.weak(if self.close {
                "已收到关闭请求，保存完成后处理"
            } else {
                "保存期间请稍候，无法取消"
            });
        });
    }
}

impl PdfReaderApp {
    /// 无窗口回放直接运行相同事务。窗口入口在完成帧统一恢复相应对话框。
    pub(super) fn write_document(
        &mut self,
        target: PathBuf,
        plan: SavePlan,
        confirmed: bool,
        origin: Option<SaveOrigin>,
    ) -> Result<(), String> {
        if self.opening.is_some() || self.saving.is_some() {
            return Err("正在打开或保存文档，请稍后保存".into());
        }
        let started = self.runtime.clock.now();
        let action = match plan {
            SavePlan::Copy(_) => DocumentAction::SaveAs,
            _ if !plan.writes_pdf() && plan.writes_source_data() => DocumentAction::Notes,
            _ => DocumentAction::Save,
        };
        let remember = confirmed
            .then(|| std::mem::take(&mut self.save_flow.remember_plaintext))
            .filter(|_| self.needs_plaintext_warning() && plan.writes_source_data());
        let (notify, stages) = mpsc::channel();
        let mut op = Operation::new(action, origin.map(|_| notify));
        let job = match self.prepare_save(target.clone(), plan, confirmed, &mut op) {
            Ok(Some(job)) => job,
            Ok(None) => {
                op.finish(Outcome::Unchanged);
                return Ok(());
            }
            Err(error) => {
                op.finish(Outcome::Failed);
                return Err(error);
            }
        };
        let Some(origin) = origin else {
            Completion::run(job, op).install(self)?;
            self.acknowledge_plaintext(remember);
            return Ok(());
        };
        let worker = thread::Builder::new()
            .name("pdf-save".into())
            .spawn(move || {
                let mut completion = Completion::run(job, op);
                completion.op.enter(Stage::Handoff);
                completion
            })
            .map_err(|error| format!("无法启动保存任务：{error}"))?;
        self.saving = Some(SaveTask {
            origin,
            target,
            action,
            remember,
            started,
            stages,
            stage: Stage::Prepare,
            worker: Some(worker),
            close: false,
        });
        Ok(())
    }

    fn acknowledge_plaintext(&mut self, remember: Option<bool>) {
        if let Some(remember) = remember {
            self.save_flow.plaintext_acknowledged = true;
            if remember {
                self.settings.save.skip_plaintext_warning = true;
                self.settings_dirty = true;
            }
        }
    }

    pub(in crate::app) fn start_save(
        &mut self,
        ctx: &egui::Context,
        origin: SaveOrigin,
        plan: SavePlan,
        target: PathBuf,
    ) {
        let confirmed = matches!(
            origin,
            SaveOrigin::Confirm | SaveOrigin::BeforeAction | SaveOrigin::Rebuild
        );
        let result = self.write_document(target, plan, confirmed, Some(origin));
        if self.saving.is_none() {
            self.save_feedback(origin, result, ctx, false);
        }
        ctx.request_repaint();
    }

    fn save_feedback(
        &mut self,
        origin: SaveOrigin,
        result: Result<(), String>,
        ctx: &egui::Context,
        close: bool,
    ) {
        if let Err(error) = result {
            match origin {
                SaveOrigin::Quick => self.message = error,
                SaveOrigin::Confirm => self.save_flow.in_place_error = Some(error),
                SaveOrigin::BeforeAction => self.save_flow.pending_action_error = Some(error),
                SaveOrigin::Copy => {
                    self.save_flow.copy_options.overwrite = Overwrite::Unconfirmed;
                    self.save_flow.save_as_error = Some(error);
                }
                SaveOrigin::Rebuild => self.message = format!("无法重新建立数据文件：{error}"),
            }
            return;
        }
        match origin {
            SaveOrigin::Confirm => {
                self.save_flow.pending_in_place = false;
                self.save_flow.in_place_error = None;
            }
            SaveOrigin::Copy => {
                self.save_flow.save_as = None;
                self.save_flow.save_as_error = None;
            }
            _ => {}
        }
        if close {
            // 保存期间明确关闭优先于原先的换文档请求。副本未写笔记仍须确认。
            self.save_flow.pending_action = Some(PendingAction {
                kind: PendingActionKind::Quit,
            });
        }
        if close || matches!(origin, SaveOrigin::BeforeAction | SaveOrigin::Copy) {
            self.resume_after_save(ctx);
        }
    }

    pub(in crate::app) fn guard_save_close(&mut self, ctx: &egui::Context) {
        if let Some(task) = &mut self.saving {
            if ctx.input(|i| i.viewport().close_requested()) {
                task.close = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            }
            if task.close && ctx.input(|i| i.viewport().visible() == Some(false)) {
                ctx.send_viewport_cmd(egui::ViewportCommand::RequestPaintWhileHidden);
                ctx.request_repaint_after(Duration::from_millis(16));
            }
        }
    }

    pub(in crate::app) fn saving_frame(&mut self, ui: &mut egui::Ui) -> bool {
        self.guard_save_close(ui.ctx());
        let Some(mut task) = self.saving.take() else {
            return false;
        };
        let ctx = ui.ctx().clone();
        self.draw_open_background(ui);
        if !task.worker.as_ref().unwrap().is_finished() {
            task.draw(&ctx, self.runtime.clock.now());
            self.saving = Some(task);
            ctx.request_repaint_after(Duration::from_millis(16));
            return true;
        }
        let result = task
            .worker
            .take()
            .unwrap()
            .join()
            .map_err(|_| "保存任务异常结束，原会话已保留，请核对磁盘文件".to_owned())
            .and_then(|completion| completion.install(self));
        if result.is_ok() {
            self.acknowledge_plaintext(task.remember);
        }
        self.save_feedback(task.origin, result, &ctx, task.close);
        if task.close && !self.save_flow.closing_after_decision {
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
        }
        ctx.request_repaint();
        true
    }
}

#[cfg(test)]
mod tests;
