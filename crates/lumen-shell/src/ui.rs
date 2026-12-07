//! Drawing: a premultiplied RGBA canvas in logical units, text, and icons.

use std::path::Path;

use ab_glyph::{Font as _, FontArc, PxScale, ScaleFont};
use resvg::tiny_skia::{self, FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Rect, Transform};

pub type Color = [f32; 4];

pub const WHITE: Color = [1.0, 1.0, 1.0, 1.0];

pub struct Font {
    font: FontArc,
}

impl Font {
    /// Loads the font fontconfig picks for `family` ("Geist:bold"). The UI face (asked for as
    /// Geist) is Inter when installed: the free face closest to macOS's SF Pro.
    pub fn load(family: &str) -> Option<Font> {
        if let Some(rest) = family.strip_prefix("Geist") {
            let inter = format!("Inter{rest}");
            if let Some(f) = Self::matching(&inter, "Inter") {
                return Some(f);
            }
        }
        Self::matching(family, "")
    }

    /// The fontconfig match for `pattern`, if its file name contains `want`.
    fn matching(pattern: &str, want: &str) -> Option<Font> {
        let out = std::process::Command::new("fc-match").args(["-f", "%{file}", pattern]).output().ok()?;
        let path = String::from_utf8(out.stdout).ok()?;
        if !path.contains(want) {
            return None;
        }
        let data = std::fs::read(path.trim()).ok()?;
        Some(Font { font: FontArc::try_from_vec(data).ok()? })
    }

    pub fn width(&self, text: &str, size: f32) -> f32 {
        let f = self.font.as_scaled(PxScale::from(size));
        let mut w = 0.0;
        let mut prev = None;
        for c in text.chars() {
            let id = f.glyph_id(c);
            if let Some(p) = prev {
                w += f.kern(p, id);
            }
            w += f.h_advance(id);
            prev = Some(id);
        }
        w
    }

    pub fn ascent(&self, size: f32) -> f32 {
        self.font.as_scaled(PxScale::from(size)).ascent()
    }
}

/// A canvas in logical units over a pixmap of `scale` px per unit.
pub struct Canvas {
    pub pixmap: Pixmap,
    pub scale: f32,
}

impl Canvas {
    pub fn new(w: u32, h: u32, scale: u32) -> Canvas {
        Canvas { pixmap: Pixmap::new((w * scale).max(1), (h * scale).max(1)).unwrap(), scale: scale as f32 }
    }

    fn paint(color: Color) -> Paint<'static> {
        let mut paint = Paint::default();
        paint.set_color_rgba8(
            (color[0] * 255.0) as u8,
            (color[1] * 255.0) as u8,
            (color[2] * 255.0) as u8,
            (color[3] * 255.0) as u8,
        );
        paint.anti_alias = true;
        paint
    }

    pub fn rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
        let s = self.scale;
        fill_rrect(&mut self.pixmap, x * s, y * s, w * s, h * s, r * s, color);
    }

    pub fn circle(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        let s = self.scale;
        if let Some(path) = PathBuilder::from_circle(cx * s, cy * s, r * s) {
            self.pixmap.fill_path(&path, &Self::paint(color), FillRule::Winding, Transform::identity(), None);
        }
    }

    pub fn ring(&mut self, cx: f32, cy: f32, r: f32, width: f32, color: Color) {
        let s = self.scale;
        if let Some(path) = PathBuilder::from_circle(cx * s, cy * s, r * s) {
            let stroke = tiny_skia::Stroke { width: width * s, ..Default::default() };
            self.pixmap.stroke_path(&path, &Self::paint(color), &stroke, Transform::identity(), None);
        }
    }

    /// Strokes a polyline with round caps and joins.
    pub fn polyline(&mut self, pts: &[(f32, f32)], width: f32, color: Color) {
        let s = self.scale;
        let mut pb = PathBuilder::new();
        for (i, &(x, y)) in pts.iter().enumerate() {
            if i == 0 {
                pb.move_to(x * s, y * s);
            } else {
                pb.line_to(x * s, y * s);
            }
        }
        if let Some(path) = pb.finish() {
            let stroke = tiny_skia::Stroke {
                width: width * s,
                line_cap: tiny_skia::LineCap::Round,
                line_join: tiny_skia::LineJoin::Round,
                ..Default::default()
            };
            self.pixmap.stroke_path(&path, &Self::paint(color), &stroke, Transform::identity(), None);
        }
    }

    /// Fills a polygon.
    pub fn polygon(&mut self, pts: &[(f32, f32)], color: Color) {
        let s = self.scale;
        let mut pb = PathBuilder::new();
        for (i, &(x, y)) in pts.iter().enumerate() {
            if i == 0 {
                pb.move_to(x * s, y * s);
            } else {
                pb.line_to(x * s, y * s);
            }
        }
        pb.close();
        if let Some(path) = pb.finish() {
            self.pixmap.fill_path(&path, &Self::paint(color), FillRule::Winding, Transform::identity(), None);
        }
    }

    /// Strokes a circular arc from `a0` to `a1` (radians, 0 = right, clockwise on screen).
    pub fn arc(&mut self, cx: f32, cy: f32, r: f32, a0: f32, a1: f32, width: f32, color: Color) {
        let n = (((a1 - a0).abs() * r) / 2.0).ceil().max(4.0) as usize;
        let pts: Vec<(f32, f32)> = (0..=n)
            .map(|i| {
                let a = a0 + (a1 - a0) * i as f32 / n as f32;
                (cx + r * a.cos(), cy + r * a.sin())
            })
            .collect();
        self.polyline(&pts, width, color);
    }

    /// Draws `text` with its baseline at `y`; returns the advance in logical units.
    pub fn text(&mut self, font: &Font, text: &str, x: f32, y: f32, size: f32, color: Color) -> f32 {
        let s = self.scale;
        let px = size * s;
        let f = font.font.as_scaled(PxScale::from(px));
        let (pw, ph) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let data = self.pixmap.data_mut();
        let mut caret = x * s;
        let mut prev = None;
        for c in text.chars() {
            let id = f.glyph_id(c);
            if let Some(p) = prev {
                caret += f.kern(p, id);
            }
            let glyph = id.with_scale_and_position(px, ab_glyph::point(caret, y * s));
            caret += f.h_advance(id);
            prev = Some(id);
            let Some(outline) = font.font.outline_glyph(glyph) else {
                continue;
            };
            let b = outline.px_bounds();
            outline.draw(|gx, gy, cov| {
                let (px_x, px_y) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px_x < 0 || px_y < 0 || px_x >= pw || px_y >= ph {
                    return;
                }
                let a = (color[3] * cov).clamp(0.0, 1.0);
                let i = ((px_y * pw + px_x) * 4) as usize;
                for (k, c) in color[..3].iter().enumerate() {
                    let d = data[i + k] as f32;
                    data[i + k] = (c * a * 255.0 + d * (1.0 - a)).round() as u8;
                }
                let d = data[i + 3] as f32;
                data[i + 3] = (a * 255.0 + d * (1.0 - a)).round() as u8;
            });
        }
        caret / s - x
    }

    /// Draws an image scaled into the square at (x, y) with side `size`.
    pub fn image(&mut self, img: &Pixmap, x: f32, y: f32, size: f32, opacity: f32) {
        let s = self.scale;
        let k = size * s / img.width().max(img.height()) as f32;
        let paint = PixmapPaint { opacity, quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        let t = Transform::from_row(k, 0.0, 0.0, k, x * s, y * s);
        self.pixmap.draw_pixmap(0, 0, img.as_ref(), &paint, t, None);
    }

    /// `image` with bilinear filtering: for frames in motion (bicubic costs several times more).
    pub fn image_fast(&mut self, img: &Pixmap, x: f32, y: f32, size: f32, opacity: f32) {
        let s = self.scale;
        let k = size * s / img.width().max(img.height()) as f32;
        let paint = PixmapPaint { opacity, quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
        let t = Transform::from_row(k, 0.0, 0.0, k, x * s, y * s);
        self.pixmap.draw_pixmap(0, 0, img.as_ref(), &paint, t, None);
    }

    /// Draws an already-sized `img` at device pixel (x, y), unscaled (a plain blend).
    pub fn blit(&mut self, img: &Pixmap, x: i32, y: i32, opacity: f32) {
        let paint = PixmapPaint { opacity, quality: tiny_skia::FilterQuality::Nearest, ..Default::default() };
        self.pixmap.draw_pixmap(x, y, img.as_ref(), &paint, Transform::identity(), None);
    }

    /// Draws `img` scaled to cover the whole canvas, centred.
    pub fn cover(&mut self, img: &Pixmap) {
        let (cw, ch) = (self.pixmap.width() as f32, self.pixmap.height() as f32);
        let k = (cw / img.width() as f32).max(ch / img.height() as f32);
        let (dx, dy) = ((cw - img.width() as f32 * k) / 2.0, (ch - img.height() as f32 * k) / 2.0);
        let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
        self.pixmap.draw_pixmap(0, 0, img.as_ref(), &paint, Transform::from_row(k, 0.0, 0.0, k, dx, dy), None);
    }

    /// A 1-px outline of a rounded rectangle.
    pub fn ring_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
        let s = self.scale;
        let Some(path) = rounded_rect_path(x * s + 0.5, y * s + 0.5, w * s - 1.0, h * s - 1.0, r * s) else {
            return;
        };
        let stroke = tiny_skia::Stroke { width: 1.0, ..Default::default() };
        self.pixmap.stroke_path(&path, &Self::paint(color), &stroke, Transform::identity(), None);
    }

    /// Draws `img` cropped to a circle of radius `r` around (cx, cy).
    pub fn image_circle(&mut self, img: &Pixmap, cx: f32, cy: f32, r: f32) {
        let s = self.scale;
        let k = 2.0 * r * s / img.width().min(img.height()) as f32;
        let (iw, ih) = (img.width() as f32 * k, img.height() as f32 * k);
        let t = Transform::from_row(k, 0.0, 0.0, k, cx * s - iw / 2.0, cy * s - ih / 2.0);
        let Some(circle) = PathBuilder::from_circle(cx * s, cy * s, r * s) else {
            return;
        };
        let mut paint = tiny_skia::Paint::default();
        paint.anti_alias = true;
        paint.shader = tiny_skia::Pattern::new(img.as_ref(), tiny_skia::SpreadMode::Pad, tiny_skia::FilterQuality::Bicubic, 1.0, t);
        self.pixmap.fill_path(&circle, &paint, FillRule::Winding, Transform::identity(), None);
    }

    /// Draws `img` stretched over (x, y, w, h), clipped to corners of radius `r`.
    pub fn image_rounded(&mut self, img: &Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32) {
        let s = self.scale;
        let (kx, ky) = (w * s / img.width() as f32, h * s / img.height() as f32);
        let t = Transform::from_row(kx, 0.0, 0.0, ky, x * s, y * s);
        let Some(path) = rounded_rect_path(x * s, y * s, w * s, h * s, r * s) else {
            return;
        };
        let mut paint = tiny_skia::Paint::default();
        paint.anti_alias = true;
        paint.shader = tiny_skia::Pattern::new(img.as_ref(), tiny_skia::SpreadMode::Pad, tiny_skia::FilterQuality::Bilinear, 1.0, t);
        self.pixmap.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }

    /// Fills the whole canvas.
    /// Fades everything drawn so far to `k` (0..1) of its opacity: the pixmap is
    /// premultiplied, so every channel scales.
    pub fn fade(&mut self, k: f32) {
        let k = k.clamp(0.0, 1.0);
        if k >= 1.0 {
            return;
        }
        let m = (k * 256.0) as u32;
        for b in self.pixmap.data_mut() {
            *b = ((*b as u32 * m) >> 8) as u8;
        }
    }

    pub fn fill(&mut self, color: Color) {
        let (w, h) = (self.pixmap.width() as f32 / self.scale, self.pixmap.height() as f32 / self.scale);
        self.rounded_rect(0.0, 0.0, w, h, 0.0, color);
    }

    /// Bytes for wl_shm ARGB8888 (little-endian BGRA, premultiplied).
    pub fn write_argb(&self, out: &mut [u8]) {
        for (dst, src) in out.chunks_exact_mut(4).zip(self.pixmap.data().chunks_exact(4)) {
            dst[0] = src[2];
            dst[1] = src[1];
            dst[2] = src[0];
            dst[3] = src[3];
        }
    }
}

pub fn rounded_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let mut pb = PathBuilder::new();
    if r <= 0.0 {
        return Some(PathBuilder::from_rect(Rect::from_xywh(x, y, w, h)?));
    }
    // Quadratic-ish corners via cubic arcs.
    let k = 0.5523 * r;
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.cubic_to(x + w - r + k, y, x + w, y + r - k, x + w, y + r);
    pb.line_to(x + w, y + h - r);
    pb.cubic_to(x + w, y + h - r + k, x + w - r + k, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.cubic_to(x + r - k, y + h, x, y + h - r + k, x, y + h - r);
    pb.line_to(x, y + r);
    pb.cubic_to(x, y + r - k, x + r - k, y, x + r, y);
    pb.close();
    pb.finish()
}

/// Loads an SVG or PNG icon rendered at `px` square.
pub fn load_icon(path: &Path, px: u32) -> Option<Pixmap> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if ext == "svg" || ext == "svgz" {
        let data = std::fs::read(path).ok()?;
        let tree = resvg::usvg::Tree::from_data(&data, &resvg::usvg::Options::default()).ok()?;
        let size = tree.size();
        let k = px as f32 / size.width().max(size.height());
        let mut pixmap = Pixmap::new(px, px)?;
        let dx = (px as f32 - size.width() * k) / 2.0;
        let dy = (px as f32 - size.height() * k) / 2.0;
        resvg::render(&tree, Transform::from_row(k, 0.0, 0.0, k, dx, dy), &mut pixmap.as_mut());
        Some(pixmap)
    } else {
        let img = image::open(path).ok()?.to_rgba8();
        let (w, h) = img.dimensions();
        let mut pixmap = Pixmap::new(w, h)?;
        for (dst, src) in pixmap.data_mut().chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
            let a = src[3] as u32;
            dst[0] = (src[0] as u32 * a / 255) as u8;
            dst[1] = (src[1] as u32 * a / 255) as u8;
            dst[2] = (src[2] as u32 * a / 255) as u8;
            dst[3] = src[3];
        }
        Some(pixmap)
    }
}


/// A solid rounded rectangle in device pixels. Pixels near the outline get coverage from the
/// rounded box's distance field; the solid inside of each row is an integer blend loop.
/// (tiny-skia's supersampled path fill costs about 12 ns a pixel; this about 1.)
pub fn fill_rrect(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, color: Color) {
    if w <= 0.0 || h <= 0.0 || color[3] <= 0.0 {
        return;
    }
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let (x1, y1) = (x + w, y + h);
    let row0 = (y.floor() as i32).max(0);
    let row1 = (y1.ceil() as i32).min(ph);
    let col0 = (x.floor() as i32).max(0);
    let col1 = (x1.ceil() as i32).min(pw);
    if row0 >= row1 || col0 >= col1 {
        return;
    }
    let a = color[3].clamp(0.0, 1.0);
    let src = [color[0] * a * 255.0, color[1] * a * 255.0, color[2] * a * 255.0, a * 255.0];
    let srci = src.map(|v| (v + 0.5) as u32);
    let inv = 255 - srci[3];
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let (hx, hy) = (w / 2.0 - r, h / 2.0 - r);
    let cover = |px: f32, py: f32| -> f32 {
        let qx = (px - cx).abs() - hx;
        let qy = (py - cy).abs() - hy;
        let (ox, oy) = (qx.max(0.0), qy.max(0.0));
        let d = (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r;
        (0.5 - d).clamp(0.0, 1.0)
    };
    // Rows (in full) and columns, from each side, that the outline can touch.
    let band = r.ceil() as i32 + 1;
    let data = pm.data_mut();
    for py in row0..row1 {
        let fy = py as f32 + 0.5;
        let base = (py * pw) as usize * 4;
        let edge_row = fy < y + r + 1.0 || fy > y1 - r - 1.0;
        // The span between the corners: covered by how much of this row is inside top..bottom.
        let (in0, in1) = if edge_row { (x + r, x1 - r) } else { (x, x1) };
        let (in0, in1) = ((in0.ceil() as i32).clamp(col0, col1), (in1.floor() as i32).clamp(col0, col1));
        let vcov = ((py as f32 + 1.0).min(y1) - (py as f32).max(y)).clamp(0.0, 1.0);
        let _ = band;
        // Outline pixels: the whole row near the top and bottom, else the two ends.
        let edge = |px: i32, data: &mut [u8]| {
            let cov = cover(px as f32 + 0.5, fy);
            if cov <= 0.0 {
                return;
            }
            let i = base + px as usize * 4;
            let k = 1.0 - src[3] * cov / 255.0;
            for c in 0..4 {
                data[i + c] = (src[c] * cov + data[i + c] as f32 * k + 0.5).min(255.0) as u8;
            }
        };
        for px in col0..in0 {
            edge(px, data);
        }
        for px in in1.max(in0)..col1 {
            edge(px, data);
        }
        if in1 > in0 && vcov < 0.999 {
            let span = &mut data[base + in0 as usize * 4..base + in1 as usize * 4];
            let k = 1.0 - src[3] * vcov / 255.0;
            for d in span.chunks_exact_mut(4) {
                for c in 0..4 {
                    d[c] = (src[c] * vcov + d[c] as f32 * k + 0.5).min(255.0) as u8;
                }
            }
        } else if in1 > in0 {
            let span = &mut data[base + in0 as usize * 4..base + in1 as usize * 4];
            for d in span.chunks_exact_mut(4) {
                for c in 0..4 {
                    let v = d[c] as u32 * inv;
                    d[c] = (srci[c] + ((v + 128 + ((v + 128) >> 8)) >> 8)) as u8;
                }
            }
        }
    }
}

/// A `width`-pixel line just inside a rounded rectangle's outline (device pixels), its alpha per
/// pixel from `alpha`: the pixels near the outline only, coverage from the distance field.
#[allow(clippy::too_many_arguments)]
pub fn stroke_rrect(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, rgb: [f32; 3], alpha: impl Fn(f32, f32) -> f32) {
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let r = r.min(w / 2.0).min(h / 2.0).max(0.0);
    let (pw, ph) = (pm.width() as i32, pm.height() as i32);
    let (x1, y1) = (x + w, y + h);
    let (cx, cy) = (x + w / 2.0, y + h / 2.0);
    let (hx, hy) = (w / 2.0 - r, h / 2.0 - r);
    let sdf = |px: f32, py: f32| -> f32 {
        let qx = (px - cx).abs() - hx;
        let qy = (py - cy).abs() - hy;
        let (ox, oy) = (qx.max(0.0), qy.max(0.0));
        (ox * ox + oy * oy).sqrt() + qx.max(qy).min(0.0) - r
    };
    let reach = width + 1.5;
    let row0 = (y.floor() as i32).max(0);
    let row1 = (y1.ceil() as i32).min(ph);
    let col0 = (x.floor() as i32).max(0);
    let col1 = (x1.ceil() as i32).min(pw);
    let data = pm.data_mut();
    for py in row0..row1 {
        let fy = py as f32 + 0.5;
        let near_edge = fy < y + reach || fy > y1 - reach;
        let in_corner = fy < y + r + reach || fy > y1 - r - reach;
        // Columns to visit: the whole row along the top and bottom, else the two sides (wider
        // where the corners curve).
        let side = if in_corner { r + reach } else { reach };
        let ranges: [(i32, i32); 2] = if near_edge {
            [(col0, col1), (col1, col1)]
        } else {
            let a = ((x + side).ceil() as i32).min(col1);
            let b = ((x1 - side).floor() as i32).max(a).max(col0);
            [(col0, a), (b, col1)]
        };
        let base = (py * pw) as usize * 4;
        for (c0, c1) in ranges {
            for px in c0..c1 {
                let fx = px as f32 + 0.5;
                let d = sdf(fx, fy);
                let cov = (0.5 - d).clamp(0.0, 1.0) - (0.5 - (d + width)).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let a = alpha(fx, fy) * cov;
                if a <= 0.0 {
                    continue;
                }
                let i = base + px as usize * 4;
                let k = 1.0 - a;
                for c in 0..3 {
                    data[i + c] = (rgb[c] * a * 255.0 + data[i + c] as f32 * k + 0.5).min(255.0) as u8;
                }
                data[i + 3] = (a * 255.0 + data[i + 3] as f32 * k + 0.5).min(255.0) as u8;
            }
        }
    }
}

impl Canvas {
    /// A copy of the device-pixel rect (x, y, w, h) (clamped to the canvas).
    pub fn grab(&self, x: i32, y: i32, w: i32, h: i32) -> Option<(i32, i32, Pixmap)> {
        let (pw, ph) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let (x0, y0) = (x.max(0), y.max(0));
        let (x1, y1) = ((x + w).min(pw), (y + h).min(ph));
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let mut out = Pixmap::new((x1 - x0) as u32, (y1 - y0) as u32)?;
        let row = (x1 - x0) as usize * 4;
        let src = self.pixmap.data();
        let dst = out.data_mut();
        for r in 0..(y1 - y0) as usize {
            let si = ((y0 as usize + r) * pw as usize + x0 as usize) * 4;
            dst[r * row..(r + 1) * row].copy_from_slice(&src[si..si + row]);
        }
        Some((x0, y0, out))
    }

    /// Puts a `grab` back (a plain copy: the place must be empty or meant to be replaced).
    pub fn put(&mut self, x0: i32, y0: i32, img: &Pixmap) {
        let pw = self.pixmap.width() as usize;
        let row = img.width() as usize * 4;
        if x0 < 0 || y0 < 0 || x0 as usize + img.width() as usize > pw || y0 as usize + img.height() as usize > self.pixmap.height() as usize {
            return;
        }
        let src = img.data();
        let dst = self.pixmap.data_mut();
        for r in 0..img.height() as usize {
            let di = ((y0 as usize + r) * pw + x0 as usize) * 4;
            dst[di..di + row].copy_from_slice(&src[r * row..(r + 1) * row]);
        }
    }
}

/// `img` resampled (bicubic) to `px` square.
pub fn resized(img: &Pixmap, px: u32) -> Option<Pixmap> {
    let mut out = Pixmap::new(px.max(1), px.max(1))?;
    let k = px as f32 / img.width().max(img.height()) as f32;
    let paint = PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() };
    out.draw_pixmap(0, 0, img.as_ref(), &paint, Transform::from_row(k, 0.0, 0.0, k, 0.0, 0.0), None);
    Some(out)
}

impl Canvas {
    /// `put`, each byte scaled by `k` (a faded copy in one pass).
    pub fn put_scaled(&mut self, x0: i32, y0: i32, img: &Pixmap, k: f32) {
        let pw = self.pixmap.width() as usize;
        let row = img.width() as usize * 4;
        if x0 < 0 || y0 < 0 || x0 as usize + img.width() as usize > pw || y0 as usize + img.height() as usize > self.pixmap.height() as usize {
            return;
        }
        let m = (k.clamp(0.0, 1.0) * 256.0) as u16;
        let src = img.data();
        let dst = self.pixmap.data_mut();
        for r in 0..img.height() as usize {
            let di = ((y0 as usize + r) * pw + x0 as usize) * 4;
            for (d, s) in dst[di..di + row].iter_mut().zip(&src[r * row..(r + 1) * row]) {
                *d = ((*s as u16 * m) >> 8) as u8;
            }
        }
    }

    /// Blends the (sw, sh) rect of `src` at (sx, sy) over this canvas at (dx, dy), at `opacity`
    /// (premultiplied source-over; both in device pixels, clipped to both).
    #[allow(clippy::too_many_arguments)]
    pub fn blend_from(&mut self, src: &Pixmap, sx: i32, sy: i32, dx: i32, dy: i32, w: i32, h: i32, opacity: f32) {
        let o = (opacity.clamp(0.0, 1.0) * 256.0) as u32;
        if o == 0 {
            return;
        }
        let (spw, sph) = (src.width() as i32, src.height() as i32);
        let (dpw, dph) = (self.pixmap.width() as i32, self.pixmap.height() as i32);
        let w = w.min(spw - sx).min(dpw - dx);
        let h = h.min(sph - sy).min(dph - dy);
        if w <= 0 || h <= 0 || sx < 0 || sy < 0 || dx < 0 || dy < 0 {
            return;
        }
        let sd = src.data();
        let dd = self.pixmap.data_mut();
        for r in 0..h {
            let si = (((sy + r) * spw + sx) * 4) as usize;
            let di = (((dy + r) * dpw + dx) * 4) as usize;
            let (s, d) = (&sd[si..si + w as usize * 4], &mut dd[di..di + w as usize * 4]);
            for (sp, dp) in s.chunks_exact(4).zip(d.chunks_exact_mut(4)) {
                if sp[3] == 0 {
                    continue;
                }
                // x/255 as (x + 128) * 257 >> 16: no divisions in the inner loop.
                let sa = (sp[3] as u32 * o) >> 8;
                let inv = 255 - sa;
                for c in 0..4 {
                    let sv = (sp[c] as u32 * o) >> 8;
                    let t = dp[c] as u32 * inv + 128;
                    dp[c] = (sv + ((t + (t >> 8)) >> 8)).min(255) as u8;
                }
            }
        }
    }
}
