//! 窗口只持有一个打开任务。候选文档独占原生读回期间，前台只重画已有纹理。
use super::*;
use backend_pdfium::readback::ScanControl;
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const SHOW_AFTER: Duration = Duration::from_millis(200);
type Completion = (Operation, Result<PreparedDocument>);

pub(in crate::app) struct OpenTask {
    path: PathBuf,
    started: Instant,
    stages: Receiver<Stage>,
    stage: Stage,
    worker: Option<JoinHandle<Completion>>,
    control: Arc<ScanControl>,
    close: bool,
    shown: bool,
}

impl Drop for OpenTask {
    fn drop(&mut self) {
        // 窗口被宿主直接销毁时，也不能在原生读回期间释放旧 PDFium 文档。
        if let Some(worker) = self.worker.take() {
            self.control.cancel();
            let _ = worker.join();
        }
    }
}

impl OpenTask {
    fn spawn(
        path: PathBuf,
        started: Instant,
        prepare: impl FnOnce(&Path, &mut Operation, &ScanControl) -> Result<PreparedDocument>
            + Send
            + 'static,
    ) -> std::io::Result<Self> {
        let (notify, stages) = mpsc::channel();
        let mut op = Operation::new(DocumentAction::Open, Some(notify));
        let control = Arc::new(ScanControl::default());
        let progress = control.clone();
        let target = path.clone();
        let worker = thread::Builder::new()
            .name("pdf-open".into())
            .spawn(move || {
                let result = prepare(&target, &mut op, &progress);
                op.enter(Stage::Handoff);
                (op, result)
            })?;
        Ok(Self {
            path,
            started,
            stages,
            stage: Stage::Source,
            worker: Some(worker),
            control,
            close: false,
            shown: false,
        })
    }

    fn label(&self) -> &'static str {
        if self.control.cancelled() {
            return "正在结束打开任务…";
        }
        match self.stage {
            Stage::CacheRead => "正在读取页面与导航缓存…",
            Stage::CacheWrite => "正在更新页面与导航缓存…",
            Stage::Source => "正在读取文件…",
            Stage::Pdfium => "正在读取文档信息…",
            Stage::SearchWait | Stage::RenderWait => "正在等待原文档的任务结束…",
            Stage::ScanWithAnnotations => "正在解析页面、链接和注释…",
            Stage::Session => "正在准备页面布局…",
            Stage::Index => "正在建立注释索引…",
            Stage::Sidecar => "正在读取自定义数据…",
            Stage::MatchIndex | Stage::Validate => "正在核对注释…",
            Stage::Verify => "正在核对源文件…",
            _ => "正在准备阅读视图…",
        }
    }

    fn draw(&mut self, ctx: &egui::Context, now: Instant) {
        if let Some(stage) = self.stages.try_iter().last() {
            self.stage = stage;
        }
        if now.duration_since(self.started) < SHOW_AFTER {
            return;
        }
        self.shown = true;
        egui::Modal::new(egui::Id::unique("opening-pdf")).show(ctx, |ui| {
            ui.set_width(300.0_f32.min((ctx.content_rect().width() - 48.0).max(120.0)));
            ui.horizontal(|ui| {
                ui.add(egui::Spinner::new().size(20.0));
                ui.heading("打开 PDF");
            });
            ui.add_space(6.0);
            if let Some(name) = self.path.file_name() {
                ui.add(egui::Label::new(name.to_string_lossy()).truncate());
            }
            // 阶段变化时给页码留出固定高度，取消按钮不随进度跳动。
            ui.label(self.label());
            let progress = self
                .control
                .progress()
                .filter(|_| self.stage == Stage::ScanWithAnnotations && !self.control.cancelled());
            ui.weak(progress.map_or_else(
                || " ".to_owned(),
                |(page, total)| format!("第 {page} / {total} 页"),
            ));
            if !self.control.cancelled() {
                ui.add_space(6.0);
                if ui.button("取消打开").clicked() {
                    self.control.cancel();
                }
            }
        });
    }
}

impl PdfReaderApp {
    pub(in crate::app) fn pause_for_document_read(
        &mut self,
    ) -> impl FnOnce(&mut Operation) + Send + 'static {
        let wait_search = self.search.pause_for_switch();
        let wait_render = self
            .session
            .as_mut()
            .map(DocumentSession::cancel_renders_for_switch);
        move |op| {
            op.enter(Stage::SearchWait);
            wait_search();
            op.enter(Stage::RenderWait);
            if let Some(wait) = wait_render {
                wait();
            }
        }
    }

    pub(in crate::app) fn start_open(
        &mut self,
        path: PathBuf,
        password: Option<String>,
        ctx: &egui::Context,
    ) {
        if !self.can_start_open(&path) {
            return;
        }
        let started = self.runtime.clock.now();
        let cache = self.document_cache.clone();
        let wait = self.pause_for_document_read();
        let task = OpenTask::spawn(path, started, move |path, op, control| {
            PreparedDocument::read(
                path,
                LoadRequest::Open {
                    password: password.as_deref(),
                },
                op,
                control,
                cache.as_ref(),
                wait,
            )
        });
        match task {
            Ok(task) => self.opening = Some(task),
            Err(error) => self.error = Some(format!("无法启动打开任务：{error}")),
        }
        ctx.request_repaint();
    }

    /// 完成帧也独占输入，不能把等待时的按键、点击和拖放交给刚安装的文档。
    pub(in crate::app) fn opening_frame(&mut self, ui: &mut egui::Ui) -> bool {
        let Some(mut task) = self.opening.take() else {
            return false;
        };
        let ctx = ui.ctx().clone();
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            task.close = true;
            task.control.cancel();
        }
        if ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            task.control.cancel();
        }

        self.draw_open_background(ui);
        let finished = task.worker.as_ref().unwrap().is_finished();
        // 结果就绪时仍处理已显示按钮的松键，避免取消和安装争用同一帧。
        if !finished || task.shown {
            task.draw(&ctx, self.runtime.clock.now());
        }
        if !finished {
            self.opening = Some(task);
            // 也覆盖动画尚未出现的首 200 ms 和线程异常退出。
            ctx.request_repaint_after(Duration::from_millis(16));
            return true;
        }

        let completion = task.worker.take().unwrap().join();
        match completion {
            Ok((op, _)) if task.control.cancelled() => {
                op.finish(Outcome::Cancelled);
                self.message = "已取消打开文档".into();
            }
            Ok((op, result)) => {
                // 窗口最小化可能使完成结果在后台停留。变化的快照不可接管会话。
                let result = result.and_then(|doc| {
                    if !doc.source.unchanged_since_verify(&doc.path) {
                        Err(CoreError::Io("打开期间 PDF 已变化，请重新打开".into()))
                    } else {
                        Ok(doc)
                    }
                });
                self.finish_open(&task.path, result, op);
            }
            Err(_) => self.error = Some("打开任务异常结束，原文档已保留".into()),
        }
        if task.close && !self.defer_document_action(PendingActionKind::Quit) {
            self.remember_document_view();
            self.flush_settings(Some(&ctx));
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        ctx.request_repaint();
        true
    }
}

#[cfg(test)]
mod tests;
