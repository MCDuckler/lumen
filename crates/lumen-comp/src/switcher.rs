//! The app switcher (Super+Tab, macOS Cmd+Tab): a glass panel of app icons in most-recently-used
//! order. Tab / Shift+Tab / arrows move, letting go of Super picks (all the app's windows come
//! up, the last used on top), Escape cancels, Q quits the selected app. Owned by the compositor so
//! it reacts instantly; a quick Super+Tab switches without the panel ever showing, as on macOS.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

use ab_glyph::{Font as _, FontArc, PxScale, ScaleFont};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, PixmapPaint, Transform};

use smithay::wayland::seat::WaylandFocus;

use crate::Lumen;

/// After this long the panel shows; a quicker switch never shows it.
pub const SHOW_AFTER: Duration = Duration::from_millis(130);
pub const ICON: f32 = 96.0;
pub const CELL: f32 = 124.0;
pub const PAD: f32 = 18.0;
pub const LABEL: f32 = 30.0;
pub const RADIUS: f32 = 30.0;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SwApp {
    /// The app id, or "#<id>" for a window without one.
    pub key: String,
    pub app_id: String,
    pub name: String,
    /// Its windows, most recently used first.
    pub ids: Vec<u32>,
}

#[derive(Debug)]
pub struct Switcher {
    pub apps: Vec<SwApp>,
    pub sel: usize,
    pub since: Instant,
}

impl Switcher {
    pub fn visible(&self) -> bool {
        self.since.elapsed() >= SHOW_AFTER
    }

    /// The panel's size in logical px.
    pub fn size(&self) -> (f32, f32) {
        (2.0 * PAD + CELL * self.apps.len() as f32, 2.0 * PAD + CELL + LABEL - 10.0)
    }
}

/// What the panel looks like; equal looks share a texture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Look {
    pub keys: Vec<String>,
    pub names: Vec<String>,
    pub sel: usize,
    pub scale_milli: u32,
}

impl Lumen {
    /// Apps in most-recently-used order: windows top of the stack first, then minimised ones.
    fn switcher_apps(&self) -> Vec<SwApp> {
        let mut order: Vec<u32> = Vec::new();
        for w in self.space.elements().collect::<Vec<_>>().into_iter().rev() {
            let Some(s) = w.wl_surface() else {
                continue;
            };
            if let Some(t) = self.shell.toplevels.iter().find(|t| t.surface == *s) {
                order.push(t.id);
            }
        }
        for t in &self.shell.toplevels {
            if !order.contains(&t.id) {
                order.push(t.id);
            }
        }
        let mut apps: Vec<SwApp> = Vec::new();
        for id in order {
            let Some(t) = self.shell.toplevels.iter().find(|t| t.id == id) else {
                continue;
            };
            let key = if t.app_id.is_empty() { format!("#{id}") } else { t.app_id.clone() };
            match apps.iter_mut().find(|a| a.key == key) {
                Some(a) => a.ids.push(id),
                None => apps.push(SwApp { key, app_id: t.app_id.clone(), name: app_name(&t.app_id, &t.title), ids: vec![id] }),
            }
        }
        apps
    }

    /// Super+Tab (dir 1) / Super+Shift+Tab (dir -1): open the switcher or move in it.
    pub fn switcher_step(&mut self, dir: i32) {
        if let Some(s) = &mut self.switcher {
            let n = s.apps.len() as i32;
            s.sel = (s.sel as i32 + dir).rem_euclid(n.max(1)) as usize;
        } else {
            let apps = self.switcher_apps();
            if apps.is_empty() {
                return;
            }
            let n = apps.len() as i32;
            // The first press goes to the previous app (index 1), as on macOS.
            let sel = if n == 1 { 0 } else if dir > 0 { 1 } else { (n - 1) as usize };
            // Frames keep coming until the panel shows (the renderer sees it pending).
            self.switcher = Some(Switcher { apps, sel, since: Instant::now() });
        }
        self.queue_redraw();
    }

    /// Super let go: bring the selected app forward, all its windows, the last used on top.
    pub fn switcher_commit(&mut self) {
        let Some(s) = self.switcher.take() else {
            return;
        };
        if let Some(app) = s.apps.get(s.sel) {
            for id in app.ids.iter().rev() {
                self.shell_activate(*id);
            }
        }
        self.queue_redraw();
    }

    pub fn switcher_cancel(&mut self) {
        self.switcher = None;
        self.queue_redraw();
    }

    /// Q in the switcher: quit the selected app, keep the switcher open.
    pub fn switcher_quit(&mut self) {
        let Some(app) = self.switcher.as_ref().and_then(|s| s.apps.get(s.sel)).cloned() else {
            return;
        };
        if let Some(id) = app.ids.first() {
            self.window_action(*id, lumen_protocols::server::lumen_shell_v1::Action::QuitApp);
        }
        if let Some(s) = &mut self.switcher {
            s.apps.retain(|a| a.key != app.key);
            if s.apps.is_empty() {
                self.switcher = None;
            } else {
                s.sel = s.sel.min(s.apps.len() - 1);
            }
        }
        self.queue_redraw();
    }

    /// The look of the panel now, if it shows.
    pub fn switcher_look(&self, scale: f64) -> Option<Look> {
        let s = self.switcher.as_ref().filter(|s| s.visible())?;
        Some(Look {
            keys: s.apps.iter().map(|a| a.app_id.clone()).collect(),
            names: s.apps.iter().map(|a| a.name.clone()).collect(),
            sel: s.sel,
            scale_milli: (scale * 1000.0).round() as u32,
        })
    }
}

fn desktop_apps() -> &'static Vec<lumen_shell::apps::App> {
    static APPS: OnceLock<Vec<lumen_shell::apps::App>> = OnceLock::new();
    APPS.get_or_init(lumen_shell::apps::all)
}

fn app_name(app_id: &str, title: &str) -> String {
    if let Some(a) = lumen_shell::apps::for_app_id(desktop_apps(), app_id) {
        return a.name.clone();
    }
    if app_id.is_empty() {
        return title.to_string();
    }
    lumen_shell::apps::pretty(app_id)
}

/// The app's icon at `px`, cached.
fn icon(app_id: &str, px: u32) -> Option<Pixmap> {
    static CACHE: OnceLock<Mutex<HashMap<(String, u32), Option<Pixmap>>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    if let Some(hit) = cache.lock().unwrap().get(&(app_id.to_string(), px)) {
        return hit.clone();
    }
    let pm = lumen_shell::apps::for_app_id(desktop_apps(), app_id)
        .and_then(|a| lumen_shell::apps::icon_path(a, px as u16))
        .and_then(|p| lumen_shell::ui::load_icon(&p, px));
    cache.lock().unwrap().insert((app_id.to_string(), px), pm.clone());
    pm
}

fn font() -> Option<&'static FontArc> {
    static FONT: OnceLock<Option<FontArc>> = OnceLock::new();
    FONT.get_or_init(|| {
        ["Geist:medium", "Geist", "sans"].iter().find_map(|f| {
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

fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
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

/// Draws `text` centred on `cx` at baseline `base`, white with alpha `a` (premultiplied over).
fn text(pm: &mut Pixmap, text: &str, cx: f32, base: f32, size: f32, max: f32, a: f32) {
    let Some(font) = font() else {
        return;
    };
    let f = font.as_scaled(PxScale::from(size));
    let width_of = |t: &str| t.chars().map(|c| f.h_advance(f.glyph_id(c))).sum::<f32>();
    let mut t = text.to_string();
    if width_of(&t) > max {
        while !t.is_empty() && width_of(&format!("{t}…")) > max {
            t.pop();
        }
        t.push('…');
    }
    let mut x = cx - width_of(&t) / 2.0;
    let (w, h) = (pm.width() as i32, pm.height() as i32);
    let data = pm.data_mut();
    for c in t.chars() {
        let id = f.glyph_id(c);
        let glyph = id.with_scale_and_position(size, ab_glyph::point(x, base));
        x += f.h_advance(id);
        let Some(outline) = font.outline_glyph(glyph) else {
            continue;
        };
        let b = outline.px_bounds();
        outline.draw(|gx, gy, cov| {
            let (px, py) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
            if px < 0 || py < 0 || px >= w || py >= h {
                return;
            }
            let i = ((py * w + px) * 4) as usize;
            let src = cov * a;
            for ch in 0..4 {
                let d = data[i + ch] as f32 / 255.0;
                data[i + ch] = ((src + d * (1.0 - src)) * 255.0).min(255.0) as u8;
            }
        });
    }
}

/// The panel's content (glass is drawn under it by the renderer): selection, icons, the
/// selected app's name.
pub fn render(look: &Look) -> Option<Pixmap> {
    let s = look.scale_milli as f32 / 1000.0;
    let n = look.keys.len() as f32;
    let (w, h) = (2.0 * PAD + CELL * n, 2.0 * PAD + CELL + LABEL - 10.0);
    let mut pm = Pixmap::new((w * s).ceil() as u32, (h * s).ceil() as u32)?;
    let t = Transform::from_scale(s, s);
    // The selected cell: a lighter rounded square, as on macOS.
    let sx = PAD + CELL * look.sel as f32;
    if let Some(p) = rounded(sx, PAD, CELL, CELL, 22.0) {
        pm.fill_path(&p, &paint(1.0, 1.0, 1.0, 0.16), FillRule::Winding, t, None);
        let stroke = tiny_skia::Stroke { width: 1.0, ..Default::default() };
        pm.stroke_path(&p, &paint(1.0, 1.0, 1.0, 0.22), &stroke, t, None);
    }
    let px = (ICON * s).round() as u32;
    for (i, key) in look.keys.iter().enumerate() {
        let x = PAD + CELL * i as f32 + (CELL - ICON) / 2.0;
        let y = PAD + (CELL - ICON) / 2.0;
        match icon(key, px) {
            Some(ic) => {
                let k = px as f32 / ic.width().max(1) as f32;
                pm.draw_pixmap(0, 0, ic.as_ref(), &PixmapPaint { quality: tiny_skia::FilterQuality::Bicubic, ..Default::default() }, Transform::from_row(k, 0.0, 0.0, k, x * s, y * s), None);
            }
            None => {
                // No icon: a plain glass tile with the first letter.
                if let Some(p) = rounded(x + 6.0, y + 6.0, ICON - 12.0, ICON - 12.0, 20.0) {
                    pm.fill_path(&p, &paint(0.35, 0.37, 0.42, 0.9), FillRule::Winding, t, None);
                }
                let letter: String = look.names[i].chars().next().map(|c| c.to_uppercase().collect()).unwrap_or_default();
                text(&mut pm, &letter, (x + ICON / 2.0) * s, (y + ICON / 2.0 + 15.0) * s, 42.0 * s, ICON * s, 0.9);
            }
        }
    }
    let name = &look.names[look.sel];
    let cx = (sx + CELL / 2.0) * s;
    text(&mut pm, name, cx.clamp(0.0, w * s), (PAD + CELL + 17.0) * s, 13.0 * s, 220.0 * s, 0.92);
    Some(pm)
}
