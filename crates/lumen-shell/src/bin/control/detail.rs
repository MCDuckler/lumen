//! Detail panels: a module's tile grows into the whole Control Center (a spring), its list
//! fades in. Wi-Fi networks, Bluetooth devices, sound devices, display and lights, energy,
//! timers, power. Escape, the back chevron or a click outside the panel goes back.

use lumen_shell::ui::Canvas;

use super::data::Lists;
use super::{dry, fit, glyph_for, run, Control, Glyph, PAD, W};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Module {
    Wifi,
    Bluetooth,
    Sound,
    Display,
    Energy,
    Timers,
    Power,
}

impl Module {
    pub fn title(self) -> &'static str {
        match self {
            Module::Wifi => "Wi-Fi",
            Module::Bluetooth => "Bluetooth",
            Module::Sound => "Sound",
            Module::Display => "Display",
            Module::Energy => "Energy Mode",
            Module::Timers => "Timers",
            Module::Power => "Power",
        }
    }

    pub fn from_name(s: &str) -> Option<Module> {
        Some(match s {
            "wifi" => Module::Wifi,
            "bt" | "bluetooth" => Module::Bluetooth,
            "sound" => Module::Sound,
            "display" => Module::Display,
            "energy" => Module::Energy,
            "timers" => Module::Timers,
            "power" => Module::Power,
            _ => return None,
        })
    }

    fn glyph(self) -> Glyph {
        match self {
            Module::Wifi => Glyph::Wifi,
            Module::Bluetooth => Glyph::Bt,
            Module::Sound => Glyph::Speaker,
            Module::Display => Glyph::Sun,
            Module::Energy => Glyph::Bolt,
            Module::Timers => Glyph::Timer,
            Module::Power => Glyph::Power,
        }
    }

    /// Settings page for the footer, if there is one to open.
    fn settings(self) -> Option<(&'static str, &'static str)> {
        match self {
            Module::Wifi => Some(("Wi-Fi Settings…", "wifi")),
            Module::Bluetooth => Some(("Bluetooth Settings…", "bluetooth")),
            Module::Sound => Some(("Sound Settings…", "sound")),
            Module::Display => Some(("Displays Settings…", "display")),
            Module::Energy => Some(("Battery Settings…", "power")),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum SliderKey {
    Warmth,
    Keyboard,
    Mic,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Act {
    None,
    Net { ssid: String, known: bool, secure: bool, active: bool },
    Bt { mac: String, connected: bool },
    Sink(u32),
    Source(u32),
    Profile(&'static str),
    DarkMode,
    NightShift,
    /// The live sun wallpaper moving (settings wall_live).
    LiveWall,
    NightSchedule,
    /// Media / sleep / shut down timer: (kind, minutes; 0 cancels).
    Timer(&'static str, u32),
    Sleep,
    Confirm(&'static str),
    Settings(&'static str),
    /// Quit an app running without a window.
    QuitApp(String),
}

#[derive(Clone, PartialEq, Debug)]
pub enum Trail {
    None,
    Check,
    Switch(bool),
    /// Wi-Fi: signal 0..100 and whether it locks.
    Signal(u8, bool),
    Battery(u8),
    /// A "Quit" button.
    Quit,
}

#[derive(Clone, PartialEq, Debug)]
pub enum Row {
    /// A small grey section heading.
    Section(String),
    Item { glyph: Option<Glyph>, title: String, sub: String, trail: Trail, act: Act, accent: bool },
    Slider { key: SliderKey, title: String, value: f32 },
    /// Timer chips: kind, label, the minutes offered, the one running (minutes left).
    Chips { kind: &'static str, title: String, options: Vec<u32>, left: Option<u32> },
    /// The Wi-Fi password field under a network.
    Password,
}

const HEADER: f32 = 60.0;
const ROW_H: f32 = 40.0;
const SECTION_H: f32 = 26.0;
const SLIDER_ROW_H: f32 = 52.0;
const CHIPS_H: f32 = 58.0;

fn row_h(r: &Row) -> f32 {
    match r {
        Row::Section(_) => SECTION_H,
        Row::Item { .. } | Row::Password => ROW_H,
        Row::Slider { .. } => SLIDER_ROW_H,
        Row::Chips { .. } => CHIPS_H,
    }
}

/// Timers run as systemd user timers (they outlive this panel); their end time is kept in
/// $XDG_RUNTIME_DIR/lumen-timer-KIND.
pub fn timer_left(kind: &str) -> Option<u32> {
    let p = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?).join(format!("lumen-timer-{kind}"));
    let end: u64 = std::fs::read_to_string(p).ok()?.trim().parse().ok()?;
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    (end > now).then(|| ((end - now) as f64 / 60.0).ceil() as u32)
}

fn set_timer(kind: &'static str, minutes: u32) {
    let file = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join(format!("lumen-timer-{kind}"));
    let unit = format!("lumen-timer-{kind}");
    run(&format!("systemctl --user stop {unit}.timer {unit}.service 2>/dev/null; true"));
    if minutes == 0 {
        if !dry() {
            let _ = std::fs::remove_file(&file);
        }
        return;
    }
    let me = std::env::current_exe().map(|p| p.display().to_string()).unwrap_or_else(|_| "lumen-control".into());
    let cmd = match kind {
        "media" => format!("'{me}' --pause-media"),
        "sleep" => "systemctl suspend".into(),
        _ => "systemctl poweroff".into(),
    };
    run(&format!("systemd-run --user --quiet --collect --unit={unit} --on-active={minutes}m --timer-property=AccuracySec=1s {cmd}"));
    if !dry() {
        let end = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0) + minutes as u64 * 60;
        let _ = std::fs::write(&file, end.to_string());
    }
}

pub struct Detail {
    pub module: Module,
    /// The tile it grew from (x, y, w, h).
    pub from: (f32, f32, f32, f32),
    pub closing: bool,
    pub hover: Option<usize>,
    pub pressed: Option<usize>,
    /// A slider row being dragged: (row index, value).
    pub drag: Option<(usize, f32)>,
    /// Joining a secured network: its name and the password typed so far.
    pub join: Option<(String, String)>,
    /// A network or device being (dis)connected: its row title, since when, and the state it
    /// had (done when that flips, or after 20 s).
    pub busy: Option<(String, std::time::Instant, bool)>,
    /// A power action waiting for its second click.
    pub confirm: Option<(&'static str, std::time::Instant)>,
    /// The header switch's hover.
    pub rows: Vec<Row>,
    /// How far the list is scrolled (px), and the most it can be.
    pub scroll: f32,
    pub max_scroll: f32,
    /// Row tops (y) as last laid out.
    pub tops: Vec<f32>,
}

impl Detail {
    pub fn new(module: Module, from: (f32, f32, f32, f32)) -> Detail {
        Detail { module, from, closing: false, hover: None, pressed: None, drag: None, join: None, busy: None, confirm: None, rows: Vec::new(), scroll: 0.0, max_scroll: 0.0, tops: Vec::new() }
    }
}

/// The panel's full rect for a detail.
pub fn full_rect(h: f32) -> (f32, f32, f32, f32) {
    (PAD, PAD, W - 2.0 * PAD, h - 2.0 * PAD)
}

impl Control {
    /// The header's switch state for the module (None: no switch).
    fn header_switch(&self, m: Module) -> Option<bool> {
        match m {
            Module::Wifi => Some(self.st.wifi),
            Module::Bluetooth => self.st.bluetooth,
            _ => None,
        }
    }

    pub fn build_rows(&self, d: &Detail, lists: &Lists) -> Vec<Row> {
        let item = |glyph: Option<Glyph>, title: &str, sub: &str, trail: Trail, act: Act| Row::Item { glyph, title: title.into(), sub: sub.into(), trail, act, accent: false };
        let mut v = Vec::new();
        match d.module {
            Module::Wifi => {
                if let Some(w) = &lists.wired {
                    v.push(Row::Section("Ethernet".into()));
                    v.push(item(Some(Glyph::Wired), w, "Connected", Trail::Check, Act::None));
                }
                if self.st.wifi {
                    let (known, other): (Vec<_>, Vec<_>) = lists.nets.iter().partition(|n| n.known || n.active);
                    if !known.is_empty() {
                        v.push(Row::Section("Known Networks".into()));
                    }
                    for n in known.iter().chain(other.iter()).take(30) {
                        if !n.known && !n.active && !v.iter().any(|r| matches!(r, Row::Section(s) if s == "Other Networks")) {
                            v.push(Row::Section("Other Networks".into()));
                        }
                        let sub = if n.active { "Connected" } else { "" };
                        let trail = if n.active { Trail::Check } else { Trail::Signal(n.signal, n.secure) };
                        v.push(Row::Item {
                            glyph: Some(Glyph::WifiLevel(n.signal)),
                            title: n.ssid.clone(),
                            sub: sub.into(),
                            trail,
                            act: Act::Net { ssid: n.ssid.clone(), known: n.known, secure: n.secure, active: n.active },
                            accent: n.active,
                        });
                        if d.join.as_ref().is_some_and(|j| j.0 == n.ssid) {
                            v.push(Row::Password);
                        }
                    }
                    if lists.nets.is_empty() {
                        v.push(item(None, "Looking for networks…", "", Trail::None, Act::None));
                    }
                }
            }
            Module::Bluetooth => {
                if self.st.bluetooth == Some(true) {
                    v.push(Row::Section("Devices".into()));
                    for b in lists.bt.iter().take(30) {
                        let sub = if b.connected { "Connected".to_string() } else { "Not connected".to_string() };
                        let trail = match b.battery {
                            Some(p) if b.connected => Trail::Battery(p),
                            _ => Trail::None,
                        };
                        v.push(Row::Item {
                            glyph: Some(glyph_for(&b.icon)),
                            title: b.name.clone(),
                            sub,
                            trail,
                            act: Act::Bt { mac: b.mac.clone(), connected: b.connected },
                            accent: b.connected,
                        });
                    }
                    if lists.bt.is_empty() {
                        v.push(item(None, "No paired devices", "", Trail::None, Act::None));
                    }
                }
            }
            Module::Sound => {
                v.push(Row::Section("Output".into()));
                for s in lists.sinks.iter().take(5) {
                    v.push(item(Some(Glyph::Speaker), &s.name, "", if s.default { Trail::Check } else { Trail::None }, Act::Sink(s.id)));
                }
                v.push(Row::Section("Input".into()));
                let mic = lists.sources.iter().find(|s| s.default).map(|s| if s.muted { 0.0 } else { s.volume }).unwrap_or(0.0);
                v.push(Row::Slider { key: SliderKey::Mic, title: "Microphone".into(), value: mic });
                for s in lists.sources.iter().take(4) {
                    v.push(item(Some(Glyph::Mic), &s.name, "", if s.default { Trail::Check } else { Trail::None }, Act::Source(s.id)));
                }
            }
            Module::Display => {
                v.push(item(Some(Glyph::Dark), "Dark Mode", "", Trail::Switch(self.st.dark), Act::DarkMode));
                let mode = lumen_shell::localsend::setting("night_shift").unwrap_or_default();
                let ns = mode == "on";
                let auto = mode == "auto";
                let sub = if auto { "Scheduled, 21:00 to 07:00" } else { "Warmer colours" };
                v.push(item(Some(Glyph::NightShift), "Night Shift", sub, Trail::Switch(ns), Act::NightShift));
                v.push(item(None, "Turn On Every Night", "", Trail::Switch(auto), Act::NightSchedule));
                if lumen_shell::localsend::setting("wallpaper").as_deref() == Some("sun") {
                    let live = lumen_shell::localsend::setting("wall_live").as_deref() != Some("off");
                    v.push(item(None, "Live Wallpaper", "Moves with the time of day and the music", Trail::Switch(live), Act::LiveWall));
                }
                if ns || auto {
                    v.push(Row::Slider { key: SliderKey::Warmth, title: "Warmth".into(), value: warmth() });
                }
                if let Some((cur, max, _)) = &lists.kbd {
                    v.push(Row::Slider { key: SliderKey::Keyboard, title: "Keyboard Brightness".into(), value: *cur as f32 / (*max).max(1) as f32 });
                }
            }
            Module::Energy => {
                if let Some(b) = &lists.battery {
                    let state = match b.state.as_str() {
                        "charging" => "Charging",
                        "fully-charged" => "Fully charged",
                        "discharging" => "On battery",
                        s => s,
                    };
                    let sub = if b.time.is_empty() { state.to_string() } else if b.state == "charging" { format!("{state} · full in {}", b.time) } else { format!("{state} · {} left", b.time) };
                    v.push(item(Some(Glyph::Battery(b.percent)), &format!("{}%", b.percent), &sub, Trail::None, Act::None));
                }
                // macOS's battery menu lists apps using energy: here the ones running without a
                // window (tray icons, players), each with Quit.
                let bg: Vec<_> = lists
                    .background
                    .iter()
                    .filter(|a| {
                        let n = a.name.to_lowercase();
                        let short = n.split_whitespace().next().unwrap_or(&n).to_string();
                        !self.windows.iter().any(|(id, title)| (!id.is_empty() && (id.contains(&short) || n.contains(id.as_str()))) || title.contains(&n))
                    })
                    .collect();
                if !bg.is_empty() {
                    v.push(Row::Section("Running in the Background".into()));
                    for a in bg {
                        v.push(Row::Item { glyph: None, title: a.name.clone(), sub: if a.mpris { "Media player".into() } else { "In the menu bar".into() }, trail: Trail::Quit, act: Act::QuitApp(a.bus.clone()), accent: false });
                    }
                }
                v.push(Row::Section("Energy Mode".into()));
                for (id, title, sub) in [("power-saver", "Low Power", "Saves battery"), ("balanced", "Automatic", "Balanced"), ("performance", "High Power", "Fastest, uses more energy")] {
                    v.push(item(Some(Glyph::Bolt), title, sub, if self.st.power == id { Trail::Check } else { Trail::None }, Act::Profile(id)));
                }
            }
            Module::Timers => {
                for (kind, title) in [("media", "Pause Media"), ("sleep", "Sleep"), ("off", "Shut Down")] {
                    v.push(Row::Chips { kind, title: title.into(), options: vec![15, 30, 45, 60, 90], left: timer_left(kind) });
                }
            }
            Module::Power => {
                let label = |what: &'static str, title: &str| -> String {
                    if d.confirm.is_some_and(|c| c.0 == what && c.1.elapsed().as_secs() < 4) {
                        format!("Click again to {}", title.to_lowercase())
                    } else {
                        title.to_string()
                    }
                };
                v.push(item(Some(Glyph::Moon), "Sleep", "", Trail::None, Act::Sleep));
                v.push(item(Some(Glyph::Restart), &label("restart", "Restart"), "", Trail::None, Act::Confirm("restart")));
                v.push(item(Some(Glyph::Power), &label("off", "Shut Down"), "", Trail::None, Act::Confirm("off")));
                v.push(item(Some(Glyph::LogOut), &label("logout", "Log Out"), "", Trail::None, Act::Confirm("logout")));
            }
        }
        if let Some((title, page)) = d.module.settings() {
            v.push(Row::Section(String::new()));
            v.push(item(None, title, "", Trail::None, Act::Settings(page)));
        }
        v
    }

    /// Draws the open detail over the grid at `m` (0 = still the tile, 1 = the whole panel).
    pub fn draw_detail(&mut self, c: &mut Canvas, m: f32, h: f32) {
        // Within a hair of open counts as open: the spring's last wobbles would otherwise make
        // every cached row and the background stale each frame.
        let m = if (m - 1.0).abs() < 0.01 { 1.0 } else { m };
        let Some(d) = self.detail.as_ref() else { return };
        let t0 = std::time::Instant::now();
        let lists = self.reader.lists.lock().unwrap().clone();
        let rows = self.build_rows(d, &lists);
        let t_rows = t0.elapsed();
        let (fx, fy, fw, fh) = d.from;
        let (tx, ty, tw, th) = full_rect(h);
        let lerp = |a: f32, b: f32| a + (b - a) * m;
        let (x, y, w, hh) = (lerp(fx, tx), lerp(fy, ty), lerp(fw, tw), lerp(fh, th));
        let _ = W;
        let a = ((m - 0.45) / 0.55).clamp(0.0, 1.0);
        let white = |k: f32| [1.0, 1.0, 1.0, k * a];
        let module = d.module;
        let (hx, hy) = (x + 14.0, y + 16.0);
        let gx = hx + 34.0;
        let on = self.header_switch(module).unwrap_or(true);
        let qf = |v: f32| (v * 1024.0).round() as i32;
        if let Some(on) = self.header_switch(module) {
            self.springs.get(9_001, on as u8 as f32);
        }
        // The faded grid, the platter and the header stay the same once the morph has settled:
        // drawn once, copied after (the fade alone touches every pixel).
        let bg_key = {
            use std::hash::{Hash, Hasher};
            let mut hs = std::collections::hash_map::DefaultHasher::new();
            (qf(m), qf(x), qf(y), qf(w), qf(hh), module as u8, on, qf(self.springs.peek(9_001)), self.grid_hash).hash(&mut hs);
            hs.finish()
        };
        let morphing = m != 1.0;
        let draw_header = |this: &mut Self, c: &mut Canvas| {
            // Header: back chevron, the module's glyph and name, its switch.
            c.polyline(&[(hx + 6.0, hy + 4.0), (hx, hy + 11.0), (hx + 6.0, hy + 18.0)], 2.2, white(0.8));
            c.circle(gx, hy + 11.0, 16.0, if on { [0.04, 0.52, 1.0, a] } else { [1.0, 1.0, 1.0, 0.18 * a] });
            module.glyph().draw(c, gx, hy + 11.0, white(1.0));
            c.text(&this.bold, module.title(), gx + 26.0, hy + 17.0, 17.0, white(0.96));
            if this.header_switch(module).is_some() {
                let k = this.springs.peek(9_001);
                c.liquid_switch(x + w - 14.0 - 40.0, hy, k, 0.0);
            }
            c.rounded_rect(x + 14.0, y + HEADER - 4.0, w - 28.0, 1.0, 0.5, white(0.12));
        };
        if self.content_pass {
            // Off-screen: the content alone, on nothing.
            draw_header(self, c);
        } else {
            match self.detail_bg.as_ref().filter(|b| b.0 == bg_key) {
                Some(b) => {
                    let pm = b.1.clone();
                    c.put(0, 0, &pm);
                }
                None => {
                    // The grid steps back (faded as its tiles were copied in); the module's
                    // platter grows over it.
                    // The page is the compositor's glass panel alone (MacShell's GGlass page: its
                    // rim and border come with the glass), nothing drawn over it.
                    let _ = (x, y, w, hh);
                    if a > 0.01 && !morphing {
                        draw_header(self, c);
                    }
                    // Kept only when it will be used again: a settled morph.
                    if !morphing {
                        if let Some((_, _, pm)) = c.grab(0, 0, c.pixmap.width() as i32, c.pixmap.height() as i32) {
                            self.detail_bg = Some((bg_key, pm));
                        }
                    }
                }
            }
        }
        let t_bg = t0.elapsed();
        if a <= 0.01 {
            return;
        }
        // Mid-morph: the content as drawn once at its final size (off-screen), faded in and
        // cut to the growing platter. Redrawing every row each frame of the morph cost ~10 ms.
        if morphing && !self.content_pass {
            let key = {
                use std::hash::{Hash, Hasher};
                let mut hs = std::collections::hash_map::DefaultHasher::new();
                let d = self.detail.as_ref().unwrap();
                (format!("{rows:?}"), module as u8, on, qf(self.springs.peek(9_001)), d.hover, d.pressed, self.chip_hover, format!("{:?}", d.join), qf(d.scroll)).hash(&mut hs);
                d.busy.as_ref().map(|b| b.1.elapsed().as_millis()).hash(&mut hs);
                hs.finish()
            };
            if self.detail_content.as_ref().is_none_or(|k| k.0 != key) {
                let (pw, ph) = (c.pixmap.width(), c.pixmap.height());
                let s = c.scale as u32;
                let mut off = Canvas::new(pw / s, ph / s, s);
                if std::env::var_os("LUMEN_CC_PARTS").is_some() {
                    eprintln!("cc parts: content rebuilt");
                }
                self.content_pass = true;
                self.draw_detail(&mut off, 1.0, h);
                self.content_pass = false;
                self.detail_content = Some((key, off.pixmap));
            }
            if let Some((_, pm)) = self.detail_content.as_ref() {
                let sc = c.scale;
                c.blend_from(pm, (tx * sc) as i32, (ty * sc) as i32, (x * sc) as i32, (y * sc) as i32, (w * sc) as i32, (hh * sc) as i32, a);
            }
            if let Some(d) = self.detail.as_mut() {
                d.tops = vec![-1.0e6; rows.len()];
                d.rows = rows;
            }
            return;
        }
        let cached_rows = !self.content_pass;
        // Rows.
        let mut tops = Vec::with_capacity(rows.len());
        let top_limit = y + HEADER - 2.0;
        let bottom = y + hh - 8.0;
        let total: f32 = rows.iter().map(row_h).sum();
        let max_scroll = (total - (bottom - (y + HEADER + 2.0))).max(0.0);
        let d = self.detail.as_ref().unwrap();
        // Clamped here only: mid-morph sizes (an overshoot) must not change the stored offset.
        let scroll = d.scroll.min(max_scroll);
        let mut ry = y + HEADER + 2.0 - scroll;
        let (hover, pressed, drag, join) = (d.hover, d.pressed, d.drag, d.join.clone());
        let d_busy = d.busy.clone();
        for (i, row) in rows.iter().enumerate() {
            let rh = row_h(row);
            // Rows not wholly inside the list area are skipped (and take no clicks).
            if ry < top_limit || ry + rh > bottom + 0.5 {
                tops.push(-1.0e6);
                ry += rh;
                continue;
            }
            tops.push(ry);
            let (rx, rw) = (x + 8.0, w - 16.0);
            // A row looks the same as when last drawn unless one of these changed: copy it.
            let row_key = {
                use std::hash::{Hash, Hasher};
                let mut hs = std::collections::hash_map::DefaultHasher::new();
                (format!("{row:?}"), i, hover == Some(i), pressed == Some(i), self.chip_hover, drag.filter(|d| d.0 == i).map(|d| qf(d.1))).hash(&mut hs);
                (qf(a), qf(ry), qf(rx), qf(rw), bg_key).hash(&mut hs);
                for id in [9_100 + i as u64, 9_300 + i as u64, 9_500 + i as u64, 9_700 + i as u64] {
                    qf(self.springs.peek(id)).hash(&mut hs);
                }
                for k in 0..8u64 {
                    qf(self.springs.peek(9_900 + i as u64 * 10 + k)).hash(&mut hs);
                }
                if matches!(row, Row::Password) {
                    format!("{join:?}").hash(&mut hs);
                }
                // A row with a spinner or an armed confirm changes with time.
                let busy_here = matches!(row, Row::Item { title, .. } if d_busy.as_ref().is_some_and(|b| &b.0 == title));
                if busy_here {
                    d_busy.as_ref().map(|b| b.1.elapsed().as_millis()).hash(&mut hs);
                }
                format!("{:?}", self.detail.as_ref().and_then(|d| d.confirm).map(|c| (c.0, c.1.elapsed().as_secs() < 4))).hash(&mut hs);
                hs.finish()
            };
            let s = c.scale;
            let (gx0, gy0, gw, gh) = (((rx - 4.0) * s).floor() as i32, (ry * s).floor() as i32, ((rw + 8.0) * s).ceil() as i32, (rh * s).ceil() as i32);
            if let Some((k, tx, ty, pm)) = self.row_tiles.get(&i).filter(|_| cached_rows) {
                if *k == row_key {
                    let (tx, ty, pm) = (*tx, *ty, pm.clone());
                    c.put(tx, ty, &pm);
                    ry += rh;
                    continue;
                }
            }
            match row {
                Row::Section(t) => {
                    if !t.is_empty() {
                        c.text(&self.bold, t, rx + 8.0, ry + 18.0, 11.5, white(0.5));
                    } else {
                        c.rounded_rect(rx + 6.0, ry + rh / 2.0, rw - 12.0, 1.0, 0.5, white(0.1));
                    }
                }
                Row::Item { glyph, title, sub, trail, act, accent } => {
                    let hv = self.springs.get(9_100 + i as u64, (hover == Some(i) && *act != Act::None) as u8 as f32);
                    let held = self.springs.get(9_300 + i as u64, (pressed == Some(i)) as u8 as f32);
                    if hv > 0.01 || held > 0.01 {
                        c.rounded_rect(rx, ry + 2.0, rw, rh - 4.0, 10.0, [1.0, 1.0, 1.0, (0.10 * hv + 0.08 * held) * a]);
                    }
                    let mut tx0 = rx + 10.0;
                    if let Some(g) = glyph {
                        let gx = rx + 22.0;
                        c.circle(gx, ry + rh / 2.0, 13.0, if *accent { [0.04, 0.52, 1.0, a] } else { [1.0, 1.0, 1.0, 0.14 * a] });
                        g.draw(c, gx, ry + rh / 2.0, white(0.95));
                        tx0 = rx + 44.0;
                    }
                    let trail_w = match trail {
                        Trail::None => 0.0,
                        Trail::Switch(_) => 48.0,
                        Trail::Quit => 56.0,
                        _ => 40.0,
                    };
                    let busy = d_busy.as_ref().is_some_and(|b| b.0 == *title && matches!(act, Act::Net { .. } | Act::Bt { .. }));
                    let trail = if busy { &Trail::None } else { trail };
                    let sub: &str = if busy { "Connecting…" } else { sub };
                    let tw = rx + rw - tx0 - trail_w - 6.0;
                    if sub.is_empty() {
                        c.text(&self.font, &fit(&self.font, title, 13.5, tw), tx0, ry + rh / 2.0 + 5.0, 13.5, white(0.95));
                    } else {
                        c.text(&self.font, &fit(&self.font, title, 13.5, tw), tx0, ry + rh / 2.0 - 1.0, 13.5, white(0.95));
                        c.text(&self.font, &fit(&self.font, sub, 11.0, tw), tx0, ry + rh / 2.0 + 13.0, 11.0, white(0.55));
                    }
                    let (ex, cy) = (rx + rw - 12.0, ry + rh / 2.0);
                    if busy {
                        let t = d_busy.as_ref().map(|b| b.1.elapsed().as_secs_f32()).unwrap_or(0.0);
                        let a0 = t * 6.0;
                        c.arc(ex - 7.0, cy, 6.5, a0, a0 + 4.2, 2.0, white(0.8));
                    }
                    match trail {
                        Trail::None => {}
                        Trail::Check => c.polyline(&[(ex - 13.0, cy), (ex - 8.0, cy + 5.0), (ex, cy - 5.0)], 2.2, [0.25, 0.62, 1.0, a]),
                        Trail::Switch(on) => {
                            let k = self.springs.get(9_500 + i as u64, *on as u8 as f32);
                            c.liquid_switch(ex - 38.0, cy - 12.0, k, held);
                        }
                        Trail::Signal(sig, lock) => {
                            if *lock {
                                // a small padlock
                                let lx = ex - 30.0;
                                c.rounded_rect(lx - 4.0, cy - 1.0, 8.0, 7.0, 1.5, white(0.6));
                                c.arc(lx, cy - 1.0, 2.8, std::f32::consts::PI, std::f32::consts::TAU, 1.4, white(0.6));
                            }
                            Glyph::WifiLevel(*sig).draw(c, ex - 8.0, cy, white(0.7));
                        }
                        Trail::Battery(p) => {
                            let t = format!("{p}%");
                            let tw = self.font.width(&t, 11.5);
                            c.text(&self.font, &t, ex - tw, cy + 4.0, 11.5, white(0.6));
                        }
                        Trail::Quit => {
                            let tw = self.font.width("Quit", 12.0);
                            let (bw, bh) = (tw + 20.0, 22.0);
                            c.rounded_rect(ex - bw, cy - bh / 2.0, bw, bh, bh / 2.0, white(0.14 + 0.1 * held));
                            c.glass_rim(ex - bw, cy - bh / 2.0, bw, bh, bh / 2.0, 0.3);
                            c.text(&self.font, "Quit", ex - bw + 10.0, cy + 4.0, 12.0, white(0.9));
                        }
                    }
                }
                Row::Slider { key, title, value } => {
                    let v = match drag {
                        Some((di, dv)) if di == i => dv,
                        _ => *value,
                    };
                    let held = self.springs.get(9_700 + i as u64, drag.is_some_and(|d| d.0 == i) as u8 as f32);
                    c.text(&self.font, title, rx + 10.0, ry + 18.0, 12.5, white(0.75));
                    let _ = key;
                    c.liquid_slider(rx + 12.0, ry + 36.0, rw - 24.0, v, held);
                }
                Row::Chips { kind: _, title, options, left } => {
                    let hd = match left {
                        Some(l) => format!("{title} · {l} min left"),
                        None => title.clone(),
                    };
                    c.text(&self.font, &hd, rx + 10.0, ry + 17.0, 12.5, white(if left.is_some() { 0.95 } else { 0.75 }));
                    let n = options.len() as f32 + 1.0;
                    let cw = (rw - 20.0 - (n - 1.0) * 6.0) / n;
                    for (k, o) in options.iter().map(Some).chain(std::iter::once(None)).enumerate() {
                        let cx = rx + 10.0 + k as f32 * (cw + 6.0);
                        let cyy = ry + 26.0;
                        let label = match o {
                            Some(m) => format!("{m}"),
                            None => "Off".to_string(),
                        };
                        let active = matches!((o, left), (None, None));
                        let hv = self.springs.get(9_900 + i as u64 * 10 + k as u64, (hover == Some(i) && self.chip_hover == Some(k)) as u8 as f32);
                        c.rounded_rect(cx, cyy, cw, 26.0, 13.0, if active { [1.0, 1.0, 1.0, 0.26 * a] } else { [1.0, 1.0, 1.0, (0.10 + 0.10 * hv) * a] });
                        c.glass_rim(cx, cyy, cw, 26.0, 13.0, 0.35 * a);
                        let lw = self.font.width(&label, 12.0);
                        c.text(&self.font, &label, cx + (cw - lw) / 2.0, cyy + 17.5, 12.0, white(0.9));
                    }
                }
                Row::Password => {
                    let (px, pw) = (rx + 44.0, rw - 44.0 - 70.0);
                    c.rounded_rect(px, ry + 6.0, pw, rh - 12.0, 8.0, [0.0, 0.0, 0.0, 0.28 * a]);
                    c.glass_rim(px, ry + 6.0, pw, rh - 12.0, 8.0, 0.4 * a);
                    let typed = join.as_ref().map(|j| j.1.chars().count()).unwrap_or(0);
                    if typed == 0 {
                        c.text(&self.font, "Password", px + 10.0, ry + rh / 2.0 + 4.5, 12.5, white(0.4));
                    }
                    let mut dx = px + 12.0;
                    for _ in 0..typed.min(28) {
                        c.circle(dx, ry + rh / 2.0, 2.8, white(0.9));
                        dx += 8.0;
                    }
                    c.rounded_rect(dx - 2.0, ry + 12.0, 1.6, rh - 24.0, 0.8, [0.25, 0.62, 1.0, a]);
                    let bx = rx + rw - 64.0;
                    c.rounded_rect(bx, ry + 6.0, 60.0, rh - 12.0, (rh - 12.0) / 2.0, [0.04, 0.52, 1.0, a]);
                    let jw = self.bold.width("Join", 12.5);
                    c.text(&self.bold, "Join", bx + (60.0 - jw) / 2.0, ry + rh / 2.0 + 4.5, 12.5, white(1.0));
                }
            }
            if cached_rows {
                if let Some((tx, ty, pm)) = c.grab(gx0, gy0, gw, gh) {
                    self.row_tiles.insert(i, (row_key, tx, ty, pm));
                }
            }
            ry += rh;
        }
        let _ = (t_rows, t_bg);
        if self.content_pass {
            return;
        }
        if let Some(d) = self.detail.as_mut() {
            d.rows = rows;
            d.tops = tops;
            d.max_scroll = max_scroll;
        }
        // A thin scroll indicator while the list is longer than the panel.
        if max_scroll > 0.0 {
            let d = self.detail.as_ref().unwrap();
            let area = bottom - (y + HEADER + 2.0);
            let bar = (area * area / (area + max_scroll)).max(24.0);
            let by = y + HEADER + 2.0 + (area - bar) * (d.scroll.min(max_scroll) / max_scroll);
            c.rounded_rect(x + w - 6.0, by, 3.0, bar, 1.5, white(0.28));
        }
    }

    /// The row under (x, y) in the open detail.
    pub fn detail_row_at(&self, x: f32, y: f32, h: f32) -> Option<usize> {
        let d = self.detail.as_ref()?;
        let (rx, _, rw, _) = full_rect(h);
        if x < rx || x > rx + rw {
            return None;
        }
        d.tops.iter().enumerate().find(|(i, &t)| y >= t && y < t + row_h(&d.rows[*i])).map(|(i, _)| i)
    }

    /// The chip (index; the last is Off) under x in a chips row.
    pub fn chip_at(&self, x: f32, row: &Row, h: f32) -> Option<usize> {
        let Row::Chips { options, .. } = row else { return None };
        let (px, _, pw, _) = full_rect(h);
        let (rx, rw) = (px + 8.0, pw - 16.0);
        let n = options.len() as f32 + 1.0;
        let cw = (rw - 20.0 - (n - 1.0) * 6.0) / n;
        let k = ((x - rx - 10.0) / (cw + 6.0)).floor();
        (k >= 0.0 && k < n).then_some(k as usize)
    }

    /// A slider row's value under x.
    pub fn detail_frac(x: f32, h: f32) -> f32 {
        let (px, _, pw, _) = full_rect(h);
        ((x - px - 8.0 - 12.0) / (pw - 16.0 - 24.0)).clamp(0.0, 1.0)
    }

    pub fn set_detail_slider(&mut self, key: SliderKey, v: f32) {
        match key {
            SliderKey::Mic => {
                super::run_keyed("mic", &format!("wpctl set-mute @DEFAULT_AUDIO_SOURCE@ 0; wpctl set-volume @DEFAULT_AUDIO_SOURCE@ {v:.2}"));
            }
            SliderKey::Warmth => {
                // 0 = barely warm (5500 K), 1 = very warm (2700 K).
                let k = (5500.0 - v * 2800.0).round() as u32;
                if !dry() {
                    lumen_shell::localsend::set_setting("night_temp", &k.to_string());
                }
            }
            SliderKey::Keyboard => {
                let lists = self.reader.lists.lock().unwrap().clone();
                if let Some((_, max, dev)) = lists.kbd {
                    let val = (v * max as f32).round() as u32;
                    super::queue(super::Job::Leds(dev, val));
                }
            }
        }
    }

    /// The header row: back chevron (closes) and the switch.
    pub fn detail_header_click(&mut self, x: f32, y: f32, h: f32) -> bool {
        let (px, py, pw, _) = full_rect(h);
        if y > py + HEADER {
            return false;
        }
        if x < px + 40.0 {
            self.close_detail();
            return true;
        }
        if x > px + pw - 70.0 {
            match self.detail.as_ref().map(|d| d.module) {
                Some(Module::Wifi) => run(if self.st.wifi { "nmcli radio wifi off" } else { "nmcli radio wifi on" }),
                Some(Module::Bluetooth) => match self.st.bluetooth {
                    Some(true) => run("bluetoothctl power off"),
                    Some(false) => run("bluetoothctl power on"),
                    None => {}
                },
                _ => {}
            }
            let _ = self.reader.poke.send(());
            return true;
        }
        true
    }

    pub fn detail_act(&mut self, act: Act, ctl: &lumen_shell::layer::Ctl) {
        match act {
            Act::None => {}
            Act::Net { ssid, known, secure, active } => {
                let q = shell_quote(&ssid);
                if active || known || !secure {
                    if let Some(d) = self.detail.as_mut() {
                        d.busy = Some((ssid.clone(), std::time::Instant::now(), active));
                    }
                }
                if active {
                    run(&format!("nmcli con down id {q}"));
                } else if known || !secure {
                    run(&format!("nmcli con up id {q} || nmcli dev wifi connect {q}"));
                } else if let Some(d) = self.detail.as_mut() {
                    d.join = Some((ssid, String::new()));
                }
            }
            Act::Bt { mac, connected } => {
                let name = self.reader.lists.lock().unwrap().bt.iter().find(|b| b.mac == mac).map(|b| b.name.clone()).unwrap_or_default();
                if let Some(d) = self.detail.as_mut() {
                    d.busy = Some((name, std::time::Instant::now(), connected));
                }
                run(&format!("bluetoothctl {} {mac}", if connected { "disconnect" } else { "connect" }));
            }
            Act::Sink(id) => run(&format!("wpctl set-default {id}")),
            Act::Source(id) => run(&format!("wpctl set-default {id}")),
            Act::Profile(p) => run(&format!("powerprofilesctl set {p}")),
            Act::DarkMode => run(if self.st.dark {
                "gsettings set org.gnome.desktop.interface color-scheme default"
            } else {
                "gsettings set org.gnome.desktop.interface color-scheme prefer-dark"
            }),
            Act::NightShift => {
                let on = lumen_shell::localsend::setting("night_shift").as_deref() == Some("on");
                if !dry() {
                    lumen_shell::localsend::set_setting("night_shift", if on { "off" } else { "on" });
                }
            }
            Act::LiveWall => {
                let live = lumen_shell::localsend::setting("wall_live").as_deref() != Some("off");
                if !dry() {
                    lumen_shell::localsend::set_setting("wall_live", if live { "off" } else { "on" });
                }
            }
            Act::NightSchedule => {
                let auto = lumen_shell::localsend::setting("night_shift").as_deref() == Some("auto");
                if !dry() {
                    lumen_shell::localsend::set_setting("night_shift", if auto { "off" } else { "auto" });
                }
            }
            Act::Timer(kind, m) => set_timer(kind, m),
            Act::QuitApp(bus) => {
                let app = self.reader.lists.lock().unwrap().background.iter().find(|a| a.bus == *bus).cloned();
                if let Some(app) = app {
                    super::data::quit_background(&app);
                    let mut l = self.reader.lists.lock().unwrap();
                    l.background.retain(|a| a.bus != *bus);
                    l.version += 1;
                }
            }
            Act::Sleep => {
                run("systemctl suspend");
                ctl.exit();
            }
            Act::Confirm(what) => {
                let armed = self.detail.as_ref().and_then(|d| d.confirm).is_some_and(|c| c.0 == what && c.1.elapsed().as_secs() < 4);
                if armed {
                    match what {
                        "restart" => run("systemctl reboot"),
                        "off" => run("systemctl poweroff"),
                        _ => super::request("logout"),
                    }
                    ctl.exit();
                } else if let Some(d) = self.detail.as_mut() {
                    d.confirm = Some((what, std::time::Instant::now()));
                }
            }
            Act::Settings(page) => {
                if which("gnome-control-center") {
                    run(&format!("XDG_CURRENT_DESKTOP=GNOME gnome-control-center {page} >/dev/null 2>&1 &"));
                } else {
                    lumen_shell::single::spawn_sibling("lumen-settings", &[]);
                }
                ctl.exit();
            }
        }
        let _ = self.reader.poke.send(());
    }

    /// Typing into the Wi-Fi password field; true when the key was taken.
    pub fn password_key(&mut self, ev: &smithay_client_toolkit::seat::keyboard::KeyEvent) -> bool {
        use smithay_client_toolkit::seat::keyboard::Keysym;
        let Some(d) = self.detail.as_mut() else { return false };
        let Some((ssid, pw)) = d.join.as_mut() else { return false };
        match ev.keysym {
            Keysym::Escape => d.join = None,
            Keysym::BackSpace => {
                pw.pop();
            }
            Keysym::Return | Keysym::KP_Enter => {
                let cmd = format!("nmcli dev wifi connect {} password {}", shell_quote(ssid), shell_quote(pw));
                d.busy = Some((ssid.clone(), std::time::Instant::now(), false));
                d.join = None;
                run(&cmd);
                let _ = self.reader.poke.send(());
            }
            _ => match ev.utf8.as_deref() {
                Some(t) if !t.chars().any(char::is_control) => pw.push_str(t),
                _ => {}
            },
        }
        true
    }

    pub fn close_detail(&mut self) {
        if let Some(d) = self.detail.as_mut() {
            d.closing = true;
            d.join = None;
        }
    }
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn which(bin: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(bin).exists()))
}

/// Night Shift warmth 0..1 from the saved colour temperature.
pub fn warmth() -> f32 {
    let k: f32 = lumen_shell::localsend::setting("night_temp").and_then(|v| v.parse().ok()).unwrap_or(4000.0);
    ((5500.0 - k) / 2800.0).clamp(0.0, 1.0)
}
