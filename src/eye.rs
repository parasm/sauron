//! The Eye: a procedurally rendered, animated eye in midnight steel (#2c3e50).
//!
//! Layers (back to front): void vignette → aura flames → almond eye with fibrous
//! iris → white-hot halo → slit pupil → lid outline → sparks.
//! Any of aura/iris/pupil can be replaced by artwork (see docs/DESIGN.md §4).

use std::f32::consts::TAU;
use std::time::Instant;

use egui::epaint::PathShape;
use egui::{Color32, Mesh, Painter, Pos2, Rect, Shape, Stroke, TextureHandle, TextureOptions, Vec2, pos2, vec2};

use crate::platform::paths;
use crate::theme::{Palette, alpha, lerp};

/// Logical geometry at scale 1.
const HALF_W: f32 = 350.0;
const HALF_H: f32 = 150.0;

pub struct EyeFrame {
    pub center: Pos2,
    pub scale: f32,
    /// 0 = full presence, 1 = fully dimmed (results are showing).
    pub dim: f32,
    /// Where the pupil should look (mouse or selected row).
    pub look_at: Option<Pos2>,
    pub intensity: f32,
    pub animate: bool,
    pub sparks: bool,
}

#[derive(Default)]
struct Art {
    aura: Option<TextureHandle>,
    iris: Option<TextureHandle>,
    pupil: Option<TextureHandle>,
}

#[derive(Clone, Copy)]
enum Ease {
    OutBack,
    InQuad,
}

struct Spark {
    pos: Vec2,
    vel: Vec2,
    life: f32,
    max_life: f32,
    size: f32,
    warmth: f32,
    phase: f32,
}

pub struct Eye {
    epoch: Instant,
    last_t: f64,
    open_from: f32,
    open_to: f32,
    open_start: f64,
    open_dur: f64,
    ease: Ease,
    gaze: Vec2,
    dilation: f32,
    sparks: Vec<Spark>,
    spark_accum: f32,
    rng: u64,
    art: Art,
}

impl Eye {
    pub fn new(ctx: &egui::Context) -> Self {
        Self {
            epoch: Instant::now(),
            last_t: 0.0,
            open_from: 0.0,
            open_to: 0.0,
            open_start: 0.0,
            open_dur: 0.001,
            ease: Ease::InQuad,
            gaze: Vec2::ZERO,
            dilation: 0.0,
            sparks: Vec::new(),
            spark_accum: 0.0,
            rng: 0x9E37_79B9_7F4A_7C15,
            art: load_art(ctx),
        }
    }

    /// Seconds since the Eye was created (monotonic, also valid while hidden).
    pub fn now(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64()
    }

    pub fn reload_art(&mut self, ctx: &egui::Context) {
        self.art = load_art(ctx);
    }

    /// Lids open with a slight overshoot.
    pub fn summon(&mut self) {
        let t = self.now();
        self.open_from = 0.0;
        self.open_to = 1.0;
        self.open_start = t;
        self.open_dur = 0.30;
        self.ease = Ease::OutBack;
        self.sparks.clear();
        self.gaze = Vec2::ZERO;
        self.dilation = 0.0;
        self.last_t = t;
    }

    /// Lids close over `secs` (a blink when launching, a quick close when dismissing).
    pub fn close(&mut self, secs: f64) {
        let t = self.now();
        self.open_from = self.openness(t).min(1.0);
        self.open_to = 0.0;
        self.open_start = t;
        self.open_dur = secs.max(0.001);
        self.ease = Ease::InQuad;
    }

    /// The pupil flares briefly (called on every keystroke).
    pub fn pulse(&mut self) {
        self.dilation = 1.0;
    }

    fn openness(&self, t: f64) -> f32 {
        let x = (((t - self.open_start) / self.open_dur) as f32).clamp(0.0, 1.0);
        let e = match self.ease {
            Ease::OutBack => {
                let (c1, c3) = (1.70158_f32, 2.70158_f32);
                1.0 + c3 * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
            }
            Ease::InQuad => x * x,
        };
        self.open_from + (self.open_to - self.open_from) * e
    }

    fn rand(&mut self) -> f32 {
        // xorshift64*
        self.rng ^= self.rng >> 12;
        self.rng ^= self.rng << 25;
        self.rng ^= self.rng >> 27;
        ((self.rng.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 40) as f32) / (1u64 << 24) as f32
    }

    pub fn paint(&mut self, painter: &Painter, p: &Palette, f: &EyeFrame) {
        let t = self.now();
        let dt = ((t - self.last_t) as f32).clamp(0.0, 0.1);
        self.last_t = t;
        let anim = if f.animate { t as f32 } else { 0.0 };

        let open = self.openness(t).max(0.0);
        let open1 = open.min(1.0);
        let s = f.scale;
        let c = f.center;
        let a = HALF_W * s;
        let b_full = HALF_H * s;
        let b = b_full * open;
        let presence = open1 * (1.0 - f.dim * 0.55);
        let intensity = f.intensity.clamp(0.2, 1.5);

        // ── gaze & pupil dynamics ─────────────────────────────────────────
        let target = match f.look_at {
            Some(pt) => {
                let d = pt - c;
                vec2((d.x / (a * 1.2)).clamp(-1.0, 1.0) * a * 0.20, (d.y / (b_full * 2.4)).clamp(-1.0, 1.0) * b_full * 0.20)
            }
            None => vec2((anim * 0.37).sin() * a * 0.05, (anim * 0.53).sin() * b_full * 0.04),
        };
        self.gaze += (target - self.gaze) * (1.0 - (-dt * 5.0).exp());
        self.dilation *= (-dt * 5.0).exp();
        let breathe = if f.animate { 0.93 + 0.07 * (anim * TAU / 2.6).sin() } else { 1.0 };

        // ── 1. void vignette: keeps the bar readable on any wallpaper ─────
        radial(
            painter,
            c,
            |th| vec2(th.cos() * a * 1.55, th.sin() * b_full * 2.6),
            72,
            &[
                (0.0, alpha(p.bg_void, 0.95 * open1)),
                (0.55, alpha(p.bg_void, 0.86 * open1)),
                (0.82, alpha(p.bg_void, 0.50 * open1)),
                (1.0, Color32::TRANSPARENT),
            ],
        );

        // ── 2. aura flames ────────────────────────────────────────────────
        let grow = 0.6 + 0.4 * open1;
        if let Some(tex) = &self.art.aura {
            let size = vec2(880.0, 560.0) * s * grow;
            painter.image(tex.id(), Rect::from_center_size(c, size), full_uv(), alpha(Color32::WHITE, presence * intensity.min(1.0)));
        } else {
            // (scale, noise amplitude, colour, alpha, seed, base frequency)
            let layers = [
                (1.52, 0.30, p.eye_flame_tip, 0.30, 5.3, 9.0),
                (1.34, 0.20, lerp(p.eye_flame, p.eye_flame_tip, 0.35), 0.85, 0.0, 6.0),
                (1.16, 0.15, p.eye_iris_mid, 0.55, 1.7, 7.0),
                (1.00, 0.09, p.eye_core_hot, 0.24, 3.1, 6.0),
            ];
            for (k, amp, col, a_mul, seed, freq) in layers {
                let shape = |th: f32| {
                    let up = (-th.sin()).max(0.0);
                    let noise = 0.55 * (freq * th + 1.9 * anim + seed).sin()
                        + 0.30 * ((2.0 * freq - 1.0) * th - 2.7 * anim + 2.0 * seed).sin()
                        + 0.15 * ((4.0 * freq - 1.0) * th + 4.1 * anim + 3.0 * seed).sin();
                    let r = k * grow * (1.0 + amp * noise + 0.42 * up.powf(1.5));
                    vec2(th.cos() * a * r, th.sin() * b_full * 1.5 * r)
                };
                let alpha_mul = (a_mul * presence * intensity).min(1.0);
                radial(
                    painter,
                    c,
                    shape,
                    144,
                    &[
                        (0.0, alpha(col, alpha_mul)),
                        (0.55, alpha(col, alpha_mul * 0.55)),
                        (0.82, alpha(col, alpha_mul * 0.18)),
                        (1.0, Color32::TRANSPARENT),
                    ],
                );
            }
        }

        if b < 0.5 {
            self.paint_sparks(painter, p, f, dt, anim, presence, a, b_full);
            return;
        }

        // ── 3. almond eye with fibrous iris ───────────────────────────────
        let pupil_c = c + self.gaze;
        let almond = |th: f32| vec2(th.cos() * a, th.sin() * th.sin().abs() * b);
        if let Some(tex) = &self.art.iris {
            painter.image(tex.id(), Rect::from_center_size(c, vec2(2.0 * a, 2.0 * b)), full_uv(), alpha(Color32::WHITE, presence));
        } else {
            let stops = [
                (0.00, p.eye_core_hot),
                (0.07, p.eye_iris_bright),
                (0.22, p.eye_iris_mid),
                (0.48, p.eye_base),
                (0.84, p.eye_deep),
                (1.15, p.eye_rim),
            ];
            let dim = f.dim;
            // Elliptical iris so the gradient fills the almond instead of a small disc.
            let iris = vec2(a * 0.62, b_full * 1.05);
            polar(painter, c, almond, 288, 44, |ring, pos| {
                let rel = pos - pupil_c;
                let ang = rel.y.atan2(rel.x);
                let dist = ((rel.x / iris.x).powi(2) + (rel.y / iris.y).powi(2)).sqrt();
                // Frequencies stay well under half the segment count to avoid blocky aliasing.
                let wobble = 0.07 * (31.0 * ang + 0.6 * anim).sin() + 0.035 * (47.0 * ang - 0.9 * anim).sin();
                let d = dist / breathe + wobble * dist.min(1.0);
                let mut col = gradient(&stops, d.max(0.0));
                // Bright fibres radiating from the pupil.
                let fibre = ((29.0 * ang + 0.4 * anim).sin() * (13.0 * ang - 0.7 * anim).sin()).max(0.0);
                col = lerp(col, p.eye_iris_bright, fibre * 0.32 * (1.0 - smoothstep(0.15, 0.95, dist)));
                col = lerp(col, p.eye_rim, smoothstep(0.72, 1.0, ring) * 0.9);
                col = lerp(col, Color32::BLACK, dim * 0.45);
                alpha_opaque(col, open1)
            });
        }

        // ── 4. white-hot halo + slit pupil ────────────────────────────────
        let lid_at = (1.0 - (self.gaze.x / a).powi(2)).max(0.0);
        let ph = (128.0 * s).min(b * lid_at * 0.88);
        let pw = 13.0 * s * (1.0 + 0.55 * self.dilation);
        if ph > 1.0 {
            radial(
                painter,
                pupil_c,
                |th| vec2(th.cos() * pw * 2.8, th.sin() * ph * 1.06),
                64,
                &[
                    (0.0, alpha(p.eye_core_hot, 0.85 * presence)),
                    (0.45, alpha(p.eye_core_hot, 0.40 * presence)),
                    (1.0, Color32::TRANSPARENT),
                ],
            );
            if let Some(tex) = &self.art.pupil {
                painter.image(tex.id(), Rect::from_center_size(pupil_c, vec2(pw * 3.6, ph * 2.0)), full_uv(), alpha(Color32::WHITE, open1));
            } else {
                let slit = |th: f32| vec2(th.cos() * th.cos().abs() * pw, th.sin() * ph);
                radial(
                    painter,
                    pupil_c,
                    slit,
                    64,
                    &[(0.0, alpha(p.eye_pupil, open1)), (0.86, alpha(p.eye_pupil, open1)), (1.0, alpha(p.eye_pupil, 0.6 * open1))],
                );
            }
        }

        // ── 5. lid outline ────────────────────────────────────────────────
        let outline: Vec<Pos2> = (0..120).map(|i| c + almond(i as f32 / 120.0 * TAU)).collect();
        painter.add(PathShape::closed_line(outline.clone(), Stroke::new(5.0 * s, alpha(p.eye_flame_tip, 0.10 * presence))));
        painter.add(PathShape::closed_line(outline, Stroke::new(1.4 * s, alpha(p.eye_flame_tip, 0.55 * presence))));

        // ── 6. sparks ─────────────────────────────────────────────────────
        self.paint_sparks(painter, p, f, dt, anim, presence, a, b_full);
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_sparks(&mut self, painter: &Painter, p: &Palette, f: &EyeFrame, dt: f32, anim: f32, presence: f32, a: f32, b_full: f32) {
        if !(f.sparks && f.animate) {
            self.sparks.clear();
            return;
        }
        let s = f.scale;
        if presence > 0.4 {
            self.spark_accum += dt * 16.0;
            while self.spark_accum >= 1.0 && self.sparks.len() < 70 {
                self.spark_accum -= 1.0;
                let th = self.rand() * TAU;
                let rr = 0.75 + 0.45 * self.rand();
                let spark = Spark {
                    pos: vec2(th.cos() * a * rr, th.sin() * b_full * 1.1 * rr - b_full * 0.25),
                    vel: vec2((self.rand() - 0.5) * 24.0 * s, -(22.0 + 38.0 * self.rand()) * s),
                    life: 0.0,
                    max_life: 1.2 + 1.5 * self.rand(),
                    size: (0.9 + 1.5 * self.rand()) * s,
                    warmth: self.rand(),
                    phase: self.rand() * TAU,
                };
                self.sparks.push(spark);
            }
        }
        for sp in &mut self.sparks {
            sp.life += dt;
            sp.vel.x += (anim * 3.0 + sp.phase).sin() * 6.0 * s * dt;
            sp.pos += sp.vel * dt;
        }
        self.sparks.retain(|sp| sp.life < sp.max_life);
        for sp in &self.sparks {
            let fade = (1.0 - sp.life / sp.max_life) * (sp.life * 4.0).min(1.0) * presence;
            let col = lerp(p.eye_flame_tip, p.eye_core_hot, sp.warmth);
            painter.circle_filled(f.center + sp.pos, sp.size, alpha(col, fade * 0.9));
        }
    }
}

fn full_uv() -> Rect {
    Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0))
}

fn alpha_opaque(c: Color32, a: f32) -> Color32 {
    if a >= 0.999 { c } else { c.gamma_multiply(a.clamp(0.0, 1.0)) }
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn gradient(stops: &[(f32, Color32)], x: f32) -> Color32 {
    if x <= stops[0].0 {
        return stops[0].1;
    }
    for w in stops.windows(2) {
        let (t0, c0) = w[0];
        let (t1, c1) = w[1];
        if x <= t1 {
            return lerp(c0, c1, (x - t0) / (t1 - t0));
        }
    }
    stops[stops.len() - 1].1
}

/// Concentric rings of `shape(θ) * t` coloured by `stops` (t, colour), t from 0 (centre) to 1.
fn radial(painter: &Painter, center: Pos2, shape: impl Fn(f32) -> Vec2, segs: usize, stops: &[(f32, Color32)]) {
    let dirs: Vec<Vec2> = (0..segs).map(|i| shape(i as f32 / segs as f32 * TAU)).collect();
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, stops[0].1);
    let mut prev_ring: Option<u32> = None;
    for &(t, col) in stops.iter().filter(|(t, _)| *t > 0.0) {
        let base = mesh.vertices.len() as u32;
        for d in &dirs {
            mesh.colored_vertex(center + *d * t, col);
        }
        let n = segs as u32;
        for i in 0..n {
            let j = (i + 1) % n;
            match prev_ring {
                None => mesh.add_triangle(0, base + i, base + j),
                Some(pb) => {
                    mesh.add_triangle(pb + i, base + i, base + j);
                    mesh.add_triangle(pb + i, base + j, pb + j);
                }
            }
        }
        prev_ring = Some(base);
    }
    painter.add(Shape::mesh(mesh));
}

/// Polar mesh over `shape` with `rings` subdivisions and a per-vertex colour function
/// `color(ring_t, world_pos)`.
fn polar(painter: &Painter, center: Pos2, shape: impl Fn(f32) -> Vec2, segs: usize, rings: usize, color: impl Fn(f32, Pos2) -> Color32) {
    let dirs: Vec<Vec2> = (0..segs).map(|i| shape(i as f32 / segs as f32 * TAU)).collect();
    let mut mesh = Mesh::default();
    mesh.colored_vertex(center, color(0.0, center));
    let n = segs as u32;
    for r in 1..=rings {
        let t = r as f32 / rings as f32;
        let base = mesh.vertices.len() as u32;
        for d in &dirs {
            let pos = center + *d * t;
            mesh.colored_vertex(pos, color(t, pos));
        }
        for i in 0..n {
            let j = (i + 1) % n;
            if r == 1 {
                mesh.add_triangle(0, base + i, base + j);
            } else {
                let pb = base - n;
                mesh.add_triangle(pb + i, base + i, base + j);
                mesh.add_triangle(pb + i, base + j, pb + j);
            }
        }
    }
    painter.add(Shape::mesh(mesh));
}

fn load_art(ctx: &egui::Context) -> Art {
    let mut art = Art::default();
    for dir in paths::eye_asset_dirs() {
        let load = |name: &str| -> Option<TextureHandle> {
            let path = dir.join(name);
            let bytes = std::fs::read(&path).ok()?;
            match image::load_from_memory(&bytes) {
                Ok(img) => {
                    let rgba = img.to_rgba8();
                    let size = [rgba.width() as usize, rgba.height() as usize];
                    let color = egui::ColorImage::from_rgba_unmultiplied(size, rgba.as_raw());
                    log::info!("loaded Eye artwork {}", path.display());
                    Some(ctx.load_texture(format!("eye:{name}"), color, TextureOptions::LINEAR))
                }
                Err(e) => {
                    log::warn!("could not decode {}: {e}", path.display());
                    None
                }
            }
        };
        if art.aura.is_none() {
            art.aura = load("aura.png");
        }
        if art.iris.is_none() {
            art.iris = load("iris.png");
        }
        if art.pupil.is_none() {
            art.pupil = load("pupil.png");
        }
    }
    art
}
