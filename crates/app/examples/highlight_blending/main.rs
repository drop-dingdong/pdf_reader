//! 独立离屏基准，使用应用的 egui_glow 后端，不参与阅读器运行。
#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("此基准需要 Linux EGL。");
}

#[cfg(target_os = "linux")]
mod batch;
#[cfg(target_os = "linux")]
mod bench;

#[cfg(target_os = "linux")]
#[path = "../../tests/support/egl.rs"]
mod egl;
#[cfg(target_os = "linux")]
fn main() {
    egl::run(bench::SIZE, bench::run);
}
