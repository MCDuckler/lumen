//! Liquid Glass controls (macOS Tahoe): switches, sliders, segmented controls and buttons whose
//! moving parts turn into clear glass while held. The glass is a lens: it magnifies what is
//! drawn under it, bends it strongly at the rim, and catches light on its edge.
//!
//! Everything draws on a [`Canvas`] in logical units. Motion comes from [`Springs`], keyed by
//! the caller's ids; widgets redraw while `Springs::moving()`.

use std::{collections::HashMap, time::Instant};


use crate::ui::{Canvas, Color};

pub const ACCENT: Color = [0.04, 0.52, 1.0, 1.0];

/// A damped spring toward `target` (slight overshoot, like Tahoe's controls).
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub x: f32,
    pub v: f32,
    pub target: f32,
}

impl Spring {
    pub fn new(x: f32) -> Self {
        Spring { x, v: 0.0, target: x }
    }

    fn step(&mut self, dt: f32, stiffness: f32, damping: f32) {
        // Semi-implicit Euler in small steps: stable at any frame rate.
        let mut left = dt.min(0.1);
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let a = stiffness * (self.target - self.x) - damping * self.v;
            self.v += a * h;
            self.x += self.v * h;
            left -= h;
        }
        if self.settled() {
            self.x = self.target;
            self.v = 0.0;
        }
    }

    pub fn settled(&self) -> bool {
        (self.target - self.x).abs() < 0.001 && self.v.abs() < 0.01
    }
}

/// Springs by id, advanced once per frame by [`Springs::frame`].
#[derive(Debug, Default)]
pub struct Springs {
    map: HashMap<u64, Spring>,
    last: Option<Instant>,
}

impl Springs {
    /// Advances every spring by the time since the last frame.
    pub fn frame(&mut self) {
        let now = Instant::now();
        let dt = self.last.map(|l| (now - l).as_secs_f32()).unwrap_or(0.0);
        self.last = Some(now);
        for s in self.map.values_mut() {
            s.step(dt, 380.0, 26.0);
        }
    }

    /// The current value of spring `id`, now heading for `target` (created there).
    pub fn get(&mut self, id: u64, target: f32) -> f32 {
        let s = self.map.entry(id).or_insert_with(|| Spring::new(target));
        s.target = target;
        s.x
    }

    /// A spring with this id exists.
    pub fn has(&self, id: u64) -> bool {
        self.map.contains_key(&id)
    }

    /// The current value without touching the target (0 if unknown).
    pub fn peek(&self, id: u64) -> f32 {
        self.map.get(&id).map(|s| s.x).unwrap_or(0.0)
    }

    /// Set at once, no motion.
    pub fn snap(&mut self, id: u64, value: f32) {
        self.map.insert(id, Spring::new(value));
    }

    pub fn moving(&self) -> bool {
        self.map.values().any(|s| !s.settled())
    }
}

fn mix(a: Color, b: Color, t: f32) -> Color {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
}

/// Signed distance from `p` to a rounded box centred at the origin (half size `b`, radius `r`).
fn sdf(px: f32, py: f32, bx: f32, by: f32, r: f32) -> f32 {
    let qx = px.abs() - bx + r;
    let qy = py.abs() - by + r;
    let ox = qx.max(0.0);
    let oy = qy.max(0.0);
    (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
}

impl Canvas {
    /// A soft shadow under a rounded rectangle.
    pub fn soft_shadow(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, spread: f32, alpha: f32) {
        let n = 6;
        for i in (1..=n).rev() {
            let k = i as f32 / n as f32;
            let e = spread * k;
            self.rounded_rect(x - e, y - e + spread * 0.35, w + 2.0 * e, h + 2.0 * e, r + e, [0.0, 0.0, 0.0, alpha / n as f32 * (1.2 - k)]);
        }
    }

    /// A thin light-catching rim: bright on the top-left, fainter on the bottom-right.
    pub fn glass_rim(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, strength: f32) {
        let s = self.scale;
        // Alpha along the light direction: top-left bright, bottom-right a little.
        let stops = [(0.0, 0.85), (0.45, 0.12), (0.75, 0.08), (1.0, 0.45)];
        let (gx, gy) = (w * 0.6 * s, h * s);
        let len2 = gx * gx + gy * gy;
        let (ox, oy) = (x * s, y * s);
        let alpha = |px: f32, py: f32| -> f32 {
            let t = (((px - ox) * gx + (py - oy) * gy) / len2).clamp(0.0, 1.0);
            let mut a = stops[3].1;
            for w in stops.windows(2) {
                if t <= w[1].0 {
                    let f = (t - w[0].0) / (w[1].0 - w[0].0);
                    a = w[0].1 + (w[1].1 - w[0].1) * f;
                    break;
                }
            }
            (a * strength).clamp(0.0, 1.0)
        };
        crate::ui::stroke_rrect(&mut self.pixmap, x * s, y * s, w * s, h * s, r * s, s, [1.0, 1.0, 1.0], alpha);
    }

    /// Clear glass over (x, y, w, h): what is already drawn there is magnified by `zoom` in the
    /// middle and bent outward near the rim, lifted slightly, and edged with light. `alpha`
    /// fades the whole lens in (0 = untouched).
    pub fn glass_lens(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, zoom: f32, alpha: f32) {
        if alpha <= 0.0 || w <= 1.0 || h <= 1.0 {
            return;
        }
        let s = self.scale;
        let (pw, ph) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let (cx, cy) = ((x + w / 2.0) * s, (y + h / 2.0) * s);
        let (bx, by, rr) = (w / 2.0 * s, h / 2.0 * s, r.min(w / 2.0).min(h / 2.0) * s);
        // The rim band where light bends: about a third of the short side.
        let band = (bx.min(by) * 0.9).max(2.0);
        let x0 = ((x * s).floor() as i32 - 1).max(0);
        let y0 = ((y * s).floor() as i32 - 1).max(0);
        let x1 = (((x + w) * s).ceil() as i32 + 1).min(pw);
        let y1 = (((y + h) * s).ceil() as i32 + 1).min(ph);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        // Copy only what the lens can sample: its box plus the rim bend.
        let m = band.ceil() as i32 + 2;
        let (sx0, sy0) = ((x0 - m).max(0), (y0 - m).max(0));
        let (sx1, sy1) = ((x1 + m).min(pw), (y1 + m).min(ph));
        let sw = sx1 - sx0;
        let mut data = Vec::with_capacity((sw * (sy1 - sy0) * 4) as usize);
        for row in sy0..sy1 {
            let i = ((row * pw + sx0) * 4) as usize;
            data.extend_from_slice(&self.pixmap.data()[i..i + (sw * 4) as usize]);
        }
        let sample = |sx: f32, sy: f32| -> [f32; 4] {
            // Bilinear, clamped to the copied area.
            let sx = sx.clamp(sx0 as f32, (sx1 - 1) as f32);
            let sy = sy.clamp(sy0 as f32, (sy1 - 1) as f32);
            let (ix, iy) = (sx.floor() as i32, sy.floor() as i32);
            let (fx, fy) = (sx - ix as f32, sy - iy as f32);
            let mut out = [0.0; 4];
            for (dx, dy, wgt) in [(0, 0, (1.0 - fx) * (1.0 - fy)), (1, 0, fx * (1.0 - fy)), (0, 1, (1.0 - fx) * fy), (1, 1, fx * fy)] {
                let px = (ix + dx).min(sx1 - 1) - sx0;
                let py = (iy + dy).min(sy1 - 1) - sy0;
                let i = ((py * sw + px) * 4) as usize;
                for c in 0..4 {
                    out[c] += data[i + c] as f32 * wgt;
                }
            }
            out
        };
        let dst = self.pixmap.data_mut();
        for py in y0..y1 {
            for px in x0..x1 {
                let (lx, ly) = (px as f32 + 0.5 - cx, py as f32 + 0.5 - cy);
                let d = sdf(lx, ly, bx, by, rr);
                // Coverage with a 1-px anti-aliased edge.
                let cover = (0.5 - d).clamp(0.0, 1.0) * alpha;
                if cover <= 0.0 {
                    continue;
                }
                // Outward normal from the SDF gradient.
                let e = 0.5;
                let gx = sdf(lx + e, ly, bx, by, rr) - sdf(lx - e, ly, bx, by, rr);
                let gy = sdf(lx, ly + e, bx, by, rr) - sdf(lx, ly - e, bx, by, rr);
                let gl = (gx * gx + gy * gy).sqrt().max(1e-4);
                let (nx, ny) = (gx / gl, gy / gl);
                // 0 at the rim, 1 deep inside.
                let depth = (-d / band).clamp(0.0, 1.0);
                let bend = (1.0 - depth).powi(2);
                // Magnify the middle; near the rim, sample from further out (the edge bends the
                // world inward, the Liquid Glass look).
                let mut sx = cx + lx / zoom;
                let mut sy = cy + ly / zoom;
                sx += nx * bend * band * 0.9;
                sy += ny * bend * band * 0.9;
                let mut c = sample(sx, sy);
                // A little lift: glass is brighter than what is under it.
                let lift = 0.10 + 0.10 * bend;
                for ch in 0..3 {
                    c[ch] = c[ch] + (255.0 - c[ch]) * lift * (c[3] / 255.0) + 255.0 * lift * 0.35 * (1.0 - c[3] / 255.0);
                }
                c[3] = c[3] + (255.0 - c[3]) * (0.10 + 0.25 * bend);
                // Light on the rim: strongest facing up-left, a fainter bounce down-right.
                let facing = (-nx * 0.55 - ny * 0.83).max(0.0);
                let back = (nx * 0.55 + ny * 0.83).max(0.0) * 0.45;
                let rim = ((1.6 * s - (-d)) / (1.6 * s)).clamp(0.0, 1.0);
                let spec = (facing + back) * rim * 0.85 + bend.powi(3) * 0.06;
                for ch in 0..3 {
                    c[ch] += (255.0 - c[ch]) * spec;
                }
                c[3] += (255.0 - c[3]) * spec;
                let i = ((py * pw + px) * 4) as usize;
                for ch in 0..4 {
                    let v = dst[i + ch] as f32 * (1.0 - cover) + c[ch].min(255.0) * cover;
                    dst[i + ch] = v.round().clamp(0.0, 255.0) as u8;
                }
                // Keep premultiplication valid.
                let a = dst[i + 3];
                for ch in 0..3 {
                    dst[i + ch] = dst[i + ch].min(a);
                }
            }
        }
    }

    /// A Tahoe switch at (x, y), 40x24. `on` animates 0..1 (knob travel and track colour);
    /// `held` 0..1 turns the knob into a wider glass lens.
    pub fn liquid_switch(&mut self, x: f32, y: f32, on: f32, held: f32) {
        let (w, h) = (40.0, 24.0);
        let track = mix([0.55, 0.55, 0.6, 0.38], ACCENT, on.clamp(0.0, 1.0));
        self.rounded_rect(x, y, w, h, h / 2.0, track);
        let kh = h - 4.0 + held * 6.0;
        let kw = 26.0 + held * 10.0;
        let kx = x + 2.0 + (w - 4.0 - kw) * on;
        let ky = y + (h - kh) / 2.0;
        self.soft_shadow(kx, ky, kw, kh, kh / 2.0, 3.0, 0.22 * (1.0 - held * 0.6));
        self.glass_lens(kx, ky, kw, kh, kh / 2.0, 1.25, held);
        if held < 1.0 {
            self.rounded_rect(kx, ky, kw, kh, kh / 2.0, [1.0, 1.0, 1.0, 1.0 - held]);
        }
        self.glass_rim(kx, ky, kw, kh, kh / 2.0, 0.4 + held * 0.6);
    }

    /// A Tahoe slider: track (x, cy) width `w`, fill to `value` 0..1. The thumb is a white
    /// capsule that swells into a glass lens while `held`.
    pub fn liquid_slider(&mut self, x: f32, cy: f32, w: f32, value: f32, held: f32) {
        let th = 6.0;
        let v = value.clamp(0.0, 1.0);
        self.rounded_rect(x, cy - th / 2.0, w, th, th / 2.0, [1.0, 1.0, 1.0, 0.18]);
        self.rounded_rect(x, cy - th / 2.0, (w * v).max(th), th, th / 2.0, ACCENT);
        let kw = 26.0 + held * 14.0;
        let kh = 18.0 + held * 10.0;
        let kx = x + w * v - kw / 2.0;
        let ky = cy - kh / 2.0;
        self.soft_shadow(kx, ky, kw, kh, kh / 2.0, 3.0, 0.25 * (1.0 - held * 0.6));
        self.glass_lens(kx, ky, kw, kh, kh / 2.0, 1.5, held);
        if held < 1.0 {
            self.rounded_rect(kx, ky, kw, kh, kh / 2.0, [1.0, 1.0, 1.0, 1.0 - held]);
        }
        self.glass_rim(kx, ky, kw, kh, kh / 2.0, 0.4 + held * 0.6);
    }

    /// The resting part of a segmented control's selection, drawn under the labels: a soft
    /// light pill that fades as the selection starts moving.
    pub fn liquid_selection_under(&mut self, x: f32, y: f32, w: f32, h: f32, moving: f32) {
        let m = moving.clamp(0.0, 1.0);
        self.rounded_rect(x, y, w, h, h / 2.0, [1.0, 1.0, 1.0, 0.26 * (1.0 - m)]);
    }

    /// The moving part, drawn over the labels: while `moving` (0..1) a glass droplet,
    /// stretched a little, that magnifies the labels it slides over.
    pub fn liquid_selection(&mut self, x: f32, y: f32, w: f32, h: f32, moving: f32) {
        let m = moving.clamp(0.0, 1.0);
        let (sw, sh) = (w + 10.0 * m, h + 6.0 * m);
        let (sx, sy) = (x - 5.0 * m, y - 3.0 * m);
        self.glass_lens(sx, sy, sw, sh, sh / 2.0, 1.2, m);
        self.glass_rim(sx, sy, sw, sh, sh / 2.0, 0.35 + 0.65 * m);
    }

    /// A glass button face (x, y, w, h, r): faint fill, light rim, brighter when hovered and
    /// pressed in when `held`.
    pub fn liquid_button(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, hover: f32, held: f32) {
        let inset = held * 1.5;
        let (x, y, w, h) = (x + inset, y + inset, w - 2.0 * inset, h - 2.0 * inset);
        self.rounded_rect(x, y, w, h, r, [1.0, 1.0, 1.0, 0.10 + 0.06 * hover + 0.08 * held]);
        self.glass_rim(x, y, w, h, r, 0.5 + 0.3 * hover);
    }
}
