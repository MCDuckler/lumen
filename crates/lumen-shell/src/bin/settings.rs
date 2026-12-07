//! lumen-settings: System Settings on glass. Wallpaper, glass frost, lock timer, trackpad and
//! keyboard. Every change is written at once to `$XDG_CONFIG_HOME/lumen/settings.conf`; the
//! compositor picks it up within a second. Escape or clicking elsewhere closes.

use std::path::{Path, PathBuf};

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    liquid::Springs,
    ui::{Canvas, Font},
};
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};
use resvg::tiny_skia::Pixmap;

const W: f32 = 560.0;
const PAD: f32 = 22.0;
const ROW: f32 = 44.0;
const THUMB_N: usize = 5;
const THUMB_GAP: f32 = 10.0;
const THUMB_W: f32 = (W - 2.0 * PAD - (THUMB_N as f32 - 1.0) * THUMB_GAP) / THUMB_N as f32;
const THUMB_H: f32 = THUMB_W * 10.0 / 16.0;

const FROST: [(&str, usize); 4] = [("Subtle", 2), ("Standard", 3), ("Heavy", 4), ("Max", 5)];
const LOCK: [(&str, u64); 5] = [("1 min", 60), ("5 min", 300), ("15 min", 900), ("1 hour", 3600), ("Never", 0)];
const RATE: [(&str, i32); 3] = [("Slow", 15), ("Normal", 25), ("Fast", 40)];
const DELAY: [(&str, i32); 3] = [("Long", 400), ("Normal", 200), ("Short", 150)];
/// Display scale choices; 0 = the compositor's own choice (by pixel density).
const SCALE: [(&str, f64); 5] = [("Auto", 0.0), ("100%", 1.0), ("125%", 1.25), ("150%", 1.5), ("200%", 2.0)];
const SIDE: [(&str, &str); 4] = [("Left", "left"), ("Right", "right"), ("Above", "above"), ("Below", "below")];

/// Connected displays, the built-in one first: /sys/class/drm/cardN-NAME/status (tests:
/// LUMEN_SETTINGS_DISPLAYS=a,b).
fn displays() -> Vec<String> {
    if let Ok(v) = std::env::var("LUMEN_SETTINGS_DISPLAYS") {
        return v.split(',').filter(|s| !s.is_empty()).map(String::from).collect();
    }
    let mut out: Vec<String> = std::fs::read_dir("/sys/class/drm")
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| std::fs::read_to_string(e.path().join("status")).is_ok_and(|s| s.trim() == "connected"))
        .filter_map(|e| e.file_name().to_string_lossy().split_once('-').map(|(_, n)| n.to_string()))
        .collect();
    out.sort_by_key(|n| (!n.starts_with("eDP"), n.clone()));
    out
}

fn display_label(name: &str) -> String {
    if name.starts_with("eDP") {
        "Built-in Display".into()
    } else if let Some(n) = name.strip_prefix("DP-") {
        format!("DisplayPort {n}")
    } else if let Some(n) = name.strip_prefix("HDMI-A-") {
        format!("HDMI {n}")
    } else {
        name.to_string()
    }
}

/// What the file holds. Unknown lines are dropped on write.
#[derive(Debug, Clone, PartialEq)]
struct Values {
    wallpaper: Option<String>,
    frost: usize,
    lock_after: u64,
    tap_to_click: bool,
    natural_scroll: bool,
    pointer_speed: f64,
    repeat_rate: i32,
    repeat_delay: i32,
    dock_magnify: bool,
    /// `display.NAME = [SCALE] [SIDE]`: (name, scale, side).
    displays: Vec<(String, Option<f64>, Option<String>)>,
}

impl Values {
    fn display(&self, name: &str) -> (Option<f64>, Option<String>) {
        self.displays.iter().find(|d| d.0 == name).map(|d| (d.1, d.2.clone())).unwrap_or_default()
    }

    fn set_display(&mut self, name: &str, scale: Option<Option<f64>>, side: Option<Option<String>>) {
        let i = match self.displays.iter().position(|d| d.0 == name) {
            Some(i) => i,
            None => {
                self.displays.push((name.to_string(), None, None));
                self.displays.len() - 1
            }
        };
        if let Some(s) = scale {
            self.displays[i].1 = s;
        }
        if let Some(s) = side {
            self.displays[i].2 = s;
        }
    }
}

impl Default for Values {
    fn default() -> Self {
        Values {
            wallpaper: None,
            frost: 3,
            lock_after: 300,
            tap_to_click: true,
            natural_scroll: true,
            pointer_speed: 0.0,
            repeat_rate: 25,
            repeat_delay: 200,
            dock_magnify: true,
            displays: Vec::new(),
        }
    }
}

fn path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("lumen/settings.conf")
}

impl Values {
    fn parse(text: &str) -> Values {
        let mut v = Values::default();
        let flag = |s: &str| matches!(s, "true" | "yes" | "on" | "1");
        for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
            let Some((k, val)) = line.split_once('=') else {
                continue;
            };
            let (k, val) = (k.trim(), val.trim());
            match k {
                "wallpaper" if !val.is_empty() => v.wallpaper = Some(val.to_string()),
                "frost" => v.frost = val.parse().unwrap_or(v.frost),
                "lock_after" => v.lock_after = val.parse().unwrap_or(v.lock_after),
                "tap_to_click" => v.tap_to_click = flag(val),
                "natural_scroll" => v.natural_scroll = flag(val),
                "pointer_speed" => v.pointer_speed = val.parse().unwrap_or(0.0),
                "repeat_rate" => v.repeat_rate = val.parse().unwrap_or(v.repeat_rate),
                "repeat_delay" => v.repeat_delay = val.parse().unwrap_or(v.repeat_delay),
                "dock_magnify" => v.dock_magnify = val != "off",
                _ if k.starts_with("display.") => {
                    let mut d = (k["display.".len()..].to_string(), None, None);
                    for w in val.split([' ', ',']).filter(|w| !w.is_empty()) {
                        match w.parse::<f64>() {
                            Ok(n) => d.1 = Some(n),
                            Err(_) => d.2 = Some(w.to_string()),
                        }
                    }
                    v.displays.push(d);
                }
                _ => {}
            }
        }
        v
    }

    fn text(&self) -> String {
        let mut s = String::from("# Written by lumen-settings.\n");
        if let Some(w) = &self.wallpaper {
            s += &format!("wallpaper = {w}\n");
        }
        s += &format!(
            "frost = {}\nlock_after = {}\ntap_to_click = {}\nnatural_scroll = {}\npointer_speed = {:.2}\nrepeat_rate = {}\nrepeat_delay = {}\n",
            self.frost, self.lock_after, self.tap_to_click, self.natural_scroll, self.pointer_speed, self.repeat_rate, self.repeat_delay
        );
        s += &format!("dock_magnify = {}\n", if self.dock_magnify { "on" } else { "off" });
        for (name, scale, side) in &self.displays {
            let words: Vec<String> = scale.map(|s| s.to_string()).into_iter().chain(side.clone()).collect();
            if !words.is_empty() {
                s += &format!("display.{name} = {}\n", words.join(" "));
            }
        }
        s
    }

    fn save(&self) {
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = p.with_extension("conf.tmp");
        // Keys this page doesn't own (airdrop, …) stay as they are.
        let ours = self.text();
        let owned: Vec<&str> = ours.lines().filter_map(|l| l.split_once('=').map(|(k, _)| k.trim())).collect();
        let mut text = ours.clone();
        for l in std::fs::read_to_string(&p).unwrap_or_default().lines() {
            if l.split_once('=').is_some_and(|(k, _)| !owned.contains(&k.trim()) && !k.trim().starts_with("display.")) {
                text += l;
                text.push('\n');
            }
        }
        if std::fs::write(&tmp, text).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }
}

/// Wallpapers to offer: GNOME's current one, then pictures from the usual folders.
fn wallpapers() -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    if let Some(p) = gnome_wallpaper() {
        out.push(("gnome".to_string(), p));
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let dirs = [home.join("Pictures/Wallpapers"), home.join("Pictures/wallpapers"), "/usr/share/backgrounds".into()];
    let is_img = |p: &Path| p.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg"));
    for dir in dirs {
        let mut found = Vec::new();
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                if let Ok(sub) = std::fs::read_dir(&p) {
                    found.extend(sub.flatten().map(|e| e.path()).filter(|p| is_img(p)));
                }
            } else if is_img(&p) {
                found.push(p);
            }
        }
        found.sort();
        out.extend(found.into_iter().map(|p| (p.display().to_string(), p)));
    }
    out
}

fn gnome_wallpaper() -> Option<PathBuf> {
    for key in ["picture-uri-dark", "picture-uri"] {
        let o = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.background", key]).output().ok()?;
        let s = String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string();
        let p = PathBuf::from(s.strip_prefix("file://").unwrap_or(&s));
        if p.is_file() && p.extension().is_some_and(|e| e != "xml") {
            return Some(p);
        }
    }
    None
}

fn thumbnail(p: &Path) -> Option<Pixmap> {
    let img = image::open(p).ok()?;
    let (w, h) = ((THUMB_W * 2.0) as u32, (THUMB_H * 2.0) as u32);
    let img = img.resize_to_fill(w, h, image::imageops::FilterType::Triangle).to_rgba8();
    let mut pm = Pixmap::new(w, h)?;
    for (d, s) in pm.data_mut().chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
        d.copy_from_slice(&[s[0], s[1], s[2], 255]);
    }
    Some(pm)
}

/// A spring id for `item`; `part` tells its springs apart.
fn key(item: Item, part: u64) -> u64 {
    let base = match item {
        Item::Wallpaper(i) => 100 + i as u64,
        Item::Frost(i) => 200 + i as u64,
        Item::Lock(i) => 300 + i as u64,
        Item::Tap => 400,
        Item::Natural => 401,
        Item::Speed => 402,
        Item::Magnify => 403,
        Item::Rate(i) => 500 + i as u64,
        Item::Delay(i) => 600 + i as u64,
        Item::Scale(d, i) => 700 + d as u64 * 10 + i as u64,
        Item::Side(d, i) => 800 + d as u64 * 10 + i as u64,
    };
    base * 10 + part
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Item {
    Wallpaper(usize),
    Frost(usize),
    Lock(usize),
    Tap,
    Natural,
    Speed,
    Magnify,
    Rate(usize),
    Delay(usize),
    /// (display, choice)
    Scale(usize, usize),
    Side(usize, usize),
}

/// A row: its title, and what sits on its right.
enum Control {
    Segments(Vec<(Item, String, bool)>),
    Switch(Item, bool),
    Slider(Item, f32),
}

struct Settings {
    font: Font,
    bold: Font,
    v: Values,
    outs: Vec<String>,
    walls: Vec<(String, Option<Pixmap>)>,
    hover: Option<Item>,
    /// The control the left button went down on.
    pressed: Option<Item>,
    springs: Springs,
    /// Hit boxes from the last draw: (item, x, y, w, h).
    hits: Vec<(Item, f32, f32, f32, f32)>,
}

impl Settings {
    fn hit(&self, x: f32, y: f32) -> Option<Item> {
        self.hits.iter().find(|&&(_, hx, hy, hw, hh)| x >= hx && x < hx + hw && y >= hy && y < hy + hh).map(|h| h.0)
    }

    fn sections(&self) -> Vec<(&'static str, Vec<(String, Control)>)> {
        let v = &self.v;
        let seg = |opts: &[(&str, i64)], cur: i64, mk: fn(usize) -> Item| {
            Control::Segments(opts.iter().enumerate().map(|(i, (l, x))| (mk(i), l.to_string(), *x == cur)).collect())
        };
        let frost: Vec<_> = FROST.iter().map(|(l, x)| (*l, *x as i64)).collect();
        let lock: Vec<_> = LOCK.iter().map(|(l, x)| (*l, *x as i64)).collect();
        let rate: Vec<_> = RATE.iter().map(|(l, x)| (*l, *x as i64)).collect();
        let delay: Vec<_> = DELAY.iter().map(|(l, x)| (*l, *x as i64)).collect();
        let mut screens = Vec::new();
        for (d, name) in self.outs.iter().enumerate() {
            let (scale, side) = v.display(name);
            let cur = SCALE.iter().position(|s| Some(s.1) == scale).unwrap_or(0);
            screens.push((format!("{} scale", display_label(name)), Control::Segments(SCALE.iter().enumerate().map(|(i, s)| (Item::Scale(d, i), s.0.to_string(), i == cur)).collect())));
            if d > 0 {
                let cur = SIDE.iter().position(|s| Some(s.1) == side.as_deref()).unwrap_or(1);
                screens.push(("    Arrangement".into(), Control::Segments(SIDE.iter().enumerate().map(|(i, s)| (Item::Side(d, i), s.0.to_string(), i == cur)).collect())));
            }
        }
        let l = |rows: Vec<(&str, Control)>| rows.into_iter().map(|(a, b)| (a.to_string(), b)).collect::<Vec<_>>();
        let mut out = vec![
            ("Appearance", vec![("Glass frost".to_string(), seg(&frost, v.frost as i64, Item::Frost))]),
            ("Dock", vec![("Magnification".to_string(), Control::Switch(Item::Magnify, v.dock_magnify))]),
            ("Lock Screen", vec![("Lock when idle for".to_string(), seg(&lock, v.lock_after as i64, Item::Lock))]),
            (
                "Trackpad & Mouse",
                l(vec![
                    ("Tap to click", Control::Switch(Item::Tap, v.tap_to_click)),
                    ("Natural scrolling", Control::Switch(Item::Natural, v.natural_scroll)),
                    ("Pointer speed", Control::Slider(Item::Speed, ((v.pointer_speed + 1.0) / 2.0) as f32)),
                ]),
            ),
            (
                "Keyboard",
                l(vec![
                    ("Key repeat rate", seg(&rate, v.repeat_rate as i64, Item::Rate)),
                    ("Delay until repeat", seg(&delay, v.repeat_delay as i64, Item::Delay)),
                ]),
            ),
        ];
        if !screens.is_empty() {
            out.insert(1, ("Displays", screens));
        }
        out
    }

    fn height(&self) -> f32 {
        let mut h = 58.0 + 24.0 + THUMB_H + 8.0;
        for (_, rows) in self.sections() {
            h += 34.0 + rows.len() as f32 * ROW;
        }
        h + PAD
    }

    /// Changes the value `item` controls; `save` writes the file (a slider saves on release).
    fn apply(&mut self, item: Item, x: f32, save: bool) {
        let v = &mut self.v;
        match item {
            Item::Wallpaper(i) => v.wallpaper = self.walls.get(i).map(|w| w.0.clone()),
            Item::Frost(i) => v.frost = FROST[i].1,
            Item::Lock(i) => v.lock_after = LOCK[i].1,
            Item::Tap => v.tap_to_click = !v.tap_to_click,
            Item::Natural => v.natural_scroll = !v.natural_scroll,
            Item::Magnify => v.dock_magnify = !v.dock_magnify,
            Item::Speed => {
                if let Some(&(_, hx, _, hw, _)) = self.hits.iter().find(|h| h.0 == Item::Speed) {
                    let f = ((x - hx) / hw).clamp(0.0, 1.0) as f64;
                    v.pointer_speed = (f * 2.0 - 1.0).clamp(-1.0, 1.0);
                }
            }
            Item::Rate(i) => v.repeat_rate = RATE[i].1,
            Item::Delay(i) => v.repeat_delay = DELAY[i].1,
            Item::Scale(d, i) => {
                if let Some(name) = self.outs.get(d) {
                    v.set_display(name, Some((i > 0).then_some(SCALE[i].1)), None);
                }
            }
            Item::Side(d, i) => {
                if let Some(name) = self.outs.get(d) {
                    v.set_display(name, None, Some((i != 1).then(|| SIDE[i].1.to_string())));
                }
            }
        }
        if save {
            v.save();
        }
    }
}

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 0.96];
const DIM: [f32; 4] = [1.0, 1.0, 1.0, 0.55];
const BLUE: [f32; 4] = [0.04, 0.52, 1.0, 1.0];

impl Widget for Settings {
    fn spec(&self) -> Spec {
        Spec { namespace: "lumen-settings", layer: Layer::Overlay, anchor: Anchor::empty(), margin: (0, 0, 0, 0), exclusive_zone: -1, keyboard: true }
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        (W as u32, self.height() as u32)
    }

    fn glass(&self, _shell: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        vec![GlassRect { x: 0, y: 0, w: w as i32, h: h as i32, radius: 28, material: Material::Slab }]
    }

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, _w: u32, _h: u32) {
        let mut hits = Vec::new();
        self.springs.frame();
        c.text(&self.bold, "Settings", PAD, 40.0, 22.0, WHITE);
        let mut y = 58.0;
        // Wallpaper thumbnails.
        c.text(&self.bold, "Wallpaper", PAD + 4.0, y + 16.0, 12.0, DIM);
        y += 24.0;
        for (i, (id, thumb)) in self.walls.iter().enumerate().take(THUMB_N) {
            let x = PAD + i as f32 * (THUMB_W + THUMB_GAP);
            match thumb {
                Some(pm) => c.image_rounded(pm, x, y, THUMB_W, THUMB_H, 10.0),
                None => c.rounded_rect(x, y, THUMB_W, THUMB_H, 10.0, [1.0, 1.0, 1.0, 0.1]),
            }
            if self.v.wallpaper.as_deref() == Some(id.as_str()) {
                c.ring_rect(x - 3.0, y - 3.0, THUMB_W + 6.0, THUMB_H + 6.0, 13.0, BLUE);
                c.ring_rect(x - 2.0, y - 2.0, THUMB_W + 4.0, THUMB_H + 4.0, 12.0, BLUE);
                c.ring_rect(x - 1.5, y - 1.5, THUMB_W + 3.0, THUMB_H + 3.0, 11.5, BLUE);
            } else if self.hover == Some(Item::Wallpaper(i)) {
                c.ring_rect(x - 2.0, y - 2.0, THUMB_W + 4.0, THUMB_H + 4.0, 12.0, [1.0, 1.0, 1.0, 0.6]);
            }
            hits.push((Item::Wallpaper(i), x, y, THUMB_W, THUMB_H));
        }
        y += THUMB_H + 8.0;
        for (title, rows) in self.sections() {
            c.text(&self.bold, title, PAD + 4.0, y + 24.0, 12.0, DIM);
            y += 34.0;
            let gh = rows.len() as f32 * ROW;
            c.rounded_rect(PAD, y, W - 2.0 * PAD, gh, 14.0, [1.0, 1.0, 1.0, 0.08]);
            for (r, (label, ctl)) in rows.into_iter().enumerate() {
                let ry = y + r as f32 * ROW;
                if r > 0 {
                    c.rounded_rect(PAD + 14.0, ry, W - 2.0 * PAD - 28.0, 1.0, 0.0, [1.0, 1.0, 1.0, 0.08]);
                }
                c.text(&self.font, &label, PAD + 14.0, ry + ROW / 2.0 + 4.5, 13.0, WHITE);
                let right = W - PAD - 10.0;
                match ctl {
                    Control::Switch(item, on) => {
                        let (sw, sh) = (40.0, 24.0);
                        let (sx, sy) = (right - sw, ry + (ROW - sh) / 2.0);
                        let on = self.springs.get(key(item, 0), on as u8 as f32);
                        let held = self.springs.get(key(item, 1), (self.pressed == Some(item)) as u8 as f32);
                        c.liquid_switch(sx, sy, on, held);
                        hits.push((item, sx - 6.0, ry, sw + 12.0, ROW));
                    }
                    Control::Slider(item, f) => {
                        let tw = 200.0;
                        let tx = right - tw - 6.0;
                        let held = self.springs.get(key(item, 1), (self.pressed == Some(item)) as u8 as f32);
                        c.liquid_slider(tx, ry + ROW / 2.0, tw, f, held);
                        hits.push((item, tx, ry, tw, ROW));
                    }
                    Control::Segments(opts) => {
                        let widths: Vec<f32> = opts.iter().map(|(_, l, _)| self.font.width(l, 12.0) + 20.0).collect();
                        let total: f32 = widths.iter().sum::<f32>() + 4.0;
                        let (mut sx, sy, sh) = (right - total, ry + (ROW - 26.0) / 2.0, 26.0);
                        c.rounded_rect(sx, sy, total, sh, sh / 2.0, [1.0, 1.0, 1.0, 0.10]);
                        c.glass_rim(sx, sy, total, sh, sh / 2.0, 0.35);
                        sx += 2.0;
                        // Where each option sits, and where the selection should be.
                        let mut boxes = Vec::new();
                        let mut target = None;
                        for ((item, l, on), w) in opts.into_iter().zip(widths) {
                            if on {
                                target = Some((sx, w));
                            }
                            boxes.push((item, l, on, sx, w));
                            sx += w;
                        }
                        // The selection slides between options on springs; while it travels
                        // (or is held) it is a glass droplet.
                        let row_key = key(boxes[0].0, 5);
                        let held_on_row = self.pressed.is_some_and(|p| boxes.iter().any(|b| b.0 == p));
                        let held = self.springs.get(row_key + 3, held_on_row as u8 as f32);
                        let sel = target.map(|(tx, tw)| {
                            let x = self.springs.get(row_key + 1, tx);
                            let w = self.springs.get(row_key + 2, tw);
                            let moving = ((x - tx).abs() / 14.0).clamp(0.0, 1.0).max(held);
                            (x, w, moving)
                        });
                        if let Some((x, w, m)) = sel {
                            c.liquid_selection_under(x, sy + 2.0, w, sh - 4.0, m);
                        }
                        for (item, l, on, bx, w) in boxes {
                            if !on && self.hover == Some(item) {
                                c.rounded_rect(bx, sy + 2.0, w, sh - 4.0, (sh - 4.0) / 2.0, [1.0, 1.0, 1.0, 0.08]);
                            }
                            let font = if on { &self.bold } else { &self.font };
                            c.text(font, &l, bx + (w - font.width(&l, 12.0)) / 2.0, sy + sh / 2.0 + 4.0, 12.0, if on { WHITE } else { [1.0, 1.0, 1.0, 0.8] });
                            hits.push((item, bx, sy, w, sh));
                        }
                        if let Some((x, w, m)) = sel {
                            c.liquid_selection(x, sy + 2.0, w, sh - 4.0, m);
                        }
                    }
                }
            }
            y += gh;
        }
        self.hits = hits;
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let h = pos.and_then(|(x, y)| self.hit(x as f32, y as f32));
        let changed = h != self.hover;
        self.hover = h;
        changed
    }

    fn press(&mut self, x: f64, y: f64, _shell: &ShellModel) -> bool {
        self.pressed = self.hit(x as f32, y as f32);
        if self.pressed == Some(Item::Speed) {
            self.apply(Item::Speed, x as f32, false);
        }
        self.pressed.is_some()
    }

    fn drag(&mut self, x: f64, _y: f64, _shell: &ShellModel) -> bool {
        if self.pressed == Some(Item::Speed) {
            self.apply(Item::Speed, x as f32, false);
            return true;
        }
        false
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        let (x, y) = (x as f32, y as f32);
        let pressed = self.pressed.take();
        match pressed {
            // A slider drag ends wherever the pointer is.
            Some(Item::Speed) => self.apply(Item::Speed, x, true),
            Some(p) if self.hit(x, y) == Some(p) => self.apply(p, x, true),
            _ => {}
        }
    }

    fn animating(&self) -> bool {
        self.springs.moving() || self.pressed.is_some()
    }

    fn key(&mut self, ev: &KeyEvent, _mods: &Modifiers, _shell: &ShellModel, ctl: &Ctl) -> bool {
        if ev.keysym == Keysym::Escape {
            ctl.exit();
        }
        false
    }

    fn keyboard_left(&mut self, ctl: &Ctl) {
        ctl.exit();
    }

    fn tick(&mut self) -> bool {
        false
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_guard) = lumen_shell::single::toggle("lumen-settings") else {
        return Ok(());
    };
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let v = std::fs::read_to_string(path()).map(|t| Values::parse(&t)).unwrap_or_default();
    // The chosen wallpaper first among the files, so it is always on show.
    let mut list = wallpapers();
    if let Some(cur) = &v.wallpaper {
        if let Some(i) = list.iter().position(|w| &w.0 == cur) {
            if i >= THUMB_N {
                let w = list.remove(i);
                list.insert(THUMB_N - 1, w);
            }
        }
    }
    list.truncate(THUMB_N * 2);
    // Pictures that fail to load (other formats) are left out.
    let mut walls: Vec<_> = std::thread::scope(|s| {
        let jobs: Vec<_> = list.iter().map(|(id, p)| s.spawn(move || (id.clone(), thumbnail(p)))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).filter(|w| w.1.is_some()).collect()
    });
    walls.truncate(THUMB_N);
    layer::run(Settings { font, bold, v, outs: displays(), walls, hover: None, pressed: None, springs: Springs::default(), hits: Vec::new() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let v = Values { wallpaper: Some("/x y.png".into()), frost: 4, lock_after: 0, tap_to_click: false, natural_scroll: true, pointer_speed: -0.5, repeat_rate: 40, repeat_delay: 150, dock_magnify: false, displays: vec![("DP-2".into(), Some(1.5), Some("left".into()))] };
        assert_eq!(Values::parse(&v.text()), v);
    }
}
