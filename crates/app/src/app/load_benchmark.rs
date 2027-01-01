//! 手动计时。每次测试进程只测一份样本，测试数据和改写结果只落在临时目录。
use super::*;
use crate::app::replay::samples::Sample;
use crate::app::test_support::{reader, Scratch};
use std::cell::RefCell;
use std::time::Instant;

#[derive(Clone, Copy)]
struct Stamp {
    wall: Instant,
    #[cfg(target_os = "linux")]
    thread_ns: u64,
    #[cfg(target_os = "linux")]
    children_us: u64,
}

impl Stamp {
    fn now() -> Self {
        #[cfg(target_os = "linux")]
        {
            // SAFETY: 两个系统调用都写入对应的本地结构，成功返回后才读取。
            let (thread, children) = unsafe {
                let mut thread = std::mem::MaybeUninit::uninit();
                let mut children = std::mem::MaybeUninit::uninit();
                assert_eq!(
                    libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, thread.as_mut_ptr()),
                    0
                );
                assert_eq!(
                    libc::getrusage(libc::RUSAGE_CHILDREN, children.as_mut_ptr()),
                    0
                );
                (thread.assume_init(), children.assume_init())
            };
            let micros = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
            Self {
                wall: Instant::now(),
                thread_ns: thread.tv_sec as u64 * 1_000_000_000 + thread.tv_nsec as u64,
                children_us: micros(children.ru_utime) + micros(children.ru_stime),
            }
        }
        #[cfg(not(target_os = "linux"))]
        Self {
            wall: Instant::now(),
        }
    }

    fn append(self, line: &mut String, name: &str, start: Self) {
        use std::fmt::Write;
        let wall = (self.wall - start.wall).as_micros();
        write!(line, " {name}={wall}").unwrap();
        #[cfg(target_os = "linux")]
        {
            let cpu = (self.thread_ns - start.thread_ns) / 1000;
            let offcpu = wall.saturating_sub(u128::from(cpu));
            write!(line, " {name}_cpu={cpu} {name}_offcpu={offcpu}").unwrap();
            if name == "writer" {
                // 每个独立测试进程只有这一次同步写回，父线程的等待包含子进程工作。
                let child = self.children_us - start.children_us;
                assert!(child > 0);
                write!(line, " writer_child_cpu={child}").unwrap();
            }
        }
    }
}

thread_local! {
    static TRACE: RefCell<Option<Vec<(&'static str, Stamp)>>> = const { RefCell::new(None) };
}

/// 仅记录同步调用线程上的阶段终点，结束计时后再打印。普通测试不采集。
pub(crate) fn mark(stage: &'static str) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(trace) = trace {
            trace.push((stage, Stamp::now()));
        }
    });
}

fn measure(case: &str, action: &str, operation: impl FnOnce()) {
    TRACE.set(Some(Vec::with_capacity(24)));
    let start = Stamp::now();
    operation();
    let end = Stamp::now();
    let trace = TRACE.take().unwrap();
    let mut previous = start;
    let mut line = format!("LOAD case={case} action={action}");
    end.append(&mut line, "total", start);
    for &(name, end) in &trace {
        end.append(&mut line, name, previous);
        previous = end;
    }
    assert_eq!(trace.last().unwrap().0, "install");
    if action == "save" {
        let reopen = trace.iter().find(|t| t.0 == "before_reopen").unwrap().1;
        previous.append(&mut line, "reopen", reopen);
        assert!(trace.iter().any(|t| t.0 == "writer"));
        assert!(trace.iter().any(|t| t.0 == "smoke"));
    }
    println!("{line}");
}

#[test]
#[ignore = "手动测量文档打开、切换和真实保存，需 PDF_READER_WRITEBACK_EXE"]
fn document_loading() {
    let _guard = crate::pdfium_test_lock();
    assert!(std::env::var_os("PDF_READER_WRITEBACK_EXE").is_some());
    let case = std::env::var("LOAD_CASE").unwrap_or_else(|_| "text500".into());
    let (bytes, pages, annotations) = match case.as_str() {
        "small" => (Sample::A4.pdf_bytes(), 3, 0),
        "lines120" => (Sample::Many.pdf_bytes(), 120, 0),
        "notes100" => (Sample::BatchNotes.pdf_bytes(), 100, 100),
        "text500" => (Sample::SearchLong.pdf_bytes(), 500, 0),
        "large500" => (backend_pdfium::fixtures::large_search_pdf(), 500, 0),
        "links2000" => (backend_pdfium::fixtures::linked_pages_pdf(2000), 2000, 0),
        "lines2000" => (
            backend_pdfium::fixtures::many_page_pdf(2000, 595.28, 841.89),
            2000,
            0,
        ),
        _ => panic!("未知样本 {case}"),
    };
    let dir = Scratch::new();
    let target = dir.0.join("target.pdf");
    std::fs::write(&target, &bytes).unwrap();
    println!(
        "SAMPLE case={case} pages={pages} bytes={} annotations={annotations}",
        bytes.len()
    );
    drop(bytes);

    let mut app = reader();
    let check = |app: &PdfReaderApp, expected| {
        assert!(app.error.is_none(), "{:?}", app.error);
        assert_eq!(app.document_path.as_ref(), Some(&target));
        assert_eq!(app.session.as_ref().unwrap().page_count(), pages);
        if case == "links2000" {
            let links = &app.navigation.as_ref().unwrap().links_by_page;
            assert_eq!(links.len(), pages as usize);
            for (i, row) in links.iter().enumerate() {
                assert_eq!(row.len(), 1);
                assert_eq!(
                    row[0].rect,
                    Rect::new(
                        75. - (i % 5) as f32 * 10.,
                        490. - (i % 3) as f32 * 15.,
                        225.,
                        35.
                    )
                );
                assert_eq!(
                    row[0].destination,
                    Destination::Page {
                        page: PageIndex::new((i as u32 + 1) % pages),
                        offset: None
                    }
                );
            }
        }
        assert_eq!(app.annotations.len(), expected);
        assert!(app.annotation_pdf.index_error.is_none());
        assert!(!app.is_dirty());
    };
    // 不在首次打开前预加载 PDFium。
    measure(&case, "first", || app.open(&target, None));
    check(&app, annotations);
    let old = Sample::SearchLong.write(&dir.0).unwrap();
    for action in ["idle", "search", "render", "both"] {
        if action != "idle" && case != "text500" {
            continue;
        }
        app.open(&old, None);
        assert_eq!(app.document_path.as_ref(), Some(&old));
        if matches!(action, "search" | "both") {
            app.start_search_for_test("fox");
        }
        if matches!(action, "render" | "both") {
            let session = app.session.as_mut().unwrap();
            let tiles = session.request_region(
                PageIndex::FIRST,
                Rect::new(0., 0., 595., 842.),
                Scale::from_zoom(4.0),
            );
            assert!(tiles > 1 && session.pending_renders() > 0);
            println!("TASK action={action} tiles={tiles}");
        }
        let token = app.document_load_token;
        measure(&case, action, || app.open(&target, None));
        assert_ne!(app.document_load_token, token);
        check(&app, annotations);
    }
    app.backup_before_inplace = false;
    app.seed_ink_strokes(PageIndex::FIRST, 1, 2.0);
    assert!(app.changes().pdf);
    let token = app.document_load_token;
    measure(&case, "save", || app.save_in_place_now().unwrap());
    assert_ne!(app.document_load_token, token);
    check(&app, annotations + 1);
}

#[cfg(target_os = "linux")]
#[test]
fn loading_cpu_counters_are_interval_deltas() {
    let start = Stamp {
        wall: Instant::now(),
        thread_ns: 55_000,
        children_us: 4_000,
    };
    let end = Stamp {
        wall: start.wall + std::time::Duration::from_micros(110),
        thread_ns: 65_000,
        children_us: 4_080,
    };
    let mut line = String::new();
    end.append(&mut line, "writer", start);
    assert_eq!(
        line,
        " writer=110 writer_cpu=10 writer_offcpu=100 writer_child_cpu=80"
    );
    // 两种时钟的采样点有细小偏差，极短的阶段可能测到稍高的 CPU 时间。
    let mut line = String::new();
    Stamp {
        wall: start.wall,
        ..end
    }
    .append(&mut line, "backend", start);
    assert_eq!(line, " backend=0 backend_cpu=10 backend_offcpu=0");
}
