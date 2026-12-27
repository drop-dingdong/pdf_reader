use super::batch::Batch;
use eframe::{
    egui::{self, pos2, vec2, Color32, PaintCallback, Rect},
    egui_glow::{CallbackFn, Painter},
    glow::{self, HasContext},
};
use std::{sync::Arc, time::Instant};

pub const SIZE: [u32; 2] = [1280, 800];
const PAPER: [usize; 2] = [1280, 1200];
const SAMPLES: usize = 120;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Current,
    Capped,
    BatchAlpha,
    Multiply,
}
use Mode::*;

#[derive(Clone, Copy)]
struct Mark {
    rect: Rect,
    rgb: [u8; 3],
    alpha: u8,
    external: bool,
}

impl Mark {
    fn color(self, mode: Mode) -> Color32 {
        let alpha = match mode {
            Current if self.external && self.alpha == 255 => 89, // 当前外部高亮回退到 35%
            Capped => self.alpha.min(179),                       // 两种来源都限制在约 70%，只作对照
            _ => self.alpha,
        };
        let [r, g, b] = self.rgb;
        Color32::from_rgba_unmultiplied(r, g, b, alpha)
    }
}

struct Scene {
    ctx: egui::Context,
    paper: egui::TextureHandle,
    painter: Painter,
    batch: Batch,
}

impl Scene {
    fn new(gl: Arc<glow::Context>) -> Self {
        let ctx = egui::Context::default();
        let mut pixels = egui::ColorImage::filled(PAPER, Color32::WHITE);
        for y in 0..PAPER[1] {
            for x in 0..PAPER[0] {
                pixels[(x, y)] = match y % 16 {
                    5..=9 if x % 24 < 19 => Color32::BLACK,
                    11..=13 => Color32::from_rgb(128, 192, 64),
                    _ => Color32::WHITE,
                };
            }
        }
        let paper = ctx.load_texture("page", pixels, egui::TextureOptions::LINEAR);
        let batch = unsafe { Batch::new(&gl) };
        let painter = Painter::new(gl, "", None, true).unwrap();
        Self {
            ctx,
            paper,
            painter,
            batch,
        }
    }

    fn frame(&mut self, mode: Mode, marks: &[Mark], step: usize, zoom: bool) -> [f64; 3] {
        let start = Instant::now();
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(SIZE[0] as f32, SIZE[1] as f32));
        let scale = if zoom {
            1.0 + (step % 60) as f32 / 60.0
        } else {
            1.0
        };
        let origin = pos2(0., -(((step * 3) % 400) as f32));
        let page = Rect::from_min_size(origin, vec2(PAPER[0] as f32, PAPER[1] as f32) * scale);
        let input = egui::RawInput {
            screen_rect: Some(screen),
            ..Default::default()
        };
        let mut visible = 0;
        let mut output = self.ctx.run_ui(input, |ui| {
            let paint = ui.painter().with_clip_rect(screen);
            paint.image(
                self.paper.id(),
                page,
                Rect::from_min_max(pos2(0., 0.), pos2(1., 1.)),
                Color32::WHITE,
            );
            let mut data = Vec::new();
            visible = 0;
            for mark in marks {
                let rect = Rect::from_min_size(
                    origin + mark.rect.min.to_vec2() * scale,
                    mark.rect.size() * scale,
                );
                let color = mark.color(mode);
                if matches!(mode, Current | Capped) {
                    paint.rect_filled(rect, 0., color);
                } else if rect.intersects(screen) {
                    let a = rect.min;
                    let b = rect.max;
                    for v in [
                        2. * a.x / screen.width() - 1.,
                        1. - 2. * a.y / screen.height(),
                        2. * b.x / screen.width() - 1.,
                        1. - 2. * b.y / screen.height(),
                    ] {
                        data.extend_from_slice(&v.to_ne_bytes());
                    }
                    data.extend_from_slice(&color.to_array());
                }
                visible += usize::from(rect.intersects(screen));
            }
            if !data.is_empty() {
                let batch = self.batch;
                paint.add(PaintCallback {
                    rect: screen,
                    callback: Arc::new(CallbackFn::new(move |_, painter| unsafe {
                        batch.draw(painter.gl(), &data, mode == Multiply);
                    })),
                });
            }
        });
        let primitives = self.ctx.tessellate(output.shapes, output.pixels_per_point);
        let prep = start.elapsed();
        self.painter
            .paint_and_update_textures(SIZE, 1., &primitives, &mut output.textures_delta);
        unsafe { self.painter.gl().finish() };
        [
            prep.as_secs_f64() * 1000.,
            start.elapsed().as_secs_f64() * 1000.,
            visible as f64,
        ]
    }

    fn sample(&self, x: i32, y: i32) -> [u8; 3] {
        let mut pixel = [0; 4];
        unsafe {
            let gl = self.painter.gl();
            gl.read_pixels(
                x,
                SIZE[1] as i32 - 1 - y,
                1,
                1,
                glow::RGBA,
                glow::UNSIGNED_BYTE,
                glow::PixelPackData::Slice(Some(&mut pixel)),
            );
            assert_eq!(gl.get_error(), glow::NO_ERROR);
        }
        [pixel[0], pixel[1], pixel[2]]
    }

    fn verify(&mut self) {
        let mark = Mark {
            rect: Rect::from_min_size(pos2(0., 0.), vec2(80., 16.)),
            rgb: [255, 0, 0],
            alpha: 255,
            external: true,
        };
        let internal = Mark {
            external: false,
            rect: mark.rect.translate(vec2(96., 0.)),
            ..mark
        };
        let faded = Mark {
            alpha: 102,
            rgb: [255, 98, 0],
            rect: mark.rect.translate(vec2(192., 0.)),
            ..mark
        };
        for mode in [Current, Capped, BatchAlpha, Multiply] {
            self.frame(mode, &[mark, internal, faded], 0, false);
            let external = self.sample(8, 2);
            let own = self.sample(104, 2);
            let black = self.sample(104, 7);
            let tint = self.sample(104, 12);
            println!(
                "{mode:?} external={external:?} own={own:?} on_black={black:?} on_tint={tint:?}"
            );
            assert_eq!(self.sample(200, 2), [255, 192, 153]);
            assert_eq!(self.sample(300, 2), [255; 3]);
            if mode != Current {
                assert_eq!(external, own);
            } else {
                assert_eq!(external, [255, 166, 166]);
            }
            if mode == Multiply {
                assert_eq!(own, [255, 0, 0]);
                assert_eq!(black, [0; 3]);
                assert_eq!(tint, [128, 0, 0]);
            }
        }
        // 区分同一份 PDF 样式与两个阅读器各自称作“黄色”的不同预设。
        for mode in [Current, Capped, Multiply] {
            let yellow = Mark {
                rgb: [255, 255, 0],
                ..mark
            };
            let same = Mark {
                rgb: yellow.rgb,
                ..internal
            };
            let preset = Mark {
                rgb: [255, 214, 0],
                alpha: 89,
                ..faded
            };
            self.frame(mode, &[yellow, same, preset], 0, false);
            let external = self.sample(8, 2);
            let own = self.sample(104, 2);
            let default = self.sample(200, 2);
            println!("{mode:?} yellow: external={external:?} same={own:?} preset={default:?}");
            assert_eq!(external == own, mode != Current);
            assert_ne!(external, default);
        }
        self.frame(
            Multiply,
            &[
                mark,
                Mark {
                    rgb: [0, 255, 0],
                    ..mark
                },
            ],
            0,
            false,
        );
        assert_eq!(self.sample(8, 2), [0; 3]);
        self.frame(Multiply, &[], 0, false);
        assert_eq!(self.sample(8, 2), [255; 3]);
    }
}

fn percentile(samples: &[[f64; 3]], column: usize, pct: usize) -> f64 {
    let mut values: Vec<_> = samples.iter().map(|row| row[column]).collect();
    values.sort_by(f64::total_cmp);
    values[(values.len() * pct).div_ceil(100) - 1]
}

pub fn run(gl: Arc<glow::Context>) {
    let mut scene = Scene::new(gl.clone());
    scene.verify();
    println!("scenario,n,visible_mean,mode,prep_p50_ms,prep_p95_ms,total_p50_ms,total_p95_ms");
    for (name, n, zoom) in [
        ("off", 0, false),
        ("scroll", 24, false),
        ("scroll", 240, false),
        ("zoom", 240, true),
        ("dense", 1000, false),
    ] {
        let marks: Vec<_> = (0..n)
            .map(|i| Mark {
                rect: Rect::from_min_size(
                    pos2(((i * 137) % 1090) as f32, ((i * 31) % 74 * 16) as f32),
                    vec2(180., 14.),
                ),
                rgb: [[255, 255, 0], [255, 214, 0], [235, 70, 70], [70, 180, 90]][i % 4],
                alpha: [255, 179, 89][i % 3],
                external: i % 2 == 0,
            })
            .collect();
        let modes = [Current, Capped, BatchAlpha, Multiply];
        let mut samples = modes.map(|_| Vec::new());
        for step in 0..SAMPLES + 12 {
            for j in 0..modes.len() {
                let k = (j + step) % modes.len();
                let result = scene.frame(modes[k], &marks, step, zoom);
                if step >= 12 {
                    samples[k].push(result);
                }
            }
        }
        for (mode, rows) in modes.into_iter().zip(samples) {
            let visible = rows.iter().map(|x| x[2]).sum::<f64>() / SAMPLES as f64;
            println!(
                "{name},{n},{visible:.1},{mode:?},{:.4},{:.4},{:.4},{:.4}",
                percentile(&rows, 0, 50),
                percentile(&rows, 0, 95),
                percentile(&rows, 1, 50),
                percentile(&rows, 1, 95)
            );
        }
    }
    unsafe {
        scene.batch.destroy(&gl);
    }
    scene.painter.destroy();
}
