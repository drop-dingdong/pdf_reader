//! PDF 高亮叠加层。只读无注释底图所在的帧缓冲，不创建页面纹理、不回读像素。
use eframe::{
    egui::{self, Color32, PaintCallback, PaintCallbackInfo, Painter, Rect, Shape},
    egui_glow::CallbackFn,
    glow::{self, HasContext},
};
use std::sync::Arc;

// 每个矩形 4 个屏幕逻辑坐标和预乘 RGBA8。不透明度只在生成颜色时乘一次。
const STRIDE: i32 = 20;
const VERTEX: &str = r#"
layout(location=0) in vec4 bounds;
layout(location=1) in vec4 rgba;
uniform vec4 view;
uniform float scale;
flat out vec4 edges;
flat out vec4 color;
void main() {
    // 屏幕左上原点转成视口内左下原点。view 使用 GL 实际取整后的物理像素。
    vec2 lo = vec2(bounds.x, -bounds.w) * scale - view.xy;
    vec2 hi = vec2(bounds.z, -bounds.y) * scale - view.xy;
    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
    vec2 pixel = mix(floor(lo), ceil(hi), corner);
    gl_Position = vec4(pixel * 2.0 / view.zw - 1.0, 0.0, 1.0);
    edges = vec4(lo, hi);
    color = rgba;
}"#;

const FRAGMENT: &str = r#"
flat in vec4 edges;
flat in vec4 color;
uniform vec2 origin;
out vec4 frag;
void main() {
    // 用矩形与像素的交叠面积抗锯齿，保留缩小后的细高亮。
    vec2 p = gl_FragCoord.xy - origin;
    vec2 coverage = clamp(min(edges.zw, p + 0.5) - max(edges.xy, p - 0.5), 0.0, 1.0);
    frag = color * (coverage.x * coverage.y);
}"#;

pub(super) struct Renderer {
    program: glow::Program,
    vao: glow::VertexArray,
    buffer: glow::Buffer,
    view: glow::UniformLocation,
    scale: glow::UniformLocation,
    origin: glow::UniformLocation,
}

impl Renderer {
    // 仅由拥有当前 GL 上下文的 eframe 创建/销毁回调调用。
    pub(super) fn new(gl: &glow::Context) -> Result<Arc<Self>, String> {
        let v = gl.version();
        let prefix = match (v.is_embedded, v.major, v.minor) {
            (true, 3.., _) => "#version 300 es\nprecision highp float;\n",
            (false, 3, 3..) | (false, 4.., _) => "#version 330 core\n",
            _ => return Err(format!("需要 OpenGL 3.3 或 GLES 3.0，当前为 {v:?}")),
        };
        // 每个失败分支释放已经创建的资源，交由普通混合接管。
        unsafe {
            let program = gl.create_program()?;
            let result = Self::setup(gl, program, prefix);
            if result.is_err() {
                gl.delete_program(program);
            }
            result.map(Arc::new)
        }
    }

    unsafe fn setup(
        gl: &glow::Context,
        program: glow::Program,
        prefix: &str,
    ) -> Result<Self, String> {
        for (kind, source) in [
            (glow::VERTEX_SHADER, VERTEX),
            (glow::FRAGMENT_SHADER, FRAGMENT),
        ] {
            let shader = gl.create_shader(kind)?;
            gl.shader_source(shader, &format!("{prefix}{source}"));
            gl.compile_shader(shader);
            if !gl.get_shader_compile_status(shader) {
                let error = gl.get_shader_info_log(shader);
                gl.delete_shader(shader);
                return Err(error);
            }
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        if !gl.get_program_link_status(program) {
            return Err(gl.get_program_info_log(program));
        }
        let uniform = |name| {
            gl.get_uniform_location(program, name)
                .ok_or_else(|| format!("缺少 {name}"))
        };
        let view = uniform("view")?;
        let scale = uniform("scale")?;
        let origin = uniform("origin")?;
        let vao = gl.create_vertex_array()?;
        let buffer = gl
            .create_buffer()
            .inspect_err(|_| gl.delete_vertex_array(vao))?;
        let old_vao = gl.get_parameter_vertex_array(glow::VERTEX_ARRAY_BINDING);
        let old_buffer = gl.get_parameter_buffer(glow::ARRAY_BUFFER_BINDING);
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
        gl.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, STRIDE, 0);
        gl.vertex_attrib_pointer_f32(1, 4, glow::UNSIGNED_BYTE, true, STRIDE, 16);
        for attr in [0, 1] {
            gl.enable_vertex_attrib_array(attr);
            gl.vertex_attrib_divisor(attr, 1);
        }
        gl.bind_vertex_array(old_vao);
        gl.bind_buffer(glow::ARRAY_BUFFER, old_buffer);
        Ok(Self {
            program,
            vao,
            buffer,
            view,
            scale,
            origin,
        })
    }

    unsafe fn draw(&self, gl: &glow::Context, info: PaintCallbackInfo, data: &[u8]) {
        let viewport = info.viewport_in_pixels();
        if viewport.width_px <= 0 || viewport.height_px <= 0 {
            return;
        }
        gl.use_program(Some(self.program));
        gl.uniform_4_f32(
            Some(&self.view),
            viewport.left_px as f32,
            -((viewport.top_px + viewport.height_px) as f32),
            viewport.width_px as f32,
            viewport.height_px as f32,
        );
        gl.uniform_1_f32(Some(&self.scale), info.pixels_per_point);
        gl.uniform_2_f32(
            Some(&self.origin),
            viewport.left_px as f32,
            viewport.from_bottom_px as f32,
        );
        gl.bind_vertex_array(Some(self.vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, data, glow::STREAM_DRAW);
        // 已预乘的源颜色乘目标颜色，再加目标颜色乘剩余透明度。目标 alpha 不变。
        gl.blend_func_separate(
            glow::DST_COLOR,
            glow::ONE_MINUS_SRC_ALPHA,
            glow::ZERO,
            glow::ONE,
        );
        gl.draw_arrays_instanced(
            glow::TRIANGLE_STRIP,
            0,
            4,
            (data.len() / STRIDE as usize) as i32,
        );
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        // egui_glow 在回调返回后重新绑定视口、着色器、VAO 和普通混合状态。
    }

    pub(super) fn destroy(&self, gl: &glow::Context) {
        // on_exit 在最后一次绘制之后、销毁 GL 上下文之前执行。
        unsafe {
            gl.delete_vertex_array(self.vao);
            gl.delete_buffer(self.buffer);
            gl.delete_program(self.program);
        }
    }
}

/// 预留绘制顺序。原有命中检测和其他注释仍只需一次遍历。
pub(super) struct Layer<'a> {
    painter: &'a Painter,
    slot: egui::layers::ShapeIdx,
    gpu: Option<&'a Arc<Renderer>>,
    data: Vec<u8>,
    fallback: Vec<Shape>,
}

impl<'a> Layer<'a> {
    pub(super) fn new(painter: &'a Painter, gpu: Option<&'a Arc<Renderer>>) -> Self {
        Self {
            painter,
            slot: painter.add(Shape::Noop),
            gpu,
            data: Vec::new(),
            fallback: Vec::new(),
        }
    }

    pub(super) fn push(&mut self, rect: Rect, rgb: [u8; 3], alpha: u8) {
        let rect = rect.intersect(self.painter.clip_rect());
        if !rect.is_positive() || !rect.is_finite() || alpha == 0 {
            return;
        }
        let [r, g, b] = rgb;
        if self.gpu.is_none() {
            // 只限制降级时的显示值，原色、模型和保存值不变。
            let color = Color32::from_rgba_unmultiplied(r, g, b, alpha.min(179));
            self.fallback.push(Shape::rect_filled(rect, 0., color));
            return;
        }
        for v in [rect.min.x, rect.min.y, rect.max.x, rect.max.y] {
            self.data.extend_from_slice(&v.to_ne_bytes());
        }
        let color = Color32::from_rgba_unmultiplied(r, g, b, alpha);
        self.data.extend_from_slice(&color.to_array());
    }

    pub(super) fn finish(self) {
        if let Some(renderer) = self.gpu {
            let data = self.data;
            if data.is_empty() {
                return;
            }
            let renderer = Arc::clone(renderer);
            self.painter.set(
                self.slot,
                PaintCallback {
                    rect: self.painter.clip_rect(),
                    callback: Arc::new(CallbackFn::new(move |info, painter| unsafe {
                        renderer.draw(painter.gl(), info, &data);
                    })),
                },
            );
        } else if !self.fallback.is_empty() {
            self.painter.set(self.slot, Shape::Vec(self.fallback));
        }
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "../../tests/support/egl.rs"]
mod egl;

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    #[test]
    fn fallback_caps_opacity_only_for_display_and_clips() {
        let ctx = egui::Context::default();
        let output = ctx.run_ui(Default::default(), |ui| {
            let clip = Rect::from_min_size(pos2(10., 10.), vec2(20., 20.));
            let painter = ui.painter_at(clip);
            let mut layer = Layer::new(&painter, None);
            layer.push(clip.expand(5.), [255, 255, 0], 255);
            layer.push(clip, [255, 98, 0], 102);
            layer.push(clip.translate(vec2(90., 0.)), [255; 3], 255);
            layer.push(clip, [255; 3], 0);
            assert_eq!(layer.fallback.len(), 2);
            let Shape::Rect(first) = &layer.fallback[0] else {
                panic!()
            };
            assert_eq!(first.rect, clip);
            assert_eq!(first.fill.a(), 179);
            let Shape::Rect(second) = &layer.fallback[1] else {
                panic!()
            };
            assert_eq!(second.fill.a(), 102);
            layer.finish();
        });
        output.drop_without_applying_deltas();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "需要 Linux EGL 离屏上下文"]
    fn highlight_gl_pixels() {
        const SIZE: [u32; 2] = [360, 240];
        egl::run(SIZE, |gl| {
            let mut painter = eframe::egui_glow::Painter::new(gl.clone(), "", None, true).unwrap();
            let renderer = Renderer::new(&gl).unwrap();
            let ctx = egui::Context::default();
            let mut input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0., 0.), vec2(240., 160.))),
                ..Default::default()
            };
            input
                .viewports
                .get_mut(&egui::ViewportId::ROOT)
                .unwrap()
                .native_pixels_per_point = Some(1.5);
            let mut frame = ctx.run_ui(input, |ui| {
                let p = ui.painter();
                p.rect_filled(ui.max_rect(), 0., Color32::WHITE);
                let stripe = |y| Rect::from_min_size(pos2(0., y), vec2(240., 10.));
                p.rect_filled(stripe(40.), 0., Color32::BLACK);
                p.rect_filled(stripe(60.), 0., Color32::from_rgb(128, 192, 64));
                let clip = Rect::from_min_max(pos2(16.2, 12.2), pos2(220., 120.));
                let clipped = p.with_clip_rect(clip);
                let mut layer = Layer::new(&clipped, Some(&renderer));
                let band = |x| Rect::from_min_size(pos2(x, 20.), vec2(50., 110.));
                layer.push(band(0.), [255, 255, 0], 255);
                layer.push(band(60.), [255, 0, 0], 255);
                layer.push(band(90.), [0, 255, 0], 255);
                layer.push(band(151.), [255, 98, 0], 102);
                // 在 finish 前提交的上层墨迹仍要保留原色，回调后恢复普通混合。
                p.rect_filled(stripe(80.), 0., Color32::BLUE);
                layer.finish();
            });
            assert_eq!(frame.pixels_per_point, 1.5);
            let primitives = ctx.tessellate(frame.shapes, frame.pixels_per_point);
            assert_eq!(
                primitives
                    .iter()
                    .filter(|s| matches!(s.primitive, egui::epaint::Primitive::Callback(_)))
                    .count(),
                1
            );
            painter.paint_and_update_textures(
                SIZE,
                frame.pixels_per_point,
                &primitives,
                &mut frame.textures_delta,
            );
            let sample = |x, y| {
                let mut pixel = [0; 4];
                unsafe {
                    gl.read_pixels(
                        x,
                        239 - y,
                        1,
                        1,
                        glow::RGBA,
                        glow::UNSIGNED_BYTE,
                        glow::PixelPackData::Slice(Some(&mut pixel)),
                    );
                    assert_eq!(gl.get_error(), glow::NO_ERROR);
                }
                [pixel[0], pixel[1], pixel[2]]
            };
            assert_eq!(sample(12, 48), [255; 3], "左侧边栏");
            assert_eq!(sample(45, 48), [255, 255, 0], "白纸");
            assert_eq!(sample(45, 67), [0; 3], "黑色文字");
            assert_eq!(sample(45, 97), [128, 192, 0], "彩色底纹");
            assert_eq!(sample(45, 127), [0, 0, 255], "上层墨迹");
            assert_eq!(sample(45, 186), [255; 3], "下方裁剪");
            assert_eq!(sample(150, 48), [0; 3], "红绿重叠");
            assert_eq!(sample(255, 48), [255, 192, 153], "半透明");
            let edge = sample(226, 48);
            assert!((203..=205).contains(&edge[2]), "半像素边缘 {edge:?}");
            renderer.destroy(&gl);
            painter.destroy();
        });
    }
}
