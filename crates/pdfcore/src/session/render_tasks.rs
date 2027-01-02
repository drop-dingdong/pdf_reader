//! 会话提交的渲染任务。主视图、预览区域与开场底图可以共用一个渲染键。
use super::*;
use crate::ids::JobId;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Consumer {
    View,
    Region,
    Thumbnail,
}

struct Task {
    job: JobId,
    priority: RenderPriority,
    region: bool,
    thumbnail: bool,
    wanted: bool,
}

#[derive(Default)]
struct Failure {
    attempts: u8,
    requested: bool,
}

const MAX_ATTEMPTS: u8 = 2;

pub(super) struct RenderTasks {
    scheduler: Arc<dyn RenderScheduler>,
    active: HashMap<RenderKey, Task>,
    failures: HashMap<RenderKey, Failure>,
    pub(super) submitted: u64,
}

impl RenderTasks {
    pub(super) fn new(scheduler: Arc<dyn RenderScheduler>) -> Self {
        Self {
            scheduler,
            active: HashMap::new(),
            failures: HashMap::new(),
            submitted: 0,
        }
    }

    pub(super) fn pending(&self) -> usize {
        self.scheduler.outstanding()
    }

    pub(super) fn exhausted(&self, key: &RenderKey) -> bool {
        self.failures
            .get(key)
            .is_some_and(|f| f.attempts >= MAX_ATTEMPTS)
    }

    pub(super) fn contains(&self, key: &RenderKey) -> bool {
        self.active.contains_key(key)
    }

    pub(super) fn request(
        &mut self,
        cache: &dyn RenderCache,
        request: RenderRequest,
        consumer: Consumer,
    ) -> bool {
        let key = request.key();
        if let Some(task) = self.active.get_mut(&key) {
            task.region |= consumer == Consumer::Region;
            task.thumbnail |= consumer == Consumer::Thumbnail;
            // 滚出视口的旧主任务先取消。下一帧若仍在预取范围内，再按低优先级请求。
            if request.priority != RenderPriority::Prefetch
                || task.priority == RenderPriority::Prefetch
            {
                task.wanted = true;
            }
            if request.priority < task.priority {
                self.scheduler.promote(task.job, request.priority);
                task.priority = request.priority;
            }
            return false;
        }
        // 同一键失败时允许下一次需要它的帧重试一次，防止损坏页永久占用后台线程。
        if let Some(failure) = self.failures.get_mut(&key) {
            failure.requested = true;
            if failure.attempts >= MAX_ATTEMPTS {
                return false;
            }
        }
        if cache.get(&key).is_some() {
            return false;
        }
        let priority = request.priority;
        let job = self.scheduler.submit(request);
        if job == JobId(0) {
            return false;
        }
        self.submitted += 1;
        self.active.insert(
            key,
            Task {
                job,
                priority,
                region: consumer == Consumer::Region,
                thumbnail: consumer == Consumer::Thumbnail,
                wanted: true,
            },
        );
        true
    }

    pub(super) fn begin_preview_frame(&mut self) {
        for task in self.active.values_mut() {
            task.region = false;
        }
    }

    /// 每帧按实际需要的键标记主视图和预取任务。同页滚动时也能识别已经离屏的瓦片。
    pub(super) fn begin_view(&mut self, visible: &[PageIndex]) {
        let nearby = |page: PageIndex| {
            visible
                .iter()
                .any(|other| other.get().abs_diff(page.get()) <= PREFETCH_PAGE_RADIUS)
        };
        for (key, task) in &mut self.active {
            task.wanted = task.region || (task.thumbnail && nearby(key.page));
        }
    }

    pub(super) fn finish_view(&mut self) {
        self.cancel_where(|task| !task.wanted);
        // 关闭预览或移开视口后允许重新尝试。仍打开的异页预览也受重试上限保护。
        self.failures.retain(|key, failure| {
            std::mem::take(&mut failure.requested) || self.active.contains_key(key)
        });
    }

    pub(super) fn change_band(&mut self) {
        // 底图与预览使用自己的渲染比例，主视图切换波段不改变其像素。
        self.cancel_where(|task| !task.region && !task.thumbnail);
        self.failures.clear();
    }

    fn cancel_where(&mut self, stale: impl Fn(&Task) -> bool) {
        let mut jobs = Vec::new();
        self.active.retain(|_, task| {
            if stale(task) {
                jobs.push(task.job);
                false
            } else {
                true
            }
        });
        self.scheduler.cancel_jobs(&jobs);
    }

    pub(super) fn retry_page(&mut self, page: PageIndex) {
        self.failures.retain(|key, _| key.page != page);
    }

    pub(super) fn invalidate(&mut self) {
        self.scheduler.cancel_all();
        self.active.clear();
        self.failures.clear();
    }

    pub(super) fn stop(&mut self) -> impl FnOnce() + Send + 'static {
        self.invalidate();
        let scheduler = self.scheduler.clone();
        move || {
            scheduler.wait_idle();
            // 候选文档打开失败后旧会话还会继续使用。切换前的完成通知不能带到这时。
            scheduler.drain_completions(usize::MAX);
        }
    }

    pub(super) fn pump(&mut self, cache: &dyn RenderCache, events: &mut Vec<SessionEvent>) {
        const MAX_EVENTS_PER_FRAME: usize = 64;
        for completion in self.scheduler.drain_completions(MAX_EVENTS_PER_FRAME) {
            let key = completion.key;
            // 同一个键可能经历 取消 → 重新提交 → 旧结果返回。
            if self.active.get(&key).map(|task| task.job) != Some(completion.job) {
                continue;
            }
            self.active.remove(&key);
            match completion.event {
                RenderEvent::Rendered { image, .. } => {
                    self.failures.remove(&key);
                    cache.insert(key, image);
                    events.push(SessionEvent::PageRendered(key));
                }
                RenderEvent::Failed { error, .. } => {
                    let failure = self.failures.entry(key).or_default();
                    failure.attempts += 1;
                    if failure.attempts >= MAX_ATTEMPTS {
                        events.push(SessionEvent::PageRenderFailed {
                            page: key.page,
                            error,
                        });
                    }
                }
                RenderEvent::Cancelled { .. } => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::PixelFormat;
    use crate::render::PageRaster;
    use crate::testkit::{ImmediateScheduler, MemoryCache};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Raster(AtomicUsize);

    impl PageRaster for Raster {
        fn render(&self, _: &RenderRequest) -> Result<Arc<RasterImage>> {
            if self
                .0
                .try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1))
                .is_ok()
            {
                return Err(CoreError::Backend("模拟渲染失败".into()));
            }
            Ok(Arc::new(
                RasterImage::new(1, 1, PixelFormat::Rgba8, Arc::from([0; 4])).unwrap(),
            ))
        }
    }

    fn tasks(failures: usize) -> RenderTasks {
        RenderTasks::new(Arc::new(ImmediateScheduler::new(Arc::new(Raster(
            AtomicUsize::new(failures),
        )))))
    }

    fn tile(col: u32) -> RenderRequest {
        RenderRequest::tiled(
            PageIndex::FIRST,
            Scale::IDENTITY,
            Rotation::None,
            TileSpec::new(col, 0),
            RenderRegion {
                page_rect: Rect::new(col as f32, 0.0, 1.0, 1.0),
                pixel_size: (1, 1),
            },
        )
    }

    #[test]
    fn one_failed_tile_does_not_forget_other_tiles_outside_the_pump_batch() {
        let mut jobs = tasks(1);
        let cache = MemoryCache::new();
        let mut events = Vec::new();
        for col in 0..65 {
            assert!(jobs.request(&cache, tile(col), Consumer::View));
        }
        jobs.pump(&cache, &mut events);
        assert_eq!(events.len(), 63);
        assert_eq!(jobs.pending(), 1);
        for col in 0..65 {
            assert_eq!(jobs.request(&cache, tile(col), Consumer::View), col == 0);
        }
        jobs.pump(&cache, &mut events);
        assert_eq!(jobs.submitted, 66);
        assert_eq!(cache.len(), 65);
        assert_eq!(jobs.pending(), 0);
        assert!(events
            .iter()
            .all(|e| matches!(e, SessionEvent::PageRendered(_))));
    }

    #[test]
    fn stopped_session_can_resume_after_document_switch_fails() {
        let mut jobs = tasks(0);
        let cache = MemoryCache::new();
        for col in 0..65 {
            jobs.request(&cache, tile(col), Consumer::View);
        }
        let wait = jobs.stop();
        std::thread::spawn(wait).join().unwrap();
        assert_eq!(jobs.pending(), 0);
        assert!(jobs.request(&cache, tile(0), Consumer::View));
        let mut events = Vec::new();
        jobs.pump(&cache, &mut events);
        assert_eq!(events.len(), 1);
        assert!(cache.get(&tile(0).key()).is_some());
        assert_eq!(jobs.pending(), 0);
    }

    #[test]
    fn late_cancellation_cannot_retire_a_replacement_with_the_same_key() {
        let mut jobs = tasks(0);
        let cache = MemoryCache::new();
        let mut events = Vec::new();
        for col in 0..64 {
            jobs.request(&cache, tile(col), Consumer::View);
        }
        jobs.invalidate();
        assert!(jobs.request(&cache, tile(0), Consumer::View));
        jobs.pump(&cache, &mut events);
        assert!(events.is_empty());
        assert!(jobs.contains(&tile(0).key()));
        jobs.pump(&cache, &mut events);
        assert_eq!(cache.len(), 1);
        assert_eq!(events.len(), 1);
        assert!(!jobs.contains(&tile(0).key()));
    }

    #[test]
    fn preview_shares_visible_tile_and_cancels_only_after_last_consumer_leaves() {
        for preview_first in [true, false] {
            let mut jobs = tasks(0);
            let cache = MemoryCache::new();
            let preview = tile(0).with_priority(RenderPriority::Preview);
            if preview_first {
                jobs.request(&cache, preview.clone(), Consumer::Region);
            }
            jobs.request(&cache, tile(0), Consumer::View);
            jobs.request(&cache, tile(1), Consumer::View);
            jobs.request(&cache, preview.clone(), Consumer::Region);
            assert_eq!(jobs.submitted, 2);
            assert_eq!(
                jobs.active[&preview.key()].priority,
                RenderPriority::Visible
            );
            jobs.begin_view(&[PageIndex::FIRST]);
            jobs.finish_view();
            assert!(jobs.contains(&preview.key()));
            assert!(!jobs.contains(&tile(1).key()));
            jobs.change_band();
            assert!(jobs.contains(&preview.key()));
            jobs.begin_preview_frame();
            jobs.begin_view(&[]);
            jobs.finish_view();
            assert!(!jobs.contains(&preview.key()));
            jobs.pump(&cache, &mut Vec::new());
            assert!(cache.is_empty());
        }
    }

    #[test]
    fn persistent_preview_failure_stops_retrying_and_can_recover() {
        let mut jobs = tasks(2);
        let cache = MemoryCache::new();
        let mut events = Vec::new();
        let preview = tile(0).with_priority(RenderPriority::Preview);
        for frame in 0..100 {
            jobs.pump(&cache, &mut events);
            assert_eq!(jobs.exhausted(&preview.key()), frame >= 2);
            assert!(!jobs.exhausted(&tile(1).key()));
            jobs.begin_preview_frame();
            jobs.request(&cache, preview.clone(), Consumer::Region);
            jobs.begin_view(&[PageIndex::new(30)]);
            jobs.finish_view();
        }
        assert_eq!(jobs.submitted, 2);
        assert_eq!(jobs.pending(), 0);
        assert!(matches!(
            events.as_slice(),
            [SessionEvent::PageRenderFailed { .. }]
        ));
        jobs.begin_preview_frame();
        jobs.begin_view(&[]);
        jobs.finish_view();
        assert!(!jobs.exhausted(&preview.key()));
        assert!(jobs.request(&cache, preview, Consumer::Region));
        jobs.pump(&cache, &mut events);
        assert!(cache.get(&tile(0).key()).is_some());
    }
}
