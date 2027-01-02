//! 文档搜索。搜索栏和画布使用同一份结果，编辑关键词时立即使上次结果失效。
use super::*;
mod worker;
use worker::Worker;

#[derive(Default)]
pub(super) struct SearchState {
    results: SearchResults,
    worker: Option<Worker>,
    /// 原生读回期间只保留前台已接收的页数。未交付的队列随线程一起释放。
    paused: Option<(u32, u32)>,
}

#[derive(Default)]
enum SearchResults {
    #[default]
    Idle,
    Matches {
        hits: Vec<SearchHit>,
        active: usize,
    },
    NotFound,
    Failed(String),
}

impl SearchState {
    fn progress(&self) -> Option<(u32, u32)> {
        self.paused.or_else(|| self.worker.as_ref()?.progress())
    }

    fn cancel_scan(&mut self) {
        if self.progress().is_some() {
            self.paused = None;
            if let Some(worker) = &mut self.worker {
                worker.cancel();
            }
            self.results = SearchResults::Idle;
        }
    }

    /// 候选文档尚未通过核验，不能把等待原生接口当作用户取消查询。
    /// 若安装成功，整个 SearchState 会被替换。否则旧搜索栏下一帧继续。
    pub(super) fn pause_for_readback(&mut self) {
        let wait = self.pause_for_switch();
        wait();
    }

    /// 立即断开旧队列，把可能阻塞的线程回收交给打开任务。
    pub(super) fn pause_for_switch(&mut self) -> impl FnOnce() + Send + 'static {
        self.paused = self.progress();
        let mut worker = self.worker.take();
        if let Some(worker) = &mut worker {
            worker.cancel();
        }
        move || drop(worker)
    }

    fn stop(&mut self) {
        self.cancel_scan();
        self.worker = None;
    }

    fn start(&mut self, session: &DocumentSession, needle: String) -> Result<()> {
        self.paused = None;
        self.results = SearchResults::Idle;
        self.launch(session, needle, 0)
    }

    fn launch(&mut self, session: &DocumentSession, needle: String, first_page: u32) -> Result<()> {
        if !session.capabilities().search {
            return Err(CoreError::unsupported("全文搜索"));
        }
        if self.worker.is_none() {
            let layer = session
                .opened()
                .text_layer()
                .ok_or_else(|| CoreError::unsupported("全文搜索"))?;
            self.worker = Some(Worker::new(layer.clone(), session.page_count())?);
        }
        self.worker.as_mut().unwrap().start(needle, first_page)
    }
}

impl PdfReaderApp {
    pub(super) fn visible_search_hits(&self) -> (&[SearchHit], Option<usize>) {
        match &self.search.results {
            SearchResults::Matches { hits, active } if self.search_open => (hits, Some(*active)),
            _ => (&[], None),
        }
    }

    /// 按页序二分定位，借用原有矩形，当前命中沿用全局序号。
    pub(super) fn page_search_hits(
        &self,
        page: PageIndex,
    ) -> impl Iterator<Item = (&SearchHit, HighlightKind)> {
        let (hits, active) = self.visible_search_hits();
        let start = hits.partition_point(|hit| hit.page < page);
        hits[start..]
            .iter()
            .take_while(move |hit| hit.page == page)
            .enumerate()
            .map(move |(offset, hit)| {
                let kind = if active == Some(start + offset) {
                    HighlightKind::ActiveSearchMatch
                } else {
                    HighlightKind::SearchMatch
                };
                (hit, kind)
            })
    }

    fn poll_search(&mut self, ctx: &egui::Context) {
        let Some(worker) = &mut self.search.worker else {
            return;
        };
        if worker.progress().is_none() {
            return;
        }
        let result = worker.poll();
        let running = worker.progress().is_some();
        if running {
            ctx.request_repaint_after(std::time::Duration::from_millis(12));
        }
        // 结果在面板绘制后到达，下一帧刷新计数并处理首个跳转。
        match result {
            Err(error) => {
                self.search.stop();
                self.search.results = SearchResults::Failed(error.to_string());
            }
            Ok(hits) if !hits.is_empty() => {
                if let SearchResults::Matches { hits: existing, .. } = &mut self.search.results {
                    existing.extend(hits);
                    if running {
                        return;
                    }
                } else {
                    self.search.results = SearchResults::Matches { hits, active: 0 };
                    if !self.dialog_owns_keyboard(ctx) && !self.interaction.capturing() {
                        self.goto_hit(0);
                    }
                }
            }
            Ok(_) if running => return,
            Ok(_) if matches!(self.search.results, SearchResults::Idle) => {
                self.search.results = SearchResults::NotFound
            }
            Ok(_) => {}
        }
        ctx.request_repaint();
    }

    /// 首个可见矩形居中。无可见包围盒的命中仍能跳到所在页。
    fn goto_hit(&mut self, index: usize) {
        let SearchResults::Matches { hits, active } = &mut self.search.results else {
            return;
        };
        let Some(hit) = hits.get(index) else {
            return;
        };
        *active = index;
        let page = hit.page;
        self.commands.push(ViewerCommand::GoToPage(page));
        if let Some(rect) = hit.rects.first() {
            self.commands.push(ViewerCommand::CenterOnPagePoint {
                page,
                point: rect.center(),
            });
        }
    }

    pub(super) fn draw_search_bar_in_center(
        &mut self,
        ui: &mut egui::Ui,
        session: &DocumentSession,
    ) {
        if !self.search_open {
            self.search.cancel_scan();
            return;
        }
        egui::Panel::bottom("search-bar").show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label("搜索：");
                let response = ui.add(
                    egui::TextEdit::singleline(&mut self.search_input)
                        .id(egui::Id::unique("document-search"))
                        .desired_width(180.0)
                        .hint_text("关键词"),
                );
                if self.focus_search {
                    response.request_focus();
                    self.focus_search = false;
                }
                if response.changed() {
                    self.search.cancel_scan();
                    self.search.results = SearchResults::Idle;
                }
                let submitted =
                    response.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("查找").clicked() || submitted) && !self.search_input.is_empty() {
                    if let Err(error) = self.search.start(session, self.search_input.clone()) {
                        self.search.stop();
                        self.search.results = SearchResults::Failed(error.to_string());
                    }
                }
                if self.search.progress().is_some() && ui.button("取消").clicked() {
                    self.search.cancel_scan();
                }
                let running = self.search.progress().is_some();
                match &self.search.results {
                    SearchResults::Idle => {}
                    SearchResults::NotFound => {
                        ui.label("未找到")
                            .on_hover_text("扫描件若没有文本层，无法搜索。");
                    }
                    SearchResults::Failed(error) => {
                        ui.colored_label(ui.visuals().error_fg_color, "搜索失败")
                            .on_hover_text(error);
                    }
                    SearchResults::Matches { hits, active } => {
                        let count = hits.len();
                        let previous = ui.button("上一个").clicked();
                        let next = ui.button("下一个").clicked();
                        let mut index = *active;
                        if previous || next {
                            // 只有一处命中时，也要允许从别处跳回它。
                            index = if previous {
                                (index + count - 1) % count
                            } else {
                                (index + 1) % count
                            };
                            self.goto_hit(index);
                        }
                        let suffix = if running { "+" } else { "" };
                        ui.label(format!("{} / {count}{suffix}", index + 1));
                    }
                }
                if let Some((scanned, total)) = self.search.progress() {
                    ui.label(format!("搜索中 {scanned}/{total} 页"));
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("关闭").clicked() {
                        self.search_open = false;
                        self.search.cancel_scan();
                    }
                });
            });
        });
        // 先处理改词、关闭、取消和新查询。只有原查询仍有效时才续搜，
        // 保留已接收的命中和活动序号，不重复跳至首个命中。
        if let Some((scanned, _)) = self.search.paused.take() {
            if let Err(error) = self
                .search
                .launch(session, self.search_input.clone(), scanned)
            {
                self.search.stop();
                self.search.results = SearchResults::Failed(error.to_string());
            }
        }
        self.poll_search(ui.ctx());
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod benchmark;
