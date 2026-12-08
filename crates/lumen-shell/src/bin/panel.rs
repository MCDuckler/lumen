//! lumen-panel: a macOS-style menu bar on glass.

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    apps::{self, App},
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    ui::{Canvas, Font},
};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, Layer};

use lumen_shell::menubar::{self, HEIGHT, TEXT};

struct Panel {
    regular: Font,
    bold: Font,
    apps: Vec<App>,
    clock: String,
    battery: Option<(u32, bool)>,
    /// Where the Control Center button was drawn (x range, logical px).
    cc: (f32, f32),
    hover_cc: bool,
    /// Where the clock was drawn.
    clock_x: (f32, f32),
    /// The titles as last drawn.
    titles: Vec<(String, bool, f32, f32)>,
    /// Dark text over a light backdrop (macOS does the same).
    dark: bool,
    springs: lumen_shell::liquid::Springs,
    /// Tray icons (menu-bar extras), and where each was drawn: (x0, x1, index).
    tray: lumen_shell::sni::Tray,
    tray_seen: u64,
    tray_x: Vec<(f32, f32, usize)>,
    /// A screen recording runs: a stop button in the bar, and where it is.
    recording: bool,
    rec_x: (f32, f32),
    /// Focus (Do Not Disturb) is on: a moon in the bar.
    focus: bool,
    /// A Control Center timer runs: minutes left on the soonest.
    timer: Option<u32>,
    /// Wi-Fi link quality 0..100 (None: no wireless link).
    wifi: Option<u8>,
    wifi_x: (f32, f32),
    /// The Spotlight-style search button (opens Activities).
    search_x: (f32, f32),
}

/// Link quality of the first wireless interface, from /proc/net/wireless (cheap, no D-Bus).
fn wifi() -> Option<u8> {
    let t = std::fs::read_to_string("/proc/net/wireless").ok()?;
    let line = t.lines().nth(2)?;
    let q: f32 = line.split_whitespace().nth(2)?.trim_end_matches('.').parse().ok()?;
    Some(((q / 70.0) * 100.0).clamp(0.0, 100.0) as u8)
}

/// A monochrome icon (most tray icons) is drawn in the bar's ink, as macOS template images;
/// a coloured one as it is.
fn tray_icon(img: &resvg::tiny_skia::Pixmap, ink: [f32; 4]) -> resvg::tiny_skia::Pixmap {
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
            let a = p[3] as f32 / 255.0 * ink[3];
            p[0] = (ink[0] * a * 255.0) as u8;
            p[1] = (ink[1] * a * 255.0) as u8;
            p[2] = (ink[2] * a * 255.0) as u8;
            p[3] = (a * 255.0) as u8;
        }
    }
    out
}

/// The bar's ink at `k` (0 = white, 1 = near black) and alpha `a`.
fn ink(k: f32, a: f32) -> [f32; 4] {
    let v = 1.0 - 0.92 * k;
    [v, v, v, a]
}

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

impl Panel {
    fn app_name(&self, shell: &ShellModel) -> String {
        match shell.active() {
            Some(t) => apps::for_app_id(&self.apps, &t.app_id)
                .map(|a| a.name.clone())
                .unwrap_or_else(|| apps::pretty(&t.app_id)),
            None => "Lumen".into(),
        }
    }

    /// Text with a faint shadow (dark under light text, light under dark) so it reads on any
    /// wallpaper.
    fn label(c: &mut Canvas, font: &Font, text: &str, x: f32, y: f32, alpha: f32, k: f32) -> f32 {
        let shadow = 1.0 - k;
        c.text(font, text, x, y + 0.6, TEXT, [1.0 - shadow, 1.0 - shadow, 1.0 - shadow, (0.28 - 0.1 * k) * alpha]);
        c.text(font, text, x, y, TEXT, ink(k, alpha))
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
        let base = h as f32 / 2.0 + TEXT * 0.36;
        // Hysteresis, so a mid-grey backdrop does not flicker between the two.
        if let Some(l) = shell.backdrop {
            if self.dark && l < 150 {
                self.dark = false;
            } else if !self.dark && l > 172 {
                self.dark = true;
            }
        }
        self.springs.frame();
        let k = self.springs.get(1, self.dark as u8 as f32).clamp(0.0, 1.0);
        let fg = ink(k, 1.0);
        // Logo: a lit ring, the Lumen mark.
        c.ring(22.0, h as f32 / 2.0, 6.0, 1.8, fg);
        c.circle(22.0, h as f32 / 2.0, 2.0, fg);
        let name = self.app_name(shell);
        self.titles = menubar::titles(&self.regular, &self.bold, &name);
        for (label, bold, x, _) in &self.titles {
            let font = if *bold { &self.bold } else { &self.regular };
            Self::label(c, font, label, *x, base, 1.0, k);
        }
        // Right side: battery, clock.
        let mut rx = w as f32 - 16.0;
        let cw = self.regular.width(&self.clock, TEXT * c.scale) / c.scale;
        rx -= cw;
        self.clock_x = (rx - 6.0, rx + cw + 6.0);
        Self::label(c, &self.regular, &self.clock, rx, base, 1.0, k);
        // Control Center: two stacked toggle pills.
        rx -= 34.0;
        self.cc = (rx - 6.0, rx + 24.0);
        if self.hover_cc {
            c.liquid_button(rx - 6.0, 3.0, 30.0, h as f32 - 6.0, 8.0, 1.0, 0.0);
        }
        let cy = h as f32 / 2.0;
        for (k, on_left) in [(-1.0f32, true), (1.0, false)] {
            let y = cy + k * 3.6 - 2.6;
            c.rounded_rect(rx, y, 18.0, 5.2, 2.6, ink(k, 0.95));
            let kx = if on_left { rx + 1.0 } else { rx + 18.0 - 6.2 };
            c.circle(kx + 2.6, y + 2.6, 1.6, ink(1.0 - k, 0.55));
        }
        rx -= 4.0;
        // Spotlight: a magnifier (opens Activities and its search).
        rx -= 24.0;
        self.search_x = (rx - 2.0, rx + 22.0);
        {
            let (cx, cy) = (rx + 9.5, h as f32 / 2.0 - 1.5);
            c.ring(cx, cy, 5.2, 1.7, fg);
            c.polyline(&[(cx + 3.9, cy + 3.9), (cx + 7.6, cy + 7.6)], 2.0, fg);
        }
        // Wi-Fi: three arcs over a dot, lit by signal; outlined only without a link.
        rx -= 26.0;
        self.wifi_x = (rx - 2.0, rx + 24.0);
        {
            let (cx, cy) = (rx + 11.0, h as f32 / 2.0 + 5.5);
            let (a0, a1) = (-2.36, -0.785);
            let lit = |i: u8| match self.wifi {
                Some(q) => q >= [0u8, 34, 67][i as usize],
                None => false,
            };
            c.circle(cx, cy, 1.7, if self.wifi.is_some() { fg } else { ink(k, 0.4) });
            for (i, r) in [(0u8, 5.0f32), (1, 9.0), (2, 13.0)] {
                c.arc(cx, cy, r, a0, a1, 2.1, if lit(i) { fg } else { ink(k, 0.3) });
            }
        }
        rx -= 6.0;
        // Menu-bar extras (tray icons), left of Control Center.
        self.tray_x.clear();
        let items = self.tray.items.lock().unwrap().clone();
        for (i, item) in items.iter().enumerate().rev() {
            rx -= 26.0;
            self.tray_x.push((rx - 2.0, rx + 22.0, i));
            match &item.icon {
                Some(img) => c.image(&tray_icon(img, fg), rx + 2.0, h as f32 / 2.0 - 9.0, 18.0, 1.0),
                None => {
                    let t: String = item.title.chars().take(1).collect::<String>().to_uppercase();
                    c.circle(rx + 11.0, h as f32 / 2.0, 8.0, ink(k, 0.3));
                    let tw = self.bold.width(&t, 11.0 * c.scale) / c.scale;
                    Self::label(c, &self.bold, &t, rx + 11.0 - tw / 2.0, base - 1.0, 0.95, k);
                }
            }
        }
        if !items.is_empty() {
            rx -= 4.0;
        }
        // A running timer: a small stopwatch and the minutes left.
        if let Some(m) = self.timer {
            let t = format!("{m}m");
            let tw = self.regular.width(&t, TEXT * c.scale) / c.scale;
            rx -= 22.0 + tw;
            let (cx, cy) = (rx + 8.0, h as f32 / 2.0 + 0.5);
            c.ring(cx, cy, 6.0, 1.5, fg);
            c.polyline(&[(cx, cy), (cx, cy - 3.5)], 1.5, fg);
            c.rounded_rect(cx - 2.0, cy - 9.0, 4.0, 1.6, 0.8, fg);
            Self::label(c, &self.regular, &t, rx + 18.0, base, 1.0, k);
            rx -= 4.0;
        }
        // Focus: a crescent moon.
        if self.focus {
            rx -= 24.0;
            c.polygon(&crescent(rx + 11.0, h as f32 / 2.0, 7.0), fg);
            rx -= 2.0;
        }
        // Screen recording: macOS's stop button (a square in a circle).
        self.rec_x = (0.0, 0.0);
        if self.recording {
            rx -= 26.0;
            let (cx, cy) = (rx + 11.0, h as f32 / 2.0);
            c.ring(cx, cy, 7.5, 1.6, fg);
            c.rounded_rect(cx - 3.2, cy - 3.2, 6.4, 6.4, 1.2, fg);
            self.rec_x = (rx - 2.0, rx + 24.0);
            rx -= 4.0;
        }
        if let Some((cap, charging)) = self.battery {
            rx -= 34.0;
            let (bx, by, bw, bh) = (rx, h as f32 / 2.0 - 6.0, 24.0, 12.0);
            c.rounded_rect(bx, by, bw, bh, 3.5, ink(k, 0.45));
            c.rounded_rect(bx + 1.2, by + 1.2, bw - 2.4, bh - 2.4, 2.5, ink(1.0 - k, 0.35));
            let fill = (bw - 4.0) * cap as f32 / 100.0;
            let col = if cap <= 15 && !charging { [1.0, 0.27, 0.23, 1.0] } else { fg };
            c.rounded_rect(bx + 2.0, by + 2.0, fill, bh - 4.0, 1.8, col);
            c.rounded_rect(bx + bw + 1.0, by + 4.0, 1.8, 4.0, 0.9, ink(k, 0.45));
            let pct = format!("{cap}%");
            let pw = self.regular.width(&pct, TEXT * c.scale) / c.scale;
            rx -= pw + 8.0;
            Self::label(c, &self.regular, &pct, rx, base, 0.92, k);
        }
    }

    fn glass(&self, _: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        vec![GlassRect { x: 0, y: 0, w: w as i32, h: h as i32, radius: 0, material: Material::Bar, alpha: 1.0 }]
    }

    fn click(&mut self, x: f64, _y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        lumen_shell::single::debug(&format!("panel: click at x={x:.0}"));
        let x = x as f32;
        if self.recording && x >= self.rec_x.0 && x <= self.rec_x.1 {
            // The compositor stops when the flag goes.
            let flag = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_default().join("lumen-recording");
            let _ = std::fs::remove_file(flag);
            self.recording = false;
        } else if let Some(&(x0, x1, i)) = self.tray_x.iter().find(|(a, b, _)| x >= *a && x <= *b) {
            self.tray_click(i, (x0 + x1) / 2.0);
        } else if x >= self.cc.0 && x <= self.cc.1 || x >= self.wifi_x.0 && x <= self.wifi_x.1 {
            lumen_shell::single::spawn_sibling("lumen-control", &[]);
        } else if x >= self.search_x.0 && x <= self.search_x.1 {
            let p = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join("lumen-request");
            let _ = std::fs::write(p, "activities");
        } else if x >= self.clock_x.0 && x <= self.clock_x.1 {
            lumen_shell::single::spawn_sibling("lumen-calendar", &[]);
        } else if let Some(i) = menubar::title_at(&self.titles, x) {
            lumen_shell::single::spawn_sibling("lumen-menu", &[&i.to_string()]);
        }
    }

    fn right_click(&mut self, x: f64, _y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        let x = x as f32;
        if let Some(&(x0, x1, i)) = self.tray_x.iter().find(|(a, b, _)| x >= *a && x <= *b) {
            self.tray_click(i, (x0 + x1) / 2.0);
        }
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let on = pos.is_some_and(|(x, _)| (x as f32) >= self.cc.0 && (x as f32) <= self.cc.1);
        let changed = on != self.hover_cc;
        self.hover_cc = on;
        changed
    }

    fn animating(&self) -> bool {
        self.springs.moving()
    }

    fn tick(&mut self) -> bool {
        let (c, b) = (clock(), battery());
        let tv = self.tray.version.load(std::sync::atomic::Ordering::Relaxed);
        let rec = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_default().join("lumen-recording").exists();
        let changed = c != self.clock || b != self.battery || tv != self.tray_seen || rec != self.recording;
        self.recording = rec;
        let focus = lumen_shell::localsend::setting("focus").as_deref() == Some("on");
        let changed = changed || focus != self.focus;
        self.focus = focus;
        let timer = ["media", "sleep", "off"].iter().filter_map(|k| timer_left(k)).min();
        let changed = changed || timer != self.timer;
        self.timer = timer;
        let wf = wifi();
        let changed = changed || wf.map(|q| q / 34) != self.wifi.map(|q| q / 34);
        self.wifi = wf;
        self.tray_seen = tv;
        self.clock = c;
        self.battery = b;
        changed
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
    // macOS's menu titles read heavier than a plain regular: Inter Medium matches them.
    let regular = Font::load("Geist:medium").or_else(|| Font::load("Geist")).ok_or("no font for Geist")?;
    let bold = Font::load("Geist:bold").ok_or("no bold font")?;
    layer::run(Panel { regular, bold, apps: apps::all(), clock: clock(), battery: battery(), cc: (0.0, 0.0), hover_cc: false, clock_x: (0.0, 0.0), titles: Vec::new(), dark: false, springs: Default::default(), tray: lumen_shell::sni::Tray::start(), tray_seen: 0, tray_x: Vec::new(), recording: false, rec_x: (0.0, 0.0), focus: false, timer: None, wifi: wifi(), wifi_x: (0.0, 0.0), search_x: (0.0, 0.0) })
}

/// Minutes left on a Control Center timer ($XDG_RUNTIME_DIR/lumen-timer-KIND holds its end).
fn timer_left(kind: &str) -> Option<u32> {
    let p = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(format!("lumen-timer-{kind}"));
    let end: u64 = std::fs::read_to_string(p).ok()?.trim().parse().ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    (end > now).then(|| ((end - now) as f64 / 60.0).ceil() as u32)
}

/// A crescent moon centred at (x, y), radius r: the outer circle's left side and the edge of a
/// circle bitten out of its top right.
fn crescent(x: f32, y: f32, r: f32) -> Vec<(f32, f32)> {
    let (bx, by, br) = (x + r * 0.55, y - r * 0.45, r * 0.85);
    // Where the two circles cross, by stepping round the outer one.
    let inside = |px: f32, py: f32| (px - bx).powi(2) + (py - by).powi(2) < br * br;
    let n = 96;
    let pt = |i: usize| {
        let a = std::f32::consts::TAU * i as f32 / n as f32;
        (x + r * a.cos(), y + r * a.sin())
    };
    let mut pts: Vec<(f32, f32)> = Vec::new();
    // Outer arc: the points not bitten, in order starting just after the bite.
    let start = (0..n).find(|&i| inside(pt(i).0, pt(i).1) && !inside(pt((i + 1) % n).0, pt((i + 1) % n).1)).unwrap_or(0) + 1;
    for k in 0..n {
        let p = pt((start + k) % n);
        if inside(p.0, p.1) {
            break;
        }
        pts.push(p);
    }
    let (first, last) = (*pts.first().unwrap_or(&(x, y)), *pts.last().unwrap_or(&(x, y)));
    // Back along the bite, from the last outer point to the first.
    let ang = |p: (f32, f32)| (p.1 - by).atan2(p.0 - bx);
    let (a0, mut a1) = (ang(last), ang(first));
    // The bite's edge inside the moon runs the short way round (through the moon's middle).
    while a1 > a0 {
        a1 -= std::f32::consts::TAU;
    }
    if a0 - a1 > std::f32::consts::PI {
        a1 += std::f32::consts::TAU;
    }
    for i in 1..24 {
        let a = a0 + (a1 - a0) * i as f32 / 24.0;
        pts.push((bx + br * a.cos(), by + br * a.sin()));
    }
    pts
}
