//! macOS title bars for windows that do not draw their own: X11 windows without CSD and Wayland
//! windows that took server-side decorations (xdg-decoration): traffic lights on the
//! left (close, minimise, zoom; their glyphs show while the pointer is over them) and the title
//! in the middle. Painted with tiny-skia into a texture, cached per look.

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use smithay::{
    desktop::Window,
    utils::{Logical, Point, Rectangle},
};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Transform};

use crate::Lumen;

/// Bar height in logical px (macOS Tahoe).
pub const HEIGHT: f64 = 32.0;
const LIGHT_X: [f64; 3] = [20.0, 40.0, 60.0];
const LIGHT_R: f64 = 6.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Close,
    Minimize,
    Zoom,
    Bar,
}

/// Whether we draw a bar for `window`.
pub fn has_bar(window: &Window) -> bool {
    use smithay::reexports::wayland_protocols::xdg::{
        decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode, shell::server::xdg_toplevel::State,
    };
    if let Some(t) = window.toplevel() {
        let st = t.current_state();
        return st.decoration_mode == Some(Mode::ServerSide) && !st.states.contains(State::Fullscreen);
    }
    window
        .x11_surface()
        .is_some_and(|x| !x.is_override_redirect() && !x.is_decorated() && !x.is_fullscreen())
}

/// The title shown in a window's bar.
pub fn title(window: &Window) -> String {
    if let Some(x) = window.x11_surface() {
        return x.title();
    }
    window
        .toplevel()
        .and_then(|t| {
            smithay::wayland::compositor::with_states(t.wl_surface(), |s| {
                s.data_map.get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>().and_then(|d| d.lock().unwrap().title.clone())
            })
        })
        .unwrap_or_default()
}

/// Which part of a bar is at `rel` (bar-relative logical).
pub fn part_at(rel: Point<f64, Logical>) -> Part {
    for (i, cx) in LIGHT_X.iter().enumerate() {
        let (dx, dy) = (rel.x - cx, rel.y - HEIGHT / 2.0);
        if dx * dx + dy * dy <= (LIGHT_R + 3.0) * (LIGHT_R + 3.0) {
            return [Part::Close, Part::Minimize, Part::Zoom][i];
        }
    }
    Part::Bar
}

impl Lumen {
    /// The bar under `pos` (global logical), unless a window above covers that spot.
    pub fn titlebar_under(&self, pos: Point<f64, Logical>) -> Option<(Window, Part)> {
        for w in self.space.elements().rev() {
            let Some(loc) = self.space.element_location(w) else {
                continue;
            };
            let size = w.geometry().size;
            let body = Rectangle::<i32, Logical>::new(loc, size).to_f64();
            if has_bar(w) {
                let bar = Rectangle::<f64, Logical>::new((loc.x as f64, loc.y as f64 - HEIGHT).into(), (size.w as f64, HEIGHT).into());
                if bar.contains(pos) {
                    return Some((w.clone(), part_at(pos - bar.loc)));
                }
            }
            if body.contains(pos) {
                return None;
            }
        }
        None
    }

    /// A press on a bar: lights act, the rest drags the window.
    pub fn titlebar_press(&mut self, window: Window, part: Part, button: u32, at: Point<f64, Logical>) {
        let x11 = window.x11_surface().cloned();
        let toplevel = window.toplevel().cloned();
        self.focus_window(&window);
        match part {
            Part::Close => {
                if let Some(x) = &x11 {
                    let _ = x.close();
                } else if let Some(t) = &toplevel {
                    t.send_close();
                }
            }
            Part::Minimize => {
                use smithay::wayland::seat::WaylandFocus;
                if let Some(s) = window.wl_surface() {
                    let s = s.into_owned();
                    self.minimize(&s);
                }
            }
            Part::Zoom => {
                if let Some(x) = &x11 {
                    let on = !x.is_maximized();
                    self.x11_set_tiled(x, crate::xwayland::Tile::Maximized, on);
                } else if let Some(t) = &toplevel {
                    use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
                    let on = !t.current_state().states.contains(State::Maximized);
                    let s = t.wl_surface().clone();
                    self.set_maximized(&s, on);
                }
            }
            Part::Bar if self.bar_double_click(&window) => {
                // Double click: zoom, as the green button.
                self.titlebar_press(window, Part::Zoom, button, at);
                return;
            }
            Part::Bar => {
                let pointer = self.seat.get_pointer().unwrap();
                let Some(loc) = self.space.element_location(&window) else {
                    return;
                };
                let start_data = smithay::input::pointer::GrabStartData { focus: None, button, location: at };
                let grab = crate::grabs::MoveSurfaceGrab::new(start_data, window, loc);
                pointer.set_grab(self, grab, smithay::utils::SERIAL_COUNTER.next_serial(), smithay::input::pointer::Focus::Clear);
            }
        }
        self.queue_redraw();
    }
}

/// What a bar looks like; equal looks share a texture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Look {
    pub title: String,
    pub width: u32,
    pub height: u32,
    pub scale_milli: u32,
    pub focused: bool,
    pub hover: bool,
}

fn font() -> Option<&'static FontArc> {
    static FONT: std::sync::OnceLock<Option<FontArc>> = std::sync::OnceLock::new();
    FONT.get_or_init(|| {
        ["Inter:semibold", "Geist:semibold", "Geist:bold", "sans:bold"].iter().find_map(|f| {
            let out = std::process::Command::new("fc-match").args(["-f", "%{file}", f]).output().ok()?;
            let data = std::fs::read(String::from_utf8(out.stdout).ok()?.trim()).ok()?;
            FontArc::try_from_vec(data).ok()
        })
    })
    .as_ref()
}

fn paint(r: f32, g: f32, b: f32, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (a * 255.0) as u8);
    p.anti_alias = true;
    p
}

/// RGBA (premultiplied) pixels of a bar `look.width` x `look.height` px, top corners rounded
/// by `radius` px.
pub fn render(look: &Look, radius: f32) -> Option<Pixmap> {
    let s = look.scale_milli as f32 / 1000.0;
    let (w, h) = (look.width as f32, look.height as f32);
    let mut pm = Pixmap::new(look.width.max(1), look.height.max(1))?;
    // Body with rounded top corners.
    let mut pb = PathBuilder::new();
    let r = radius.min(h).min(w / 2.0);
    let k = 0.5523 * r;
    pb.move_to(0.0, h);
    pb.line_to(0.0, r);
    pb.cubic_to(0.0, r - k, r - k, 0.0, r, 0.0);
    pb.line_to(w - r, 0.0);
    pb.cubic_to(w - r + k, 0.0, w, r - k, w, r);
    pb.line_to(w, h);
    pb.close();
    let bg = if look.focused { (0.165, 0.165, 0.175) } else { (0.14, 0.14, 0.15) };
    pm.fill_path(&pb.finish()?, &paint(bg.0, bg.1, bg.2, 1.0), FillRule::Winding, Transform::identity(), None);
    // Hairline under the bar.
    if let Some(rect) = tiny_skia::Rect::from_xywh(0.0, h - s.max(1.0), w, s.max(1.0)) {
        pm.fill_rect(rect, &paint(0.0, 0.0, 0.0, 0.45), Transform::identity(), None);
    }
    // Traffic lights.
    let colours = [(1.0, 0.373, 0.341), (0.996, 0.737, 0.18), (0.157, 0.784, 0.251)];
    for (i, cx) in LIGHT_X.iter().enumerate() {
        let (cx, cy, rr) = (*cx as f32 * s, h / 2.0, LIGHT_R as f32 * s);
        let c = if look.focused || look.hover { colours[i] } else { (0.30, 0.30, 0.32) };
        if let Some(circle) = PathBuilder::from_circle(cx, cy, rr) {
            pm.fill_path(&circle, &paint(c.0, c.1, c.2, 1.0), FillRule::Winding, Transform::identity(), None);
        }
        if look.hover {
            let g = 2.8 * s;
            let mut pb = PathBuilder::new();
            match i {
                0 => {
                    pb.move_to(cx - g, cy - g);
                    pb.line_to(cx + g, cy + g);
                    pb.move_to(cx + g, cy - g);
                    pb.line_to(cx - g, cy + g);
                }
                1 => {
                    pb.move_to(cx - g - 0.6 * s, cy);
                    pb.line_to(cx + g + 0.6 * s, cy);
                }
                _ => {
                    pb.move_to(cx - g - 0.4 * s, cy);
                    pb.line_to(cx + g + 0.4 * s, cy);
                    pb.move_to(cx, cy - g - 0.4 * s);
                    pb.line_to(cx, cy + g + 0.4 * s);
                }
            }
            if let Some(path) = pb.finish() {
                let stroke = tiny_skia::Stroke { width: 1.3 * s, line_cap: tiny_skia::LineCap::Round, ..Default::default() };
                pm.stroke_path(&path, &paint(0.25, 0.08, 0.05, 0.8), &stroke, Transform::identity(), None);
            }
        }
    }
    // Title, centred, ellipsised to stay clear of the lights.
    if let Some(font) = font() {
        let size = 13.0 * s;
        let f = font.as_scaled(PxScale::from(size));
        let width_of = |t: &str| t.chars().map(|c| f.h_advance(f.glyph_id(c))).sum::<f32>();
        let max = w - 2.0 * (80.0 * s);
        let mut title = look.title.clone();
        if width_of(&title) > max {
            while !title.is_empty() && width_of(&format!("{title}…")) > max {
                title.pop();
            }
            title.push('…');
        }
        let tw = width_of(&title);
        let mut x = (w - tw) / 2.0;
        let base = h / 2.0 + 4.5 * s;
        let a = if look.focused { 0.86 } else { 0.5 };
        let data = pm.data_mut();
        for c in title.chars() {
            let id = f.glyph_id(c);
            let glyph = id.with_scale_and_position(size, ab_glyph::point(x, base));
            x += f.h_advance(id);
            let Some(outline) = font.outline_glyph(glyph) else {
                continue;
            };
            let b = outline.px_bounds();
            outline.draw(|gx, gy, cov| {
                let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if px < 0 || py < 0 || px >= look.width as i32 || py >= look.height as i32 {
                    return;
                }
                let i = ((py as u32 * look.width + px as u32) * 4) as usize;
                let src = cov * a;
                for ch in 0..3 {
                    let d = data[i + ch] as f32 / 255.0;
                    data[i + ch] = ((src + d * (1.0 - src)) * 255.0) as u8;
                }
                let d = data[i + 3] as f32 / 255.0;
                data[i + 3] = ((src + d * (1.0 - src)) * 255.0) as u8;
            });
        }
    }
    Some(pm)
}
