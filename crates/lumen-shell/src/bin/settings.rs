//! lumen-settings: Lumen's System Settings, laid out like macOS Tahoe's: a window with a glass
//! sidebar (window buttons on top, then each section with its coloured icon) and one page at a
//! time on the right. Writes ~/.config/lumen/settings.conf, which the compositor and shell watch,
//! so every change applies at once. Displays shows an arrangement map you can drag the displays
//! around on, "Larger Text … More Space" scaling with the size it looks like, resolution and
//! refresh rate, brightness and Night Shift.
//!
//! Tests: `LUMEN_SETTINGS_PAGE=displays` opens on that page; `LUMEN_CC_DRY=1` leaves the
//! backlight alone.

use std::path::{Path, PathBuf};

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    liquid::Springs,
    localsend as ls,
    ui::{Canvas, Font},
};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};

const WIN_W: f32 = 860.0;
const WIN_H: f32 = 600.0;
/// The sidebar's width (glass); the page starts right of it.
const SIDE_W: f32 = 232.0;
const X0: f32 = SIDE_W + 28.0;
const CW: f32 = WIN_W - X0 - 28.0;
const ROW: f32 = 44.0;
const TOP: f32 = 64.0;
const THUMBS_PER_ROW: usize = 3;
const THUMB_GAP: f32 = 14.0;
const THUMB_W: f32 = (CW - (THUMBS_PER_ROW as f32 - 1.0) * THUMB_GAP) / THUMBS_PER_ROW as f32;
const THUMB_H: f32 = THUMB_W * 10.0 / 16.0;

const FROST: [(&str, usize); 4] = [("Subtle", 2), ("Standard", 3), ("Heavy", 4), ("Max", 5)];
const LOCK: [(&str, u64); 5] = [("1 min", 60), ("5 min", 300), ("15 min", 900), ("1 hour", 3600), ("Never", 0)];
const RATE: [(&str, i32); 3] = [("Slow", 15), ("Normal", 25), ("Fast", 40)];
const DELAY: [(&str, i32); 3] = [("Long", 400), ("Normal", 200), ("Short", 150)];
/// "Larger Text … More Space": scale factors offered, largest text first.
const SCALES: [f64; 5] = [2.0, 1.75, 1.5, 1.25, 1.0];
const VIS: [&str; 3] = ["Off", "Everyone for 10 Minutes", "Everyone"];

const WHITE: [f32; 4] = [1.0, 1.0, 1.0, 0.96];
const DIM: [f32; 4] = [1.0, 1.0, 1.0, 0.55];
const FAINT: [f32; 4] = [1.0, 1.0, 1.0, 0.38];
const BLUE: [f32; 4] = [0.04, 0.52, 1.0, 1.0];
const BODY: [f32; 4] = [0.115, 0.115, 0.125, 1.0];
const GROUP: [f32; 4] = [1.0, 1.0, 1.0, 0.055];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Page {
    Wallpaper,
    Appearance,
    Displays,
    Dock,
    Lock,
    Trackpad,
    Keyboard,
    AirDrop,
}

const PAGES: [Page; 8] = [Page::Wallpaper, Page::Appearance, Page::Displays, Page::Dock, Page::Lock, Page::Trackpad, Page::Keyboard, Page::AirDrop];

impl Page {
    fn title(self) -> &'static str {
        match self {
            Page::Wallpaper => "Wallpaper",
            Page::Appearance => "Appearance",
            Page::Displays => "Displays",
            Page::Dock => "Desktop & Dock",
            Page::Lock => "Lock Screen",
            Page::Trackpad => "Trackpad & Mouse",
            Page::Keyboard => "Keyboard",
            Page::AirDrop => "AirDrop",
        }
    }
    fn color(self) -> [f32; 4] {
        match self {
            Page::Wallpaper => [0.18, 0.72, 0.93, 1.0],
            Page::Appearance => [0.22, 0.22, 0.24, 1.0],
            Page::Displays => [0.10, 0.48, 0.98, 1.0],
            Page::Dock => [0.20, 0.20, 0.22, 1.0],
            Page::Lock => [0.20, 0.20, 0.22, 1.0],
            Page::Trackpad => [0.55, 0.56, 0.60, 1.0],
            Page::Keyboard => [0.55, 0.56, 0.60, 1.0],
            Page::AirDrop => [0.10, 0.48, 0.98, 1.0],
        }
    }
    fn id(self) -> &'static str {
        match self {
            Page::Wallpaper => "wallpaper",
            Page::Appearance => "appearance",
            Page::Displays => "displays",
            Page::Dock => "dock",
            Page::Lock => "lock",
            Page::Trackpad => "trackpad",
            Page::Keyboard => "keyboard",
            Page::AirDrop => "airdrop",
        }
    }
}

// ---------- settings.conf ----------

#[derive(Debug, Clone, Default, PartialEq)]
struct DisplayConf {
    name: String,
    scale: Option<f64>,
    side: Option<String>,
    at: Option<(i32, i32)>,
    mode: Option<(i32, i32, i32)>,
    off: bool,
}

impl DisplayConf {
    fn parse(name: &str, val: &str) -> DisplayConf {
        let mut d = DisplayConf { name: name.to_string(), ..Default::default() };
        for w in val.split([' ', ',']).filter(|w| !w.is_empty()) {
            if w == "off" {
                d.off = true;
            } else if let Some(xy) = w.strip_prefix("at:") {
                if let Some((x, y)) = xy.split_once(':') {
                    d.at = x.parse().ok().zip(y.parse().ok());
                }
            } else if w.contains('x') && w.starts_with(|c: char| c.is_ascii_digit()) {
                let (wh, hz) = w.split_once('@').unwrap_or((w, "0"));
                if let Some((a, b)) = wh.split_once('x') {
                    d.mode = (|| Some((a.parse().ok()?, b.parse().ok()?, hz.parse::<f64>().ok()?.round() as i32)))();
                }
            } else if let Ok(n) = w.parse::<f64>() {
                d.scale = Some(n);
            } else {
                d.side = Some(w.to_string());
            }
        }
        d
    }
    fn text(&self) -> String {
        let mut words = Vec::new();
        if self.off {
            words.push("off".to_string());
        }
        if let Some(s) = self.scale {
            words.push(s.to_string());
        }
        if let Some(s) = &self.side {
            words.push(s.clone());
        }
        if let Some((x, y)) = self.at {
            words.push(format!("at:{x}:{y}"));
        }
        if let Some((w, h, r)) = self.mode {
            words.push(format!("{w}x{h}@{r}"));
        }
        words.join(" ")
    }
}

/// What the file holds. Unknown lines are kept on write.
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
    displays: Vec<DisplayConf>,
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
                _ if k.starts_with("display.") => v.displays.push(DisplayConf::parse(&k["display.".len()..], val)),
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
        for d in &self.displays {
            let t = d.text();
            if !t.is_empty() {
                s += &format!("display.{} = {t}\n", d.name);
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
        // Keys these pages don't own (airdrop, night shift, …) stay as they are.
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

    fn display(&mut self, name: &str) -> &mut DisplayConf {
        if let Some(i) = self.displays.iter().position(|d| d.name == name) {
            return &mut self.displays[i];
        }
        self.displays.push(DisplayConf { name: name.to_string(), ..Default::default() });
        self.displays.last_mut().unwrap()
    }
}

// ---------- displays as the compositor sees them ----------

#[derive(Debug, Clone, PartialEq)]
struct Screen {
    name: String,
    label: String,
    main: bool,
    builtin: bool,
    mode: (i32, i32, i32),
    modes: Vec<(i32, i32, i32)>,
    scale: f64,
    at: (i32, i32),
    size: (i32, i32),
    /// Connected but turned off.
    off: bool,
}

fn screens() -> Vec<Screen> {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let Ok(text) = std::fs::read_to_string(dir.join("lumen-displays.json")) else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Array(list)) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    let tri = |v: &serde_json::Value| -> Option<(i32, i32, i32)> { Some((v[0].as_i64()? as i32, v[1].as_i64()? as i32, v[2].as_i64()? as i32)) };
    let pair = |v: &serde_json::Value| -> Option<(i32, i32)> { Some((v[0].as_i64()? as i32, v[1].as_i64()? as i32)) };
    list.iter()
        .filter_map(|d| {
            Some(Screen {
                name: d["name"].as_str()?.to_string(),
                label: d["label"].as_str().unwrap_or("Display").to_string(),
                main: d["main"].as_bool().unwrap_or(false),
                builtin: d["builtin"].as_bool().unwrap_or(false),
                mode: tri(&d["mode"])?,
                modes: d["modes"].as_array().map(|m| m.iter().filter_map(tri).collect()).unwrap_or_default(),
                scale: d["scale"].as_f64().unwrap_or(1.0),
                at: pair(&d["at"]).unwrap_or((0, 0)),
                size: pair(&d["size"])?,
                off: d["off"].as_bool().unwrap_or(false),
            })
        })
        .collect()
}

/// The built-in panel's backlight: (device, current, max).
fn backlight() -> Option<(String, u32, u32)> {
    let rd = std::fs::read_dir("/sys/class/backlight").ok()?;
    let e = rd.flatten().next()?;
    let read = |f: &str| std::fs::read_to_string(e.path().join(f)).ok()?.trim().parse::<u32>().ok();
    Some((e.file_name().to_string_lossy().into_owned(), read("brightness")?, read("max_brightness")?))
}

fn set_backlight(dev: &str, value: u32) {
    if std::env::var_os("LUMEN_CC_DRY").is_some() {
        eprintln!("[dry] backlight {dev} {value}");
        return;
    }
    let dev = dev.to_string();
    std::thread::spawn(move || {
        let _ = (|| -> zbus::Result<()> {
            let conn = zbus::blocking::Connection::system()?;
            conn.call_method(Some("org.freedesktop.login1"), "/org/freedesktop/login1/session/auto", Some("org.freedesktop.login1.Session"), "SetBrightness", &("backlight", dev.as_str(), value))?;
            Ok(())
        })();
    });
}

// ---------- wallpapers ----------

/// The live sun's thumbnail: a few of the night picture's rings (Lumen draws the real one).
fn sun_thumbnail() -> Pixmap {
    let (w, h) = ((THUMB_W * 2.0) as u32, (THUMB_H * 2.0) as u32);
    let stops: [(f32, [f32; 3]); 9] = [
        (0.0, [82.0, 0.0, 20.0]),
        (0.06, [137.0, 0.0, 28.0]),
        (0.12, [254.0, 135.0, 104.0]),
        (0.18, [255.0, 56.0, 143.0]),
        (0.30, [254.0, 207.0, 240.0]),
        (0.37, [2.0, 153.0, 232.0]),
        (0.43, [80.0, 84.0, 175.0]),
        (0.55, [129.0, 3.0, 58.0]),
        (0.8, [82.0, 0.0, 20.0]),
    ];
    let mut pm = Pixmap::new(w, h).expect("thumbnail size");
    let k = w.max(h) as f32;
    for (i, px) in pm.data_mut().chunks_exact_mut(4).enumerate() {
        let (x, y) = ((i as u32 % w) as f32, (i as u32 / w) as f32);
        // the picture's square covers the thumbnail; the sun sits at 0.5, 0.717 of it
        let (u, v) = ((x - w as f32 / 2.0) / k + 0.5, (y - h as f32 / 2.0) / k + 0.5);
        let r = ((u - 0.5).powi(2) + (v - 0.717).powi(2)).sqrt();
        let j = stops.partition_point(|s| s.0 <= r).clamp(1, stops.len() - 1);
        let (a, b) = (stops[j - 1], stops[j]);
        let t = ((r - a.0) / (b.0 - a.0)).clamp(0.0, 1.0);
        for c in 0..3 {
            px[c] = (a.1[c] + (b.1[c] - a.1[c]) * t) as u8;
        }
        px[3] = 255;
    }
    pm
}

/// Wallpapers to offer: GNOME's current one, then pictures from the usual folders.
fn wallpapers() -> Vec<(String, PathBuf)> {
    let mut out = vec![("sun".to_string(), PathBuf::from("sun"))];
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
    if p == Path::new("sun") {
        return Some(sun_thumbnail());
    }
    let img = image::open(p).ok()?;
    let (w, h) = ((THUMB_W * 2.0) as u32, (THUMB_H * 2.0) as u32);
    let img = img.resize_to_fill(w, h, image::imageops::FilterType::Triangle).to_rgba8();
    let mut pm = Pixmap::new(w, h)?;
    for (d, s) in pm.data_mut().chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
        d.copy_from_slice(&[s[0], s[1], s[2], 255]);
    }
    Some(pm)
}

// ---------- controls ----------

#[derive(Debug, Clone, Copy, PartialEq)]
enum Item {
    Nav(usize),
    Close,
    Minimize,
    Wallpaper(usize),
    Frost(usize),
    Lock(usize),
    Tap,
    Natural,
    Speed,
    Magnify,
    Rate(usize),
    Delay(usize),
    /// Which display the page shows.
    Pick(usize),
    /// A display on the arrangement map (drag to move).
    Map(usize),
    Scale(usize),
    Res(usize),
    Hz(usize),
    Brightness,
    /// Use This Display (on/off).
    Use,
    Night,
    NightAuto,
    Warmth,
    Vis(usize),
    /// Screen corner size (index into CORNERS).
    Corners(usize),
    /// The live sun: on, music, follow the sun, how much, on battery (index into WALL_BATTERY).
    WallLive,
    WallMusic,
    WallMotion,
    WallSun,
    WallStrength,
    WallBattery(usize),
}

/// Rounded screen corners: (label, radius in logical px).
const CORNERS: [(&str, u32); 4] = [("Off", 0), ("Small", 8), ("Medium", 12), ("Large", 18)];
const WALL_BATTERY: [(&str, &str); 3] = [("As on power", "full"), ("Calm", "calm"), ("Still", "still")];

/// A spring id for `item`; `part` tells its springs apart.
fn key(item: Item, part: u64) -> u64 {
    let base = match item {
        Item::Nav(i) => 10 + i as u64,
        Item::Close => 30,
        Item::Minimize => 31,
        Item::Wallpaper(i) => 100 + i as u64,
        Item::Frost(i) => 200 + i as u64,
        Item::Lock(i) => 300 + i as u64,
        Item::Tap => 400,
        Item::Natural => 401,
        Item::Speed => 402,
        Item::Magnify => 403,
        Item::Brightness => 404,
        Item::Use => 408,
        Item::Night => 405,
        Item::NightAuto => 406,
        Item::Warmth => 407,
        Item::Rate(i) => 500 + i as u64,
        Item::Delay(i) => 600 + i as u64,
        Item::Pick(i) => 700 + i as u64,
        Item::Map(i) => 750 + i as u64,
        Item::Scale(i) => 800 + i as u64,
        Item::Res(i) => 850 + i as u64,
        Item::Hz(i) => 900 + i as u64,
        Item::Vis(i) => 950 + i as u64,
        Item::Corners(i) => 980 + i as u64,
        Item::WallLive => 1000,
        Item::WallMusic => 1001,
        Item::WallSun => 1002,
        Item::WallStrength => 1003,
        Item::WallMotion => 1004,
        Item::WallBattery(i) => 1010 + i as u64,
    };
    base * 10 + part
}

/// A row: its title, and what sits on its right.
enum Control {
    Segments(Vec<(Item, String, bool)>),
    Switch(Item, bool),
    Slider(Item, f32),
    Text(String),
}

struct Settings {
    font: Font,
    bold: Font,
    v: Values,
    page: Page,
    screens: Vec<Screen>,
    /// The display the Displays page is about.
    pick: usize,
    walls: Vec<(String, Option<Pixmap>)>,
    hover: Option<Item>,
    /// The control the left button went down on.
    pressed: Option<Item>,
    /// Dragging a display on the map: (which, pointer offset inside it in map px).
    map_drag: Option<(usize, f32, f32)>,
    /// Where the dragged display is on the map, in logical points (main at 0,0).
    map_pos: Option<(f32, f32)>,
    springs: Springs,
    /// Hit boxes from the last draw: (item, x, y, w, h).
    hits: Vec<(Item, f32, f32, f32, f32)>,
    /// Page scroll (pages taller than the window).
    scroll: f32,
    content_h: f32,
    backlight: Option<(String, u32, u32)>,
    /// When the display list was last read.
    last_poll: std::time::Instant,
    /// The arrangement map's origin and scale from the last draw: (x, y, px per point).
    map_geo: (f32, f32, f32),
}

impl Settings {
    fn hit(&self, x: f32, y: f32) -> Option<Item> {
        self.hits.iter().rev().find(|&&(_, hx, hy, hw, hh)| x >= hx && x < hx + hw && y >= hy && y < hy + hh).map(|h| h.0)
    }

    fn screen(&self) -> Option<&Screen> {
        self.screens.get(self.pick)
    }

    /// The rows on the current page (below anything drawn specially).
    fn rows(&self) -> Vec<(&'static str, Vec<(String, Control)>)> {
        let v = &self.v;
        let seg = |opts: &[(&str, i64)], cur: i64, mk: fn(usize) -> Item| Control::Segments(opts.iter().enumerate().map(|(i, (l, x))| (mk(i), l.to_string(), *x == cur)).collect());
        let l = |rows: Vec<(&str, Control)>| rows.into_iter().map(|(a, b)| (a.to_string(), b)).collect::<Vec<_>>();
        match self.page {
            Page::Wallpaper => Vec::new(),
            Page::Appearance => {
                let frost: Vec<_> = FROST.iter().map(|(l, x)| (*l, *x as i64)).collect();
                vec![("Liquid Glass", l(vec![("Frost", seg(&frost, v.frost as i64, Item::Frost))]))]
            }
            Page::Dock => vec![("Dock", l(vec![("Magnification", Control::Switch(Item::Magnify, v.dock_magnify))]))],
            Page::Lock => {
                let lock: Vec<_> = LOCK.iter().map(|(l, x)| (*l, *x as i64)).collect();
                vec![("", l(vec![("Lock when idle for", seg(&lock, v.lock_after as i64, Item::Lock))]))]
            }
            Page::Trackpad => vec![(
                "",
                l(vec![
                    ("Tap to click", Control::Switch(Item::Tap, v.tap_to_click)),
                    ("Natural scrolling", Control::Switch(Item::Natural, v.natural_scroll)),
                    ("Tracking speed", Control::Slider(Item::Speed, ((v.pointer_speed + 1.0) / 2.0) as f32)),
                ]),
            )],
            Page::Keyboard => {
                let rate: Vec<_> = RATE.iter().map(|(l, x)| (*l, *x as i64)).collect();
                let delay: Vec<_> = DELAY.iter().map(|(l, x)| (*l, *x as i64)).collect();
                vec![("", l(vec![("Key repeat rate", seg(&rate, v.repeat_rate as i64, Item::Rate)), ("Delay until repeat", seg(&delay, v.repeat_delay as i64, Item::Delay))]))]
            }
            Page::AirDrop => {
                let cur = match ls::visibility() {
                    ls::Visibility::Off => 0,
                    ls::Visibility::For(_) => 1,
                    ls::Visibility::Everyone => 2,
                };
                let apple = if lumen_shell::apple::available() {
                    "iPhones and Macs: while “Everyone for 10 Minutes” (Wi-Fi pauses)"
                } else {
                    "iPhones and Macs: install owly"
                };
                vec![(
                    "",
                    vec![
                        ("Allow me to be discovered by".into(), Control::Segments(VIS.iter().enumerate().map(|(i, s)| (Item::Vis(i), s.to_string(), i == cur)).collect())),
                        ("Name".into(), Control::Text(ls::alias())),
                        ("Apple devices".into(), Control::Text(apple.into())),
                        ("Android, Windows, Linux".into(), Control::Text("with the LocalSend app".into())),
                    ],
                )]
            }
            Page::Displays => {
                let Some(s) = self.screen() else { return Vec::new() };
                let mut rows: Vec<(&'static str, Vec<(String, Control)>)> = Vec::new();
                // Any display but the last one in use can be turned off.
                let others_on = self.screens.iter().any(|o| o.name != s.name && !o.off);
                if s.off {
                    return vec![("", vec![("Use This Display".into(), Control::Switch(Item::Use, false))])];
                }
                // Resolutions this display offers (largest first, a handful).
                let mut sizes: Vec<(i32, i32)> = Vec::new();
                for m in &s.modes {
                    if !sizes.contains(&(m.0, m.1)) {
                        sizes.push((m.0, m.1));
                    }
                }
                sizes.truncate(4);
                let mut first = Vec::new();
                if others_on {
                    first.push(("Use This Display".into(), Control::Switch(Item::Use, true)));
                }
                if sizes.len() > 1 {
                    first.push(("Resolution".into(), Control::Segments(sizes.iter().enumerate().map(|(i, (w, h))| (Item::Res(i), format!("{w}×{h}"), (s.mode.0, s.mode.1) == (*w, *h))).collect())));
                }
                let mut rates: Vec<i32> = s.modes.iter().filter(|m| (m.0, m.1) == (s.mode.0, s.mode.1)).map(|m| m.2).collect();
                rates.sort_by(|a, b| b.cmp(a));
                rates.dedup();
                rates.truncate(5);
                if rates.len() > 1 {
                    first.push(("Refresh rate".into(), Control::Segments(rates.iter().enumerate().map(|(i, r)| (Item::Hz(i), format!("{r} Hz"), *r == s.mode.2)).collect())));
                } else {
                    first.push(("Refresh rate".into(), Control::Text(format!("{} Hz", s.mode.2))));
                }
                if s.builtin {
                    if let Some((_, cur, max)) = &self.backlight {
                        first.push(("Brightness".into(), Control::Slider(Item::Brightness, *cur as f32 / (*max).max(1) as f32)));
                    }
                }
                rows.push(("", first));
                let night = ls::setting("night_shift").unwrap_or_default();
                let temp: f32 = ls::setting("night_temp").and_then(|t| t.parse().ok()).unwrap_or(4000.0);
                rows.push((
                    "Night Shift",
                    vec![
                        ("Turn on now".into(), Control::Switch(Item::Night, night == "on")),
                        ("Every night, 21:00 to 07:00".into(), Control::Switch(Item::NightAuto, night == "auto")),
                        ("Colour temperature".into(), Control::Slider(Item::Warmth, ((6500.0 - temp) / (6500.0 - 2700.0)).clamp(0.0, 1.0))),
                    ],
                ));
                let corners: u32 = ls::setting("screen_corners").and_then(|t| t.parse().ok()).unwrap_or(12);
                rows.push((
                    "Screen",
                    vec![(
                        "Rounded corners".into(),
                        Control::Segments(CORNERS.iter().enumerate().map(|(i, (label, r))| (Item::Corners(i), label.to_string(), *r == corners)).collect()),
                    )],
                ));
                rows
            }
        }
    }

    /// Changes the value `item` controls; `save` writes the file (a slider saves on release).
    fn apply(&mut self, item: Item, x: f32, save: bool) {
        let slider = |hits: &[(Item, f32, f32, f32, f32)]| hits.iter().find(|h| h.0 == item).map(|&(_, hx, _, hw, _)| ((x - hx) / hw).clamp(0.0, 1.0));
        let shown = self.screen().cloned();
        let v = &mut self.v;
        match item {
            Item::Nav(i) => {
                self.page = PAGES[i];
                self.scroll = 0.0;
                return;
            }
            Item::Close | Item::Minimize | Item::Map(_) => return,
            Item::Wallpaper(i) => v.wallpaper = self.walls.get(i).map(|w| w.0.clone()),
            Item::Frost(i) => v.frost = FROST[i].1,
            Item::Lock(i) => v.lock_after = LOCK[i].1,
            Item::Tap => v.tap_to_click = !v.tap_to_click,
            Item::Natural => v.natural_scroll = !v.natural_scroll,
            Item::Magnify => v.dock_magnify = !v.dock_magnify,
            Item::Speed => {
                if let Some(f) = slider(&self.hits) {
                    v.pointer_speed = (f as f64 * 2.0 - 1.0).clamp(-1.0, 1.0);
                }
            }
            Item::Rate(i) => v.repeat_rate = RATE[i].1,
            Item::Delay(i) => v.repeat_delay = DELAY[i].1,
            Item::Pick(i) => {
                self.pick = i;
                return;
            }
            Item::Use => {
                if let Some(s) = &shown {
                    let others_on = self.screens.iter().any(|o| o.name != s.name && !o.off);
                    if s.off || others_on {
                        v.display(&s.name).off = !s.off;
                    }
                }
            }
            Item::Scale(i) => {
                if let Some(s) = &shown {
                    v.display(&s.name).scale = Some(SCALES[i]);
                }
            }
            Item::Res(i) => {
                if let Some(s) = &shown {
                    let mut sizes: Vec<(i32, i32)> = Vec::new();
                    for m in &s.modes {
                        if !sizes.contains(&(m.0, m.1)) {
                            sizes.push((m.0, m.1));
                        }
                    }
                    if let Some(&(w, h)) = sizes.get(i) {
                        let hz = s.modes.iter().filter(|m| (m.0, m.1) == (w, h)).map(|m| m.2).max().unwrap_or(60);
                        v.display(&s.name).mode = Some((w, h, hz));
                    }
                }
            }
            Item::Hz(i) => {
                if let Some(s) = &shown {
                    let mut rates: Vec<i32> = s.modes.iter().filter(|m| (m.0, m.1) == (s.mode.0, s.mode.1)).map(|m| m.2).collect();
                    rates.sort_by(|a, b| b.cmp(a));
                    rates.dedup();
                    if let Some(&r) = rates.get(i) {
                        v.display(&s.name).mode = Some((s.mode.0, s.mode.1, r));
                    }
                }
            }
            Item::Brightness => {
                if let (Some(f), Some((dev, cur, max))) = (slider(&self.hits), self.backlight.as_mut()) {
                    *cur = ((f * *max as f32).round() as u32).max(1);
                    set_backlight(dev, *cur);
                }
                return;
            }
            Item::Night => {
                let on = ls::setting("night_shift").as_deref() == Some("on");
                ls::set_setting("night_shift", if on { "off" } else { "on" });
                return;
            }
            Item::NightAuto => {
                let auto = ls::setting("night_shift").as_deref() == Some("auto");
                ls::set_setting("night_shift", if auto { "off" } else { "auto" });
                return;
            }
            Item::Warmth => {
                if let Some(f) = slider(&self.hits) {
                    let k = (6500.0 - f * (6500.0 - 2700.0)).round() as u32;
                    ls::set_setting("night_temp", &k.to_string());
                }
                return;
            }
            Item::Corners(i) => {
                ls::set_setting("screen_corners", &CORNERS[i].1.to_string());
                return;
            }
            Item::WallLive | Item::WallMusic | Item::WallMotion => {
                let k = match item {
                    Item::WallLive => "wall_live",
                    Item::WallMusic => "wall_music",
                    _ => "wall_motion",
                };
                let on = ls::setting(k).as_deref() != Some("off");
                ls::set_setting(k, if on { "off" } else { "on" });
                return;
            }
            Item::WallSun => {
                let sun = ls::setting("wall_daytime").as_deref().unwrap_or("sun") == "sun";
                ls::set_setting("wall_daytime", if sun { "scheme" } else { "sun" });
                return;
            }
            Item::WallStrength => {
                if let Some(f) = slider(&self.hits) {
                    ls::set_setting("wall_strength", &format!("{f:.2}"));
                }
                return;
            }
            Item::WallBattery(i) => {
                ls::set_setting("wall_battery", WALL_BATTERY[i].1);
                return;
            }
            Item::Vis(i) => {
                ls::set_visibility(match i {
                    0 => ls::Visibility::Off,
                    1 => ls::Visibility::For(600),
                    _ => ls::Visibility::Everyone,
                });
                return;
            }
        }
        if save {
            v.save();
        }
    }

    // ---------- drawing ----------

    fn draw_sidebar(&mut self, c: &mut Canvas, hits: &mut Vec<(Item, f32, f32, f32, f32)>) {
        // A light veil on the glass, a hairline where it meets the page.
        c.rounded_rect(0.0, 0.0, SIDE_W, WIN_H, 0.0, [0.05, 0.05, 0.08, 0.30]);
        c.rounded_rect(SIDE_W - 1.0, 0.0, 1.0, WIN_H, 0.0, [0.0, 0.0, 0.0, 0.35]);
        // Window buttons.
        let hov = matches!(self.hover, Some(Item::Close | Item::Minimize));
        for (i, (item, col)) in [(Item::Close, [1.0, 0.37, 0.34, 1.0]), (Item::Minimize, [1.0, 0.74, 0.18, 1.0])].into_iter().enumerate() {
            let cx = 22.0 + i as f32 * 20.0;
            c.circle(cx, 22.0, 6.5, col);
            if hov {
                let ink = [0.0, 0.0, 0.0, 0.55];
                match item {
                    Item::Close => {
                        c.polyline(&[(cx - 2.5, 19.5), (cx + 2.5, 24.5)], 1.3, ink);
                        c.polyline(&[(cx + 2.5, 19.5), (cx - 2.5, 24.5)], 1.3, ink);
                    }
                    _ => c.polyline(&[(cx - 3.0, 22.0), (cx + 3.0, 22.0)], 1.3, ink),
                }
            }
            hits.push((item, cx - 9.0, 13.0, 18.0, 18.0));
        }
        c.circle(62.0, 22.0, 6.5, [1.0, 1.0, 1.0, 0.18]);
        // Sections.
        let mut y = 52.0;
        for (i, p) in PAGES.iter().enumerate() {
            if matches!(p, Page::Displays | Page::Lock | Page::AirDrop) {
                y += 10.0;
            }
            let sel = *p == self.page;
            let hover = self.hover == Some(Item::Nav(i));
            if sel {
                c.rounded_rect(10.0, y, SIDE_W - 20.0, 30.0, 8.0, [1.0, 1.0, 1.0, 0.16]);
                c.glass_rim(10.0, y, SIDE_W - 20.0, 30.0, 8.0, 0.25);
            } else if hover {
                c.rounded_rect(10.0, y, SIDE_W - 20.0, 30.0, 8.0, [1.0, 1.0, 1.0, 0.07]);
            }
            icon(c, *p, 20.0, y + 4.0);
            c.text(&self.font, p.title(), 52.0, y + 19.5, 13.0, WHITE);
            hits.push((Item::Nav(i), 10.0, y, SIDE_W - 20.0, 30.0));
            y += 32.0;
        }
    }

    /// Rows in rounded groups from `y`; returns where they end.
    fn draw_rows(&mut self, c: &mut Canvas, mut y: f32, groups: Vec<(&'static str, Vec<(String, Control)>)>, hits: &mut Vec<(Item, f32, f32, f32, f32)>) -> f32 {
        for (title, rows) in groups {
            if rows.is_empty() {
                continue;
            }
            if !title.is_empty() {
                c.text(&self.bold, title, X0 + 4.0, y + 22.0, 13.0, WHITE);
                y += 32.0;
            } else {
                y += 8.0;
            }
            let gh = rows.len() as f32 * ROW;
            c.rounded_rect(X0, y, CW, gh, 12.0, GROUP);
            for (r, (label, ctl)) in rows.into_iter().enumerate() {
                let ry = y + r as f32 * ROW;
                if r > 0 {
                    c.rounded_rect(X0 + 14.0, ry, CW - 28.0, 1.0, 0.0, [1.0, 1.0, 1.0, 0.07]);
                }
                c.text(&self.font, &label, X0 + 14.0, ry + ROW / 2.0 + 4.5, 13.0, WHITE);
                let right = X0 + CW - 12.0;
                match ctl {
                    Control::Text(t) => {
                        let tw = self.font.width(&t, 13.0);
                        c.text(&self.font, &t, right - tw, ry + ROW / 2.0 + 4.5, 13.0, DIM);
                    }
                    Control::Switch(item, on) => {
                        let (sw, sh) = (40.0, 24.0);
                        let (sx, sy) = (right - sw, ry + (ROW - sh) / 2.0);
                        let on = self.springs.get(key(item, 0), on as u8 as f32);
                        let held = self.springs.get(key(item, 1), (self.pressed == Some(item)) as u8 as f32);
                        c.liquid_switch(sx, sy, on, held);
                        hits.push((item, sx - 6.0, ry, sw + 12.0, ROW));
                    }
                    Control::Slider(item, f) => {
                        let tw = 220.0;
                        let tx = right - tw - 6.0;
                        let held = self.springs.get(key(item, 1), (self.pressed == Some(item)) as u8 as f32);
                        c.liquid_slider(tx, ry + ROW / 2.0, tw, f, held);
                        hits.push((item, tx, ry, tw, ROW));
                    }
                    Control::Segments(opts) => self.segments(c, opts, right, ry + (ROW - 26.0) / 2.0, hits),
                }
            }
            y += gh + 6.0;
        }
        y
    }

    /// A segmented control ending at `right`.
    fn segments(&mut self, c: &mut Canvas, opts: Vec<(Item, String, bool)>, right: f32, sy: f32, hits: &mut Vec<(Item, f32, f32, f32, f32)>) {
        let sh = 26.0;
        let widths: Vec<f32> = opts.iter().map(|(_, l, _)| self.font.width(l, 12.0) + 22.0).collect();
        let total: f32 = widths.iter().sum::<f32>() + 4.0;
        let mut sx = right - total;
        c.rounded_rect(sx, sy, total, sh, sh / 2.0, [1.0, 1.0, 1.0, 0.09]);
        c.glass_rim(sx, sy, total, sh, sh / 2.0, 0.3);
        sx += 2.0;
        let mut boxes = Vec::new();
        let mut target = None;
        for ((item, l, on), w) in opts.into_iter().zip(widths) {
            if on {
                target = Some((sx, w));
            }
            boxes.push((item, l, on, sx, w));
            sx += w;
        }
        let Some(first) = boxes.first() else { return };
        let row_key = key(first.0, 5);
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
                c.rounded_rect(bx, sy + 2.0, w, sh - 4.0, (sh - 4.0) / 2.0, [1.0, 1.0, 1.0, 0.07]);
            }
            let font = if on { &self.bold } else { &self.font };
            c.text(font, &l, bx + (w - font.width(&l, 12.0)) / 2.0, sy + sh / 2.0 + 4.0, 12.0, if on { WHITE } else { [1.0, 1.0, 1.0, 0.78] });
            hits.push((item, bx, sy, w, sh));
        }
        if let Some((x, w, m)) = sel {
            c.liquid_selection(x, sy + 2.0, w, sh - 4.0, m);
        }
    }

    fn draw_wallpapers(&mut self, c: &mut Canvas, mut y: f32, hits: &mut Vec<(Item, f32, f32, f32, f32)>) -> f32 {
        // The current one big, like macOS's preview, then all of them.
        let cur = self.walls.iter().position(|w| Some(&w.0) == self.v.wallpaper.as_ref());
        y += 8.0;
        let (pw, ph) = (220.0, 220.0 * 10.0 / 16.0);
        c.rounded_rect(X0, y, CW, ph + 24.0, 14.0, GROUP);
        if let Some(Some(pm)) = cur.and_then(|i| self.walls.get(i)).map(|w| w.1.as_ref()) {
            c.image_rounded(pm, X0 + 12.0, y + 12.0, pw, ph, 10.0);
        } else {
            c.rounded_rect(X0 + 12.0, y + 12.0, pw, ph, 10.0, [1.0, 1.0, 1.0, 0.08]);
        }
        let name = match cur.and_then(|i| self.walls.get(i)) {
            Some((id, _)) if id == "gnome" => "Same as GNOME".to_string(),
            Some((id, _)) if id == "sun" => "Live Sun".to_string(),
            Some((id, _)) => Path::new(id).file_stem().map(|s| s.to_string_lossy().replace(['-', '_'], " ")).unwrap_or_default(),
            None => "Lumen Default".into(),
        };
        c.text(&self.bold, &name, X0 + pw + 30.0, y + 40.0, 15.0, WHITE);
        let sub = if self.v.wallpaper.as_deref() == Some("sun") { "Moves with the time of day and the music" } else { "Shown on every display" };
        c.text(&self.font, sub, X0 + pw + 30.0, y + 62.0, 12.0, DIM);
        y += ph + 24.0 + 22.0;
        c.text(&self.bold, "Pictures", X0 + 4.0, y + 6.0, 13.0, WHITE);
        y += 18.0;
        for (i, (id, thumb)) in self.walls.iter().enumerate() {
            let (col, row) = (i % THUMBS_PER_ROW, i / THUMBS_PER_ROW);
            let x = X0 + col as f32 * (THUMB_W + THUMB_GAP);
            let ty = y + row as f32 * (THUMB_H + THUMB_GAP);
            match thumb {
                Some(pm) => c.image_rounded(pm, x, ty, THUMB_W, THUMB_H, 10.0),
                None => c.rounded_rect(x, ty, THUMB_W, THUMB_H, 10.0, [1.0, 1.0, 1.0, 0.1]),
            }
            if self.v.wallpaper.as_deref() == Some(id.as_str()) {
                for d in [3.0, 2.0, 1.5] {
                    c.ring_rect(x - d, ty - d, THUMB_W + 2.0 * d, THUMB_H + 2.0 * d, 10.0 + d, BLUE);
                }
            } else if self.hover == Some(Item::Wallpaper(i)) {
                c.ring_rect(x - 2.0, ty - 2.0, THUMB_W + 4.0, THUMB_H + 4.0, 12.0, [1.0, 1.0, 1.0, 0.6]);
            }
            hits.push((Item::Wallpaper(i), x, ty, THUMB_W, THUMB_H));
        }
        let rows = self.walls.len().div_ceil(THUMBS_PER_ROW) as f32;
        let y = y + rows * (THUMB_H + THUMB_GAP);
        if self.v.wallpaper.as_deref() != Some("sun") {
            return y;
        }
        let get = |k: &str, d: &str| ls::setting(k).unwrap_or_else(|| d.to_string());
        let on = |k: &str| get(k, "on") != "off";
        let strength: f32 = get("wall_strength", "0.5").parse().unwrap_or(0.5);
        let battery = get("wall_battery", "calm");
        let groups = vec![(
            "Live Sun",
            vec![
                ("Live".to_string(), Control::Switch(Item::WallLive, on("wall_live"))),
                ("Follows the sun (else light / dark mode)".to_string(), Control::Switch(Item::WallSun, get("wall_daytime", "sun") == "sun")),
                ("Moves with the music".to_string(), Control::Switch(Item::WallMusic, on("wall_music"))),
                ("Drifts without music".to_string(), Control::Switch(Item::WallMotion, on("wall_motion"))),
                ("How much".to_string(), Control::Slider(Item::WallStrength, strength)),
                (
                    "On battery".to_string(),
                    Control::Segments(WALL_BATTERY.iter().enumerate().map(|(i, (l, v))| (Item::WallBattery(i), l.to_string(), *v == battery)).collect()),
                ),
            ],
        )];
        self.draw_rows(c, y + 10.0, groups, hits)
    }

    /// The arrangement map, the display picker and the "Larger Text … More Space" choices.
    fn draw_displays(&mut self, c: &mut Canvas, mut y: f32, hits: &mut Vec<(Item, f32, f32, f32, f32)>) -> f32 {
        if self.screens.is_empty() {
            c.text(&self.font, "No displays reported by Lumen.", X0, y + 30.0, 13.0, DIM);
            return y + 50.0;
        }
        // Map: every display to scale, in a dark well.
        let mh = 170.0;
        y += 8.0;
        c.rounded_rect(X0, y, CW, mh, 14.0, [0.0, 0.0, 0.0, 0.28]);
        let (minx, miny, maxx, maxy) = self.screens.iter().filter(|s| !s.off).fold((i32::MAX, i32::MAX, i32::MIN, i32::MIN), |a, s| (a.0.min(s.at.0), a.1.min(s.at.1), a.2.max(s.at.0 + s.size.0), a.3.max(s.at.1 + s.size.1)));
        let (bw, bh) = ((maxx - minx).max(1) as f32, (maxy - miny).max(1) as f32);
        // Room around so a display can be dragged to any side.
        let k = ((CW - 60.0) / (bw * 1.8)).min((mh - 30.0) / (bh * 1.6)).min(0.12);
        let ox = X0 + CW / 2.0 - (minx as f32 + bw / 2.0) * k;
        let oy = y + mh / 2.0 - (miny as f32 + bh / 2.0) * k;
        for (i, s) in self.screens.iter().enumerate().filter(|(_, s)| !s.off) {
            let (mut sx, mut sy) = (s.at.0 as f32, s.at.1 as f32);
            if let (Some((d, _, _)), Some((px, py))) = (self.map_drag, self.map_pos) {
                if d == i {
                    (sx, sy) = (px, py);
                }
            }
            let (rx, ry, rw, rh) = (ox + sx * k, oy + sy * k, s.size.0 as f32 * k, s.size.1 as f32 * k);
            let sel = i == self.pick;
            c.rounded_rect(rx, ry, rw, rh, 5.0, if sel { [0.16, 0.42, 0.85, 1.0] } else { [0.30, 0.31, 0.35, 1.0] });
            c.glass_rim(rx, ry, rw, rh, 5.0, if sel { 0.7 } else { 0.35 });
            if s.main {
                // The menu bar lives here.
                c.rounded_rect(rx + 3.0, ry + 3.0, rw - 6.0, 3.0, 1.5, [1.0, 1.0, 1.0, 0.8]);
            }
            let label = if s.builtin { "Built-in" } else { &s.label };
            let lw = self.font.width(label, 11.0);
            if lw < rw - 6.0 {
                c.text(&self.font, label, rx + (rw - lw) / 2.0, ry + rh / 2.0 + 4.0, 11.0, WHITE);
            }
            hits.push((Item::Map(i), rx, ry, rw, rh));
        }
        if self.screens.len() > 1 {
            c.text(&self.font, "Drag the displays to arrange them.", X0 + 12.0, y + mh - 10.0, 11.0, FAINT);
        }
        self.map_geo = (ox, oy, k);
        y += mh + 14.0;
        // Which display the rest is about.
        if self.screens.len() > 1 {
            let opts: Vec<(Item, String, bool)> = self.screens.iter().enumerate().map(|(i, s)| (Item::Pick(i), format!("{}{}", if s.builtin { "Built-in Display" } else { &s.label }, if s.off { " (Off)" } else { "" }), i == self.pick)).collect();
            let w: f32 = opts.iter().map(|o| self.font.width(&o.1, 12.0) + 22.0).sum::<f32>() + 4.0;
            self.segments(c, opts, X0 + CW / 2.0 + w / 2.0, y, hits);
            y += 40.0;
        }
        let Some(s) = self.screen().cloned() else { return y };
        if s.off {
            return y;
        }
        // "Larger Text … More Space": each scale's look-alike size.
        let n = SCALES.len() as f32;
        let gap = 10.0;
        let tw = (CW - 24.0 - gap * (n - 1.0)) / n;
        let th = 64.0;
        c.rounded_rect(X0, y, CW, th + 64.0, 12.0, GROUP);
        c.text(&self.font, "Larger Text", X0 + 14.0, y + 22.0, 12.0, DIM);
        let mt = self.font.width("More Space", 12.0);
        c.text(&self.font, "More Space", X0 + CW - 14.0 - mt, y + 22.0, 12.0, DIM);
        let cur = self.v.displays.iter().find(|d| d.name == s.name).and_then(|d| d.scale).unwrap_or(s.scale);
        for (i, sc) in SCALES.iter().enumerate() {
            let x = X0 + 12.0 + i as f32 * (tw + gap);
            let ty = y + 34.0;
            let on = (cur - sc).abs() < 0.01;
            let hover = self.hover == Some(Item::Scale(i));
            c.rounded_rect(x, ty, tw, th, 8.0, [1.0, 1.0, 1.0, if on { 0.14 } else if hover { 0.09 } else { 0.05 }]);
            if on {
                for d in [2.0, 1.5] {
                    c.ring_rect(x - d, ty - d, tw + 2.0 * d, th + 2.0 * d, 8.0 + d, BLUE);
                }
            }
            // "Aa" smaller as the space grows.
            let fs = 13.0 + 9.0 * ((sc - 1.0) / 1.0) as f32;
            let aw = self.bold.width("Aa", fs);
            c.text(&self.bold, "Aa", x + (tw - aw) / 2.0, ty + th / 2.0 + fs * 0.35, fs, WHITE);
            let looks = format!("{}×{}", (s.mode.0 as f64 / sc).round(), (s.mode.1 as f64 / sc).round());
            let lw = self.font.width(&looks, 10.5);
            c.text(&self.font, &looks, x + (tw - lw) / 2.0, ty + th + 18.0, 10.5, if on { WHITE } else { FAINT });
            hits.push((Item::Scale(i), x, ty, tw, th));
        }
        y += th + 64.0 + 6.0;
        let rows = self.rows();
        self.draw_rows(c, y, rows, hits)
    }
}

/// The section's icon: a coloured rounded square with a white glyph, like System Settings.
fn icon(c: &mut Canvas, p: Page, x: f32, y: f32) {
    let s = 22.0;
    c.rounded_rect(x, y, s, s, 6.0, p.color());
    c.glass_rim(x, y, s, s, 6.0, 0.25);
    let w = [1.0, 1.0, 1.0, 0.95];
    let (cx, cy) = (x + s / 2.0, y + s / 2.0);
    match p {
        Page::Wallpaper => {
            c.polygon(&[(x + 4.0, y + 17.0), (x + 9.5, y + 9.0), (x + 13.0, y + 13.5), (x + 15.0, y + 11.5), (x + 18.0, y + 17.0)], w);
            c.circle(x + 15.5, y + 7.0, 2.0, w);
        }
        Page::Appearance => {
            c.ring(cx, cy, 6.5, 1.6, w);
            c.polygon(&(0..=16).map(|i| {
                let a = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 16.0;
                (cx + 6.5 * a.cos(), cy + 6.5 * a.sin())
            }).collect::<Vec<_>>(), w);
        }
        Page::Displays => {
            c.ring_rect(x + 4.0, y + 5.0, 14.0, 9.5, 1.5, w);
            c.polyline(&[(cx, y + 14.5), (cx, y + 17.0)], 1.5, w);
            c.polyline(&[(cx - 3.5, y + 17.5), (cx + 3.5, y + 17.5)], 1.5, w);
        }
        Page::Dock => {
            c.ring_rect(x + 4.0, y + 5.0, 14.0, 12.0, 2.0, w);
            c.rounded_rect(x + 6.0, y + 13.0, 10.0, 2.0, 1.0, w);
        }
        Page::Lock => {
            c.arc(cx, y + 9.0, 3.5, std::f32::consts::PI, std::f32::consts::TAU, 1.6, w);
            c.rounded_rect(x + 6.0, y + 9.5, 10.0, 8.0, 1.5, w);
        }
        Page::Trackpad => {
            c.ring_rect(x + 4.0, y + 5.0, 14.0, 12.0, 2.5, w);
            c.polyline(&[(cx, y + 13.5), (cx, y + 17.0)], 1.0, w);
        }
        Page::Keyboard => {
            c.ring_rect(x + 3.5, y + 7.0, 15.0, 9.0, 1.5, w);
            for i in 0..4 {
                c.circle(x + 6.5 + i as f32 * 3.0, y + 10.0, 0.8, w);
            }
            c.polyline(&[(x + 8.0, y + 13.2), (x + 14.0, y + 13.2)], 1.2, w);
        }
        Page::AirDrop => {
            for r in [7.0, 4.5] {
                c.arc(cx, cy + 3.0, r, std::f32::consts::PI * 1.15, std::f32::consts::PI * 1.85, 1.5, w);
            }
            c.circle(cx, cy + 3.0, 1.7, w);
        }
    }
}

impl Widget for Settings {
    fn spec(&self) -> Spec {
        Spec { namespace: "lumen-settings", layer: Layer::Overlay, anchor: Anchor::empty(), margin: (0, 0, 0, 0), exclusive_zone: -1, keyboard: true }
    }

    fn window(&self) -> Option<(&'static str, &'static str)> {
        Some(("Lumen Settings", "lumen-settings"))
    }

    fn grab(&self, x: f64, y: f64) -> bool {
        let (x, y) = (x as f32, y as f32);
        // The sidebar's empty parts and the page's title strip move the window.
        self.hit(x, y).is_none() && (x < SIDE_W || y < TOP - 8.0)
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        (WIN_W as u32, WIN_H as u32)
    }

    fn glass(&self, _shell: &ShellModel, _w: u32, h: u32) -> Vec<GlassRect> {
        // The sidebar; a little wider than it shows, the page covers the rest.
        vec![GlassRect { x: 0, y: 0, w: SIDE_W as i32 + 20, h: h as i32, radius: 16, material: Material::Slab, alpha: 1.0 }]
    }

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, _w: u32, _h: u32) {
        let mut hits = Vec::new();
        self.springs.frame();
        // The page (opaque), then its content, then the title strip over scrolled content.
        c.rounded_rect(SIDE_W, 0.0, WIN_W - SIDE_W, WIN_H, 0.0, BODY);
        let y0 = TOP - self.scroll;
        let end = match self.page {
            Page::Wallpaper => self.draw_wallpapers(c, y0, &mut hits),
            Page::Displays => self.draw_displays(c, y0, &mut hits),
            _ => {
                let rows = self.rows();
                self.draw_rows(c, y0, rows, &mut hits)
            }
        };
        self.content_h = end + self.scroll - TOP + 24.0;
        // Hits under the title strip don't count.
        hits.retain(|h| h.2 + h.4 > TOP - 6.0 || matches!(h.0, Item::Nav(_)));
        c.rounded_rect(SIDE_W, 0.0, WIN_W - SIDE_W, TOP - 6.0, 0.0, BODY);
        c.text(&self.bold, self.page.title(), X0, 36.0, 17.0, WHITE);
        if self.scroll > 1.0 {
            c.rounded_rect(SIDE_W, TOP - 7.0, WIN_W - SIDE_W, 1.0, 0.0, [1.0, 1.0, 1.0, 0.08]);
        }
        self.draw_sidebar(c, &mut hits);
        self.hits = hits;
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let h = pos.and_then(|(x, y)| self.hit(x as f32, y as f32));
        let changed = h != self.hover || matches!(h, Some(Item::Close | Item::Minimize));
        self.hover = h;
        changed
    }

    fn press(&mut self, x: f64, y: f64, _shell: &ShellModel) -> bool {
        let (x, y) = (x as f32, y as f32);
        self.pressed = self.hit(x, y);
        match self.pressed {
            Some(i @ (Item::Speed | Item::Brightness | Item::Warmth)) => self.apply(i, x, false),
            Some(Item::Map(i)) => {
                let (ox, oy, k) = self.map_geo;
                if let Some(s) = self.screens.get(i) {
                    self.pick = i;
                    let (rx, ry) = (ox + s.at.0 as f32 * k, oy + s.at.1 as f32 * k);
                    self.map_drag = Some((i, x - rx, y - ry));
                    self.map_pos = Some((s.at.0 as f32, s.at.1 as f32));
                }
            }
            _ => {}
        }
        self.pressed.is_some()
    }

    fn drag(&mut self, x: f64, y: f64, _shell: &ShellModel) -> bool {
        let (x, y) = (x as f32, y as f32);
        match self.pressed {
            Some(i @ (Item::Speed | Item::Brightness | Item::Warmth)) => {
                self.apply(i, x, false);
                true
            }
            Some(Item::Map(_)) => {
                if let Some((i, dx, dy)) = self.map_drag {
                    let (ox, oy, k) = self.map_geo;
                    let want = ((x - dx - ox) / k, (y - dy - oy) / k);
                    self.map_pos = Some(snap(&self.screens, i, want));
                }
                true
            }
            _ => false,
        }
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, ctl: &Ctl) {
        let (x, y) = (x as f32, y as f32);
        let pressed = self.pressed.take();
        match pressed {
            // A slider drag ends wherever the pointer is.
            Some(i @ (Item::Speed | Item::Warmth)) => self.apply(i, x, true),
            Some(Item::Brightness) => {}
            Some(Item::Map(i)) => {
                if let (Some((d, _, _)), Some((px, py))) = (self.map_drag.take(), self.map_pos.take()) {
                    if d == i && !self.screens[i].main {
                        let at = (px.round() as i32, py.round() as i32);
                        if at != self.screens[i].at {
                            let name = self.screens[i].name.clone();
                            let dc = self.v.display(&name);
                            dc.at = Some(at);
                            dc.side = None;
                            self.screens[i].at = at;
                            self.v.save();
                        }
                    }
                }
            }
            Some(Item::Close) if self.hit(x, y) == Some(Item::Close) => ctl.exit(),
            Some(Item::Minimize) if self.hit(x, y) == Some(Item::Minimize) => ctl.minimize(),
            Some(p) if self.hit(x, y) == Some(p) => self.apply(p, x, true),
            _ => {}
        }
    }

    fn scroll(&mut self, dy: f64, _shell: &ShellModel) -> bool {
        let max = (self.content_h - (WIN_H - TOP)).max(0.0);
        let s = (self.scroll + dy as f32).clamp(0.0, max);
        let changed = (s - self.scroll).abs() > 0.1;
        self.scroll = s;
        changed
    }

    fn animating(&self) -> bool {
        self.springs.moving() || self.pressed.is_some()
    }

    fn key(&mut self, ev: &KeyEvent, mods: &Modifiers, _shell: &ShellModel, ctl: &Ctl) -> bool {
        match ev.keysym {
            Keysym::Escape => ctl.exit(),
            Keysym::w | Keysym::q if mods.logo || mods.ctrl => ctl.exit(),
            Keysym::Up | Keysym::Down => {
                let i = PAGES.iter().position(|p| *p == self.page).unwrap_or(0) as i32 + if ev.keysym == Keysym::Up { -1 } else { 1 };
                self.page = PAGES[i.clamp(0, PAGES.len() as i32 - 1) as usize];
                self.scroll = 0.0;
                return true;
            }
            _ => {}
        }
        false
    }

    fn tick(&mut self) -> bool {
        // The compositor rewrites the display list when something changes (a mode switch, a
        // display plugged in): follow it.
        if self.last_poll.elapsed().as_millis() >= 700 && self.map_drag.is_none() {
            self.last_poll = std::time::Instant::now();
            let now = screens();
            if !now.is_empty() && now != self.screens {
                self.screens = now;
                self.pick = self.pick.min(self.screens.len().saturating_sub(1));
                return true;
            }
        }
        false
    }
}

/// Where display `i` lands when dropped near `want` (logical points): against the nearest edge
/// of another display, sliding along it, like macOS.
fn snap(screens: &[Screen], i: usize, want: (f32, f32)) -> (f32, f32) {
    let me = &screens[i];
    let (w, h) = (me.size.0 as f32, me.size.1 as f32);
    let mut best = (f32::MAX, want);
    for (j, o) in screens.iter().enumerate() {
        if j == i {
            continue;
        }
        let (ox, oy, ow, oh) = (o.at.0 as f32, o.at.1 as f32, o.size.0 as f32, o.size.1 as f32);
        let ys = want.1.clamp(oy - h + 40.0, oy + oh - 40.0);
        let xs = want.0.clamp(ox - w + 40.0, ox + ow - 40.0);
        for cand in [(ox - w, ys), (ox + ow, ys), (xs, oy - h), (xs, oy + oh)] {
            let d = (cand.0 - want.0).powi(2) + (cand.1 - want.1).powi(2);
            if d < best.0 {
                best = (d, cand);
            }
        }
    }
    best.1
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_guard) = lumen_shell::single::toggle("lumen-settings") else {
        return Ok(());
    };
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let v = std::fs::read_to_string(path()).map(|t| Values::parse(&t)).unwrap_or_default();
    let mut list = wallpapers();
    list.truncate(12);
    if let Some(cur) = &v.wallpaper {
        if !list.iter().any(|w| &w.0 == cur) {
            if let Some(w) = wallpapers().into_iter().find(|w| &w.0 == cur) {
                list.push(w);
            }
        }
    }
    // Pictures that fail to load (other formats) are left out.
    let walls: Vec<_> = std::thread::scope(|s| {
        let jobs: Vec<_> = list.iter().map(|(id, p)| s.spawn(move || (id.clone(), thumbnail(p)))).collect();
        jobs.into_iter().filter_map(|j| j.join().ok()).filter(|w| w.1.is_some()).collect()
    });
    let page = std::env::var("LUMEN_SETTINGS_PAGE").ok().and_then(|p| PAGES.iter().copied().find(|x| x.id() == p)).unwrap_or(Page::Displays);
    layer::run(Settings {
        font,
        bold,
        v,
        page,
        screens: screens(),
        pick: 0,
        walls,
        hover: None,
        pressed: None,
        map_drag: None,
        map_pos: None,
        map_geo: (0.0, 0.0, 0.1),
        springs: Springs::default(),
        hits: Vec::new(),
        scroll: 0.0,
        content_h: 0.0,
        backlight: backlight(),
        last_poll: std::time::Instant::now(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip() {
        let v = Values {
            wallpaper: Some("/x y.png".into()),
            frost: 4,
            lock_after: 0,
            tap_to_click: false,
            natural_scroll: true,
            pointer_speed: -0.5,
            repeat_rate: 40,
            repeat_delay: 150,
            dock_magnify: false,
            displays: vec![DisplayConf { name: "DP-2".into(), scale: Some(1.5), side: Some("left".into()), at: Some((-1920, 100)), mode: Some((2560, 1440, 144)) }],
        };
        assert_eq!(Values::parse(&v.text()), v);
    }

    #[test]
    fn snaps_to_an_edge() {
        let s = |name: &str, at: (i32, i32), size: (i32, i32)| Screen { name: name.into(), label: name.into(), main: at == (0, 0), builtin: false, mode: (0, 0, 60), modes: vec![], scale: 1.0, at, size };
        let list = vec![s("a", (0, 0), (1000, 600)), s("b", (1000, 0), (800, 500))];
        // Dropped a bit left of the main display: flush against its left edge.
        assert_eq!(snap(&list, 1, (-850.0, 30.0)), (-800.0, 30.0));
        // Dropped far below: under it.
        assert_eq!(snap(&list, 1, (100.0, 700.0)), (100.0, 600.0));
    }
}
