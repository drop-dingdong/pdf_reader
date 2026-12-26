//! 一个会话复用一个线程。每次查询有独立的有界回传通道，取消时直接断开旧通道。
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, SyncSender, TryRecvError};
use std::thread::{self, JoinHandle};

type Page = Result<Vec<SearchHit>>;
const QUEUE_PAGES: usize = 32;

struct Job {
    first_page: u32,
    query: SearchQuery,
    pages: SyncSender<Page>,
    cancelled: Arc<AtomicBool>,
}

struct Scan {
    pages: Receiver<Page>,
    cancelled: Arc<AtomicBool>,
    scanned: u32,
}

impl Drop for Scan {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }
}

pub(super) struct Worker {
    thread: Option<(Sender<Job>, JoinHandle<()>)>,
    scan: Option<Scan>,
    total: u32,
}

impl Worker {
    pub(super) fn new(layer: Arc<dyn TextLayer>, total: u32) -> Result<Self> {
        let (sender, jobs) = mpsc::channel::<Job>();
        let handle = thread::Builder::new()
            .name("pdf-search".into())
            .spawn(move || {
                for job in jobs {
                    for index in job.first_page..total {
                        if job.cancelled.load(Ordering::Relaxed) {
                            break;
                        }
                        let result = layer.search_page(PageIndex::new(index), &job.query);
                        let failed = result.is_err();
                        if job.pages.send(result).is_err() || failed {
                            break;
                        }
                    }
                }
            })?;
        Ok(Self {
            thread: Some((sender, handle)),
            scan: None,
            total,
        })
    }

    pub(super) fn start(&mut self, needle: String, first_page: u32) -> Result<()> {
        debug_assert!(first_page < self.total);
        self.cancel();
        let (pages, receiver) = mpsc::sync_channel(QUEUE_PAGES);
        let cancelled = Arc::new(AtomicBool::new(false));
        let job = Job {
            first_page,
            query: SearchQuery::new(needle),
            pages,
            cancelled: cancelled.clone(),
        };
        let (sender, _) = self.thread.as_ref().expect("工作线程只在析构时移除");
        sender
            .send(job)
            .map_err(|_| CoreError::Backend("搜索线程已退出".into()))?;
        self.scan = Some(Scan {
            pages: receiver,
            cancelled,
            scanned: first_page,
        });
        Ok(())
    }

    pub(super) fn cancel(&mut self) {
        self.scan = None;
    }

    pub(super) fn progress(&self) -> Option<(u32, u32)> {
        self.scan.as_ref().map(|scan| (scan.scanned, self.total))
    }

    /// 每帧最多消费一队列，不等待后台。
    pub(super) fn poll(&mut self) -> Result<Vec<SearchHit>> {
        let mut batch = Vec::new();
        let Some(scan) = &mut self.scan else {
            return Ok(batch);
        };
        for _ in 0..QUEUE_PAGES {
            match scan.pages.try_recv() {
                Ok(Ok(hits)) => batch.extend(hits),
                Err(TryRecvError::Empty) => break,
                error => {
                    self.scan = None;
                    return Err(match error {
                        Ok(Err(err)) => err,
                        _ => CoreError::Backend("搜索线程意外退出".into()),
                    });
                }
            }
            scan.scanned += 1;
            if scan.scanned == self.total {
                self.scan = None;
                break;
            }
        }
        Ok(batch)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // 先释放接收端，让阻塞于满队列的发送退出。原生注释读回必须等线程归还 PDFium。
        self.cancel();
        if let Some((sender, handle)) = self.thread.take() {
            drop(sender);
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    // 第 33 页已经读出时，前 32 页还留在队列内。此时取消必须能唤醒发送端。
    struct Probe(mpsc::Sender<PageIndex>);

    impl TextLayer for Probe {
        fn page_text(&self, page: PageIndex) -> Result<Arc<PageText>> {
            self.0.send(page).unwrap();
            Ok(Arc::new(pdfcore::testkit::build_page_text(
                page,
                Size::new(300., 400.),
                &["old new".into()],
            )))
        }
    }

    #[test]
    fn replacement_and_shutdown_disconnect_a_full_queue() {
        let (tx, rx) = mpsc::channel();
        let count = QUEUE_PAGES as u32 + 10;
        let mut worker = Worker::new(Arc::new(Probe(tx)), count).unwrap();
        let wait_full = || {
            for i in 0..=QUEUE_PAGES {
                assert_eq!(
                    rx.recv_timeout(Duration::from_secs(5)).unwrap().get(),
                    i as u32
                );
            }
        };
        worker.start("old".into(), 0).unwrap();
        wait_full();
        worker.start("new".into(), 0).unwrap();
        let mut hits = Vec::new();
        let start = Instant::now();
        while worker.progress().is_some() {
            assert!(start.elapsed() < Duration::from_secs(5));
            hits.extend(worker.poll().unwrap());
            std::thread::yield_now();
        }
        assert_eq!(hits.len(), count as usize);
        for (i, hit) in hits.iter().enumerate() {
            assert_eq!(hit.page.get(), i as u32);
            assert_eq!(hit.range, TextRange::new(4, 7));
        }
        assert_eq!(rx.try_iter().count(), count as usize);
        worker.start("old".into(), 0).unwrap();
        wait_full();
        drop(worker);
        assert!(rx.try_recv().is_err());
    }
}
