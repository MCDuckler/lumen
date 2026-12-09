//! lumen-dock: a macOS-style dock on glass.

use std::{collections::HashMap, time::Instant};

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    apps::{self, App},
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    liquid::{presets, Springs},
    ui::{load_icon, Canvas, Font},
};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, Layer};

// macOS dock proportions (pt): 48 tiles, ~9 padding, 6 between tiles, 8 above the screen edge.
const ICON: f32 = 48.0;
const PAD: f32 = 9.0;
const GAP: f32 = 6.0;
const SEP: f32 = 13.0;
const EDGE: i32 = 8;
const ICON_RADIUS: f32 = 0.2237; // squircle radius / icon size
/// Room above the dock for magnified icons and the name label (not part of the input region).
const TOP: f32 = 78.0;
/// Launch bounce: height, period, give up after.
const BOUNCE_H: f32 = 20.0;
const BOUNCE_T: f32 = 0.62;
const BOUNCE_MAX: f32 = 8.0;
const LABEL_H: f32 = 26.0;
/// Magnification: the size under the pointer, and how far (pt) the swell reaches either side.
const MAG: f32 = 1.55;
const MAG_R: f32 = 2.6 * ICON;
/// Spare width each side of the slab for magnified icons.
/// Room on each side for the swell: the most a cosine bump of radius MAG_R adds, all to one
/// side (pointer at an end), so the surface never has to resize while magnifying.
const SIDE: f32 = (MAG - 1.0) * MAG_R * 1.05;

/// An icon place in the dock. Apps that quit stay a moment as `leaving` while they shrink away.
#[derive(Clone)]
struct Slot {
    app: App,
    pinned: bool,
    leaving: bool,
}

/// Where things were drawn in the last frame (hit testing uses what the user sees).
#[derive(Default)]
struct Geo {
    /// slot index, x, width of the slot (icon centred in it)
    icons: Vec<(usize, f32, f32)>,
    slab_x: f32,
    slab_w: f32,
}

struct Dock {
    all: Vec<App>,
    pinned: Vec<App>,
    conf_mtime: Option<std::time::SystemTime>,
    icons: HashMap<String, Option<Pixmap>>,
    font: Font,
    slots: Vec<Slot>,
    /// Slots exist (first frame: no grow-in for everything).
    started: bool,
    geo: Geo,
    /// The pointer's x over the dock, for magnification.
    pointer: Option<f32>,
    born: std::time::Instant,
    /// Where it last was: the swell shrinks back around it after the pointer leaves.
    last_pointer: Option<f32>,
    magnify: bool,
    hover: Option<usize>,
    /// The last app hovered, so its label can fade out.
    label_app: Option<(usize, String)>,
    /// Apps launched from the dock that have no window yet.
    bouncing: HashMap<String, Instant>,
    /// The slot the left button went down on.
    pressed: Option<usize>,
    springs: Springs,
    /// Players that play now (desktop entry, identity), from a thread; and its version.
    playing: std::sync::Arc<std::sync::Mutex<(u64, Vec<lumen_shell::mpris::NowPlaying>)>>,
    playing_seen: u64,
    settings_mtime: Option<std::time::SystemTime>,
    /// Each slot's magnification in the last frame.
    scales: Vec<f32>,
    /// Icons resized to a device-pixel size: (app id, px).
    sized: HashMap<(String, u32), Pixmap>,
    /// (app id, window id) from the last draw.
    model_windows: Vec<(String, u32)>,
}

/// Spring ids per app: 1 hover, 2 press, 3 presence, 4 magnification, 5 running dot.
fn spring_id(app: &str, part: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    app.hash(&mut h);
    (h.finish() & !0xf) | part
}
const S_LABEL: u64 = 0xf00d_0001;
const S_SEP: u64 = 0xf00d_0002;

fn settings_conf() -> std::path::PathBuf {
    apps::dock_conf().with_file_name("settings.conf")
}

impl Dock {
    /// What should be in the dock now: kept apps, then running ones.
    fn items(&self, shell: &ShellModel) -> Vec<Slot> {
        let mut items: Vec<Slot> = self.pinned.iter().map(|a| Slot { app: a.clone(), pinned: true, leaving: false }).collect();
        for t in &shell.toplevels {
            let app = apps::for_app_id(&self.all, &t.app_id).cloned().unwrap_or_else(|| App {
                id: t.app_id.clone(),
                name: apps::pretty(&t.app_id),
                icon: Some(t.app_id.clone()),
                exec: None,
                wm_class: None,
                actions: Vec::new(),
            });
            if !items.iter().any(|i| i.app.id == app.id) {
                items.push(Slot { app, pinned: false, leaving: false });
            }
        }
        items
    }

    fn windows<'a>(&self, app: &App, shell: &'a ShellModel) -> Vec<&'a layer::Toplevel> {
        shell
            .toplevels
            .iter()
            .filter(|t| apps::for_app_id(&self.all, &t.app_id).map(|a| a.id.as_str()).unwrap_or(t.app_id.as_str()) == app.id)
            .collect()
    }

    /// Brings the slots in line with `items`: new ones grow in where they belong, gone ones
    /// stay where they were (shrinking) until their presence spring reaches zero.
    fn reconcile(&mut self, shell: &ShellModel) {
        let items = self.items(shell);
        let mut out: Vec<Slot> = Vec::new();
        let mut old = std::mem::take(&mut self.slots).into_iter().peekable();
        let mut gone: Vec<(usize, Slot)> = Vec::new();
        for (oi, o) in old.by_ref().enumerate() {
            if !items.iter().any(|i| i.app.id == o.app.id) {
                let p = self.springs.get(spring_id(&o.app.id, 3), 0.0);
                if p > 0.02 {
                    gone.push((oi, Slot { leaving: true, ..o }));
                }
            }
        }
        for i in items {
            let id = spring_id(&i.app.id, 3);
            if !self.started {
                self.springs.snap(id, 1.0);
            } else if !self.springs.has(id) {
                self.springs.snap(id, 0.0);
            }
            self.springs.get(id, 1.0);
            out.push(i);
        }
        for (oi, g) in gone {
            let at = oi.min(out.len());
            out.insert(at, g);
        }
        self.slots = out;
        self.started = true;
    }

    /// Width of the dock with every present slot at rest (no magnification, no animation).
    fn rest_width(items: &[Slot]) -> f32 {
        if items.is_empty() {
            return 2.0 * PAD + ICON;
        }
        let sep = items.iter().any(|i| i.pinned) && items.iter().any(|i| !i.pinned);
        2.0 * PAD + items.len() as f32 * (ICON + GAP) - GAP + if sep { SEP - GAP } else { 0.0 }
    }

    fn icon(&mut self, app: &App, px: u32) -> Option<Pixmap> {
        self.icons
            .entry(format!("{}@{px}", app.id))
            .or_insert_with(|| apps::icon_path(app, px as u16).and_then(|p| load_icon(&p, px)))
            .clone()
    }

    /// The slot under surface x (in the dock band), from the last frame.
    fn slot_at(&self, x: f32) -> Option<usize> {
        self.geo.icons.iter().find(|&&(si, sx, sw)| x >= sx - GAP / 2.0 && x < sx + sw + GAP / 2.0 && !self.slots.get(si).is_some_and(|s| s.leaving)).map(|g| g.0)
    }

    fn surface_w(&self, shell: &ShellModel) -> f32 {
        // The rest width only: growing with the swell resized the surface (a configure round
        // trip, the whole dock re-centred by 16 px) while the pointer came in: a visible jump.
        let rest = Self::rest_width(&self.items(shell));
        // Whole steps of 32 so the surface doesn't resize every frame of an animation.
        ((rest + 2.0 * SIDE) / 32.0).ceil() * 32.0
    }
}

impl Widget for Dock {
    fn spec(&self) -> Spec {
        Spec {
            namespace: "lumen-dock",
            layer: Layer::Top,
            anchor: Anchor::BOTTOM,
            margin: (0, 0, EDGE, 0),
            exclusive_zone: (ICON + 2.0 * PAD) as i32,
            keyboard: false,
        }
    }

    fn size(&self, shell: &ShellModel) -> (u32, u32) {
        (self.surface_w(shell) as u32, (TOP + ICON + 2.0 * PAD) as u32)
    }

    fn draw(&mut self, c: &mut Canvas, shell: &ShellModel, sw: u32, h: u32) {
        // Tests: LUMEN_DOCK_WIGGLE sweeps the pointer along the dock (frame-rate tests).
        if std::env::var_os("LUMEN_DOCK_WIGGLE").is_some() {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f32() % 1000.0;
            self.pointer = Some(sw as f32 / 2.0 + self.geo.slab_w * 0.5 * (t * 1.5).sin());
        }
        // Tests: LUMEN_DOCK_ENTER=F parks the pointer at F (0..1) of the rest dock from 2 s to
        // 3.5 s after start, and logs where the icon under it is drawn each frame.
        if let Some(f) = std::env::var("LUMEN_DOCK_ENTER").ok().and_then(|v| v.parse::<f32>().ok()) {
            let t = self.born.elapsed().as_secs_f32();
            let rest = Self::rest_width(&self.items(shell));
            self.pointer = (2.0..3.5).contains(&t).then(|| (sw as f32 - rest) / 2.0 + rest * f);
            if self.pointer.is_some() {
                self.last_pointer = self.pointer;
            }
            if let Some(p) = self.pointer.or(self.last_pointer) {
                if let Some(&(_, x, w)) = self.geo.icons.iter().min_by(|a, b| ((a.1 + a.2 / 2.0) - p).abs().total_cmp(&((b.1 + b.2 / 2.0) - p).abs())) {
                    eprintln!("dock enter t={t:.3} ptr={p:.1} icon_centre={:.2} slab={:.2}+{:.2} sw={sw}", x + w / 2.0, self.geo.slab_x, self.geo.slab_w);
                }
            }
        }
        self.springs.frame();
        self.reconcile(shell);
        self.model_windows = shell
            .toplevels
            .iter()
            .map(|t| (apps::for_app_id(&self.all, &t.app_id).map(|a| a.id.clone()).unwrap_or(t.app_id.clone()), t.id))
            .collect();
        let sw = sw as f32;
        let px = (ICON * MAG * c.scale) as u32;
        // A window came up, or it took too long: stop bouncing.
        let slots = self.slots.clone();
        let launched: Vec<String> = slots.iter().filter(|s| !self.windows(&s.app, shell).is_empty()).map(|s| s.app.id.clone()).collect();
        self.bouncing.retain(|id, t| !launched.contains(id) && t.elapsed().as_secs_f32() < BOUNCE_MAX);

        // Rest layout (no magnification) decides how much each icon swells: the pointer's
        // distance from each rest centre, so the swell doesn't feed back into itself.
        let present: Vec<f32> = slots.iter().map(|s| self.springs.get(spring_id(&s.app.id, 3), if s.leaving { 0.0 } else { 1.0 })).collect();
        let has_sep = slots.iter().any(|s| s.pinned && !s.leaving) && slots.iter().any(|s| !s.pinned && !s.leaving);
        let sep_k = self.springs.get(S_SEP, has_sep as u8 as f32);
        let first_unpinned = slots.iter().position(|s| !s.pinned);
        let rest_w: f32 = 2.0 * PAD + present.iter().map(|p| (ICON + GAP) * p).sum::<f32>() - GAP + (SEP - GAP) * sep_k;
        let rest_x0 = (sw - rest_w) / 2.0 + PAD;
        let mut rest_centres = Vec::new();
        let mut x = rest_x0;
        for (i, p) in present.iter().enumerate() {
            if Some(i) == first_unpinned && i > 0 {
                x += (SEP - GAP) * sep_k;
            }
            rest_centres.push(x + (ICON + GAP) * p / 2.0 - GAP * p / 2.0);
            x += (ICON + GAP) * p;
        }
        let scales: Vec<f32> = slots
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let target = match self.pointer.filter(|_| self.magnify && self.pressed.is_none()) {
                    Some(px) => {
                        let d = (px - rest_centres[i]).abs();
                        if d < MAG_R {
                            1.0 + (MAG - 1.0) * (0.5 + 0.5 * (std::f32::consts::PI * d / MAG_R).cos())
                        } else {
                            1.0
                        }
                    }
                    None => 1.0,
                };
                // Following the pointer wants to be quick; the springs smooth entering/leaving.
                self.springs.get(spring_id(&s.app.id, 4), target)
            })
            .collect();
        // Actual layout: slot widths swell with their icons.
        let widths: Vec<f32> = slots.iter().enumerate().map(|(i, _)| (ICON * scales[i] + GAP) * present[i]).collect();
        let slab_w = 2.0 * PAD + widths.iter().sum::<f32>() - GAP * present.last().copied().unwrap_or(1.0) + (SEP - GAP) * sep_k;
        let slab_w = slab_w.max(2.0 * PAD);
        // Swell grows the dock to both sides around the pointer, as macOS's does: the point of
        // the rest layout under the pointer stays under it (centring instead slid every icon
        // sideways as the dock grew: the jitter on entering). Blended with centring by how
        // swollen the dock is, so it settles back centred when the pointer leaves.
        let centred = (sw - slab_w) / 2.0;
        let swell = scales.iter().fold(0.0f32, |m, s| m.max(s - 1.0)) / (MAG - 1.0);
        let slab_x = match self.pointer.or(self.last_pointer).filter(|_| self.magnify && slots.len() == rest_centres.len()) {
            Some(p) if swell > 0.0 => {
                // Where p sits in the rest layout (slot + fraction), and where that point is
                // in the swollen layout measured from the slab's left edge.
                let mut rx = rest_x0;
                let mut ax = PAD;
                let mut mapped = None;
                for (i, pr) in present.iter().enumerate() {
                    if Some(i) == first_unpinned && i > 0 {
                        rx += (SEP - GAP) * sep_k;
                        ax += (SEP - GAP) * sep_k;
                    }
                    let rw = (ICON + GAP) * pr;
                    if p < rx + rw || i + 1 == present.len() {
                        let f = if rw > 0.0 { (p - rx) / rw } else { 0.0 };
                        mapped = Some(ax + f * widths[i]);
                        break;
                    }
                    rx += rw;
                    ax += widths[i];
                }
                let anchored = mapped.map(|m| p - m).unwrap_or(centred);
                // Never past the surface's edges.
                let anchored = anchored.clamp(1.0, (sw - slab_w - 1.0).max(1.0));
                centred + (anchored - centred) * swell.clamp(0.0, 1.0) * anchor_k()
            }
            _ => centred,
        };
        let mut geo = Geo { icons: Vec::new(), slab_x, slab_w };
        let moving = self.springs.moving() || !self.bouncing.is_empty() || std::env::var_os("LUMEN_DOCK_WIGGLE").is_some();
        let bottom = TOP + PAD + ICON;
        let mut x = slab_x + PAD;
        let mut sep_x = None;
        for (i, slot) in slots.iter().enumerate() {
            if Some(i) == first_unpinned && i > 0 {
                sep_x = Some(x + (SEP - GAP * 2.0) / 2.0 * sep_k + GAP / 2.0 - GAP / 2.0);
                x += (SEP - GAP) * sep_k;
            }
            let wslot = widths[i];
            let size = ICON * scales[i] * present[i];
            geo.icons.push((i, x, (wslot - GAP * present[i]).max(0.0)));
            let id = &slot.app.id;
            let hover = self.springs.get(spring_id(id, 1), (self.hover == Some(i)) as u8 as f32);
            // Pressed icons sink and shrink to 90 %, and bounce back past full size when let go.
            let is_held = self.pressed == Some(i);
            let held = self.springs.get_with(spring_id(id, 2), is_held as u8 as f32, if is_held { presets::PRESS } else { presets::RELEASE });
            let mut lift = if self.magnify { 0.0 } else { 2.0 * hover } - 1.5 * held;
            if let Some(t) = self.bouncing.get(id) {
                // Each hop eases out of the landing and slows at the top.
                let p = (t.elapsed().as_secs_f32() / BOUNCE_T).fract();
                lift += BOUNCE_H * (std::f32::consts::PI * p).sin().powf(0.8);
            }
            let size = size * (1.0 - 0.10 * held);
            let ix = x + ((wslot - GAP * present[i]) - size) / 2.0;
            let iy = bottom - size - lift - (ICON * scales[i] * present[i] - size) / 2.0;
            if size > 0.5 {
                let alpha = present[i].clamp(0.0, 1.0);
                match self.icon(&slot.app, px) {
                    Some(img) => {
                        // Pre-sized copies per device pixel of size, made once: a frame only
                        // blends them in (resampling seven icons each frame cost ~1-3 ms).
                        let dev = (size * c.scale).round().max(1.0) as u32;
                        let key = (slot.app.id.clone(), dev);
                        if !self.sized.contains_key(&key) {
                            if self.sized.len() > 600 {
                                self.sized.clear();
                            }
                            if let Some(p) = lumen_shell::ui::resized(&img, dev) {
                                self.sized.insert(key.clone(), p);
                            }
                        }
                        match self.sized.get(&key) {
                            Some(p) => {
                                let (dx, dy) = ((ix * c.scale + (size * c.scale - dev as f32) / 2.0).round() as i32, (iy * c.scale + (size * c.scale - dev as f32) / 2.0).round() as i32);
                                c.blit(p, dx, dy, alpha);
                            }
                            None => c.image_fast(&img, ix, iy, size, alpha),
                        }
                        let _ = moving;
                        if held > 0.01 {
                            c.rounded_rect(ix + 2.0 * scales[i], iy + 2.0 * scales[i], size - 4.0 * scales[i], size - 4.0 * scales[i], size * ICON_RADIUS, [0.0, 0.0, 0.0, 0.28 * held]);
                        }
                    }
                    None => {
                        c.rounded_rect(ix + 2.0, iy + 2.0, size - 4.0, size - 4.0, size * ICON_RADIUS, [0.55, 0.56, 0.6, alpha]);
                        let letter: String = slot.app.name.chars().take(1).collect();
                        let fs = 22.0 * size / ICON;
                        let lw = self.font.width(&letter, fs);
                        c.text(&self.font, &letter, ix + (size - lw) / 2.0, iy + size / 2.0 + fs * 0.36, fs, [1.0, 1.0, 1.0, alpha]);
                    }
                }
            }
            // The running dot fades in and out.
            let running = !slot.leaving && !self.windows(&slot.app, shell).is_empty();
            let dot = self.springs.get(spring_id(id, 5), running as u8 as f32).clamp(0.0, 1.0) * present[i].clamp(0.0, 1.0);
            if dot > 0.01 {
                c.circle(x + (wslot - GAP * present[i]) / 2.0, h as f32 - 3.5, 2.0 * (0.6 + 0.4 * dot), [1.0, 1.0, 1.0, 0.85 * dot]);
            }
            // Playing music: a small play badge on the icon's top right, as macOS shows audio.
            let plays = self.playing.lock().map(|p| p.1.iter().any(|n| lumen_shell::mpris::is_app(n, id, &slot.app.name))).unwrap_or(false);
            if plays && size > 8.0 {
                let k = size / ICON;
                let (bx, by) = (ix + size - 7.0 * k, iy + 5.0 * k);
                c.circle(bx, by, 8.5 * k, [0.04, 0.52, 1.0, 1.0]);
                c.polygon(&[(bx - 2.6 * k, by - 4.0 * k), (bx - 2.6 * k, by + 4.0 * k), (bx + 4.2 * k, by)], [1.0, 1.0, 1.0, 1.0]);
            }
            x += wslot;
        }
        if let Some(sx) = sep_x.filter(|_| sep_k > 0.01) {
            let hgt = (ICON - 12.0) * sep_k;
            c.rounded_rect(sx - 0.5, TOP + PAD + 6.0 + (ICON - 12.0 - hgt) / 2.0, 1.0, hgt, 0.5, [1.0, 1.0, 1.0, 0.35 * sep_k]);
        }
        // The hovered app's name above its icon: a glass droplet that swells in.
        let show = self.hover.and_then(|i| slots.get(i).map(|s| (i, s))).filter(|(_, s)| !self.bouncing.contains_key(&s.app.id) && !s.leaving);
        if let Some((i, s)) = show {
            self.label_app = Some((i, s.app.name.clone()));
        }
        let k = self.springs.get(S_LABEL, show.is_some() as u8 as f32).clamp(0.0, 1.2);
        self.geo = geo;
        if let Some((li, name)) = self.label_app.clone() {
            if k > 0.02 {
                if let Some(r) = self.label_rect(li, &name, &scales, k) {
                    c.glass_rim(r.0, r.1, r.2, r.3, r.3 / 2.0 * 0.7, 0.6 * k.min(1.0));
                    let a = ((k - 0.35) / 0.65).clamp(0.0, 1.0);
                    c.text(&self.font, &name, r.0 + (r.2 - self.font.width(&name, 13.0)) / 2.0, r.1 + r.3 / 2.0 + 4.5, 13.0, [1.0, 1.0, 1.0, 0.95 * a]);
                }
            } else if show.is_none() {
                self.label_app = None;
            }
        }
        self.scales = scales;
    }

    fn icon_rects(&self, _shell: &ShellModel) -> Vec<(u32, i32, i32, i32, i32)> {
        // Where minimised windows fly: their app's icon at rest size.
        let mut out = Vec::new();
        for &(si, x, w) in &self.geo.icons {
            let Some(slot) = self.slots.get(si) else { continue };
            for t in self.windows_cached(&slot.app) {
                out.push((t, (x + (w - ICON) / 2.0).round() as i32, (TOP + PAD) as i32, ICON as i32, ICON as i32));
            }
        }
        out
    }

    fn glass(&self, _shell: &ShellModel, _w: u32, h: u32) -> Vec<GlassRect> {
        let radius = (ICON_RADIUS * ICON + PAD).round() as u32;
        let mut out = vec![GlassRect { x: self.geo.slab_x.round() as i32, y: TOP as i32, w: self.geo.slab_w.round() as i32, h: h as i32 - TOP as i32, radius, material: Material::Slab, alpha: 1.0 }];
        if let Some((li, name)) = &self.label_app {
            let k = self.springs.peek(S_LABEL);
            if k > 0.02 {
                if let Some(r) = self.label_rect(*li, name, &self.scales, k) {
                    out.push(GlassRect { x: r.0.round() as i32, y: r.1.round() as i32, w: r.2.round() as i32, h: r.3.round() as i32, radius: (r.3 / 2.0 * 0.7).round() as u32, material: Material::Slab, alpha: 1.0 });
                }
            }
        }
        out
    }

    fn input(&self, _: &ShellModel, _w: u32, h: u32) -> Option<Vec<(i32, i32, i32, i32)>> {
        Some(vec![(self.geo.slab_x.floor() as i32, TOP as i32, self.geo.slab_w.ceil() as i32, h as i32 - TOP as i32)])
    }

    fn animating(&self) -> bool {
        std::env::var_os("LUMEN_DOCK_WIGGLE").is_some() || (std::env::var_os("LUMEN_DOCK_ENTER").is_some() && self.born.elapsed().as_secs() < 7) || !self.bouncing.is_empty() || self.springs.moving() || self.slots.iter().any(|s| s.leaving)
    }

    fn press(&mut self, x: f64, y: f64, _shell: &ShellModel) -> bool {
        self.pressed = (y as f32 >= TOP).then(|| self.slot_at(x as f32)).flatten();
        self.pressed.is_some()
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let band = pos.filter(|&(_, y)| y as f32 >= TOP);
        let new = band.and_then(|(x, _)| self.slot_at(x as f32));
        let ptr = band.map(|(x, _)| x as f32);
        let changed = new != self.hover || ptr != self.pointer;
        self.hover = new;
        self.pointer = ptr;
        if ptr.is_some() {
            self.last_pointer = ptr;
        }
        changed
    }

    fn accepts_drops(&self) -> bool {
        true
    }

    /// Files dragged over an icon light it like a hover.
    fn drag_over(&mut self, pos: Option<(f64, f64)>, shell: &ShellModel) -> bool {
        self.hover(pos, shell)
    }

    /// Files let go on an icon: opened with that app (as macOS's dock does).
    fn dropped(&mut self, x: f64, y: f64, uris: Vec<String>, shell: &ShellModel, _ctl: &Ctl) {
        if (y as f32) < TOP {
            return;
        }
        let Some(i) = self.slot_at(x as f32) else { return };
        let app = self.slots[i].app.clone();
        apps::launch_with(&app, &uris);
        if self.windows(&app, shell).is_empty() {
            self.bouncing.insert(app.id.clone(), Instant::now());
        }
    }

    fn right_click(&mut self, x: f64, _y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        let Some(i) = self.slot_at(x as f32) else { return };
        let Some(&(_, sx, swd)) = self.geo.icons.iter().find(|g| g.0 == i) else { return };
        self.pressed = None;
        // The menu positions itself from the dock's centre: x relative to the slab.
        let cx = sx + swd / 2.0 - self.geo.slab_x;
        let bottom = EDGE as f32 + ICON + 2.0 * PAD + 8.0;
        let id = self.slots[i].app.id.clone();
        lumen_shell::single::spawn_sibling("lumen-menu", &["--dock", &id, &cx.to_string(), &self.geo.slab_w.to_string(), &bottom.to_string()]);
    }

    fn tick(&mut self) -> bool {
        let mut changed = false;
        let v = self.playing.lock().map(|p| p.0).unwrap_or(0);
        if v != self.playing_seen {
            self.playing_seen = v;
            changed = true;
        }
        // The kept apps changed (from a dock menu): reload.
        let m = std::fs::metadata(apps::dock_conf()).and_then(|m| m.modified()).ok();
        if m != self.conf_mtime {
            self.conf_mtime = m;
            self.pinned = apps::pinned(&self.all);
            changed = true;
        }
        let m = std::fs::metadata(settings_conf()).and_then(|m| m.modified()).ok();
        if m != self.settings_mtime {
            self.settings_mtime = m;
            self.magnify = lumen_shell::localsend::setting("dock_magnify").is_none_or(|v| v != "off");
            changed = true;
        }
        changed
    }

    fn click(&mut self, x: f64, _y: f64, shell: &ShellModel, ctl: &Ctl) {
        let pressed = self.pressed.take();
        let Some(i) = self.slot_at(x as f32) else { return };
        // Released over another icon: nothing (as on macOS).
        if pressed.is_some_and(|p| p != i) {
            return;
        }
        let app = self.slots[i].app.clone();
        let windows = self.windows(&app, shell);
        // The app is already in front with more windows: the next one (cycles).
        if let Some(k) = windows.iter().position(|t| t.id == shell.active).filter(|_| windows.len() > 1) {
            ctl.activate(windows[(k + 1) % windows.len()].id);
            return;
        }
        match windows.last() {
            Some(t) => ctl.activate(t.id),
            None => {
                apps::launch(&app);
                self.bouncing.insert(app.id.clone(), Instant::now());
            }
        }
    }
}

impl Dock {
    /// The name label for slot `i`, swollen by `k` (0..1): x, y, w, h.
    fn label_rect(&self, i: usize, name: &str, scales: &[f32], k: f32) -> Option<(f32, f32, f32, f32)> {
        let &(_, sx, sw) = self.geo.icons.iter().find(|g| g.0 == i)?;
        let s = scales.get(i).copied().unwrap_or(1.0);
        let lw = self.font.width(name, 13.0) + 24.0;
        let cx = sx + sw / 2.0;
        let icon_top = TOP + PAD + ICON - ICON * s;
        let (w, hh) = (lw * (0.55 + 0.45 * k), LABEL_H * (0.55 + 0.45 * k));
        let x = (cx - w / 2.0).clamp(0.0, (self.geo.slab_x * 2.0 + self.geo.slab_w - w).max(0.0));
        let y = icon_top - 10.0 - LABEL_H / 2.0 - hh / 2.0 + (1.0 - k.min(1.0)) * 8.0;
        Some((x, y, w, hh))
    }

    /// Window ids per app, from the last shell model seen in draw.
    fn windows_cached(&self, app: &App) -> Vec<u32> {
        self.model_windows.iter().filter(|(a, _)| *a == app.id).map(|(_, t)| *t).collect()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let all = apps::all();
    let pinned = apps::pinned(&all);
    let font = Font::load("Geist:bold").ok_or("no font")?;
    let conf_mtime = std::fs::metadata(apps::dock_conf()).and_then(|m| m.modified()).ok();
    layer::run(Dock {
        all,
        pinned,
        conf_mtime,
        icons: HashMap::new(),
        font,
        slots: Vec::new(),
        started: false,
        geo: Geo::default(),
        pointer: None,
        born: std::time::Instant::now(),
        last_pointer: None,
        magnify: true,
        hover: None,
        label_app: None,
        bouncing: HashMap::new(),
        pressed: None,
        springs: Springs::default(),
        playing: watch_players(),
        playing_seen: 0,
        settings_mtime: None,
        scales: Vec::new(),
        sized: HashMap::new(),
        model_windows: Vec::new(),
    })
}

/// Polls the music players every 2 s; the list changes version when who plays changes.
fn watch_players() -> std::sync::Arc<std::sync::Mutex<(u64, Vec<lumen_shell::mpris::NowPlaying>)>> {
    let shared = std::sync::Arc::new(std::sync::Mutex::new((0u64, Vec::new())));
    let out = shared.clone();
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        loop {
            let now: Vec<_> = lumen_shell::mpris::all(&conn).into_iter().filter(|p| p.playing).collect();
            if let Ok(mut g) = shared.lock() {
                let key = |v: &[lumen_shell::mpris::NowPlaying]| v.iter().map(|p| p.bus.clone()).collect::<Vec<_>>();
                if key(&g.1) != key(&now) {
                    g.0 += 1;
                    g.1 = now;
                }
            }
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
    });
    out
}

/// How much the swell keeps the point under the pointer in place (1) instead of growing evenly
/// around the dock's centre (0). Full anchoring slid the whole dock left and right with the
/// pointer; centred keeps it put. LUMEN_DOCK_ANCHOR overrides (tests).
fn anchor_k() -> f32 {
    std::env::var("LUMEN_DOCK_ANCHOR").ok().and_then(|v| v.parse().ok()).unwrap_or(0.0)
}
