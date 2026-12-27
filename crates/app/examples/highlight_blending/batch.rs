//! 一个可见区域一次回调。每个实例四个屏幕坐标和预乘 RGBA，共 20 字节。
use eframe::glow::{self, HasContext};

#[derive(Clone, Copy)]
pub struct Batch {
    program: glow::Program,
    vao: glow::VertexArray,
    buffer: glow::Buffer,
}

impl Batch {
    // 整个基准只在创建 GL 上下文的线程上串行运行，结束时统一释放这些句柄。
    pub unsafe fn new(gl: &glow::Context) -> Self {
        let program = gl.create_program().unwrap();
        for (kind, source) in [
            (
                glow::VERTEX_SHADER,
                r#"#version 330 core
                layout(location=0) in vec4 bounds;
                layout(location=1) in vec4 rgba;
                out vec4 color;
                void main() {
                    vec2 corner = vec2(gl_VertexID & 1, gl_VertexID >> 1);
                    gl_Position = vec4(mix(bounds.xy, bounds.zw, corner), 0, 1);
                    color = rgba;
                }"#,
            ),
            (
                glow::FRAGMENT_SHADER,
                r#"#version 330 core
                in vec4 color;
                out vec4 frag;
                void main() { frag = color; }"#,
            ),
        ] {
            let shader = gl.create_shader(kind).unwrap();
            gl.shader_source(shader, source);
            gl.compile_shader(shader);
            assert!(
                gl.get_shader_compile_status(shader),
                "{}",
                gl.get_shader_info_log(shader)
            );
            gl.attach_shader(program, shader);
            gl.delete_shader(shader);
        }
        gl.link_program(program);
        assert!(
            gl.get_program_link_status(program),
            "{}",
            gl.get_program_info_log(program)
        );
        let vao = gl.create_vertex_array().unwrap();
        let buffer = gl.create_buffer().unwrap();
        gl.bind_vertex_array(Some(vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(buffer));
        gl.vertex_attrib_pointer_f32(0, 4, glow::FLOAT, false, 20, 0);
        gl.vertex_attrib_pointer_f32(1, 4, glow::UNSIGNED_BYTE, true, 20, 16);
        for attr in [0, 1] {
            gl.enable_vertex_attrib_array(attr);
            gl.vertex_attrib_divisor(attr, 1);
        }
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        Self {
            program,
            vao,
            buffer,
        }
    }

    pub unsafe fn draw(self, gl: &glow::Context, data: &[u8], multiply: bool) {
        gl.use_program(Some(self.program));
        gl.bind_vertex_array(Some(self.vao));
        gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.buffer));
        gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, data, glow::STREAM_DRAW);
        // 已经预乘过 alpha。目标是完全不透明的页面，保持目标 alpha 不变。
        let src = if multiply { glow::DST_COLOR } else { glow::ONE };
        gl.blend_func_separate(src, glow::ONE_MINUS_SRC_ALPHA, glow::ZERO, glow::ONE);
        gl.draw_arrays_instanced(glow::TRIANGLE_STRIP, 0, 4, (data.len() / 20) as i32);
        gl.bind_vertex_array(None);
        gl.bind_buffer(glow::ARRAY_BUFFER, None);
        // egui_glow 在每次回调返回后重新设置其着色器、视口和混合状态。
    }

    pub unsafe fn destroy(self, gl: &glow::Context) {
        gl.delete_vertex_array(self.vao);
        gl.delete_buffer(self.buffer);
        gl.delete_program(self.program);
    }
}
