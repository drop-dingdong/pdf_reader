//! 后台线程 + 优先级队列的渲染调度器 —— [`RenderScheduler`] 的默认实现。
//!
//! ## 结构
//! ```text
//!   UI 线程                        工作线程（数量 = concurrency）
//!   submit ──▶ [优先级队列] ──▶ 取出 ──▶ 检查取消令牌 ──▶ PageRaster::render
//!   drain_completions ◀── [事件队列] ◀──────────── 结果 ─────────────┘
//! ```
//!
//! 取消排队任务时立即释放键并发布取消通知。PDFium 已进入后端的调用
//! 可以自然完成，迟到结果由会话核对任务号。队列、结果和空闲状态共用同一把锁，
//! 后端调用始终在锁外执行。
//! ## 并发上限
//! 工作线程数由构造参数决定，调用方应传入 [`Capabilities::max_concurrency`]
//! （PDFium 为 1，即单线程串行）。

use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;

use crate::document::Capabilities;
use crate::ids::{JobId, PageIndex};
use crate::render::{
    CancelToken, PageRaster, RenderCompletion, RenderKey, RenderPriority, RenderRequest,
    RenderScheduler,
};

/// 后台线程 + 优先级队列的调度器。
pub struct WorkerScheduler {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

struct Shared {
    raster: Arc<dyn PageRaster>,
    state: Mutex<State>,
    wake: Condvar,
    idle: Condvar,
}

#[derive(Default)]
struct State {
    queue: BinaryHeap<QueuedJob>,
    /// 取消后原键立即可重新提交，旧任务结束时必须核对任务号。
    active: HashMap<RenderKey, JobId>,
    running: HashMap<JobId, (RenderKey, CancelToken)>,
    events: VecDeque<RenderCompletion>,
    shutting_down: bool,
    next_job: u64,
}

impl State {
    fn pending(&self) -> usize {
        self.queue.len() + self.running.len()
    }

    fn cancel_matching(&mut self, matches: impl Fn(JobId, RenderKey) -> bool) {
        self.queue.retain(|entry| {
            let key = entry.request.key();
            if !matches(entry.job, key) {
                return true;
            }
            entry.request.cancel.cancel();
            self.active.remove(&key);
            self.events
                .push_back(RenderCompletion::cancelled(entry.job, key));
            false
        });
        for (&job, (key, token)) in &self.running {
            if matches(job, *key) {
                token.cancel();
                if self.active.get(key) == Some(&job) {
                    self.active.remove(key);
                }
            }
        }
    }

    fn promote(&mut self, job: JobId, priority: RenderPriority) {
        if self.running.contains_key(&job) {
            return;
        }
        let mut queued = std::mem::take(&mut self.queue).into_vec();
        if let Some(entry) = queued.iter_mut().find(|entry| entry.job == job) {
            entry.request.priority = entry.request.priority.min(priority);
        }
        self.queue = BinaryHeap::from(queued);
    }
}

/// 队列中的任务。排序规则：**优先级小的先出**，同优先级按提交顺序 FIFO。
struct QueuedJob {
    job: JobId,
    request: RenderRequest,
}

impl PartialEq for QueuedJob {
    fn eq(&self, other: &Self) -> bool {
        self.request.priority == other.request.priority && self.job == other.job
    }
}
impl Eq for QueuedJob {}
impl PartialOrd for QueuedJob {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for QueuedJob {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // BinaryHeap 是最大堆，因此把优先级反过来比较
        other
            .request
            .priority
            .cmp(&self.request.priority)
            .then_with(|| other.job.cmp(&self.job))
    }
}

impl WorkerScheduler {
    /// 以指定的工作线程数构造。
    pub fn new(raster: Arc<dyn PageRaster>, concurrency: usize) -> Self {
        let concurrency = concurrency.max(1);
        let shared = Arc::new(Shared {
            raster,
            state: Mutex::new(State::default()),
            wake: Condvar::new(),
            idle: Condvar::new(),
        });

        // 即使后续线程创建失败，已启动的线程也随 scheduler 一起关闭。
        let mut scheduler = Self {
            shared,
            workers: Vec::with_capacity(concurrency),
        };
        for index in 0..concurrency {
            let shared = scheduler.shared.clone();
            scheduler.workers.push(
                std::thread::Builder::new()
                    .name(format!("pdfcore-render-{index}"))
                    .spawn(move || worker_loop(shared))
                    .expect("创建渲染线程"),
            );
        }
        scheduler
    }

    /// 按后端声明的并发上限构造（**推荐用法**）。
    pub fn with_capabilities(raster: Arc<dyn PageRaster>, capabilities: Capabilities) -> Self {
        Self::new(raster, capabilities.max_concurrency as usize)
    }

    /// 当前事件队列长度（`drain_events` 尚未取走的条数）。
    pub fn queued_events(&self) -> usize {
        self.shared.state.lock().unwrap().events.len()
    }

    fn cancel_matching(&self, matches: impl Fn(JobId, RenderKey) -> bool) {
        let mut state = self.shared.state.lock().unwrap();
        state.cancel_matching(matches);
        if state.pending() == 0 {
            self.shared.idle.notify_all();
        }
    }
}

impl Drop for WorkerScheduler {
    fn drop(&mut self) {
        {
            // 与 wait 的条件检查持同一把锁，避免在检查和入睡之间丢失关闭通知。
            let mut state = self.shared.state.lock().unwrap();
            state.shutting_down = true;
            for entry in &state.queue {
                entry.request.cancel.cancel();
            }
            for (_, token) in state.running.values() {
                token.cancel();
            }
        }
        self.shared.wake.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        let entry = {
            let state = shared.state.lock().unwrap();
            let mut state = shared
                .wake
                .wait_while(state, |s| s.queue.is_empty() && !s.shutting_down)
                .unwrap();
            if state.shutting_down {
                return;
            }
            let entry = state.queue.pop().expect("已有待执行的渲染任务");
            state.running.insert(
                entry.job,
                (entry.request.key(), entry.request.cancel.clone()),
            );
            entry
        };
        let completion =
            RenderCompletion::render(entry.job, &entry.request, shared.raster.as_ref());
        let mut state = shared.state.lock().unwrap();
        state.running.remove(&entry.job);
        if state.active.get(&completion.key) == Some(&entry.job) {
            state.active.remove(&completion.key);
        }
        // 在发布前与取消操作同步。后端即使无法中断，也不保留已取消的位图。
        if entry.request.cancel.is_cancelled() {
            state
                .events
                .push_back(RenderCompletion::cancelled(entry.job, completion.key));
        } else {
            state.events.push_back(completion);
        }
        if state.pending() == 0 {
            shared.idle.notify_all();
        }
    }
}

impl RenderScheduler for WorkerScheduler {
    fn submit(&self, request: RenderRequest) -> JobId {
        let key = request.key();
        let mut state = self.shared.state.lock().unwrap();
        if state.active.contains_key(&key) {
            return JobId(0);
        }
        state.next_job += 1;
        let job = JobId(state.next_job);
        state.active.insert(key, job);
        state.queue.push(QueuedJob { job, request });
        drop(state);
        self.shared.wake.notify_one();
        job
    }

    fn cancel(&self, job: JobId) {
        self.cancel_matching(|id, _| id == job);
    }

    fn cancel_jobs(&self, jobs: &[JobId]) {
        if !jobs.is_empty() {
            let ids: HashSet<_> = jobs.iter().copied().collect();
            self.cancel_matching(|id, _| ids.contains(&id));
        }
    }

    fn promote(&self, job: JobId, priority: RenderPriority) {
        self.shared.state.lock().unwrap().promote(job, priority);
    }

    fn cancel_page(&self, page: PageIndex) {
        self.cancel_matching(|_, key| key.page == page);
    }

    fn cancel_all(&self) {
        self.cancel_matching(|_, _| true);
    }

    fn wait_idle(&self) {
        let state = self.shared.state.lock().unwrap();
        let _idle = self
            .shared
            .idle
            .wait_while(state, |s| s.pending() != 0)
            .unwrap();
    }

    fn drain_completions(&self, max: usize) -> Vec<RenderCompletion> {
        let mut state = self.shared.state.lock().unwrap();
        let take = max.min(state.events.len());
        state.events.drain(..take).collect()
    }

    fn pending(&self) -> usize {
        self.shared.state.lock().unwrap().pending()
    }

    fn outstanding(&self) -> usize {
        let state = self.shared.state.lock().unwrap();
        state.pending() + state.events.len()
    }
}

impl std::fmt::Debug for WorkerScheduler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.shared.state.lock().unwrap();
        f.debug_struct("WorkerScheduler")
            .field("workers", &self.workers.len())
            .field("queued", &state.queue.len())
            .field("in_flight", &state.running.len())
            .field("events", &state.events.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::Result;
    use crate::geometry::Rotation;
    use crate::image::{PixelFormat, RasterImage};
    use crate::render::{RenderEvent, Scale};
    use std::sync::Mutex as StdMutex;
    use std::time::{Duration, Instant};

    /// 可以把渲染"卡住"的闸门，用于构造确定性的并发场景。
    #[derive(Default)]
    struct Gate {
        open: StdMutex<bool>,
        condvar: Condvar,
    }

    impl Gate {
        fn closed() -> Self {
            Self {
                open: StdMutex::new(false),
                condvar: Condvar::new(),
            }
        }
        fn wait(&self) {
            let mut open = self.open.lock().unwrap();
            while !*open {
                open = self.condvar.wait(open).unwrap();
            }
        }
        fn open(&self) {
            *self.open.lock().unwrap() = true;
            self.condvar.notify_all();
        }
    }

    /// 受控光栅器：记录开始/完成顺序，可阻塞在闸门上，可指定某些页失败。
    struct TestRaster {
        gate: Arc<Gate>,
        started: StdMutex<Vec<PageIndex>>,
        finished: StdMutex<Vec<PageIndex>>,
        failing: StdMutex<Vec<PageIndex>>,
        bytes: usize,
    }

    impl TestRaster {
        fn new(gate: Arc<Gate>) -> Self {
            Self {
                gate,
                started: StdMutex::new(Vec::new()),
                finished: StdMutex::new(Vec::new()),
                failing: StdMutex::new(Vec::new()),
                bytes: 16,
            }
        }
        fn started_count(&self) -> usize {
            self.started.lock().unwrap().len()
        }
        fn finished(&self) -> Vec<PageIndex> {
            self.finished.lock().unwrap().clone()
        }
    }

    impl PageRaster for TestRaster {
        fn render(&self, request: &RenderRequest) -> Result<Arc<RasterImage>> {
            if request.cancel.is_cancelled() {
                return Err(crate::error::CoreError::Cancelled);
            }
            self.started.lock().unwrap().push(request.page);
            self.gate.wait();
            if self.failing.lock().unwrap().contains(&request.page) {
                return Err(crate::error::CoreError::Backend("测试用失败".to_string()));
            }
            self.finished.lock().unwrap().push(request.page);
            let data: Arc<[u8]> = Arc::from(vec![0u8; self.bytes].into_boxed_slice());
            Ok(Arc::new(
                RasterImage::new(4, 1, PixelFormat::Rgba8, data).expect("测试位图"),
            ))
        }
    }

    fn request(page: u32, priority: RenderPriority) -> RenderRequest {
        RenderRequest::new(PageIndex::new(page), Scale::IDENTITY, Rotation::None)
            .with_priority(priority)
    }

    /// 轮询等待条件成立（避免依赖固定 sleep）。
    fn wait_until(label: &str, timeout: Duration, mut condition: impl FnMut() -> bool) {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if condition() {
                return;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        panic!("超时：{label}");
    }

    fn drain_all(scheduler: &WorkerScheduler) -> Vec<RenderEvent> {
        scheduler.wait_idle();
        scheduler.drain_events(usize::MAX)
    }

    #[test]
    fn renders_in_background_and_reports_event() {
        let gate = Arc::new(Gate::default());
        gate.open();
        let raster = Arc::new(TestRaster::new(gate));
        let scheduler = WorkerScheduler::new(raster, 1);

        let job = scheduler.submit(request(3, RenderPriority::Visible));
        assert_ne!(job, JobId(0));

        wait_until("任务完成", Duration::from_secs(2), || {
            scheduler.pending() == 0
        });
        let events = scheduler.drain_events(8);
        assert_eq!(events.len(), 1);
        match &events[0] {
            RenderEvent::Rendered { key, image } => {
                assert_eq!(key.page, PageIndex::new(3));
                assert_eq!(image.byte_len(), 16);
            }
            other => panic!("期望 Rendered，实际 {other:?}"),
        }
    }

    #[test]
    fn deduplicates_identical_keys() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);

        let first = scheduler.submit(request(1, RenderPriority::Visible));
        wait_until("第一个任务已开始", Duration::from_secs(2), || {
            raster.started_count() == 1
        });
        // 同一页同一缩放同一旋转 → 应被去重，不入队
        let second = scheduler.submit(request(1, RenderPriority::Interactive));
        assert_eq!(second, JobId(0), "重复提交应返回可忽略的任务号");
        assert_eq!(scheduler.pending(), 1, "去重后队列里仍只有一个任务");

        gate.open();
        let events = drain_all(&scheduler);
        assert_eq!(raster.started_count(), 1, "同一键只渲染一次");
        assert_eq!(events.len(), 1);
        assert_ne!(first, second);
    }

    #[test]
    fn honours_priority_order() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);

        // 先占住唯一的工作线程
        scheduler.submit(request(9, RenderPriority::Visible));
        wait_until("占位任务已开始", Duration::from_secs(2), || {
            raster.started_count() == 1
        });

        // 依次提交：低优先级先提交，高优先级后提交
        scheduler.submit(request(3, RenderPriority::Background));
        scheduler.submit(request(2, RenderPriority::Prefetch));
        scheduler.submit(request(1, RenderPriority::Interactive));

        gate.open();
        drain_all(&scheduler);

        assert_eq!(
            raster.finished(),
            vec![
                PageIndex::new(9),
                PageIndex::new(1),
                PageIndex::new(2),
                PageIndex::new(3)
            ],
            "同优先级 FIFO，跨优先级按 rank 升序"
        );
    }

    #[test]
    fn promotion_preserves_job_id_and_idle_publishes_all_completions() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);
        scheduler.submit(request(9, RenderPriority::Visible));
        wait_until("占位任务已开始", Duration::from_secs(2), || {
            raster.started_count() == 1
        });

        scheduler.submit(request(4, RenderPriority::Prefetch));
        scheduler.submit(request(3, RenderPriority::Preview));
        scheduler.submit(request(2, RenderPriority::Visible));
        let promoted = scheduler.submit(request(1, RenderPriority::Prefetch));
        scheduler.promote(promoted, RenderPriority::Interactive);
        gate.open();
        scheduler.wait_idle();

        assert_eq!(raster.finished(), [9, 1, 2, 3, 4].map(PageIndex::new));
        assert_eq!(scheduler.pending(), 0);
        assert_eq!(scheduler.outstanding(), 5);
        assert_eq!(scheduler.drain_completions(2)[1].job, promoted);
        assert_eq!(scheduler.outstanding(), 3);
        assert_eq!(scheduler.drain_events(8).len(), 3);
        assert_eq!(scheduler.outstanding(), 0);
    }

    #[test]
    fn running_cancel_allows_an_immediate_replacement_with_its_own_id() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);
        let first = request(1, RenderPriority::Visible);
        let token = first.cancel.clone();
        let original = scheduler.submit(first);
        wait_until("旧任务已进入后端", Duration::from_secs(2), || {
            raster.started_count() == 1
        });
        scheduler.cancel_page(PageIndex::new(1));
        let replacement = scheduler.submit(request(1, RenderPriority::Visible));
        gate.open();
        scheduler.wait_idle();

        assert!(token.is_cancelled());
        assert_ne!(replacement, JobId(0));
        assert_ne!(original, replacement);
        let results = scheduler.drain_completions(8);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].job, original);
        assert!(matches!(results[0].event, RenderEvent::Cancelled { .. }));
        assert_eq!(results[1].job, replacement);
        assert_eq!(results[0].key, results[1].key);
        assert!(matches!(results[1].event, RenderEvent::Rendered { .. }));
    }

    #[cfg(panic = "unwind")]
    #[test]
    fn raster_panic_reports_a_failure_and_worker_continues() {
        struct BrokenPage;
        impl PageRaster for BrokenPage {
            fn render(&self, req: &RenderRequest) -> Result<Arc<RasterImage>> {
                assert_ne!(req.page, PageIndex::FIRST, "模拟单页渲染异常");
                Err(crate::error::CoreError::Cancelled)
            }
        }
        let scheduler = WorkerScheduler::new(Arc::new(BrokenPage), 1);
        let first = scheduler.submit(request(0, RenderPriority::Visible));
        let next = scheduler.submit(request(1, RenderPriority::Visible));
        wait_until(
            "工作线程继续处理下一页",
            Duration::from_secs(2),
            || scheduler.queued_events() == 2,
        );
        let results = scheduler.drain_completions(2);
        assert_eq!(results[0].job, first);
        assert!(matches!(
            results[0].event,
            RenderEvent::Failed {
                error: crate::error::CoreError::Internal(_),
                ..
            }
        ));
        assert_eq!(results[1].job, next);
        assert!(matches!(results[1].event, RenderEvent::Cancelled { .. }));
    }

    #[test]
    fn cancelling_a_queued_job_emits_cancelled_without_rendering() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);

        scheduler.submit(request(9, RenderPriority::Visible)); // 占位
        wait_until("占位任务已开始", Duration::from_secs(2), || {
            raster.started_count() == 1
        });
        let doomed = scheduler.submit(request(5, RenderPriority::Visible));

        scheduler.cancel(doomed);
        gate.open();
        let events = drain_all(&scheduler);

        assert!(
            !raster.finished().contains(&PageIndex::new(5)),
            "被取消的任务不应进入渲染"
        );
        let cancelled = events.iter().find_map(|event| match event {
            RenderEvent::Cancelled { page } if page.get() == 5 => Some(()),
            _ => None,
        });
        assert!(
            cancelled.is_some(),
            "必须补发 Cancelled 事件（否则调用方在飞集合泄漏）：{events:?}"
        );
    }

    #[test]
    fn cancelling_a_page_clears_all_its_scales_and_tiles() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);

        scheduler.submit(request(9, RenderPriority::Visible)); // 占位
        wait_until("占位任务已开始", Duration::from_secs(2), || {
            raster.started_count() == 1
        });

        scheduler.submit(request(4, RenderPriority::Visible));
        scheduler.submit(request(5, RenderPriority::Visible));
        scheduler.cancel_page(PageIndex::new(4));
        gate.open();
        drain_all(&scheduler);

        let finished = raster.finished();
        assert!(
            !finished.contains(&PageIndex::new(4)),
            "页 4 的任务应全部取消"
        );
        assert!(finished.contains(&PageIndex::new(5)), "页 5 不受影响");
    }

    #[test]
    fn respects_concurrency_limit() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));

        // 并发 2：两个任务应同时在渲染中
        let scheduler = WorkerScheduler::new(raster.clone(), 2);
        scheduler.submit(request(1, RenderPriority::Visible));
        scheduler.submit(request(2, RenderPriority::Visible));
        wait_until(
            "两个任务应并发开始",
            Duration::from_secs(2),
            || raster.started_count() == 2,
        );
        assert_eq!(scheduler.pending(), 2);
        gate.open();
        drain_all(&scheduler);
        assert_eq!(raster.finished().len(), 2);
    }

    #[test]
    fn capabilities_decide_the_worker_count() {
        // PDFium 声明 max_concurrency = 1：即便提交多个任务，同一时刻也只有一个在渲染
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::with_capabilities(
            raster.clone(),
            crate::document::Capabilities::full(),
        );

        for page in 0..4 {
            scheduler.submit(request(page, RenderPriority::Visible));
        }
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(raster.started_count(), 1, "并发上限为 1 时不得并行渲染");

        gate.open();
        drain_all(&scheduler);
        assert_eq!(raster.finished().len(), 4);
    }

    #[test]
    fn failed_render_is_reported_as_event() {
        let gate = Arc::new(Gate::default());
        gate.open();
        let raster = Arc::new(TestRaster::new(gate));
        raster.failing.lock().unwrap().push(PageIndex::new(6));
        let scheduler = WorkerScheduler::new(raster, 1);

        scheduler.submit(request(6, RenderPriority::Visible));
        let events = drain_all(&scheduler);
        assert_eq!(events.len(), 1);
        match &events[0] {
            RenderEvent::Failed { page, error } => {
                assert_eq!(*page, PageIndex::new(6));
                assert!(matches!(error, crate::error::CoreError::Backend(_)));
            }
            other => panic!("期望 Failed，实际 {other:?}"),
        }
    }

    #[test]
    fn drop_shuts_down_workers_without_hanging() {
        let gate = Arc::new(Gate::default());
        gate.open();
        let raster = Arc::new(TestRaster::new(gate));
        let scheduler = WorkerScheduler::new(raster.clone(), 2);
        scheduler.submit(request(1, RenderPriority::Visible));
        wait_until("任务完成", Duration::from_secs(2), || {
            scheduler.pending() == 0
        });

        let start = Instant::now();
        drop(scheduler);
        assert!(
            start.elapsed() < Duration::from_secs(2),
            "Drop 应join 工作线程而不是挂住"
        );
    }

    #[test]
    fn cancel_all_stops_pending_work() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);

        scheduler.submit(request(9, RenderPriority::Visible)); // 占位（已进入渲染，无法中断）
        wait_until("占位任务已开始", Duration::from_secs(2), || {
            raster.started_count() == 1
        });
        for page in 0..3 {
            scheduler.submit(request(page, RenderPriority::Visible));
        }

        scheduler.cancel_all();
        gate.open();
        scheduler.wait_idle();
        assert_eq!(scheduler.pending(), 0);
        drain_all(&scheduler);

        // 占位任务已在渲染中（PDFium 无法中断），它仍会完成；
        // 但排队中的 3 个任务必须一个都不渲染。
        let finished = raster.finished();
        for page in 0..3 {
            assert!(
                !finished.contains(&PageIndex::new(page)),
                "排队中的任务被取消后不应渲染，实际完成：{finished:?}"
            );
        }
    }

    #[test]
    fn cancelled_queued_key_can_be_replaced_before_worker_wakes() {
        let gate = Arc::new(Gate::closed());
        let raster = Arc::new(TestRaster::new(gate.clone()));
        let scheduler = WorkerScheduler::new(raster.clone(), 1);
        scheduler.submit(request(9, RenderPriority::Visible));
        wait_until("占位任务", Duration::from_secs(2), || {
            raster.started_count() == 1
        });
        let old = scheduler.submit(request(1, RenderPriority::Prefetch));
        scheduler.cancel(old);
        let pending = scheduler.pending();
        let new = scheduler.submit(request(1, RenderPriority::Interactive));
        gate.open();
        scheduler.wait_idle();
        assert_eq!(pending, 1, "取消的任务不应继续占队列");
        assert_ne!(new, JobId(0));
        assert_eq!(raster.finished(), [PageIndex::new(9), PageIndex::new(1)]);
        assert_eq!(scheduler.queued_events(), 3);
    }
}
