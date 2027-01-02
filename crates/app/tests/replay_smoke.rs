//! 回放器冒烟测试：用真实 PDFium 打开一个生成的 PDF，按脚本缩放/滚动/跳页，
//! 检查"动作能稳定下来、诊断被按动作分组收集、帧耗时/上传字节有值、三条断言不炸"。
//!
//! 找不到 PDFium 动态库时跳过（与 `backend-pdfium/tests/real_pdf.rs` 同一约定）。

use std::path::PathBuf;

use app::clock::Clock;
use app::diag::Diagnostics;
use app::replay::{self, Action, RunOptions, Script};

fn backend_available() -> bool {
    backend_pdfium::pdfium().is_ok()
}

/// 三页 A4（带满页横线），放大后必然分块。
fn sample_pdf(name: &str) -> PathBuf {
    backend_pdfium::fixtures::many_page_pdf_file(name, 3, 595.28, 841.89)
}

#[test]
fn replay_runs_a_script_and_reports_per_action() {
    if !backend_available() {
        eprintln!("跳过：未找到 PDFium 动态库（scripts/fetch-pdfium.sh）");
        return;
    }
    let pdf = sample_pdf("replay-smoke");
    let script = Script {
        name: "smoke".to_string(),
        pdf,
        actions: vec![
            (
                "resize".to_string(),
                Action::Resize {
                    width: 1100.0,
                    height: 900.0,
                },
            ),
            ("zoom_100".to_string(), Action::Zoom { value: 1.0 }),
            ("zoom_800".to_string(), Action::Zoom { value: 8.0 }),
            (
                "scroll".to_string(),
                Action::ScrollBy {
                    dx: 300.0,
                    dy: 200.0,
                },
            ),
            ("page3".to_string(), Action::GoToPage { page: 2 }),
            ("back".to_string(), Action::Zoom { value: 1.0 }),
        ],
        start_zoom: None,
    };

    let clock = Clock::manual();
    let mut app = app::PdfReaderApp::new_headless(clock.clone(), Diagnostics::capturing(), None);
    let report = replay::run(&mut app, &script, &clock, &RunOptions::default());

    assert!(report.actions.len() == 6, "每个动作都要有一条记录");
    assert!(report.frames() > 0, "至少要跑一帧");
    for action in &report.actions {
        assert!(
            action.settled,
            "动作 {} 应在帧数上限内稳定；违规：{:?}",
            action.id, report.violations
        );
        assert!(action.frames >= 1, "动作 {} 至少跑一帧", action.id);
    }
    // 高倍缩放动作应产生逐帧诊断（贴图/画法），并被按动作分组收集
    let zoom_800 = report
        .actions
        .iter()
        .find(|action| action.id == "zoom_800")
        .expect("应有 zoom_800");
    assert!(
        zoom_800.diag.iter().any(|line| line.starts_with("[贴图]")),
        "高倍缩放应产生 [贴图] 诊断：{:?}",
        zoom_800.diag
    );

    // 忙帧耗时与上传字节必须有值（无 GPU 时 upload_bytes 仍反映"打算上传多少"）
    let (p50, _, p99, max) = report.busy_frame_percentiles();
    assert!(p50 > 0.0 && p99 > 0.0 && max >= p99, "忙帧耗时应可统计");
    assert!(report.busy_frames() > 0, "至少要有一帧真的干了活");
    assert!(report.busy_cpu_ms_total() > 0.0, "CPU 合计应可统计");

    // 结构断言（S1 版本）不应误报
    assert!(
        report.violations.is_empty(),
        "S1 的结构断言不应报违规：{:?}",
        report.violations
    );

    let _ = std::fs::remove_file(&script.pdf);
}

#[test]
fn script_json_parses_actions() {
    let text = r#"{
      "name": "demo",
      "pdf": "samples/a4.pdf",
      "actions": [
        {"id": "open", "op": "resize", "width": 1200, "height": 900},
        {"id": "z", "op": "zoom", "value": 8},
        {"id": "s", "op": "scroll_by", "dx": 10, "dy": -20},
        {"id": "p", "op": "go_to_page", "page": 3},
        {"id": "h", "op": "hover_link", "page": 0, "link": 1},
        {"id": "u", "op": "unhover"},
        {"id": "w", "op": "wait", "frames": 5}
      ]
    }"#;
    let script = replay::parse_script(text).expect("应能解析");
    assert_eq!(script.name, "demo");
    assert_eq!(script.pdf, PathBuf::from("samples/a4.pdf"));
    assert_eq!(script.actions.len(), 7);
    assert_eq!(script.actions[1].1, Action::Zoom { value: 8.0 });
    assert_eq!(script.actions[3].1, Action::GoToPage { page: 3 });
    assert!(
        replay::parse_script("{\"pdf\": \"x\"}").is_err(),
        "缺 actions 应报错"
    );
    assert!(
        replay::parse_script("{\"pdf\": \"x\", \"actions\": [{\"op\": \"nope\"}]}").is_err(),
        "未知动作应报错"
    );
}

#[test]
fn document_timing_is_opt_in_and_covers_open_write_and_first_content() {
    if !backend_available() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("reader-timing-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let script = dir.join("probe.json");
    std::fs::write(
        &script,
        r#"{"name":"timing","pdf":"private-title.pdf","actions":[
        {"id":"wait","op":"wait","frames":12},
        {"id":"ink","op":"seed_ink","page":0,"count":1},
        {"id":"save","op":"save"},
        {"id":"after","op":"wait","frames":12}
    ]}"#,
    )
    .unwrap();
    for enabled in [false, true] {
        let pdf = dir.join("private-title.pdf");
        std::fs::write(&pdf, backend_pdfium::fixtures::many_page_pdf(3, 595., 842.)).unwrap();
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_app"));
        cmd.arg("--replay")
            .arg(&script)
            .env_remove("PDF_READER_TIMING")
            .env_remove("PDF_READER_WRITEBACK_EXE");
        if enabled {
            cmd.env("PDF_READER_TIMING", "1");
        }
        let output = cmd.output().unwrap();
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{stderr}");
        let lines: Vec<_> = stderr
            .lines()
            .filter(|l| l.starts_with("[timing]"))
            .collect();
        if !enabled {
            assert!(lines.is_empty());
            continue;
        }
        assert!(lines
            .iter()
            .all(|l| !l.contains("private-title") && !l.contains("pdf_reader")));
        let writers: Vec<_> = lines
            .iter()
            .filter(|l| l.starts_with("[timing] op=Writer "))
            .collect();
        assert_eq!(writers.len(), 1, "{lines:?}");
        assert!(writers[0].contains("counts=reused"));
        for stage in [
            "Read",
            "Index",
            "Open",
            "InputCount",
            "Patch",
            "Write",
            "OutputCount",
        ] {
            assert!(writers[0].contains(&format!(" {stage}_ms=")), "{lines:?}");
        }
        for action in ["Open", "Save"] {
            let prefix = format!("[timing] op={action} ");
            let rows: Vec<_> = lines.iter().filter(|l| l.starts_with(&prefix)).collect();
            assert_eq!(rows.len(), 2, "{lines:?}");
            let summary = rows[0];
            assert!(summary.contains("status=Ok") && summary.contains("pages=3"));
            for key in [
                "Pdfium_ms",
                "scan=combined",
                "ScanWithAnnotations_ms",
                "Index_ms",
                "MatchIndex_ms",
                "Install_ms",
            ] {
                assert!(summary.contains(key), "{summary}");
            }
            if action == "Save" {
                assert!(
                    summary.contains("annotations=1")
                        && summary.contains("Writer_ms")
                        && summary.contains("Smoke_ms")
                );
            }
            assert!(rows[1].contains("first_content_ms=") && rows[1].contains("after_install_ms="));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn writer_scans_when_the_hint_is_absent_stale_or_incomplete() {
    if !backend_available() {
        return;
    }
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    let dir = std::env::temp_dir().join(format!("reader-counts-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let pdf = backend_pdfium::fixtures::two_page_pdf();
    let mut hash = String::new();
    for byte in Sha256::digest(&pdf) {
        write!(hash, "{byte:02x}").unwrap();
    }
    let job = dir.join("job.json");
    std::fs::write(dir.join("in.pdf"), &pdf).unwrap();
    // 第一页原有一个链接，第二页为空。调换计数时总数不变，仍须回退。
    let mut baseline = None;
    for (digest, counts, mode) in [
        ("", "", "scanned"),
        (&hash[..], "[1,0]", "reused"),
        (&hash, "[0,1]", "scanned"),
        (&hash, "[1]", "scanned"),
        (&hash, "[1,null]", "scanned"),
        (&hash, "[1,-1]", "scanned"),
        (&"0".repeat(64), "[1,0]", "scanned"),
    ] {
        let hint = if digest.is_empty() {
            String::new()
        } else {
            format!(r#""input_counts":{{"sha256":"{digest}","pages":{counts}}},"#)
        };
        std::fs::write(
            &job,
            format!(
                r#"{{"pdf":"in.pdf","output":"out.pdf","incremental":true,{hint}
          "pages":[{{"page":1,"annotations":[{{"kind":"note","id":123,"author":"test","created":1700000000,"modified":1700000001,"rect":[20,30,16,16]}}]}}]}}"#
            ),
        )
        .unwrap();
        let child = std::process::Command::new(env!("CARGO_BIN_EXE_app"))
            .arg("--writeback")
            .arg(&job)
            .env("PDF_READER_TIMING", "1")
            .output()
            .unwrap();
        let stderr = String::from_utf8_lossy(&child.stderr);
        assert!(child.status.success(), "{stderr}");
        assert!(
            stderr.contains(&format!("op=Writer counts={mode} ")),
            "{stderr}"
        );
        assert!(stderr.contains("OutputCount_ms=") && !stderr.contains(&hash));
        let output = std::fs::read(dir.join("out.pdf")).unwrap();
        assert!(output.starts_with(&pdf));
        assert_eq!(baseline.get_or_insert_with(|| output.clone()), &output);
        let pages = backend_pdfium::pdf_index::page_annotations(&output).unwrap();
        assert_eq!(pages.iter().map(Vec::len).collect::<Vec<_>>(), [1, 1]);
    }
    std::fs::remove_dir_all(dir).unwrap();
}
