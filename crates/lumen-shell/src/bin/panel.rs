//! lumen-panel: the menu bar, laid out as MacShell's (https://github.com/0-ss/MacShell). Its
//! strip follows settings.conf `menu_bar`: `clear` (macOS Tahoe's default: no background, the
//! ink turns dark over light backdrops), `tinted` (Tahoe's "Show menu bar background": a plain
//! frosted strip) or `glass` (MacShell's refracting glass bar, always white ink). Left: the logo. Right, in MacShell's order: tray
//! icons, Bluetooth, volume, keyboard layout, battery, notifications, Wi-Fi, search, Control
//! Center, clock. A running screen recording adds its stop button left of the tray.

use std::sync::{Arc, Mutex};

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    glyphs,
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    ui::{Canvas, Font},
};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, Layer};

use lumen_shell::menubar::HEIGHT;

/// The bar's ink: main marks, secondary marks, the highlight behind a button whose popover is
/// open.
#[derive(Clone, Copy, PartialEq)]
struct Ink {
    fg: [f32; 4],
    fg2: [f32; 4],
    hover: [f32; 4],
}

/// MacShell's: white, and white at 62 % for secondary marks.
const WHITE: Ink = Ink { fg: [1.0, 1.0, 1.0, 1.0], fg2: [1.0, 1.0, 1.0, 0.62], hover: [1.0, 1.0, 1.0, 0.14] };
/// macOS over a light backdrop: near-black.
const BLACK: Ink = Ink { fg: [0.0, 0.0, 0.0, 0.85], fg2: [0.0, 0.0, 0.0, 0.42], hover: [0.0, 0.0, 0.0, 0.10] };

/// What the strip behind the bar is (settings.conf `menu_bar`).
#[derive(Clone, Copy, PartialEq, Debug)]
enum Style {
    Clear,
    Tinted,
    Glass,
}

fn style() -> Style {
    match lumen_shell::localsend::setting("menu_bar").as_deref() {
        Some("tinted") => Style::Tinted,
        Some("glass") => Style::Glass,
        _ => Style::Clear,
    }
}
const GREEN: [f32; 4] = [0.188, 0.820, 0.345, 1.0];
const RED: [f32; 4] = [1.0, 0.271, 0.227, 1.0];

/// What a slot in the bar does.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Slot {
    Tray(usize),
    Record,
    Bluetooth,
    Volume,
    Keyboard,
    Battery,
    Bell,
    Wifi,
    Search,
    Control,
    Clock,
}

/// Status read off the UI thread (each of these runs a command).
#[derive(Default, Clone, PartialEq)]
struct Slow {
    /// Volume 0..1 and mute.
    volume: Option<(f32, bool)>,
    /// Bluetooth: powered, connected devices.
    bt: Option<(bool, u32)>,
}

struct Panel {
    regular: Font,
    bold: Font,
    clock: String,
    battery: Option<(u32, bool)>,
    tray: lumen_shell::sni::Tray,
    tray_seen: u64,
    recording: bool,
    /// Wi-Fi link quality 0..100 (None: no wireless link); a wired link instead.
    wifi: Option<u8>,
    wired: bool,
    /// Keyboard layout code and how many there are.
    layout: (String, usize),
    /// Notifications: unread count and Focus (do not disturb).
    unread: usize,
    dnd: bool,
    slow: Arc<Mutex<Slow>>,
    shown: Slow,
    /// Where each slot was drawn: (x0, x1, slot).
    slots: Vec<(f32, f32, Slot)>,
    /// The slot under the pointer (MacShell highlights the keyboard one on hover).
    hover: Option<Slot>,
    style: Style,
    /// The ink of the frame being drawn.
    ink: Ink,
}

fn runtime() -> std::path::PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_default()
}

/// Link quality of the first wireless interface, from /proc/net/wireless (cheap, no D-Bus).
fn wifi() -> Option<u8> {
    let t = std::fs::read_to_string("/proc/net/wireless").ok()?;
    let line = t.lines().nth(2)?;
    let q: f32 = line.split_whitespace().nth(2)?.trim_end_matches('.').parse().ok()?;
    Some(((q / 70.0) * 100.0).clamp(0.0, 100.0) as u8)
}

/// A wired link is up (an interface with a carrier that is not wireless, virtual or loopback).
fn wired() -> bool {
    let Ok(dir) = std::fs::read_dir("/sys/class/net") else { return false };
    dir.flatten().any(|e| {
        let p = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        !p.join("wireless").exists()
            && p.join("device").exists()
            && name != "lo"
            && std::fs::read_to_string(p.join("operstate")).is_ok_and(|s| s.trim() == "up")
    })
}

/// "Tue 8 Dec  17:05", MacShell's default (date shown, 24 h).
fn clock() -> String {
    chrono::Local::now().format("%a %-d %b  %H:%M").to_string()
}

fn battery() -> Option<(u32, bool)> {
    let dir = std::fs::read_dir("/sys/class/power_supply").ok()?;
    for e in dir.flatten() {
        let p = e.path();
        if !p.file_name()?.to_str()?.starts_with("BAT") {
            continue;
        }
        let cap = std::fs::read_to_string(p.join("capacity")).ok()?.trim().parse().ok()?;
        let charging = std::fs::read_to_string(p.join("status")).map(|s| s.trim() == "Charging").unwrap_or(false);
        return Some((cap, charging));
    }
    None
}

/// The compositor's keyboard layouts: (active code, how many).
fn layout() -> (String, usize) {
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    let t = std::fs::read_to_string(runtime().join(format!("lumen-layout-{display}"))).unwrap_or_default();
    let mut it = t.split_whitespace();
    let code = it.next().unwrap_or("").to_string();
    let n = it.next().map(|l| l.split(',').count()).unwrap_or(0);
    (code, n)
}

fn sh(cmd: &str) -> String {
    std::process::Command::new("sh").args(["-c", cmd]).output().map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default()
}

/// Reads volume and Bluetooth every two seconds on a thread.
fn poll_slow(out: Arc<Mutex<Slow>>) {
    std::thread::spawn(move || loop {
        let v = sh("wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>/dev/null");
        let volume = v.split_whitespace().nth(1).and_then(|n| n.parse::<f32>().ok()).map(|n| (n, v.contains("MUTED")));
        let show = sh("bluetoothctl show 2>/dev/null");
        let bt = (!show.is_empty()).then(|| {
            let on = show.contains("Powered: yes");
            let n = if on { sh("bluetoothctl devices Connected 2>/dev/null").lines().filter(|l| l.starts_with("Device")).count() as u32 } else { 0 };
            (on, n)
        });
        *out.lock().unwrap() = Slow { volume, bt };
        std::thread::sleep(std::time::Duration::from_secs(2));
    });
}

/// Notifications received since the bell was last opened.
fn unread() -> usize {
    let total = lumen_shell::history::load().len();
    let seen: usize = std::fs::read_to_string(runtime().join("lumen-notifications-seen")).ok().and_then(|s| s.trim().parse().ok()).unwrap_or(0);
    total.saturating_sub(seen.min(total))
}

/// A monochrome icon (most tray icons) is drawn in the bar's ink, as macOS template images;
/// a coloured one as it is.
fn tray_icon(img: &resvg::tiny_skia::Pixmap, dark: bool) -> resvg::tiny_skia::Pixmap {
    let px = img.data();
    let (mut sat, mut n) = (0.0f32, 0.0f32);
    for p in px.chunks_exact(4).filter(|p| p[3] > 128) {
        let (r, g, b) = (p[0] as f32, p[1] as f32, p[2] as f32);
        let (mx, mn) = (r.max(g).max(b), r.min(g).min(b));
        sat += if mx > 0.0 { (mx - mn) / mx } else { 0.0 };
        n += 1.0;
    }
    let mut out = img.clone();
    if n > 0.0 && sat / n < 0.18 {
        for p in out.data_mut().chunks_exact_mut(4) {
            let a = if dark { 0 } else { p[3] };
            p[0] = a;
            p[1] = a;
            p[2] = a;
        }
    }
    out
}

impl Panel {
    /// MacShell's highlight behind a button: its width less 2, the bar less 6, radius 6.
    fn highlight(&self, c: &mut Canvas, x0: f32, x1: f32, h: f32) {
        c.rounded_rect(x0 + 1.0, 3.0, x1 - x0 - 2.0, h - 6.0, 6.0, self.ink.hover);
    }

    /// MacShell highlights a button while its popover is open (and the keyboard one on hover).
    fn open(&self, slot: Slot) -> bool {
        match slot {
            Slot::Control => lumen_shell::single::is_open("lumen-control"),
            Slot::Clock => lumen_shell::single::is_open("lumen-calendar"),
            Slot::Keyboard => self.hover == Some(Slot::Keyboard),
            _ => false,
        }
    }

    /// MacShell's battery: the percentage (12 px), a 22 x 12 outline with a nub, filled to the
    /// charge (green while charging, red at 15 % and below), a bolt while charging.
    fn draw_battery(&self, c: &mut Canvas, x: f32, cy: f32, cap: u32, charging: bool) -> f32 {
        let pct = format!("{cap}%");
        let pw = self.regular.width(&pct, 12.0);
        let base = cy + self.regular.ascent(12.0) / 2.0 - 1.0;
        c.text(&self.regular, &pct, x, base, 12.0, self.ink.fg);
        let bx = x + pw + 5.0;
        let by = cy - 6.0;
        c.ring_rect(bx, by, 22.0, 12.0, 3.5, self.ink.fg2);
        let fill = ((22.0 - 3.0) * (cap as f32 / 100.0).min(1.0)).max(2.0);
        let col = if charging { GREEN } else if cap <= 15 { RED } else { self.ink.fg };
        c.rounded_rect(bx + 1.5, by + 1.5, fill, 9.0, 2.0, col);
        c.rounded_rect(bx + 23.0, by + 4.0, 2.0, 4.0, 1.0, self.ink.fg2);
        if charging {
            glyphs::draw(c, "bolt", bx + 11.0, cy, 9.0, [0.067, 0.067, 0.067, 1.0]);
        }
        pw + 5.0 + 25.0
    }
}

impl Widget for Panel {
    fn spec(&self) -> Spec {
        Spec {
            namespace: "lumen-panel",
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::LEFT | Anchor::RIGHT,
            margin: (0, 0, 0, 0),
            exclusive_zone: HEIGHT as i32,
            keyboard: false,
        }
    }

    fn size(&self, _: &ShellModel) -> (u32, u32) {
        (0, HEIGHT)
    }

    fn draw(&mut self, c: &mut Canvas, shell: &ShellModel, w: u32, h: u32) {
        // Light backdrop (the measure is the blurred scene under the bar): dark ink, as macOS.
        // A little hysteresis so a backdrop near the threshold does not flicker.
        let light = match shell.backdrop {
            Some(l) if self.ink == BLACK => l >= 140,
            Some(l) => l >= 165,
            None => false,
        };
        self.ink = if self.style != Style::Glass && light { BLACK } else { WHITE };
        let h = h as f32;
        let cy = h / 2.0;
        // Left: the logo, 15 px in a 30 px slot at x 8.
        glyphs::draw(c, "antifa", 8.0 + 15.0, cy, 15.0, self.ink.fg);

        // Right to left from 6 px in.
        self.slots.clear();
        let mut rx = w as f32 - 6.0;
        let slot = |rx: &mut f32, width: f32, s: Slot| {
            *rx -= width;
            (*rx, *rx + width, s)
        };
        // Clock: 14 px Open Runde Semibold, 8 px each side.
        let cw = self.bold.width(&self.clock, 14.0);
        let sl = slot(&mut rx, cw + 16.0, Slot::Clock);
        self.slots.push(sl);
        // Control Center: the glyph at x 7.
        let sl = slot(&mut rx, 30.0, Slot::Control);
        self.slots.push(sl);
        let sl = slot(&mut rx, 28.0, Slot::Search);
        self.slots.push(sl);
        let sl = slot(&mut rx, 28.0, Slot::Wifi);
        self.slots.push(sl);
        let sl = slot(&mut rx, 28.0, Slot::Bell);
        self.slots.push(sl);
        if let Some((cap, _)) = self.battery {
            let pw = self.regular.width(&format!("{cap}%"), 12.0);
            let sl = slot(&mut rx, pw + 5.0 + 25.0 + 14.0, Slot::Battery);
            self.slots.push(sl);
        }
        if self.layout.1 > 1 {
            let sl = slot(&mut rx, 34.0, Slot::Keyboard);
            self.slots.push(sl);
        }
        let sl = slot(&mut rx, 28.0, Slot::Volume);
        self.slots.push(sl);
        if self.shown.bt.is_some() {
            let sl = slot(&mut rx, 26.0, Slot::Bluetooth);
            self.slots.push(sl);
        }
        let items = self.tray.items.lock().unwrap().clone();
        for i in (0..items.len()).rev() {
            let sl = slot(&mut rx, 26.0, Slot::Tray(i));
            self.slots.push(sl);
        }
        if self.recording {
            let sl = slot(&mut rx, 28.0, Slot::Record);
            self.slots.push(sl);
        }

        let slots = self.slots.clone();
        for (x0, x1, s) in slots {
            if self.open(s) {
                self.highlight(c, x0, x1, h);
            }
            let mx = (x0 + x1) / 2.0;
            match s {
                Slot::Clock => {
                    let base = cy + self.bold.ascent(14.0) / 2.0 - 0.5;
                    c.text(&self.bold, &self.clock, x0 + 8.0, base, 14.0, self.ink.fg);
                }
                Slot::Control => glyphs::draw(c, "cc", x0 + 7.0 + 8.0, cy, 16.0, self.ink.fg),
                Slot::Search => glyphs::draw(c, "search", mx, cy, 15.0, self.ink.fg),
                Slot::Wifi => {
                    if self.wired && self.wifi.is_none() {
                        glyphs::draw(c, "ethernet", mx, cy, 18.0, self.ink.fg);
                    } else {
                        let name = match self.wifi {
                            Some(q) => ["wifi_1", "wifi_2", "wifi_3"][((q as f32 / 34.0).ceil().clamp(1.0, 3.0) as usize) - 1],
                            None => "wifi_off",
                        };
                        glyphs::draw(c, name, mx, cy, 18.0, if self.wifi.is_some() { self.ink.fg } else { self.ink.fg2 });
                    }
                }
                Slot::Bell => {
                    glyphs::draw(c, "bell", mx, cy, 16.0, if self.dnd { self.ink.fg2 } else { self.ink.fg });
                    if self.unread > 0 && !self.dnd {
                        c.circle(mx + 2.0 + 3.5, cy - 8.0 + 3.5, 3.5, RED);
                    }
                }
                Slot::Battery => {
                    if let Some((cap, charging)) = self.battery {
                        self.draw_battery(c, x0 + 7.0, cy, cap, charging);
                    }
                }
                Slot::Keyboard => {
                    // MacShell thickens its 12 px label with a second copy 0.4 px aside.
                    let tw = self.bold.width(&self.layout.0, 12.0);
                    let base = cy + self.bold.ascent(12.0) / 2.0 - 1.0;
                    c.text(&self.bold, &self.layout.0, mx - tw / 2.0, base, 12.0, self.ink.fg);
                    c.text(&self.bold, &self.layout.0, mx - tw / 2.0 + 0.4, base, 12.0, self.ink.fg);
                }
                Slot::Volume => {
                    let level = match self.shown.volume {
                        Some((v, muted)) if !muted && v > 0.001 => {
                            if v < 0.34 {
                                1
                            } else if v < 0.67 {
                                2
                            } else {
                                3
                            }
                        }
                        Some(_) => 0,
                        None => 3,
                    };
                    glyphs::draw(c, &format!("speaker_{level}"), mx, cy, 18.0 * 1.1, self.ink.fg);
                }
                Slot::Bluetooth => {
                    let lit = self.shown.bt.is_some_and(|(on, n)| on && n > 0);
                    glyphs::draw(c, "bluetooth", mx, cy, 15.0, if lit { self.ink.fg } else { self.ink.fg2 });
                }
                Slot::Tray(i) => {
                    if let Some(item) = items.get(i) {
                        match &item.icon {
                            Some(img) => c.image(&tray_icon(img, self.ink == BLACK), mx - 8.0, cy - 8.0, 16.0, 1.0),
                            None => {
                                let t: String = item.title.chars().take(1).collect::<String>().to_uppercase();
                                let tw = self.bold.width(&t, 11.0);
                                c.text(&self.bold, &t, mx - tw / 2.0, cy + 4.0, 11.0, self.ink.fg);
                            }
                        }
                    }
                }
                Slot::Record => glyphs::draw(c, "stoprec", mx, cy, 16.0, self.ink.fg),
            }
        }
    }

    fn glass(&self, _: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        // Clear keeps a region that cannot be seen (0.1 %: a region at 0 is dropped before the
        // blur, and the compositor measures the backdrop for the ink from that blur).
        let (material, alpha) = match self.style {
            Style::Clear => (Material::Flat, 0.001),
            Style::Tinted => (Material::Flat, 1.0),
            Style::Glass => (Material::Bar, 1.0),
        };
        vec![GlassRect { x: 0, y: 0, w: w as i32, h: h as i32, radius: 0, material, alpha }]
    }

    fn click(&mut self, x: f64, _y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        let x = x as f32;
        let Some(&(x0, x1, s)) = self.slots.iter().find(|(a, b, _)| x >= *a && x < *b) else { return };
        lumen_shell::single::debug(&format!("panel: click {s:?}"));
        let request = |word: &str| {
            let _ = std::fs::write(runtime().join("lumen-request"), word);
        };
        match s {
            Slot::Record => {
                // The compositor stops when the flag goes.
                let _ = std::fs::remove_file(runtime().join("lumen-recording"));
                self.recording = false;
            }
            Slot::Tray(i) => self.tray_click(i, (x0 + x1) / 2.0),
            Slot::Bluetooth => lumen_shell::single::spawn_sibling("lumen-control", &["--page", "bt"]),
            Slot::Volume => lumen_shell::single::spawn_sibling("lumen-control", &["--page", "sound"]),
            Slot::Wifi => lumen_shell::single::spawn_sibling("lumen-control", &["--page", "wifi"]),
            Slot::Keyboard => request("next-layout"),
            Slot::Battery | Slot::Control => lumen_shell::single::spawn_sibling("lumen-control", &[]),
            Slot::Search => request("activities"),
            Slot::Bell => {
                let _ = std::fs::write(runtime().join("lumen-notifications-seen"), lumen_shell::history::load().len().to_string());
                self.unread = 0;
                lumen_shell::single::spawn_sibling("lumen-calendar", &[]);
            }
            Slot::Clock => lumen_shell::single::spawn_sibling("lumen-calendar", &[]),
        }
    }

    fn right_click(&mut self, x: f64, _y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        let x = x as f32;
        if let Some(&(x0, x1, Slot::Tray(i))) = self.slots.iter().find(|(a, b, _)| x >= *a && x < *b) {
            self.tray_click(i, (x0 + x1) / 2.0);
        }
    }

    fn scroll(&mut self, dy: f64, _shell: &ShellModel) -> bool {
        // Over the speaker: volume up and down in 3 % steps, as MacShell.
        if self.hover == Some(Slot::Volume) {
            let step = if dy < 0.0 { "3%+" } else { "3%-" };
            let _ = std::process::Command::new("wpctl").args(["set-volume", "-l", "1.0", "@DEFAULT_AUDIO_SINK@", step]).spawn();
            return true;
        }
        false
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let now = pos.and_then(|(x, _)| self.slots.iter().find(|(a, b, _)| (x as f32) >= *a && (x as f32) < *b).map(|s| s.2));
        let changed = now != self.hover && (now == Some(Slot::Keyboard) || self.hover == Some(Slot::Keyboard));
        self.hover = now;
        changed
    }

    fn tick(&mut self) -> bool {
        let tv = self.tray.version.load(std::sync::atomic::Ordering::Relaxed);
        let rec = runtime().join("lumen-recording").exists();
        let slow = self.slow.lock().unwrap().clone();
        let next = (clock(), battery(), wifi(), wired(), layout(), unread(), lumen_shell::localsend::setting("focus").as_deref() == Some("on"));
        let wifi_bucket = |q: Option<u8>| q.map(|q| q / 34);
        let changed = next.0 != self.clock
            || next.1 != self.battery
            || wifi_bucket(next.2) != wifi_bucket(self.wifi)
            || next.3 != self.wired
            || next.4 != self.layout
            || next.5 != self.unread
            || next.6 != self.dnd
            || tv != self.tray_seen
            || rec != self.recording
            || slow != self.shown;
        (self.clock, self.battery, self.wifi, self.wired, self.layout, self.unread, self.dnd) = next;
        self.tray_seen = tv;
        self.recording = rec;
        self.shown = slow;
        let st = style();
        let restyled = st != self.style;
        self.style = st;
        changed || restyled
    }
}

impl Panel {
    /// A tray icon clicked: its menu under it (as macOS menu-bar extras), else the app's own
    /// "activate".
    fn tray_click(&self, i: usize, cx: f32) {
        let Some(item) = self.tray.items.lock().unwrap().get(i).cloned() else { return };
        match &item.menu {
            Some(menu) => {
                lumen_shell::single::spawn_sibling("lumen-menu", &["--sni", &item.bus, menu, &format!("{cx:.0}"), &item.title]);
            }
            _ => self.tray.activate(&item, cx as i32, 0),
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // MacShell's faces: Open Runde for the battery, Open Runde Semibold for the clock.
    let regular = Font::load("Open Runde").or_else(|| Font::load("Geist:medium")).ok_or("no font for the bar")?;
    let bold = Font::load("Open Runde:semibold").or_else(|| Font::load("Geist:bold")).ok_or("no bold font")?;
    let slow = Arc::new(Mutex::new(Slow::default()));
    poll_slow(slow.clone());
    layer::run(Panel {
        regular,
        bold,
        clock: clock(),
        battery: battery(),
        tray: lumen_shell::sni::Tray::start(),
        tray_seen: 0,
        recording: false,
        wifi: wifi(),
        wired: wired(),
        layout: layout(),
        unread: unread(),
        dnd: false,
        slow,
        shown: Slow::default(),
        slots: Vec::new(),
        hover: None,
        style: style(),
        ink: WHITE,
    })
}
