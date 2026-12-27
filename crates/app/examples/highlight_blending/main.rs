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
fn main() {
    use eframe::glow::{self, HasContext};
    use glutin::{
        api::egl::{device::Device, display::Display},
        config::{ConfigSurfaceTypes, ConfigTemplateBuilder},
        context::{ContextApi, ContextAttributesBuilder, Version},
        display::GlDisplay,
        prelude::*,
        surface::{PbufferSurface, SurfaceAttributesBuilder},
    };
    use std::{ffi::CString, sync::Arc};
    let devices = Device::query_devices().expect("需要 EGL 设备枚举");
    let index = std::env::var("EGL_DEVICE_INDEX").map_or(0, |s| s.parse().unwrap());
    let device = devices.into_iter().nth(index).expect("找不到 EGL 设备");
    // 无原生窗口句柄。所有 GL 调用都在同一线程、同一 current 上下文中完成。
    unsafe {
        let display = Display::with_device(&device, None).unwrap();
        let template = ConfigTemplateBuilder::new()
            .with_surface_type(ConfigSurfaceTypes::PBUFFER)
            .with_alpha_size(8)
            .build();
        let config = display
            .find_configs(template)
            .unwrap()
            .find(|c| c.num_samples() == 0)
            .unwrap();
        let attrs = ContextAttributesBuilder::new()
            .with_context_api(ContextApi::OpenGl(Some(Version::new(3, 3))))
            .build(None);
        let context = display.create_context(&config, &attrs).unwrap();
        let [w, h] = bench::SIZE;
        let params = SurfaceAttributesBuilder::<PbufferSurface>::new()
            .build(w.try_into().unwrap(), h.try_into().unwrap());
        let surface = display.create_pbuffer_surface(&config, &params).unwrap();
        let _current = context.make_current(&surface).unwrap();
        let gl = Arc::new(glow::Context::from_loader_function(|name| {
            display.get_proc_address(&CString::new(name).unwrap())
        }));
        println!(
            "{} / {}",
            gl.get_parameter_string(glow::RENDERER),
            gl.get_parameter_string(glow::VERSION)
        );
        bench::run(gl);
    }
}
