//! lumen-dock: a macOS-style dock on glass.

use std::{collections::HashMap, time::Instant};

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    apps::{self, App},
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    liquid::Springs,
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
/// Room above the dock for the name label and the launch bounce.
const TOP: f32 = 44.0;
/// Launch bounce: height (pt), period (s), and how long at most.
const BOUNCE_H: f32 = 20.0;
const BOUNCE_T: f32 = 0.62;
const BOUNCE_MAX: f32 = 8.0;
const LABEL_H: f32 = 26.0;

struct Item {
    app: App,
    pinned: bool,
}

struct Dock {
    all: Vec<App>,
    pinned: Vec<App>,
    conf_mtime: Option<std::time::SystemTime>,
    icons: HashMap<String, Option<Pixmap>>,
    font: Font,
    hover: Option<usize>,
    /// Apps launched from the dock that have no window yet.
    bouncing: HashMap<String, Instant>,
    /// The icon the left button went down on.
    pressed: Option<usize>,
    springs: Springs,
    /// Players that play now (desktop entry, identity), from a thread; and its version.
    playing: std::sync::Arc<std::sync::Mutex<(u64, Vec<lumen_shell::mpris::NowPlaying>)>>,
    playing_seen: u64,
}

/// Spring ids per app: hover lift and press.
fn spring_id(app: &str, part: u64) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    app.hash(&mut h);
    (h.finish() & !0xf) | part
}

impl Dock {
    fn items(&self, shell: &ShellModel) -> Vec<Item> {
        let mut items: Vec<Item> = self.pinned.iter().map(|a| Item { app: a.clone(), pinned: true }).collect();
        for t in &shell.toplevels {
            let app = apps::for_app_id(&self.all, &t.app_id).cloned().unwrap_or_else(|| App {
                id: t.app_id.clone(),
                name: apps::pretty(&t.app_id),
                icon: Some(t.app_id.clone()),
                exec: None,
                wm_class: None,
            });
            if !items.iter().any(|i| i.app.id == app.id) {
                items.push(Item { app, pinned: false });
            }
        }
        items
    }

    fn windows<'a>(&self, item: &Item, shell: &'a ShellModel) -> Vec<&'a layer::Toplevel> {
        shell
            .toplevels
            .iter()
            .filter(|t| {
                apps::for_app_id(&self.all, &t.app_id).map(|a| a.id.as_str()).unwrap_or(t.app_id.as_str()) == item.app.id
            })
            .collect()
    }

    /// x of each item, and of the separator if there is one.
    fn layout(items: &[Item]) -> (Vec<f32>, Option<f32>, f32) {
        let mut xs = Vec::new();
        let mut sep = None;
        let mut x = PAD;
        for (i, item) in items.iter().enumerate() {
            if i > 0 && !item.pinned && items[i - 1].pinned {
                sep = Some(x + (SEP - GAP) / 2.0);
                x += SEP;
            }
            xs.push(x);
            x += ICON + GAP;
        }
        let w = if items.is_empty() { 2.0 * PAD + ICON } else { x - GAP + PAD };
        (xs, sep, w)
    }

    /// The hovered app's name label: x, width, text. Hidden while that app bounces.
    fn label(&self, items: &[Item], xs: &[f32], dock_w: f32) -> Option<(f32, f32, String)> {
        let i = self.hover?;
        let item = items.get(i)?;
        if self.bouncing.contains_key(&item.app.id) {
            return None;
        }
        let name = item.app.name.clone();
        let lw = self.font.width(&name, 13.0) + 24.0;
        let lx = (xs[i] + ICON / 2.0 - lw / 2.0).clamp(0.0, (dock_w - lw).max(0.0));
        Some((lx, lw, name))
    }

    fn icon(&mut self, app: &App, px: u32) -> Option<Pixmap> {
        self.icons
            .entry(format!("{}@{px}", app.id))
            .or_insert_with(|| apps::icon_path(app, px as u16).and_then(|p| load_icon(&p, px)))
            .clone()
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
        let (_, _, w) = Self::layout(&self.items(shell));
        (w.ceil() as u32, (TOP + ICON + 2.0 * PAD) as u32)
    }

    fn draw(&mut self, c: &mut Canvas, shell: &ShellModel, _w: u32, h: u32) {
        let items = self.items(shell);
        let (xs, sep, w) = Self::layout(&items);
        let px = (ICON * c.scale) as u32;
        // A window came up, or it took too long: stop bouncing.
        let launched: Vec<String> = items.iter().filter(|i| !self.windows(i, shell).is_empty()).map(|i| i.app.id.clone()).collect();
        self.bouncing.retain(|id, t| !launched.contains(id) && t.elapsed().as_secs_f32() < BOUNCE_MAX);
        const PAD: f32 = TOP + self::PAD;
        self.springs.frame();
        for (i, item) in items.iter().enumerate() {
            let x = xs[i];
            // Hover lifts the icon a little and pressing sinks and dims it, both on springs.
            let hover = self.springs.get(spring_id(&item.app.id, 1), (self.hover == Some(i)) as u8 as f32);
            let held = self.springs.get(spring_id(&item.app.id, 2), (self.pressed == Some(i)) as u8 as f32);
            let mut lift = 2.0 * hover - 1.5 * held;
            if let Some(t) = self.bouncing.get(&item.app.id) {
                // Bounces ease out of each landing; the last one finishes on the ground.
                let p = (t.elapsed().as_secs_f32() / BOUNCE_T).fract();
                lift += BOUNCE_H * (std::f32::consts::PI * p).sin().powf(0.8);
            }
            let size = ICON * (1.0 - 0.06 * held);
            let inset = (ICON - size) / 2.0;
            match self.icon(&item.app, px) {
                Some(img) => {
                    c.image(&img, x + inset, PAD - lift + inset, size, 1.0);
                    if held > 0.01 {
                        c.rounded_rect(x + inset + 2.0, PAD - lift + inset + 2.0, size - 4.0, size - 4.0, size * ICON_RADIUS, [0.0, 0.0, 0.0, 0.28 * held]);
                    }
                }
                None => {
                    c.rounded_rect(x + 2.0, PAD + 2.0 - lift, ICON - 4.0, ICON - 4.0, ICON * ICON_RADIUS, [0.55, 0.56, 0.6, 1.0]);
                    let letter: String = item.app.name.chars().take(1).collect();
                    let lw = self.font.width(&letter, 22.0 * c.scale) / c.scale;
                    c.text(&self.font, &letter, x + (ICON - lw) / 2.0, PAD + ICON / 2.0 + 8.0 - lift, 22.0, [1.0; 4]);
                }
            }
            if !self.windows(item, shell).is_empty() {
                c.circle(x + ICON / 2.0, h as f32 - 3.5, 2.0, [1.0, 1.0, 1.0, 0.85]);
            }
            // Playing music: a small play badge on the icon's top right, as macOS shows audio.
            let plays = self.playing.lock().map(|p| p.1.iter().any(|n| lumen_shell::mpris::is_app(n, &item.app.id, &item.app.name))).unwrap_or(false);
            if plays {
                let (bx, by) = (x + ICON - 7.0, PAD - lift + 5.0);
                c.circle(bx, by, 8.5, [0.04, 0.52, 1.0, 1.0]);
                c.polygon(&[(bx - 2.6, by - 4.0), (bx - 2.6, by + 4.0), (bx + 4.2, by)], [1.0, 1.0, 1.0, 1.0]);
            }
        }
        if let Some(sx) = sep {
            c.rounded_rect(sx - 0.5, PAD + 6.0, 1.0, ICON - 12.0, 0.5, [1.0, 1.0, 1.0, 0.35]);
        }
        if let Some((lx, lw, name)) = self.label(&items, &xs, w) {
            c.glass_rim(lx, TOP - 12.0 - LABEL_H, lw, LABEL_H, 9.0, 0.6);
            c.text(&self.font, &name, lx + 12.0, TOP - 12.0 - LABEL_H / 2.0 + 4.5, 13.0, [1.0, 1.0, 1.0, 0.95]);
            let _ = lw;
        }
    }

    fn icon_rects(&self, shell: &ShellModel) -> Vec<(u32, i32, i32, i32, i32)> {
        let items = self.items(shell);
        let (xs, _, _) = Self::layout(&items);
        let mut out = Vec::new();
        for (i, item) in items.iter().enumerate() {
            for t in self.windows(item, shell) {
                out.push((t.id, xs[i].round() as i32, (TOP + PAD) as i32, ICON as i32, ICON as i32));
            }
        }
        out
    }

    fn glass(&self, shell: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        let radius = (ICON_RADIUS * ICON + PAD).round() as u32;
        let mut out = vec![GlassRect { x: 0, y: TOP as i32, w: w as i32, h: h as i32 - TOP as i32, radius, material: Material::Slab }];
        let items = self.items(shell);
        let (xs, _, dw) = Self::layout(&items);
        if let Some((lx, lw, _)) = self.label(&items, &xs, dw) {
            out.push(GlassRect {
                x: lx.round() as i32,
                y: (TOP - 12.0 - LABEL_H) as i32,
                w: lw.round() as i32,
                h: LABEL_H as i32,
                radius: 9,
                material: Material::Slab,
            });
        }
        out
    }

    fn input(&self, _: &ShellModel, w: u32, h: u32) -> Option<Vec<(i32, i32, i32, i32)>> {
        Some(vec![(0, TOP as i32, w as i32, h as i32 - TOP as i32)])
    }

    fn animating(&self) -> bool {
        !self.bouncing.is_empty() || self.springs.moving()
    }

    fn press(&mut self, x: f64, y: f64, shell: &ShellModel) -> bool {
        let items = self.items(shell);
        let (xs, _, _) = Self::layout(&items);
        self.pressed = (y as f32 >= TOP).then(|| xs.iter().position(|&ix| x as f32 >= ix && (x as f32) < ix + ICON)).flatten();
        self.pressed.is_some()
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, shell: &ShellModel) -> bool {
        let items = self.items(shell);
        let (xs, _, _) = Self::layout(&items);
        let new = pos.filter(|&(_, y)| y as f32 >= TOP).and_then(|(x, _)| xs.iter().position(|&ix| x as f32 >= ix && (x as f32) < ix + ICON));
        let changed = new != self.hover;
        self.hover = new;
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
        let items = self.items(shell);
        let (xs, _, _) = Self::layout(&items);
        if (y as f32) < TOP {
            return;
        }
        let Some(i) = xs.iter().position(|&ix| x as f32 >= ix && (x as f32) < ix + ICON) else {
            return;
        };
        apps::launch_with(&items[i].app, &uris);
        if self.windows(&items[i], shell).is_empty() {
            self.bouncing.insert(items[i].app.id.clone(), Instant::now());
        }
    }

    fn right_click(&mut self, x: f64, _y: f64, shell: &ShellModel, _ctl: &Ctl) {
        let items = self.items(shell);
        let (xs, _, w) = Self::layout(&items);
        let Some(i) = xs.iter().position(|&ix| x as f32 >= ix && (x as f32) < ix + ICON) else {
            return;
        };
        self.pressed = None;
        let cx = xs[i] + ICON / 2.0;
        let bottom = EDGE as f32 + ICON + 2.0 * PAD + 8.0;
        lumen_shell::single::spawn_sibling("lumen-menu", &["--dock", &items[i].app.id, &cx.to_string(), &w.to_string(), &bottom.to_string()]);
    }

    fn tick(&mut self) -> bool {
        let v = self.playing.lock().map(|p| p.0).unwrap_or(0);
        if v != self.playing_seen {
            self.playing_seen = v;
            return true;
        }
        // The kept apps changed (from a dock menu): reload.
        let m = std::fs::metadata(apps::dock_conf()).and_then(|m| m.modified()).ok();
        if m != self.conf_mtime {
            self.conf_mtime = m;
            self.pinned = apps::pinned(&self.all);
            return true;
        }
        false
    }

    fn click(&mut self, x: f64, _y: f64, shell: &ShellModel, ctl: &Ctl) {
        let items = self.items(shell);
        let (xs, _, _) = Self::layout(&items);
        let pressed = self.pressed.take();
        let Some(i) = xs.iter().position(|&ix| x as f32 >= ix && (x as f32) < ix + ICON) else {
            return;
        };
        // Released over another icon: nothing (as on macOS).
        if pressed.is_some_and(|p| p != i) {
            return;
        }
        let windows = self.windows(&items[i], shell);
        // The app is already in front with more windows: the next one (cycles).
        if let Some(k) = windows.iter().position(|t| t.id == shell.active).filter(|_| windows.len() > 1) {
            ctl.activate(windows[(k + 1) % windows.len()].id);
            return;
        }
        match windows.last() {
            Some(t) => ctl.activate(t.id),
            None => {
                apps::launch(&items[i].app);
                self.bouncing.insert(items[i].app.id.clone(), Instant::now());
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let all = apps::all();
    let pinned = apps::pinned(&all);
    let font = Font::load("Geist:bold").ok_or("no font")?;
    let conf_mtime = std::fs::metadata(apps::dock_conf()).and_then(|m| m.modified()).ok();
    layer::run(Dock { all, pinned, conf_mtime, icons: HashMap::new(), font, hover: None, bouncing: HashMap::new(), pressed: None, springs: Springs::default(), playing: watch_players(), playing_seen: 0 })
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
