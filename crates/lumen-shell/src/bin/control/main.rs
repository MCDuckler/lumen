//! lumen-control: a macOS Tahoe Control Center on glass, opened from the menu bar.
//!
//! Tiles (Wi-Fi, Bluetooth, AirDrop, Focus, Energy, Timers), round buttons (Dark Mode, Night
//! Shift, Airplane Mode, Screen Recording, Screenshot), sliders (display through logind, sound
//! through wpctl), a bottom row (battery, Settings, Lock, Power). Most open into a detail
//! panel (detail.rs) with lists read on a thread (data.rs). Escape goes back, then closes.

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::liquid::presets;
use lumen_shell::{
    layer::{self, Ctl, GlassRect, Live, ShellModel, Spec, Widget},
    liquid::Springs,
    ui::{Canvas, Font},
};
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};

// MacShell's Control Center (github.com/0-ss/MacShell, MIT): no panel behind it, every tile is its
// own piece of Liquid Glass on a 4-column grid of 66 px cells, 6 px apart (10 around sliders).
pub(crate) const W: f32 = 300.0;
pub(crate) const PAD: f32 = 0.0;
const CELL_H: f32 = 66.0;
pub(crate) const GAP: f32 = 6.0;
const SLIDER_GAP: f32 = 10.0;
const COL_W: f32 = (W - 3.0 * GAP) / 4.0;
/// Tile corners (MacShell: buttons 34, the slider tiles 26, a page 26).
const TILE_R: f32 = 34.0;
const SLIDER_R: f32 = 26.0;
pub(crate) const PAGE_R: f32 = 26.0;
/// The pill row under the grid ("Edit Controls" in MacShell): 10 px below, 28 tall.
const PILL_H: f32 = 28.0;
/// macOS blue (#0A84FF): glyphs of controls that are on.
const ACCENT: [f32; 4] = [0.039, 0.518, 1.0, 1.0];
fn mix4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t, a[3] + (b[3] - a[3]) * t]
}

pub(crate) fn sh(cmd: &str) -> String {
    std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Tests set LUMEN_CC_DRY: nothing on the system changes, commands are only printed.
/// Commands are only printed: LUMEN_CC_DRY, and always with fake data (LUMEN_CC_FAKE), so a
/// test clicking toggles never reaches the real radios or settings.
fn lumen_motion_reduced() -> bool {
    lumen_shell::liquid::reduced_motion()
}

fn toggle_loop() -> bool {
    std::env::var_os("LUMEN_CC_TOGGLE_LOOP").is_some()
        && std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs() % 2 == 1
}

pub(crate) fn dry() -> bool {
    std::env::var_os("LUMEN_CC_DRY").is_some() || std::env::var_os("LUMEN_CC_FAKE").is_some()
}

/// Work for the background thread: the UI thread never waits on a process or D-Bus.
pub(crate) enum Job {
    /// A shell command; a newer one with the same key replaces a waiting one (slider drags).
    Run(&'static str, String),
    Brightness(String, u32),
    /// The keyboard light (logind, "leds" subsystem).
    Leds(String, u32),
}

struct Worker {
    jobs: std::sync::mpsc::Sender<(u64, Job)>,
    /// Statuses, each with the number of the last job done before it was read.
    status: std::sync::mpsc::Receiver<(u64, Status)>,
}

static WORKER: std::sync::OnceLock<std::sync::Mutex<std::sync::mpsc::Sender<(u64, Job)>>> = std::sync::OnceLock::new();
/// Jobs are numbered so the UI knows when a status already shows a change it asked for.
static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Starts the thread that runs commands and re-reads the status (after each batch of
/// commands, and every second).
fn start_worker() -> Worker {
    let (jobs, rx) = std::sync::mpsc::channel::<(u64, Job)>();
    let (status_tx, status) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
    let mut last_done = 0u64;
    loop {
        let first = match rx.recv_timeout(std::time::Duration::from_secs(1)) {
            Ok(j) => Some(j),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => None,
            Err(_) => return,
        };
        // Take everything queued; for each key only the newest command runs.
        let mut batch: Vec<(u64, Job)> = first.into_iter().chain(rx.try_iter()).collect();
        let done = batch.iter().map(|j| j.0).max().unwrap_or(0).max(last_done);
        last_done = done;
        let mut seen = std::collections::HashSet::new();
        let mut latest = Vec::new();
        while let Some((_, j)) = batch.pop() {
            let key = match &j {
                Job::Run(k, _) => *k,
                Job::Brightness(..) => "brightness",
                Job::Leds(..) => "leds",
            };
            if seen.insert(key) {
                latest.push(j);
            }
        }
        for j in latest.into_iter().rev() {
            match j {
                Job::Run(_, cmd) => exec(&cmd),
                Job::Brightness(dev, v) => exec_brightness("backlight", &dev, v),
                Job::Leds(dev, v) => exec_brightness("leds", &dev, v),
            }
        }
        let st = Status::read();
        st.save_cache();
        if status_tx.send((done, st)).is_err() {
            return;
        }
    }
    });
    let _ = WORKER.set(std::sync::Mutex::new(jobs.clone()));
    Worker { jobs, status }
}

/// Queues `job`; returns its number.
pub(crate) fn queue(job: Job) -> u64 {
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if let Some(tx) = WORKER.get() {
        let _ = tx.lock().unwrap().send((seq, job));
    }
    seq
}

/// Runs `cmd` on the worker thread. Commands sharing a `key` coalesce.
pub(crate) fn run_keyed(key: &'static str, cmd: &str) -> u64 {
    queue(Job::Run(key, cmd.to_string()))
}

pub(crate) fn run(cmd: &str) {
    run_keyed("cmd", cmd);
}

fn exec(cmd: &str) {
    if dry() {
        eprintln!("[dry] {cmd}");
        return;
    }
    let _ = std::process::Command::new("sh").arg("-c").arg(cmd).status();
}

#[derive(Default, Clone, Debug)]
struct Status {
    wifi: bool,
    ssid: String,
    bluetooth: Option<bool>,
    dark: bool,
    power: String,
    /// (current, max, device)
    backlight: Option<(u32, u32, String)>,
    volume: Option<f32>,
    muted: bool,
}

impl Status {
    fn cache_path() -> Option<std::path::PathBuf> {
        let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default().replace('/', "_");
        std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::PathBuf::from(d).join(format!("lumen-control-status-{display}")))
    }

    /// The last status read, so the panel can show at once (updated a moment later).
    fn load_cache() -> Option<Status> {
        let text = std::fs::read_to_string(Self::cache_path()?).ok()?;
        let mut st = Status::default();
        for line in text.lines() {
            let (k, v) = line.split_once('=')?;
            match k {
                "wifi" => st.wifi = v == "1",
                "ssid" => st.ssid = v.to_string(),
                "bluetooth" => st.bluetooth = v.parse::<u8>().ok().map(|b| b == 1),
                "dark" => st.dark = v == "1",
                "power" => st.power = v.to_string(),
                "backlight" => {
                    let mut it = v.splitn(3, ',');
                    st.backlight = (|| Some((it.next()?.parse().ok()?, it.next()?.parse().ok()?, it.next()?.to_string())))();
                }
                "volume" => st.volume = v.parse().ok(),
                "muted" => st.muted = v == "1",
                _ => {}
            }
        }
        Some(st)
    }

    fn save_cache(&self) {
        let Some(p) = Self::cache_path() else {
            return;
        };
        let b = |x: bool| if x { "1" } else { "0" };
        let mut s = format!("wifi={}\nssid={}\ndark={}\npower={}\nmuted={}\n", b(self.wifi), self.ssid, b(self.dark), self.power, b(self.muted));
        if let Some(bt) = self.bluetooth {
            s += &format!("bluetooth={}\n", b(bt) );
        }
        if let Some((cur, max, dev)) = &self.backlight {
            s += &format!("backlight={cur},{max},{dev}\n");
        }
        if let Some(v) = self.volume {
            s += &format!("volume={v}\n");
        }
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, s).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    fn read() -> Status {
        // Tests: simulate a slow system (LUMEN_CC_SLOW=seconds).
        if let Some(secs) = std::env::var("LUMEN_CC_SLOW").ok().and_then(|v| v.parse::<f64>().ok()) {
            std::thread::sleep(std::time::Duration::from_secs_f64(secs));
        }
        let wifi = sh("nmcli radio wifi") == "enabled";
        let ssid = sh("nmcli -t -f ACTIVE,SSID dev wifi list --rescan no 2>/dev/null | grep '^yes:' | head -1 | cut -d: -f2-");
        let bt = sh("bluetoothctl show 2>/dev/null | grep -m1 'Powered:'");
        let bluetooth = (!bt.is_empty()).then(|| bt.contains("yes"));
        let dark = sh("gsettings get org.gnome.desktop.interface color-scheme").contains("dark");
        let power = sh("powerprofilesctl get 2>/dev/null");
        let backlight = std::fs::read_dir("/sys/class/backlight").ok().and_then(|mut d| {
            let e = d.next()?.ok()?;
            let p = e.path();
            let cur = std::fs::read_to_string(p.join("brightness")).ok()?.trim().parse().ok()?;
            let max = std::fs::read_to_string(p.join("max_brightness")).ok()?.trim().parse().ok()?;
            Some((cur, max, e.file_name().to_string_lossy().into_owned()))
        });
        let vol = sh("wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>/dev/null");
        let volume = vol.split_whitespace().nth(1).and_then(|v| v.parse().ok());
        Status { wifi, ssid, bluetooth, dark, power, backlight, volume, muted: vol.contains("MUTED") }
    }
}

/// Sets the backlight through logind (works for the active session's user without root).
fn set_brightness(device: &str, value: u32) -> u64 {
    queue(Job::Brightness(device.to_string(), value))
}

fn exec_brightness(subsystem: &str, device: &str, value: u32) {
    if dry() {
        eprintln!("[dry] brightness {subsystem} {device} {value}");
        return;
    }
    let r = (|| -> zbus::Result<()> {
        let conn = zbus::blocking::Connection::system()?;
        conn.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            Some("org.freedesktop.login1.Session"),
            "SetBrightness",
            &(subsystem, device, value),
        )?;
        Ok(())
    })();
    if let Err(e) = r {
        eprintln!("brightness: {e}");
    }
}

mod data;
mod detail;

use detail::{Detail, Module, Row};

/// Asks the compositor for something only it does (record, region screenshot, lock, log
/// out): one word in $XDG_RUNTIME_DIR/lumen-request, read and removed within 0.1 s.
pub fn request(word: &str) {
    if dry() {
        eprintln!("[dry] request {word}");
        return;
    }
    let p = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join("lumen-request");
    let _ = std::fs::write(p, word);
}

/// Small vector glyphs (macOS uses SF Symbols; these are stand-ins drawn at (x, y)).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Glyph {
    Wifi,
    WifiLevel(u8),
    Wired,
    Bt,
    AirDrop,
    Moon,
    Dark,
    Bolt,
    Sun,
    Speaker,
    Mic,
    Timer,
    Power,
    Restart,
    LogOut,
    NightShift,
    Airplane,
    Record,
    Screenshot,
    Gear,
    Lock,
    Battery(u8),
    Headphones,
    Mouse,
    Keyboard,
    Gamepad,
    Phone,
    Device,
}

/// A Bluetooth device's glyph from its BlueZ icon name.
pub fn glyph_for(icon: &str) -> Glyph {
    if icon.contains("headset") || icon.contains("headphone") || icon.contains("audio") {
        Glyph::Headphones
    } else if icon.contains("mouse") {
        Glyph::Mouse
    } else if icon.contains("keyboard") {
        Glyph::Keyboard
    } else if icon.contains("gaming") || icon.contains("joystick") {
        Glyph::Gamepad
    } else if icon.contains("phone") {
        Glyph::Phone
    } else {
        Glyph::Device
    }
}

impl Glyph {
    /// MacShell's glyph for this one, where it has one.
    fn mac(self) -> Option<&'static str> {
        Some(match self {
            Glyph::Wifi => "wifi_3",
            Glyph::WifiLevel(s) => ["wifi_1", "wifi_2", "wifi_3"][((s as f32 / 34.0).ceil().clamp(1.0, 3.0) as usize) - 1],
            Glyph::Wired => "ethernet",
            Glyph::Bt => "bluetooth",
            Glyph::Moon => "moon",
            Glyph::Dark => "contrast",
            Glyph::Bolt => "bolt",
            Glyph::Sun => "sun_3",
            Glyph::Speaker => "speaker_3",
            Glyph::Mic => "mic",
            Glyph::Power => "power",
            Glyph::Restart => "restart",
            Glyph::LogOut => "logout",
            Glyph::NightShift => "nightshift",
            Glyph::Airplane => "airplane",
            Glyph::Record => "record",
            Glyph::Gear => "gear",
            Glyph::Lock => "lock",
            Glyph::Headphones => "headphones",
            Glyph::Gamepad => "gamepad",
            Glyph::Device => "monitor",
            _ => return None,
        })
    }

    pub fn draw(self, c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
        use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};
        if let Some(name) = self.mac() {
            lumen_shell::glyphs::draw(c, name, x, y, 18.0, col);
            return;
        }
        let dim = [col[0], col[1], col[2], col[3] * 0.3];
        match self {
            Glyph::Wifi | Glyph::WifiLevel(_) => {
                let level = match self {
                    Glyph::WifiLevel(s) => (s as f32 / 34.0).ceil().clamp(1.0, 3.0) as usize,
                    _ => 3,
                };
                let (a0, a1) = (-PI * 0.75, -PI * 0.25);
                for (i, r) in [3.0f32, 6.5, 10.0].iter().enumerate() {
                    c.arc(x, y + 5.0, *r, a0, a1, 2.0, if i < level { col } else { dim });
                }
                c.circle(x, y + 5.0, 1.4, col);
            }
            Glyph::Wired => {
                c.rounded_rect(x - 5.0, y - 7.0, 10.0, 8.0, 1.5, col);
                c.rounded_rect(x - 1.0, y + 1.0, 2.0, 6.0, 1.0, col);
                c.rounded_rect(x - 7.0, y + 6.0, 14.0, 2.0, 1.0, col);
            }
            Glyph::Bt => c.polyline(&[(x - 4.5, y - 4.0), (x + 4.5, y + 4.5), (x, y + 9.0), (x, y - 9.0), (x + 4.5, y - 4.5), (x - 4.5, y + 4.0)], 1.8, col),
            Glyph::AirDrop => {
                for r in [9.5f32, 5.5] {
                    c.arc(x, y, r, PI * 0.72, PI * 2.28, 1.8, col);
                }
                c.circle(x, y, 1.9, col);
            }
            Glyph::Moon => {
                // A crescent: the outer circle's arc from one crossing to the other, back along
                // the inner (cut) circle; no background colour assumed.
                let (r1, (ox, oy), r2) = (8.0f32, (4.5f32, -3.5f32), 7.0f32);
                let d = (ox * ox + oy * oy).sqrt();
                let a = (d * d + r1 * r1 - r2 * r2) / (2.0 * d);
                let base = oy.atan2(ox);
                let span = (a / r1).clamp(-1.0, 1.0).acos();
                let mut pts = Vec::new();
                for i in 0..=24 {
                    let t = base + span + (TAU - 2.0 * span) * i as f32 / 24.0;
                    pts.push((x + r1 * t.cos(), y + r1 * t.sin()));
                }
                let (p1x, p1y) = (r1 * (base - span).cos() - ox, r1 * (base - span).sin() - oy);
                let (p2x, p2y) = (r1 * (base + span).cos() - ox, r1 * (base + span).sin() - oy);
                let (b1, b2) = (p1y.atan2(p1x), p2y.atan2(p2x));
                let mut sweep = b2 - b1;
                while sweep > 0.0 {
                    sweep -= TAU;
                }
                for i in 0..=16 {
                    let t = b1 + sweep * i as f32 / 16.0;
                    pts.push((x + ox + r2 * t.cos(), y + oy + r2 * t.sin()));
                }
                c.polygon(&pts, col);
            }
            Glyph::Dark => {
                c.ring(x, y, 8.0, 1.8, col);
                let pts: Vec<(f32, f32)> = (0..=16).map(|i| FRAC_PI_2 + PI * i as f32 / 16.0).map(|a| (x + 8.0 * a.cos(), y + 8.0 * a.sin())).collect();
                c.polygon(&pts, col);
            }
            Glyph::Bolt => c.polygon(&[(x + 2.0, y - 9.0), (x - 5.5, y + 1.5), (x - 0.5, y + 1.5), (x - 2.0, y + 9.0), (x + 5.5, y - 1.5), (x + 0.5, y - 1.5)], col),
            Glyph::Sun => {
                c.circle(x, y, 4.0, col);
                for k in 0..8 {
                    let a = k as f32 * FRAC_PI_4;
                    c.circle(x + a.cos() * 7.0, y + a.sin() * 7.0, 1.2, col);
                }
            }
            Glyph::NightShift => {
                // a sun half under the horizon
                c.arc(x, y + 3.0, 5.0, PI, TAU, 2.0, col);
                for k in 0..5 {
                    let a = PI + PI * k as f32 / 4.0;
                    c.circle(x + a.cos() * 8.5, y + 3.0 + a.sin() * 8.5, 1.1, col);
                }
                c.rounded_rect(x - 9.0, y + 4.0, 18.0, 1.8, 0.9, col);
            }
            Glyph::Speaker => {
                c.polygon(&[(x - 7.0, y - 2.5), (x - 4.0, y - 2.5), (x, y - 6.0), (x, y + 6.0), (x - 4.0, y + 2.5), (x - 7.0, y + 2.5)], col);
                c.arc(x + 1.0, y, 4.0, -PI * 0.3, PI * 0.3, 1.4, col);
            }
            Glyph::Mic => {
                c.rounded_rect(x - 3.0, y - 8.0, 6.0, 11.0, 3.0, col);
                c.arc(x, y + 0.5, 5.5, 0.0, PI, 1.4, col);
                c.rounded_rect(x - 0.7, y + 6.0, 1.4, 3.0, 0.7, col);
            }
            Glyph::Timer => {
                c.ring(x, y + 1.0, 7.5, 1.8, col);
                c.polyline(&[(x, y + 1.0), (x, y - 3.5)], 1.8, col);
                c.polyline(&[(x, y + 1.0), (x + 3.0, y + 3.0)], 1.8, col);
                c.rounded_rect(x - 2.5, y - 9.5, 5.0, 2.0, 1.0, col);
            }
            Glyph::Power => {
                c.arc(x, y + 1.0, 7.0, -PI * 0.35, PI * 1.35, 1.9, col);
                c.rounded_rect(x - 0.95, y - 8.0, 1.9, 8.0, 0.95, col);
            }
            Glyph::Restart => {
                c.arc(x, y, 7.0, -PI * 0.2, PI * 1.5, 1.9, col);
                c.polygon(&[(x + 3.5, y - 9.0), (x + 7.5, y - 5.0), (x + 2.0, y - 3.5)], col);
            }
            Glyph::LogOut => {
                c.polyline(&[(x + 1.0, y - 8.0), (x - 7.0, y - 8.0), (x - 7.0, y + 8.0), (x + 1.0, y + 8.0)], 1.8, col);
                c.polyline(&[(x - 2.0, y), (x + 8.0, y)], 1.8, col);
                c.polyline(&[(x + 4.5, y - 3.5), (x + 8.0, y), (x + 4.5, y + 3.5)], 1.8, col);
            }
            Glyph::Airplane => {
                c.polygon(&[(x, y - 9.0), (x + 1.6, y - 6.0), (x + 1.6, y - 2.0), (x + 9.0, y + 2.5), (x + 9.0, y + 4.0), (x + 1.6, y + 1.5), (x + 1.4, y + 6.0), (x + 3.8, y + 8.0), (x + 3.8, y + 9.0), (x, y + 8.0), (x - 3.8, y + 9.0), (x - 3.8, y + 8.0), (x - 1.4, y + 6.0), (x - 1.6, y + 1.5), (x - 9.0, y + 4.0), (x - 9.0, y + 2.5), (x - 1.6, y - 2.0), (x - 1.6, y - 6.0)], col);
            }
            Glyph::Record => {
                c.ring(x, y, 8.5, 1.8, col);
                c.circle(x, y, 4.5, col);
            }
            Glyph::Screenshot => {
                for (dx, dy) in [(-1.0f32, -1.0f32), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
                    let (cx, cy) = (x + dx * 8.0, y + dy * 6.5);
                    c.polyline(&[(cx, cy - dy * 4.0), (cx, cy), (cx - dx * 4.0, cy)], 1.8, col);
                }
            }
            Glyph::Gear => {
                c.ring(x, y, 4.5, 2.2, col);
                for k in 0..8 {
                    let a = k as f32 * FRAC_PI_4;
                    c.circle(x + a.cos() * 7.5, y + a.sin() * 7.5, 1.7, col);
                }
            }
            Glyph::Lock => {
                c.rounded_rect(x - 6.0, y - 1.0, 12.0, 9.5, 2.0, col);
                c.arc(x, y - 1.0, 4.0, PI, TAU, 1.8, col);
                c.rounded_rect(x - 4.0 - 0.9, y - 5.0, 1.8, 4.0, 0.9, col);
                c.rounded_rect(x + 4.0 - 0.9, y - 5.0, 1.8, 4.0, 0.9, col);
            }
            Glyph::Battery(p) => {
                c.ring_rect(x - 10.0, y - 5.5, 18.0, 11.0, 3.0, col);
                c.rounded_rect(x + 8.5, y - 2.0, 1.8, 4.0, 0.9, col);
                c.rounded_rect(x - 8.0, y - 3.5, 14.0 * p.min(100) as f32 / 100.0, 7.0, 1.5, col);
            }
            Glyph::Headphones => {
                c.arc(x, y + 1.0, 7.5, PI, TAU, 1.9, col);
                c.rounded_rect(x - 9.0, y, 4.5, 8.0, 2.0, col);
                c.rounded_rect(x + 4.5, y, 4.5, 8.0, 2.0, col);
            }
            Glyph::Mouse => {
                c.ring_rect(x - 5.5, y - 8.5, 11.0, 17.0, 5.5, col);
                c.rounded_rect(x - 0.8, y - 7.0, 1.6, 4.0, 0.8, col);
            }
            Glyph::Keyboard => {
                c.ring_rect(x - 9.5, y - 6.0, 19.0, 12.0, 2.5, col);
                for r in 0..2 {
                    for k in 0..5 {
                        c.rounded_rect(x - 7.0 + k as f32 * 3.0, y - 3.5 + r as f32 * 3.0, 1.8, 1.8, 0.5, col);
                    }
                }
                c.rounded_rect(x - 4.0, y + 2.8, 8.0, 1.6, 0.8, col);
            }
            Glyph::Gamepad => {
                c.rounded_rect(x - 9.5, y - 5.0, 19.0, 10.0, 5.0, col);
                let bg = [0.2, 0.2, 0.22, col[3]];
                c.rounded_rect(x - 6.5, y - 0.75, 5.0, 1.5, 0.7, bg);
                c.rounded_rect(x - 4.75, y - 2.5, 1.5, 5.0, 0.7, bg);
                c.circle(x + 4.0, y - 1.0, 1.2, bg);
                c.circle(x + 6.5, y + 1.2, 1.2, bg);
            }
            Glyph::Phone => {
                c.ring_rect(x - 5.0, y - 9.0, 10.0, 18.0, 2.5, col);
                c.rounded_rect(x - 2.0, y + 5.5, 4.0, 1.4, 0.7, col);
            }
            Glyph::Device => {
                c.ring_rect(x - 7.0, y - 7.0, 14.0, 14.0, 3.0, col);
                c.circle(x, y, 2.5, col);
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Part {
    Wifi,
    Bluetooth,
    AirDrop,
    Focus,
    Energy,
    Timers,
    // the row of round buttons
    Dark,
    Night,
    Airplane,
    Record,
    Shot,
    Brightness,
    Sound,
    SoundIcon,
    /// Now Playing (shown while a music player has a track).
    Media,
    // the bottom row
    BatteryInfo,
    Settings,
    Lock,
    PowerMenu,
}

/// Now Playing is in the layout (a player has a track).
static MEDIA: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// The transport row: three 32 px cells, 2 apart.
const MEDIA_ROW: f32 = 100.0;

/// Now Playing kept fresh on a thread of its own (D-Bus calls never block a frame); commands
/// to the player go the same way.
struct Media {
    now: std::sync::Arc<std::sync::Mutex<Option<lumen_shell::mpris::NowPlaying>>>,
    cmds: std::sync::mpsc::Sender<(String, &'static str)>,
}

fn start_media() -> Media {
    use std::sync::{mpsc, Arc, Mutex};
    let now = Arc::new(Mutex::new(None));
    let (cmds, rx) = mpsc::channel::<(String, &'static str)>();
    let shared = now.clone();
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        loop {
            *shared.lock().unwrap() = lumen_shell::mpris::current(&conn);
            match rx.recv_timeout(std::time::Duration::from_millis(800)) {
                Ok((bus, m)) => {
                    lumen_shell::mpris::command(&conn, &bus, m);
                    std::thread::sleep(std::time::Duration::from_millis(150));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
        }
    });
    // a moment for the first read, so the panel opens at its size
    for _ in 0..15 {
        if now.lock().unwrap().is_some() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    Media { now, cmds }
}



struct Control {
    /// The panel's open and close (MacShell's: a 520 ms OutBack spring in, 150 ms OutCubic out).
    anim: OpenAnim,
    /// Open windows (app id, title), to tell background apps from ones with a window.
    windows: Vec<(String, String)>,
    font: Font,
    bold: Font,
    st: Status,
    hover: Option<Part>,
    /// Where the pointer is (surface px), for the glass light.
    pointer: Option<(f32, f32)>,
    /// The part whose press was let go last, and when (its rim shimmer runs from then).
    released: Option<(Part, std::time::Instant)>,
    /// How far a slider drag runs past the track's end (px, signed), for the rubber band.
    over: f32,
    /// The part the left button went down on.
    pressed: Option<Part>,
    /// A slider's value while it is dragged (wins over the polled status).
    drag: Option<f32>,
    worker: Worker,
    /// Seq of the last job the newest status already reflects.
    status_seq: u64,
    /// Released slider values (part, value, job seq) shown until a status catches up.
    hold: Vec<(Part, f32, u64)>,
    /// Until when to keep redrawing for a status the worker is about to send.
    expect_until: std::time::Instant,
    springs: Springs,
    media: Media,
    /// The cover shown, by its file.
    art: Option<(String, Option<resvg::tiny_skia::Pixmap>)>,
    /// Each part's pixels from the frame it was last drawn, with the key of what it showed.
    tiles: std::collections::HashMap<Part, (u64, i32, i32, resvg::tiny_skia::Pixmap)>,
    /// Rects redrawn this frame (None: all of it), for the compositor.
    damage: Option<Vec<(f32, f32, f32, f32)>>,
    /// The layout the tiles were drawn for.
    tiles_layout: Vec<(Part, f32, f32, f32, f32)>,
    /// The last frame had a detail panel.
    was_detail: bool,
    /// All tile keys of this frame together (the grid under a detail panel).
    grid_hash: u64,
    /// The detail panel's settled background, and its rows' pixels (as `tiles`).
    detail_bg: Option<(u64, resvg::tiny_skia::Pixmap)>,
    row_tiles: std::collections::HashMap<usize, (u64, i32, i32, resvg::tiny_skia::Pixmap)>,
    /// The detail's header and rows at full size on nothing, for the morph.
    detail_content: Option<(u64, resvg::tiny_skia::Pixmap)>,
    /// Drawing that content now (no background, no row cache).
    content_pass: bool,
    /// Lists for the detail panels, read on a thread.
    reader: data::Reader,
    lists_seen: u64,
    /// The open detail panel, if any.
    detail: Option<Detail>,
    /// The chip under the pointer in a timers row.
    chip_hover: Option<usize>,
}

fn part_id(p: Part) -> u64 {
    p as u64 * 10
}

/// Layout in logical px: (part, x, y, w, h). MacShell's grid: 4 columns, controls placed in
/// order at the first free spot (its default order, Lumen's own controls after it), the two
/// sliders 10 px apart, then a row of glass pills.
fn layout() -> Vec<(Part, f32, f32, f32, f32)> {
    // (part, columns, rows)
    let order: [(Part, usize, usize); 15] = [
        (Part::Wifi, 2, 1),
        (Part::Media, 2, 2),
        (Part::Bluetooth, 2, 1),
        (Part::Airplane, 1, 1),
        (Part::Focus, 2, 1),
        (Part::Record, 2, 1),
        (Part::Night, 1, 1),
        (Part::Dark, 1, 1),
        (Part::Shot, 1, 1),
        (Part::AirDrop, 2, 1),
        (Part::Energy, 2, 1),
        (Part::Timers, 2, 1),
        (Part::BatteryInfo, 2, 1),
        (Part::Brightness, 4, 1),
        (Part::Sound, 4, 1),
    ];
    let mut occ = vec![[false; 4]; 16];
    let mut placed = Vec::new();
    for (part, w, h) in order {
        'find: for r in 0..16 {
            for c in 0..=(4 - w) {
                if (r..r + h).all(|rr| (c..c + w).all(|cc| !occ[rr][cc])) {
                    for row in occ.iter_mut().skip(r).take(h) {
                        for cell in row.iter_mut().skip(c).take(w) {
                            *cell = true;
                        }
                    }
                    placed.push((part, c, r, w, h));
                    break 'find;
                }
            }
        }
    }
    let rows = placed.iter().map(|p| p.2 + p.4).max().unwrap_or(0);
    let slider_row = |r: usize| placed.iter().any(|p| matches!(p.0, Part::Brightness | Part::Sound) && p.2 == r);
    let mut ys = vec![0.0f32; rows + 1];
    for r in 1..=rows {
        ys[r] = ys[r - 1] + CELL_H + if slider_row(r) || slider_row(r - 1) { SLIDER_GAP } else { GAP };
    }
    let mut v: Vec<(Part, f32, f32, f32, f32)> = placed
        .iter()
        .map(|&(part, c, r, w, h)| {
            let x = c as f32 * (COL_W + GAP);
            let wpx = w as f32 * COL_W + (w as f32 - 1.0) * GAP;
            let hpx = ys[r + h - 1] + CELL_H - ys[r];
            (part, x, ys[r], wpx, hpx)
        })
        .collect();
    // The pills, centred.
    let y = ys[rows - 1] + CELL_H + 10.0;
    let widths: Vec<(Part, f32)> = [Part::Settings, Part::Lock, Part::PowerMenu].iter().map(|p| (*p, pill_width(*p))).collect();
    let total: f32 = widths.iter().map(|w| w.1).sum::<f32>() + 8.0 * (widths.len() as f32 - 1.0);
    let mut x = (W - total) / 2.0;
    for (p, w) in widths {
        v.push((p, x, y, w, PILL_H));
        x += w + 8.0;
    }
    v
}

fn pill_label(p: Part) -> &'static str {
    match p {
        Part::Settings => "Settings…",
        Part::Lock => "Lock Screen",
        _ => "Power…",
    }
}

/// A pill's width: its label (12 px Open Runde Semibold) plus 16 px each side.
fn pill_width(p: Part) -> f32 {
    PILL_FONT.with(|f| f.as_ref().map(|f| f.width(pill_label(p), 12.0)).unwrap_or(60.0)) + 32.0
}

thread_local! {
    static PILL_FONT: Option<Font> = cc_font();
}

/// MacShell's Control Center face: Open Runde Semibold for all of its text.
fn cc_font() -> Option<Font> {
    Font::load("Open Runde:semibold").or_else(|| Font::load("Geist:bold"))
}

/// MacShell's Control Center open and close: `openT` runs 0 -> 1 in 520 ms (OutBack, overshoot
/// 1.5) and back in 150 ms (OutCubic). The panel scales 0.94 -> 1 about its top-right corner,
/// fades in at 2.2x the pace, and starts out of focus.
#[derive(Default)]
struct OpenAnim {
    opened: Option<std::time::Instant>,
    /// When closing began, and openT then.
    closing: Option<(std::time::Instant, f32)>,
}

impl OpenAnim {
    fn slow() -> f32 {
        std::env::var("LUMEN_ANIM_SLOW").ok().and_then(|v| v.parse().ok()).unwrap_or(1.0)
    }

    /// Starts the clock at the first frame drawn.
    fn start(&mut self) {
        if self.opened.is_none() {
            self.opened = Some(std::time::Instant::now());
        }
    }

    fn close(&mut self) {
        if self.closing.is_none() {
            self.closing = Some((std::time::Instant::now(), self.open_t()));
        }
    }

    fn open_t(&self) -> f32 {
        if let Some((at, from)) = self.closing {
            let t = (at.elapsed().as_secs_f32() / (0.15 * Self::slow())).clamp(0.0, 1.0);
            return from * (1.0 - t).powi(3);
        }
        let Some(at) = self.opened else { return 0.0 };
        let t = (at.elapsed().as_secs_f32() / (0.52 * Self::slow())).clamp(0.0, 1.0);
        // Qt's OutBack with overshoot s.
        let (s, u) = (1.5f32, t - 1.0);
        u * u * ((s + 1.0) * u + s) + 1.0
    }

    /// (scale, opacity, blur radius in logical px) now.
    fn now(&self) -> (f32, f32, f32) {
        let o = self.open_t();
        let k = 0.94 + 0.06 * o.min(1.0);
        let alpha = (o * 2.2).clamp(0.0, 1.0);
        // MultiEffect blur 0.85 of blurMax 40.
        let blur = (1.0 - o.min(1.0)).max(0.0).powf(1.4) * 0.85 * 40.0 * 0.5;
        (k, alpha, blur)
    }

    fn running(&self) -> bool {
        match (self.opened, self.closing) {
            (_, Some((at, _))) => at.elapsed().as_secs_f32() < 0.15 * Self::slow(),
            (Some(at), None) => at.elapsed().as_secs_f32() < 0.52 * Self::slow(),
            (None, None) => true,
        }
    }

    /// A glass rect moved with the panel: scaled about the top-right corner (W, 0).
    fn rect(&self, r: GlassRect) -> GlassRect {
        let (k, alpha, _) = self.now();
        if k >= 0.9999 && alpha >= 0.999 {
            return r;
        }
        let x0 = W - (W - r.x as f32) * k;
        GlassRect {
            x: x0.round() as i32,
            y: (r.y as f32 * k).round() as i32,
            w: (r.w as f32 * k).round() as i32,
            h: (r.h as f32 * k).round() as i32,
            radius: (r.radius as f32 * k).round() as u32,
            material: r.material,
            alpha: r.alpha * alpha,
        }
    }
}

/// The drawn panel scaled by `k` about its top-right corner, at `alpha`, blurred by about
/// `blur` logical px (drawn small and scaled back up: cheap, and soft enough for a few frames).
fn animate_canvas(c: &mut Canvas, k: f32, alpha: f32, blur: f32) {
    use resvg::tiny_skia::{FilterQuality, Pixmap, PixmapPaint, Transform};
    let (pw, ph) = (c.pixmap.width(), c.pixmap.height());
    let src = c.pixmap.clone();
    let d = (1.0 + blur * c.scale / 3.0).max(1.0);
    let small = if d > 1.05 {
        let (sw, sh) = (((pw as f32 / d).ceil() as u32).max(1), ((ph as f32 / d).ceil() as u32).max(1));
        Pixmap::new(sw, sh).map(|mut p| {
            let paint = PixmapPaint { quality: FilterQuality::Bilinear, ..Default::default() };
            p.draw_pixmap(0, 0, src.as_ref(), &paint, Transform::from_scale(1.0 / d, 1.0 / d), None);
            (p, d)
        })
    } else {
        None
    };
    c.pixmap.fill(resvg::tiny_skia::Color::TRANSPARENT);
    let paint = PixmapPaint { opacity: alpha, quality: FilterQuality::Bilinear, ..Default::default() };
    // About (pw, 0): x' = pw - (pw - x) * k.
    let about = Transform::from_row(k, 0.0, 0.0, k, pw as f32 * (1.0 - k), 0.0);
    match &small {
        Some((p, d)) => c.pixmap.draw_pixmap(0, 0, p.as_ref(), &paint, about.pre_scale(*d, *d), None),
        None => c.pixmap.draw_pixmap(0, 0, src.as_ref(), &paint, about, None),
    }
}

/// The slider knob (x, y, w, h, radius): MacShell's 21 x 14 rounded square, 27 x 17 held,
/// popping in from half size with the hover spring.
/// The knob stretched between its two edge positions `vl` and `vr` (each a value 0..1).
fn knob_span(tx: f32, tw: f32, cy: f32, vl: f32, vr: f32, k: f32, held: f32) -> (f32, f32, f32, f32, f32) {
    let (ax, ay, aw, ah, rad) = knob_rect(tx, tw, cy, vl.min(vr), k, held);
    let (bx, _, bw, _, _) = knob_rect(tx, tw, cy, vl.max(vr), k, held);
    (ax, ay, (bx + bw - ax).max(aw), ah, rad)
}

fn knob_rect(tx: f32, tw: f32, cy: f32, v: f32, k: f32, held: f32) -> (f32, f32, f32, f32, f32) {
    let sc = 0.5 + 0.5 * k.min(1.2);
    let (kw, kh) = ((21.0 + 6.0 * held) * sc, (14.0 + 3.0 * held) * sc);
    let rad = (kh / 2.0).min((8.0 + 3.0 * held) * sc);
    (tx + tw * v - kw / 2.0, cy - kh / 2.0, kw, kh, rad)
}

/// One of Lumen's glyphs (about 18 px across) at `k` times its size.
fn glyph_at(c: &mut Canvas, g: Glyph, cx: f32, cy: f32, k: f32, col: [f32; 4]) {
    if (k - 1.0).abs() < 0.01 {
        g.draw(c, cx, cy, col);
        return;
    }
    let half = 14.0;
    let s = c.scale * k;
    let px = (2.0 * half * s).ceil() as u32;
    let Some(pm) = resvg::tiny_skia::Pixmap::new(px.max(1), px.max(1)) else { return };
    let mut tmp = Canvas { pixmap: pm, scale: s };
    g.draw(&mut tmp, half, half, col);
    let x0 = ((cx - half * k) * c.scale).round() as i32;
    let y0 = ((cy - half * k) * c.scale).round() as i32;
    c.blit(&tmp.pixmap, x0, y0, 1.0);
}

/// Baseline for text of `size` whose line box starts at `top` (Qt's Text y).
fn base(font: &Font, top: f32, size: f32) -> f32 {
    top + font.ascent(size)
}

fn height() -> f32 {
    layout().iter().map(|p| p.2 + p.4).fold(0.0, f32::max) + PAD
}

/// Slider tiles (MacShell's CCSlider at x 12, y 28, 28 tall): the track runs from TRACK_X to the
/// tile's width minus `track_r`; the slider row starts at TRACK_Y.
const TRACK_X: f32 = 40.0;
const TRACK_Y: f32 = 28.0;
/// The track's centre line.
const TRACK_CY: f32 = 42.0;
/// Sound keeps a mute button (28 px) at its right end.
/// A span (x, w) pulled `d` px past its right end (d > 0) or its left end (d < 0).
fn stretch(x: f32, w: f32, d: f32) -> (f32, f32) {
    if d >= 0.0 {
        (x, w + d)
    } else {
        (x + d, w - d)
    }
}

fn track_r(part: Part) -> f32 {
    if part == Part::Sound {
        12.0 + 36.0 + 26.0
    } else {
        12.0 + 26.0
    }
}

/// Tiles that open a detail (everywhere but their round icon).
fn tile_module(p: Part) -> Option<Module> {
    Some(match p {
        Part::Wifi => Module::Wifi,
        Part::Bluetooth => Module::Bluetooth,
        Part::Energy => Module::Energy,
        Part::Timers => Module::Timers,
        Part::Brightness => Module::Display,
        Part::Sound => Module::Sound,
        Part::BatteryInfo => Module::Energy,
        Part::PowerMenu => Module::Power,
        _ => return None,
    })
}

impl Control {
    /// Part `p`'s release shimmer progress (0.55 s, easing out), 0 when none runs.
    fn shimmer_of(&self, p: Part) -> f32 {
        match self.released {
            Some((rp, at)) if rp == p && !lumen_motion_reduced() => {
                let u = at.elapsed().as_secs_f32() / 0.55;
                if u < 1.0 { 1.0 - (1.0 - u) * (1.0 - u) } else { 0.0 }
            }
            _ => 0.0,
        }
    }

    fn glass_rects(&self, _shell: &ShellModel, _w: u32, h: u32) -> Vec<(GlassRect, Live)> {
        let m = if self.detail.is_some() { self.springs.peek(S_MORPH).clamp(0.0, 1.2) } else { 0.0 };
        let grid_a = (1.0 - m * 1.4).clamp(0.0, 1.0);
        let mut v = Vec::new();
        if grid_a > 0.0 {
            for (part, x, y, w, ph) in layout() {
                if part == Part::SoundIcon {
                    continue;
                }
                let held_raw = self.springs.peek(part_id(part) + 2);
                let held = held_raw.clamp(0.0, 1.0);
                let sliders = matches!(part, Part::Brightness | Part::Sound);
                // Pressed glass swells (Tahoe), overshooting a little as it springs back.
                let k = if sliders || part == Part::Media { 0.0 } else { -0.035 * held_raw.max(-0.5) };
                let light = (self.springs.peek(part_id(part) + 4), self.springs.peek(part_id(part) + 5));
                let hv = self.springs.peek(part_id(part) + 1).clamp(0.0, 1.0);
                let shimmer = self.shimmer_of(part);
                let live = |rx: i32, ry: i32| Live { interact: Some([hv, held, light.0 - rx as f32, light.1 - ry as f32]), shimmer, group: 0 };
                let (dx, dy) = (w * k / 2.0, ph * k / 2.0);
                let (r, mat) = match part {
                    Part::Brightness | Part::Sound => (SLIDER_R, Material::Clear),
                    Part::Settings | Part::Lock | Part::PowerMenu => (PILL_H / 2.0, Material::Button),
                    _ => (TILE_R, Material::Clear),
                };
                // A rubber-banded slider's glass stretches with it (60 % of the track's pull).
                let (sx, sw_) = if sliders { stretch(x + dx, w - 2.0 * dx, 0.6 * self.springs.peek(part_id(part) + 6)) } else { (x + dx, w - 2.0 * dx) };
                let (rx, ry) = (sx.round() as i32, (y + dy).round() as i32);
                v.push((
                    GlassRect {
                        x: rx,
                        y: ry,
                        w: sw_.round() as i32,
                        h: (ph - 2.0 * dy).round() as i32,
                        radius: r.min((ph - 2.0 * dy) / 2.0).round() as u32,
                        material: mat,
                        alpha: grid_a,
                    },
                    if sliders {
                        let l = live(rx, ry);
                        Live { interact: l.interact.map(|[h, _, lx, ly]| [h * 0.6, 0.0, lx, ly]), shimmer: 0.0, group: 0 }
                    } else {
                        live(rx, ry)
                    },
                ));
                if sliders && held > 0.02 {
                    let v_now = self.slider_value(part);
                    let tw = (w - 24.0 - if part == Part::Sound { 36.0 } else { 0.0 } - 28.0 - 26.0).max(1.0);
                    let (ktx, ktw) = stretch(x + TRACK_X, tw, self.springs.peek(part_id(part) + 6));
                    let _ = v_now;
                    let (vl, vr) = (self.springs.peek(part_id(part) + 7), self.springs.peek(part_id(part) + 8));
                    let (kx, ky, kw, kh, rad) = knob_span(ktx, ktw, y + TRACK_CY, vl, vr, 1.0, held);
                    // The held knob is a lens, lit from its middle.
                    v.push((
                        GlassRect {
                            x: kx.round() as i32,
                            y: ky.round() as i32,
                            w: kw.round() as i32,
                            h: kh.round() as i32,
                            radius: rad.round() as u32,
                            material: Material::Button,
                            alpha: grid_a * (held * 1.6).min(1.0),
                        },
                        Live { interact: Some([held, held, kw / 2.0, kh / 2.0]), ..Live::default() },
                    ));
                }
            }
        }
        if let Some(d) = &self.detail {
            let (fx, fy, fw, fh) = d.from;
            let (tx, ty, tw, th) = detail::full_rect(h as f32);
            let lerp = |a: f32, b: f32| a + (b - a) * m;
            v.push((GlassRect {
                x: lerp(fx, tx).round() as i32,
                y: lerp(fy, ty).round() as i32,
                w: lerp(fw, tw).round() as i32,
                h: lerp(fh, th).round() as i32,
                radius: (TILE_R + (PAGE_R - TILE_R) * m.min(1.0)).round() as u32,
                material: Material::Panel,
                alpha: (m * 3.0).clamp(0.0, 1.0),
            }, Live::default()));
        }
        v
    }

    fn draw_grid(&mut self, c: &mut Canvas, shell: &ShellModel, _w: u32, h: u32) {
        self.windows = shell.toplevels.iter().map(|t| (t.app_id.to_lowercase(), t.title.to_lowercase())).collect();
        // Tests: LUMEN_CC_MORPH_LOOP opens and closes the Wi-Fi panel over and over.
        if std::env::var_os("LUMEN_CC_MORPH_LOOP").is_some() && !self.springs.moving() {
            match &self.detail {
                Some(d) if !d.closing => self.close_detail(),
                None => {
                    if let Some(&(_, x, y, w, h)) = layout().iter().find(|l| l.0 == Part::Wifi) {
                        self.open_detail(Module::Wifi, (x, y, w, h));
                    }
                }
                _ => {}
            }
        }
        // Tests: LUMEN_CC_WIGGLE drags the brightness slider back and forth (frame-rate tests).
        if std::env::var_os("LUMEN_CC_WIGGLE").is_some() {
            let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_secs_f32() % 1000.0;
            self.pressed = Some(Part::Brightness);
            self.drag = Some(0.5 + 0.4 * (t * 3.0).sin());
        }
        if self.drag.is_none() {
            self.poll_status();
        }
        self.springs.frame();
        let st = self.st.clone();
        let st = &st;
        let now = self.media.now.lock().unwrap().clone();
        MEDIA.store(now.is_some(), std::sync::atomic::Ordering::Relaxed);
        let in_detail = self.detail.is_some();
        let prof = std::env::var_os("LUMEN_DRAW_PROFILE").is_some();
        let mut marks: Vec<(String, std::time::Instant)> = vec![("start".into(), std::time::Instant::now())];
        // Everything outside the parts' own springs that they show: a part whose key is the same
        // as when it was last drawn is copied from then instead of drawn again.
        let sig = {
            // (battery_text locks the lists itself: read it first.)
            let battery = self.battery_text().1;
            let lists = self.reader.lists.lock().unwrap();
            let np = now.as_ref().map(|n| (n.title.clone(), n.artist.clone(), n.playing, n.art.clone(), n.can_next, n.can_prev, n.can_pause));
            format!(
                "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{}|{}|{:?}|{:?}|{}",
                st,
                np,
                self.art.as_ref().map(|a| (&a.0, a.1.is_some())),
                lumen_shell::localsend::visibility(),
                lumen_shell::localsend::setting("focus"),
                ["media", "sleep", "off"].map(detail::timer_left),
                battery,
                Self::night_on(),
                lists.airplane,
                lists.kbd,
                c.scale,
            )
        };
        let lay = layout();
        let relaid = lay != self.tiles_layout;
        if relaid {
            self.tiles.clear();
            self.tiles_layout = lay.clone();
        }
        let mut damage = Vec::new();
        let mut grid_hash = 0u64;
        // Under a detail panel the grid steps back: faded as its tiles are copied in.
        let grid_fade = if self.detail.is_some() { (1.0 - 1.4 * self.springs.peek(S_MORPH)).clamp(0.0, 1.0) } else { 1.0 };
        let q = |v: f32| (v * 1024.0).round() as i32;
        for (part, x, y, w, ph) in lay {
            if prof {
                marks.push((format!("{part:?}"), std::time::Instant::now()));
            }
            let hover = self.springs.get_with(part_id(part) + 1, (self.hover == Some(part) && !in_detail) as u8 as f32, presets::HOVER);
            let is_held = self.pressed == Some(part);
            let held = self.springs.get_with(part_id(part) + 2, is_held as u8 as f32, if is_held { presets::PRESS } else { presets::RELEASE });
            // The light: follows the pointer over the tile, stays where it was as it fades.
            if let (Some((px_, py_)), true) = (self.pointer, self.hover == Some(part) || is_held) {
                self.springs.get_with(part_id(part) + 4, px_, presets::POINTER);
                self.springs.get_with(part_id(part) + 5, py_, presets::POINTER);
            } else if !self.springs.has(part_id(part) + 4) {
                self.springs.snap(part_id(part) + 4, x + w / 2.0);
                self.springs.snap(part_id(part) + 5, y + ph / 2.0);
            }
            // A slider dragged past its end stretches after the pointer, ever more stiffly, and
            // snaps back with a bounce when let go (spring 6, px).
            if matches!(part, Part::Brightness | Part::Sound) {
                let pull = if is_held && self.drag.is_some() { 12.0 * (self.over / 48.0).tanh() } else { 0.0 };
                self.springs.get_with(part_id(part) + 6, pull, if pull != 0.0 { presets::PRESS } else { presets::RELEASE });
            }
            // The knob's edges follow the value on their own springs (7 left, 8 right): the one
            // ahead leads (LENS_LEAD), the one behind trails (LENS_TRAIL), so a quick drag
            // stretches the knob in its direction, as MacShell's GlassSwitch lens.
            if matches!(part, Part::Brightness | Part::Sound) {
                let v = self.slider_value(part).clamp(0.0, 1.0);
                let up = v >= self.springs.peek(part_id(part) + 7) || !self.springs.has(part_id(part) + 7);
                let (lead, trail) = (presets::LENS_LEAD, presets::LENS_TRAIL);
                self.springs.get_with(part_id(part) + 7, v, if up { trail } else { lead });
                self.springs.get_with(part_id(part) + 8, v, if up { lead } else { trail });
            }
            // The transport buttons press on their own (MacShell's PlayerBtn): springs 6..8.
            if part == Part::Media {
                let row_x = x + (w - MEDIA_ROW) / 2.0;
                let down = match (is_held, self.pointer) {
                    (true, Some((px_, py_))) if py_ >= y + ph - 38.0 && px_ >= row_x && px_ < row_x + MEDIA_ROW => Some((((px_ - row_x) / 34.0) as usize).min(2)),
                    _ => None,
                };
                for i in 0..3u64 {
                    let on = down == Some(i as usize);
                    self.springs.get_with(part_id(part) + 6 + i, on as u8 as f32, if on { presets::PRESS } else { presets::RELEASE });
                }
            }
            let key = {
                use std::hash::{Hash, Hasher};
                let mut hs = std::collections::hash_map::DefaultHasher::new();
                sig.hash(&mut hs);
                part.hash(&mut hs);
                (q(hover), q(held), q(self.springs.peek(part_id(part) + 3))).hash(&mut hs);
                (self.hover == Some(part), self.pressed == Some(part)).hash(&mut hs);
                toggle_loop().hash(&mut hs);
                if matches!(part, Part::Brightness | Part::Sound | Part::SoundIcon) {
                    (self.drag.map(q), self.hold.iter().map(|h| (h.0 as u8, q(h.1), h.2)).collect::<Vec<_>>(), self.status_seq).hash(&mut hs);
                }
                // Springs a part keeps for itself (slider beads, lenses).
                for k in 4..10 {
                    q(self.springs.peek(part_id(part) + k)).hash(&mut hs);
                }
                hs.finish()
            };
            grid_hash = grid_hash.rotate_left(5) ^ key;
            let s = c.scale;
            let m = 3.0;
            let (rx, ry, rw, rh) = (((x - m) * s).floor() as i32, ((y - m) * s).floor() as i32, ((w + 2.0 * m) * s).ceil() as i32, ((ph + 2.0 * m) * s).ceil() as i32);
            if let Some((k, tx, ty, pm)) = self.tiles.get(&part) {
                if *k == key {
                    if grid_fade < 1.0 {
                        c.put_scaled(*tx, *ty, pm, grid_fade);
                    } else {
                        c.put(*tx, *ty, pm);
                    }
                    continue;
                }
            }
            damage.push((x - m, y - m, w + 2.0 * m, ph + 2.0 * m));
            // On/off blooms with a little overshoot (RELEASE).
            // Tests: LUMEN_CC_TOGGLE_LOOP inverts every toggle each odd second (bloom frames).
            let flip = toggle_loop();
            let mut on_of = |on: bool| self.springs.get_with(part_id(part) + 3, (on ^ flip) as u8 as f32, presets::RELEASE);
            match part {
                Part::Wifi => {
                    // owly has the card for Apple AirDrop: say so rather than "Not connected".
                    let sub = if lumen_shell::apple::link_up() {
                        "Paused".to_string()
                    } else if !st.wifi {
                        "Off".to_string()
                    } else if st.ssid.is_empty() {
                        "Not connected".to_string()
                    } else {
                        st.ssid.clone()
                    };
                    let on = on_of(st.wifi);
                    self.tile(c, x, y, w, on, hover, held, Glyph::Wifi, "Wi-Fi", &sub, true);
                }
                Part::Bluetooth => {
                    let (on, sub) = match st.bluetooth {
                        Some(true) => (true, "On"),
                        Some(false) => (false, "Off"),
                        None => (false, "Unavailable"),
                    };
                    let on = on_of(on);
                    self.tile(c, x, y, w, on, hover, held, Glyph::Bt, "Bluetooth", sub, true);
                }
                Part::AirDrop => {
                    use lumen_shell::localsend::Visibility;
                    let vis = lumen_shell::localsend::visibility();
                    let sub = match vis {
                        Visibility::Off => "Receiving Off".to_string(),
                        Visibility::Everyone => "Everyone".to_string(),
                        Visibility::For(s) if lumen_shell::apple::link_up() => format!("iPhones too · {} min", s.div_ceil(60)),
                        Visibility::For(s) => format!("Everyone · {} min", s.div_ceil(60)),
                    };
                    let on = on_of(vis != Visibility::Off);
                    self.tile(c, x, y, w, on, hover, held, Glyph::AirDrop, "AirDrop", &sub, false);
                }
                Part::Focus => {
                    let on_ = lumen_shell::localsend::setting("focus").as_deref() == Some("on");
                    let on = on_of(on_);
                    self.tile(c, x, y, w, on, hover, held, Glyph::Moon, "Focus", if on_ { "Do Not Disturb" } else { "Off" }, false);
                }
                Part::Energy => {
                    let sub = match st.power.as_str() {
                        "power-saver" => "Low Power",
                        "performance" => "High Power",
                        "balanced" => "Automatic",
                        _ => "Unavailable",
                    };
                    let on = on_of(st.power == "performance" || st.power == "power-saver");
                    self.tile(c, x, y, w, on, hover, held, Glyph::Bolt, "Energy Mode", sub, true);
                }
                Part::Timers => {
                    let running: Vec<(u32, &str)> = [("media", "Pause"), ("sleep", "Sleep"), ("off", "Off")].iter().filter_map(|(k, n)| detail::timer_left(k).map(|m| (m, *n))).collect();
                    let sub = match running.iter().min_by_key(|r| r.0) {
                        Some((m, n)) => format!("{n} in {m} min"),
                        None => "None".into(),
                    };
                    let on = on_of(!running.is_empty());
                    self.tile(c, x, y, w, on, hover, held, Glyph::Timer, "Timers", &sub, true);
                }
                Part::Dark => {
                    let on = on_of(st.dark);
                    self.small(c, x, y, w, on, hover, held, Glyph::Dark);
                }
                Part::Night => {
                    let on = on_of(Self::night_on());
                    self.small(c, x, y, w, on, hover, held, Glyph::NightShift);
                }
                Part::Airplane => {
                    let ap = self.reader.lists.lock().unwrap().airplane;
                    let on = on_of(ap);
                    self.small(c, x, y, w, on, hover, held, Glyph::Airplane);
                }
                Part::Record => {
                    let rec = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join("lumen-recording").exists();
                    let on = on_of(rec);
                    self.tile(c, x, y, w, on, hover, held, Glyph::Record, "Record", if rec { "Recording" } else { "Screen" }, false);
                }
                Part::Shot => self.small(c, x, y, w, 0.0, hover, held, Glyph::Screenshot),
                Part::Brightness => {
                    let polled = st.backlight.as_ref().map(|(cur, max, _)| *cur as f32 / (*max).max(1) as f32).unwrap_or(1.0);
                    let v = self.shown(part, polled);
                    self.slider(c, part, x, y, w, "Display", v, held, Glyph::Sun, hover, false);
                }
                Part::Sound => {
                    let polled = if st.muted { 0.0 } else { st.volume.unwrap_or(0.0) };
                    let v = self.shown(part, polled);
                    self.slider(c, part, x, y, w, "Sound", v, held, Glyph::Speaker, hover, st.muted);
                }
                Part::SoundIcon => {}
                Part::Media => {
                    let n = now.clone();
                    self.now_playing(c, x, y, w, ph, hover, n.as_ref());
                }
                Part::BatteryInfo => {
                    let (p, text) = self.battery_text();
                    let (pct, rest) = match text.split_once(" · ") {
                        Some((a, b)) => (a.to_string(), b.to_string()),
                        None => (format!("{p}%"), text.clone()),
                    };
                    let _ = pct;
                    self.tile(c, x, y, w, 0.0, hover, held, Glyph::Battery(p), "Battery", &format!("{p}% · {rest}"), true);
                }
                Part::Settings | Part::Lock | Part::PowerMenu => {
                    let _ = held;
                    self.pill(c, x, y, w, hover, pill_label(part));
                }
            }
            if let Some((tx, ty, pm)) = c.grab(rx, ry, rw, rh) {
                if grid_fade < 1.0 {
                    c.put_scaled(tx, ty, &pm, grid_fade);
                }
                self.tiles.insert(part, (key, tx, ty, pm));
            }
        }
        // A detail panel draws over everything (and the grid fades under it): whole frames
        // while one is open and the frame after.
        self.grid_hash = grid_hash;
        self.damage = (!relaid && self.detail.is_none() && !self.was_detail).then_some(damage);
        self.was_detail = self.detail.is_some();
        marks.push(("detail".into(), std::time::Instant::now()));
        // The open detail over it all.
        let target = match &self.detail {
            Some(d) if !d.closing => 1.0,
            Some(_) => 0.0,
            None => 0.0,
        };
        if self.detail.is_some() {
            let m = self.springs.get(S_MORPH, target);
            if self.detail.as_ref().is_some_and(|d| d.closing) && m < 0.02 {
                self.detail = None;
                *self.reader.want.lock().unwrap() = data::Want::default();
            } else {
                self.draw_detail(c, m, h as f32);
            }
        }
        if prof {
            marks.push(("end".into(), std::time::Instant::now()));
            let mut out = String::new();
            for w in marks.windows(2) {
                let ms = (w[1].1 - w[0].1).as_secs_f64() * 1000.0;
                if ms > 0.3 {
                    out += &format!("{} {:.1}  ", w[0].0, ms);
                }
            }
            if !out.is_empty() && std::env::var_os("LUMEN_CC_PARTS").is_some() {
                eprintln!("cc parts: {out}");
            }
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<(Part, f32, f32, f32)> {
        layout().into_iter().find(|&(_, px, py, pw, ph)| x >= px && x < px + pw && y >= py && y < py + ph).map(|(p, px, py, pw, _)| (p, px, py, pw))
    }

    /// MacShell's Now Playing tile (2x2, radius 34): the cover (52 px, radius 13) at the top
    /// left, the title (13) and artist (12) under it at y 66, ⏮ ⏯ ⏭ (26 px glyphs in 32 x 30
    /// cells) centred along the bottom; dimmed with nothing playing.
    #[allow(clippy::too_many_arguments)]
    fn now_playing(&mut self, c: &mut Canvas, x: f32, y: f32, w: f32, h: f32, hover: f32, n: Option<&lumen_shell::mpris::NowPlaying>) {
        if hover > 0.01 {
            c.rounded_rect(x, y, w, h, TILE_R, [1.0, 1.0, 1.0, 0.025 * hover]);
        }
        let (ax, ay, side) = (x + 12.0, y + 12.0, 52.0);
        let art = n.and_then(|n| n.art.clone());
        if self.art.as_ref().map(|a| &a.0) != art.as_ref() {
            let px = (side * c.scale) as u32;
            self.art = art.map(|p| {
                let img = lumen_shell::ui::load_icon(std::path::Path::new(&p), px);
                (p, img)
            });
        }
        match self.art.as_ref().and_then(|a| a.1.as_ref()) {
            Some(img) => c.image_rounded(img, ax, ay, side, side, 13.0),
            None => {
                c.rounded_rect(ax, ay, side, side, 13.0, [1.0, 1.0, 1.0, 0.10]);
                lumen_shell::glyphs::draw(c, "note", ax + side / 2.0, ay + side / 2.0, 22.0, [1.0, 1.0, 1.0, 0.62]);
            }
        }
        let f = &self.bold;
        let tw = w - 24.0;
        let (title, artist) = match n {
            Some(n) => (if n.title.is_empty() { n.identity.clone() } else { n.title.clone() }, n.artist.clone()),
            None => ("Now Playing".to_string(), String::new()),
        };
        let fg = if n.is_some() { [1.0, 1.0, 1.0, 1.0] } else { [1.0, 1.0, 1.0, 0.62] };
        c.text(f, &fit(f, &title, 13.0, tw), x + 12.0, base(f, y + 66.0, 13.0), 13.0, fg);
        if !artist.is_empty() {
            c.text(f, &fit(f, &artist, 12.0, tw), x + 12.0, base(f, y + 66.0 + 16.25 + 1.0, 12.0), 12.0, [1.0, 1.0, 1.0, 0.62]);
        }
        // ⏮ ⏯ ⏭
        let a = if n.is_some() { 1.0 } else { 0.4 };
        let wh = [1.0, 1.0, 1.0, a];
        let row_x = x + (w - MEDIA_ROW) / 2.0;
        let cy = y + h - 38.0 + 15.0;
        let bx = |i: f32| row_x + i * 34.0 + 16.0;
        let playing = n.is_some_and(|n| n.playing && n.can_pause);
        // Pressed: scale 0.86 and 60 % opacity, springing back past full size (PlayerBtn).
        for (i, g) in ["prev", if playing { "pause" } else { "play" }, "next"].into_iter().enumerate() {
            let v = self.springs.peek(part_id(Part::Media) + 6 + i as u64);
            let col = [wh[0], wh[1], wh[2], wh[3] * (1.0 - 0.4 * v.clamp(0.0, 1.0))];
            lumen_shell::glyphs::draw(c, g, bx(i as f32), cy, 26.0 * (1.0 - 0.14 * v), col);
        }
    }

    /// MacShell's CCButton, wide (2x1): a 40 px round icon at x 12 (white with a blue glyph when
    /// on, a grey disc when off), the name and state at x 62 (13 / 12 px, centred together); an
    /// arrow fades in at the right edge while the pointer is over a tile with a page.
    #[allow(clippy::too_many_arguments)]
    fn tile(&self, c: &mut Canvas, x: f32, y: f32, w: f32, on: f32, hover: f32, held: f32, glyph: Glyph, title: &str, sub: &str, chevron: bool) {
        let _ = held;
        if hover > 0.01 {
            c.rounded_rect(x, y, w, CELL_H, TILE_R, [1.0, 1.0, 1.0, 0.025 * hover]);
        }
        let (cx, cy) = (x + 12.0 + 20.0, y + CELL_H / 2.0);
        // Off: a faint disc. Turning on, the white fill blooms out of the middle (and bulges a
        // hair past the rim as the spring overshoots); turning off it sinks back in.
        c.circle(cx, cy, 20.0, [1.0, 1.0, 1.0, 0.16 * (1.0 - on.clamp(0.0, 1.0))]);
        if on > 0.003 {
            c.circle(cx, cy, (20.0 * on).min(21.0), [1.0, 1.0, 1.0, (on * 1.6).min(1.0)]);
        }
        glyph_at(c, glyph, cx, cy, 40.0 * 0.46 / 18.0, mix4([1.0, 1.0, 1.0, 1.0], ACCENT, on.clamp(0.0, 1.0)));
        let tx = x + 62.0;
        let tw = w - (tx - x) - 12.0;
        let f = &self.bold;
        let (lh1, lh2) = (13.0 * 1.25, 12.0 * 1.25);
        let top = y + (CELL_H - (lh1 + 1.0 + lh2)) / 2.0;
        c.text(f, &fit(f, title, 13.0, tw), tx, base(f, top, 13.0), 13.0, [1.0, 1.0, 1.0, 1.0]);
        c.text(f, &fit(f, sub, 12.0, tw), tx, base(f, top + lh1 + 1.0, 12.0), 12.0, [1.0, 1.0, 1.0, 0.62]);
        // The arrow where it does not run into the text.
        let room = tw - f.width(title, 13.0).max(f.width(sub, 12.0));
        if chevron && hover > 0.01 && room > 18.0 {
            chevron_at(c, x + w - 8.0 - 7.0, cy, 0.62 * hover);
        }
    }

    /// MacShell's small (1x1) CCButton: the glyph alone (23 px), on the tile's glass; when on, the
    /// whole tile turns white and the glyph blue.
    #[allow(clippy::too_many_arguments)]
    fn small(&self, c: &mut Canvas, x: f32, y: f32, w: f32, on: f32, hover: f32, held: f32, glyph: Glyph) {
        let _ = held;
        if on > 0.003 {
            // The fill grows out of the middle of the button.
            let k = (0.6 + 0.4 * on).min(1.03);
            let (fw, fh) = (w * k, CELL_H * k);
            c.rounded_rect(x + (w - fw) / 2.0, y + (CELL_H - fh) / 2.0, fw, fh, TILE_R * k, [1.0, 1.0, 1.0, (on * 1.4).min(1.0)]);
        }
        if hover > 0.01 {
            c.rounded_rect(x, y, w, CELL_H, TILE_R, [1.0, 1.0, 1.0, 0.025 * hover * (1.0 - on)]);
        }
        glyph_at(c, glyph, x + w / 2.0, y + CELL_H / 2.0, 23.0 / 18.0, mix4([1.0, 1.0, 1.0, 1.0], ACCENT, on.clamp(0.0, 1.0)));
    }

    /// MacShell's CCPill: a 28 px glass pill with its label (12 px).
    fn pill(&self, c: &mut Canvas, x: f32, y: f32, w: f32, hover: f32, label: &str) {
        if hover > 0.01 {
            c.rounded_rect(x, y, w, PILL_H, PILL_H / 2.0, [1.0, 1.0, 1.0, 0.04 * hover]);
        }
        let f = &self.bold;
        let tw = f.width(label, 12.0);
        c.text(f, label, x + (w - tw) / 2.0, base(f, y + (PILL_H - 15.0) / 2.0, 12.0), 12.0, [1.0, 1.0, 1.0, 1.0]);
    }

    /// MacShell's slider tile (radius 26): the name at x 14, y 8 (12 px), the slider below it at
    /// x 12, y 28: a 4 px track with a 16 px glyph at each end. The knob, a rounded square,
    /// springs in while the pointer is over the tile and turns to glass while held. Sound keeps a
    /// round mute button at the right.
    #[allow(clippy::too_many_arguments)]
    fn slider(&self, c: &mut Canvas, part: Part, x: f32, y: f32, w: f32, title: &str, value: f32, held: f32, icon: Glyph, hover: f32, muted: bool) {
        if hover > 0.01 {
            c.rounded_rect(x, y, w, CELL_H, SLIDER_R, [1.0, 1.0, 1.0, 0.025 * hover]);
        }
        let f = &self.bold;
        c.text(f, title, x + 14.0, base(f, y + 8.0, 12.0), 12.0, [1.0, 1.0, 1.0, 1.0]);
        if hover > 0.01 {
            chevron_at(c, x + w - 18.0, y + 16.0, 0.62 * hover);
        }
        let cy = y + TRACK_CY;
        let sw = w - 24.0 - if part == Part::Sound { 36.0 } else { 0.0 };
        let (tx, tw) = (x + TRACK_X, (sw - 28.0 - 26.0).max(1.0));
        let (tx, tw) = stretch(tx, tw, self.springs.peek(part_id(part) + 6));
        let v = value.clamp(0.0, 1.0);
        c.rounded_rect(tx, cy - 2.0, tw, 4.0, 2.0, [1.0, 1.0, 1.0, 0.20]);
        if v > 0.0 {
            c.rounded_rect(tx, cy - 2.0, (tw * v).max(2.0), 4.0, 2.0, [1.0, 1.0, 1.0, 1.0]);
        }
        let kind = if icon == Glyph::Sun { "sun" } else { "speaker" };
        lumen_shell::glyphs::draw(c, &format!("{kind}_1"), x + 12.0 + 4.0 + 8.0, cy, 16.0, [1.0, 1.0, 1.0, 1.0]);
        lumen_shell::glyphs::draw(c, &format!("{kind}_3"), x + 12.0 + sw - 20.0 + 8.0, cy, 16.0, [1.0, 1.0, 1.0, 0.62]);
        if part == Part::Sound {
            // the mute button: a flat round button, white with a blue glyph while muted
            let (bx, by) = (x + w - 12.0 - 14.0, y + 28.0 + 14.0);
            c.circle(bx, by, 14.0, if muted { [1.0, 1.0, 1.0, 1.0] } else { [1.0, 1.0, 1.0, 0.16] });
            lumen_shell::glyphs::draw(c, if muted { "speaker_0" } else { "speaker_3" }, bx, by, 28.0 * 0.46, if muted { ACCENT } else { [1.0, 1.0, 1.0, 1.0] });
        }
        // The knob: 21 x 14 on hover, 27 x 17 while held (its glass comes from the compositor).
        let k = hover.max(held).clamp(0.0, 1.3);
        if k > 0.01 {
            let (vl, vr) = (self.springs.peek(part_id(part) + 7), self.springs.peek(part_id(part) + 8));
            let (kx, ky, kw, kh, rad) = knob_span(tx, tw, cy, vl, vr, k, held);
            let a = (k * 1.6).min(1.0);
            let solid = (1.0 - held * 1.4).max(0.0);
            if solid > 0.0 {
                c.rounded_rect(kx, ky, kw, kh, rad, [1.0, 1.0, 1.0, a * solid]);
            }
            if held > 0.02 {
                // the track seen through the glass, and a sheen along the top
                let ha = (held * 1.6).min(1.0);
                c.rounded_rect(kx.max(tx), cy - 2.0, (tx + tw * v - kx.max(tx)).clamp(0.0, kw), 4.0, 2.0, [1.0, 1.0, 1.0, 0.9 * ha * 0.5]);
                c.rounded_rect(kx, ky, kw, kh * 0.5, rad, [1.0, 1.0, 1.0, 0.12 * ha]);
            }
        }
    }

    /// Takes the newest status the worker has read, if any. Returns whether one came.
    fn poll_status(&mut self) -> bool {
        let mut got = false;
        while let Ok((seq, st)) = self.worker.status.try_recv() {
            self.st = st;
            self.status_seq = seq;
            got = true;
        }
        let seen = self.status_seq;
        self.hold.retain(|h| h.2 > seen);
        got
    }

    /// The slider value under x for a slider part at (px, pw).
    fn frac(part: Part, x: f32, px: f32, pw: f32) -> f32 {
        ((x - px - TRACK_X) / (pw - TRACK_X - track_r(part))).clamp(0.0, 1.0)
    }

    /// Sends a slider value to the system; returns the job's number.
    fn set_slider(&self, part: Part, frac: f32) -> u64 {
        match part {
            Part::Brightness => match &self.st.backlight {
                Some((_, max, dev)) => {
                    // Never fully dark.
                    let v = ((frac * *max as f32).round() as u32).max(max / 20).min(*max);
                    set_brightness(dev, v)
                }
                None => 0,
            },
            Part::Sound => run_keyed("volume", &format!("wpctl set-mute @DEFAULT_AUDIO_SINK@ 0; wpctl set-volume @DEFAULT_AUDIO_SINK@ {frac:.2}")),
            _ => 0,
        }
    }

    /// The value a slider part shows now.
    fn slider_value(&self, part: Part) -> f32 {
        let polled = match part {
            Part::Brightness => self.st.backlight.as_ref().map(|(cur, max, _)| *cur as f32 / (*max).max(1) as f32).unwrap_or(1.0),
            _ => {
                if self.st.muted {
                    0.0
                } else {
                    self.st.volume.unwrap_or(0.0)
                }
            }
        };
        self.shown(part, polled).clamp(0.0, 1.0)
    }

    /// The value a slider shows: the pointer's while dragged, then the released value until a
    /// status read after it arrives, then the system's.
    fn shown(&self, part: Part, polled: f32) -> f32 {
        if self.pressed == Some(part) {
            if let Some(d) = self.drag {
                return d;
            }
        }
        self.hold.iter().find(|h| h.0 == part && h.2 > self.status_seq).map(|h| h.1).unwrap_or(polled)
    }

    fn open_detail(&mut self, module: Module, from: (f32, f32, f32, f32)) {
        let mut w = data::Want::default();
        match module {
            Module::Wifi => w.wifi = true,
            Module::Bluetooth => w.bt = true,
            Module::Sound => w.audio = true,
            Module::Energy => w.background = true,
            _ => {}
        }
        *self.reader.want.lock().unwrap() = w;
        let _ = self.reader.poke.send(());
        self.springs.snap(S_MORPH, 0.0);
        self.detail = Some(Detail::new(module, from));
    }

    /// Night Shift is on now (by hand, or by its schedule at night).
    fn night_on() -> bool {
        match lumen_shell::localsend::setting("night_shift").as_deref() {
            Some("on") => true,
            Some("auto") => {
                let h: u32 = chrono_hour();
                !(7..21).contains(&h)
            }
            _ => false,
        }
    }

    /// The bottom row's battery text.
    fn battery_text(&self) -> (u8, String) {
        let l = self.reader.lists.lock().unwrap();
        match &l.battery {
            Some(b) => {
                let t = if b.time.is_empty() {
                    format!("{}%", b.percent)
                } else if b.state == "charging" {
                    format!("{}% · full in {}", b.percent, b.time)
                } else {
                    format!("{}% · {}", b.percent, b.time)
                };
                (b.percent, t)
            }
            None => (100, "Power".into()),
        }
    }
}

const S_MORPH: u64 = 8_000;

fn chrono_hour() -> u32 {
    use chrono::Timelike;
    chrono::Local::now().hour()
}

fn fit(font: &Font, text: &str, size: f32, max: f32) -> String {
    if font.width(text, size) <= max {
        return text.to_string();
    }
    let mut s = text.to_string();
    while !s.is_empty() && font.width(&format!("{s}…"), size) > max {
        s.pop();
    }
    format!("{s}…")
}

fn chevron_at(c: &mut Canvas, x: f32, y: f32, alpha: f32) {
    c.polyline(&[(x - 3.0, y - 5.5), (x + 2.5, y), (x - 3.0, y + 5.5)], 1.9, [1.0, 1.0, 1.0, alpha]);
}

impl Widget for Control {
    fn spec(&self) -> Spec {
        Spec {
            namespace: "lumen-control",
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::RIGHT,
            margin: (36, 10, 0, 0),
            exclusive_zone: -1,
            keyboard: true,
        }
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        (W as u32, height() as u32)
    }

    /// Every tile, button and pill is its own glass (pressed ones shrink a little, as MacShell's
    /// scale to 0.97); a held slider knob turns to glass; an open page is one panel growing out
    /// of its tile while the grid's glass fades under it.
    fn glass(&self, shell: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        self.glass_live(shell, w, h).into_iter().map(|r| r.0).collect()
    }

    fn glass_live(&self, shell: &ShellModel, w: u32, h: u32) -> Vec<(GlassRect, Live)> {
        let (k, _, _) = self.anim.now();
        self.glass_rects(shell, w, h)
            .into_iter()
            .map(|(r, l)| (self.anim.rect(r), Live { interact: l.interact.map(|[a, b, x, y]| [a, b, x * k, y * k]), ..l }))
            .filter(|r| r.0.alpha > 0.0)
            .collect()
    }

    fn damage(&self) -> Option<Vec<(f32, f32, f32, f32)>> {
        if self.anim.running() {
            None
        } else {
            self.damage.clone()
        }
    }

    fn draw(&mut self, c: &mut Canvas, shell: &ShellModel, w: u32, h: u32) {
        self.anim.start();
        self.draw_grid(c, shell, w, h);
        let (k, alpha, blur) = self.anim.now();
        if k < 0.9999 || alpha < 0.999 || blur > 0.3 {
            animate_canvas(c, k, alpha, blur);
        }
    }

    fn leave(&mut self) -> bool {
        self.anim.close();
        true
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let h = height();
        if self.detail.as_ref().is_some_and(|d| !d.closing) {
            let row = pos.and_then(|(x, y)| self.detail_row_at(x as f32, y as f32, h));
            let chip = match (pos, row) {
                (Some((x, _)), Some(i)) => self.detail.as_ref().and_then(|d| d.rows.get(i).cloned()).and_then(|r| self.chip_at(x as f32, &r, h)),
                _ => None,
            };
            let d = self.detail.as_mut().unwrap();
            let changed = d.hover != row || self.chip_hover != chip;
            d.hover = row;
            self.chip_hover = chip;
            return changed;
        }
        let hp = pos.and_then(|(x, y)| self.hit(x as f32, y as f32)).map(|h| h.0);
        let changed = hp != self.hover;
        self.hover = hp;
        self.pointer = pos.map(|(x, y)| (x as f32, y as f32));
        // The glass under the pointer follows it with its light.
        changed || hp.is_some() || self.pressed.is_some()
    }

    fn press(&mut self, x: f64, y: f64, _shell: &ShellModel) -> bool {
        let (x, y) = (x as f32, y as f32);
        let h = height();
        if self.detail.as_ref().is_some_and(|d| !d.closing) {
            let row = self.detail_row_at(x, y, h);
            let slider = row.and_then(|i| match self.detail.as_ref()?.rows.get(i)? {
                Row::Slider { key, .. } => Some((i, *key)),
                _ => None,
            });
            let d = self.detail.as_mut().unwrap();
            d.pressed = row;
            if let Some((i, key)) = slider {
                let v = Self::detail_frac(x, h);
                d.drag = Some((i, v));
                self.set_detail_slider(key, v);
            }
            return true;
        }
        let hit = self.hit(x, y);
        self.pressed = hit.map(|h| h.0);
        self.drag = None;
        self.over = 0.0;
        if let Some((part @ (Part::Brightness | Part::Sound), px, py, pw)) = hit {
            let on_speaker = part == Part::Sound && x > px + pw - 12.0 - 32.0;
            if y >= py + TRACK_Y - 6.0 && !on_speaker {
                let f = Self::frac(part, x, px, pw);
                self.drag = Some(f);
                self.set_slider(part, f);
            }
        }
        self.pressed.is_some()
    }

    fn drag(&mut self, x: f64, _y: f64, _shell: &ShellModel) -> bool {
        let h = height();
        if let Some((i, _)) = self.detail.as_ref().and_then(|d| d.drag) {
            let v = Self::detail_frac(x as f32, h);
            let key = match self.detail.as_ref().and_then(|d| d.rows.get(i)) {
                Some(Row::Slider { key, .. }) => *key,
                _ => return false,
            };
            self.detail.as_mut().unwrap().drag = Some((i, v));
            self.set_detail_slider(key, v);
            return true;
        }
        let Some(part @ (Part::Brightness | Part::Sound)) = self.pressed else {
            return false;
        };
        if self.drag.is_none() {
            return false;
        }
        let Some(&(_, px, _, pw, _)) = layout().iter().find(|l| l.0 == part) else {
            return false;
        };
        let f = Self::frac(part, x as f32, px, pw);
        let (raw, len) = (x as f32 - px - TRACK_X, pw - TRACK_X - track_r(part));
        self.over = if raw < 0.0 { raw } else if raw > len { raw - len } else { 0.0 };
        self.drag = Some(f);
        // The worker runs only the newest value; no need to throttle here.
        self.set_slider(part, f);
        true
    }

    fn scroll(&mut self, dy: f64, _shell: &ShellModel) -> bool {
        match self.detail.as_mut() {
            Some(d) if !d.closing && d.max_scroll > 0.0 => {
                let before = d.scroll.min(d.max_scroll);
                d.scroll = (before + dy as f32).clamp(0.0, d.max_scroll);
                d.scroll != before
            }
            _ => false,
        }
    }


    fn animating(&self) -> bool {
        self.anim.running() || std::env::var_os("LUMEN_CC_MORPH_LOOP").is_some() || std::env::var_os("LUMEN_CC_TOGGLE_LOOP").is_some() || self.released.is_some_and(|(_, at)| at.elapsed().as_secs_f32() < 0.6) || self.springs.moving() || self.pressed.is_some() || std::time::Instant::now() < self.expect_until || self.detail.as_ref().is_some_and(|d| d.drag.is_some() || d.busy.is_some())
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, ctl: &Ctl) {
        let (x, y) = (x as f32, y as f32);
        let h = height();
        // In a detail: rows act; outside the panel's platter it goes back.
        if self.detail.as_ref().is_some_and(|d| !d.closing) {
            let (pressed, dragged) = {
                let d = self.detail.as_mut().unwrap();
                (d.pressed.take(), d.drag.take())
            };
            if let Some((i, _)) = dragged {
                let key = match self.detail.as_ref().and_then(|d| d.rows.get(i)) {
                    Some(Row::Slider { key, .. }) => Some(*key),
                    _ => None,
                };
                if let Some(k) = key {
                    self.set_detail_slider(k, Self::detail_frac(x, h));
                }
                let _ = self.reader.poke.send(());
                return;
            }
            if self.detail_header_click(x, y, h) {
                return;
            }
            let Some(i) = self.detail_row_at(x, y, h) else {
                let (px, py, pw, ph) = detail::full_rect(h);
                if x < px || x > px + pw || y < py || y > py + ph {
                    self.close_detail();
                }
                return;
            };
            if pressed != Some(i) {
                return;
            }
            let row = self.detail.as_ref().and_then(|d| d.rows.get(i).cloned());
            match row {
                Some(Row::Item { act, .. }) => self.detail_act(act, ctl),
                Some(Row::Chips { kind, options, .. }) => {
                    if let Some(k) = self.chip_at(x, &Row::Chips { kind, title: String::new(), options: options.clone(), left: None }, h) {
                        let m = options.get(k).copied().unwrap_or(0);
                        self.detail_act(detail::Act::Timer(kind, m), ctl);
                    }
                }
                Some(Row::Password) => {
                    // the Join button
                    let (px, _, pw, _) = detail::full_rect(h);
                    if x > px + pw - 8.0 - 64.0 {
                        let ev = smithay_client_toolkit::seat::keyboard::KeyEvent { time: 0, raw_code: 0, keysym: Keysym::Return, utf8: None };
                        self.password_key(&ev);
                    }
                }
                _ => {}
            }
            self.expect_until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            return;
        }
        let pressed = self.pressed.take();
        if let Some(p) = pressed {
            self.released = Some((p, std::time::Instant::now()));
        }
        // A slider drag ends where the pointer is, even outside the slider.
        if let (Some(part @ (Part::Brightness | Part::Sound)), Some(_)) = (pressed, self.drag.take()) {
            if let Some(&(_, px, _, pw, _)) = layout().iter().find(|l| l.0 == part) {
                let f = Self::frac(part, x, px, pw);
                let seq = self.set_slider(part, f);
                // Keep showing the new value until the system reports it.
                self.hold.retain(|h| h.0 != part);
                self.hold.push((part, f, seq));
                self.expect_until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            }
            self.poll_status();
            return;
        }
        let Some((mut part, px, py, pw)) = self.hit(x, y) else {
            return;
        };
        // A click lands on what it started on.
        if pressed != Some(part) {
            return;
        }
        let ph = layout().iter().find(|l| l.0 == part).map(|l| l.4).unwrap_or(0.0);
        // The round button at the right end of the sound slider mutes.
        if part == Part::Sound && x > px + pw - 12.0 - 32.0 && y >= py + TRACK_Y {
            part = Part::SoundIcon;
        }
        // Pages: Wi-Fi and Bluetooth by their arrow (the rest of the tile switches), a slider's
        // title row, Energy, Timers, Battery and Power as a whole.
        let opens = match part {
            Part::Wifi | Part::Bluetooth => x > px + pw - 40.0,
            Part::Energy | Part::Timers | Part::BatteryInfo | Part::PowerMenu => true,
            Part::Brightness | Part::Sound => y < py + TRACK_Y - 6.0,
            _ => false,
        };
        if opens {
            if let Some(m) = tile_module(part) {
                self.open_detail(m, (px, py, pw, ph));
                return;
            }
        }
        if part == Part::Media {
            let Some(n) = self.media.now.lock().unwrap().clone() else { return };
            // the transport row along the bottom; elsewhere: the player's window
            let row_x = px + (pw - MEDIA_ROW) / 2.0;
            let method = if y >= py + ph - 38.0 && x >= row_x && x < row_x + MEDIA_ROW {
                ["Previous", "PlayPause", "Next"][(((x - row_x) / 34.0) as usize).min(2)]
            } else {
                "Raise"
            };
            let _ = self.media.cmds.send((n.bus.clone(), method));
            if method == "Raise" {
                ctl.exit();
            }
            self.expect_until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            return;
        }
        let st = &self.st;
        match part {
            Part::Wifi => run(if st.wifi { "nmcli radio wifi off" } else { "nmcli radio wifi on" }),
            Part::Bluetooth => match st.bluetooth {
                Some(true) => run("bluetoothctl power off"),
                Some(false) => run("bluetoothctl power on"),
                None => {}
            },
            Part::Dark => run(if st.dark {
                "gsettings set org.gnome.desktop.interface color-scheme default"
            } else {
                "gsettings set org.gnome.desktop.interface color-scheme prefer-dark"
            }),
            Part::Night => {
                if !dry() {
                    lumen_shell::localsend::set_setting("night_shift", if Self::night_on() { "off" } else { "on" });
                }
            }
            Part::Airplane => {
                let ap = self.reader.lists.lock().unwrap().airplane;
                run(if ap { "rfkill unblock all" } else { "rfkill block all" });
                let _ = self.reader.poke.send(());
            }
            Part::Record => {
                request("record");
                ctl.exit();
            }
            Part::Shot => {
                request("screenshot-region");
                ctl.exit();
            }
            Part::SoundIcon => run("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle"),
            Part::AirDrop => {
                // Off → Everyone for 10 Minutes → Everyone → Off.
                use lumen_shell::localsend::{set_visibility, visibility, Visibility};
                let next = match visibility() {
                    Visibility::Off => Visibility::For(600),
                    Visibility::For(_) => Visibility::Everyone,
                    Visibility::Everyone => Visibility::Off,
                };
                if dry() {
                    eprintln!("[dry] airdrop {next:?}");
                } else {
                    set_visibility(next);
                }
            }
            Part::Focus => {
                let on = lumen_shell::localsend::setting("focus").as_deref() == Some("on");
                if !dry() {
                    lumen_shell::localsend::set_setting("focus", if on { "off" } else { "on" });
                }
            }
            Part::Settings => {
                lumen_shell::single::spawn_sibling("lumen-settings", &[]);
                ctl.exit();
            }
            Part::Lock => {
                request("lock");
                ctl.exit();
            }
            _ => {}
        }
        self.poll_status();
        self.expect_until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
    }

    fn key(&mut self, ev: &KeyEvent, _mods: &Modifiers, _shell: &ShellModel, ctl: &Ctl) -> bool {
        if self.detail.as_ref().is_some_and(|d| d.join.is_some()) {
            return self.password_key(ev);
        }
        if ev.keysym == Keysym::Escape {
            if self.detail.as_ref().is_some_and(|d| !d.closing) {
                self.close_detail();
                return true;
            }
            ctl.exit();
        }
        false
    }

    fn keyboard_left(&mut self, ctl: &Ctl) {
        ctl.exit();
    }

    fn tick(&mut self) -> bool {
        // Others may change things (keys, other apps): keep in step. Not mid-drag: the polled
        // value would fight the pointer.
        if self.drag.is_none() {
            self.poll_status();
        }
        let v = self.reader.lists.lock().unwrap().version;
        if v != self.lists_seen {
            self.lists_seen = v;
            // A connect finished: the row's state flipped (or it is taking too long).
            let lists = self.reader.lists.lock().unwrap().clone();
            if let Some(d) = self.detail.as_mut() {
                if let Some((name, since, was)) = d.busy.clone() {
                    let now = lists.nets.iter().find(|n| n.ssid == name).map(|n| n.active).or_else(|| lists.bt.iter().find(|b| b.name == name).map(|b| b.connected));
                    if now.is_some_and(|n| n != was) || since.elapsed().as_secs() > 20 {
                        d.busy = None;
                    }
                }
            }
        }
        true
    }
}

/// `lumen-control --pause-media`: pauses every music player (the media sleep timer).
fn pause_media() {
    if let Ok(conn) = zbus::blocking::Connection::session() {
        for bus in lumen_shell::mpris::players(&conn) {
            lumen_shell::mpris::command(&conn, &bus, "Pause");
        }
    }
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR") {
        let _ = std::fs::remove_file(std::path::PathBuf::from(d).join("lumen-timer-media"));
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().nth(1).as_deref() == Some("--pause-media") {
        pause_media();
        return Ok(());
    }
    let Some(_guard) = lumen_shell::single::toggle("lumen-control") else {
        return Ok(());
    };
    let font = cc_font().or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = cc_font().or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    lumen_shell::single::debug("lumen-control: fonts loaded");
    let worker = start_worker();
    let media = start_media();
    let reader = data::start();
    let _ = worker.jobs.send((0, Job::Run("noop", "true".into())));
    // Show at once with the last known status; only the very first run waits for a read.
    let st = match Status::load_cache() {
        Some(st) => st,
        None => worker.status.recv_timeout(std::time::Duration::from_millis(200)).map(|s| s.1).unwrap_or_default(),
    };
    lumen_shell::single::debug("lumen-control: first status in (or timed out)");
    let mut control = Control {
        anim: OpenAnim::default(),
        windows: Vec::new(),
        font,
        bold,
        st,
        hover: None,
        pointer: None,
        released: None,
        over: 0.0,
        pressed: None,
        drag: None,
        worker,
        status_seq: 0,
        hold: Vec::new(),
        expect_until: std::time::Instant::now(),
        springs: Springs::default(),
        media,
        art: None,
        tiles: std::collections::HashMap::new(),
        damage: None,
        tiles_layout: Vec::new(),
        was_detail: false,
        grid_hash: 0,
        detail_bg: None,
        row_tiles: std::collections::HashMap::new(),
        detail_content: None,
        content_pass: false,
        reader,
        lists_seen: 0,
        detail: None,
        chip_hover: None,
    };
    // `--page wifi|bt|sound|…` (the menu bar's Wi-Fi, Bluetooth and volume buttons) opens on
    // that page; tests: LUMEN_CC_OPEN does the same.
    let args: Vec<String> = std::env::args().collect();
    let page = args.iter().position(|a| a == "--page").and_then(|i| args.get(i + 1).cloned()).or_else(|| std::env::var("LUMEN_CC_OPEN").ok());
    if let Some(m) = page.and_then(|s| Module::from_name(&s)) {
        // Grown out of its own tile.
        let from = layout().into_iter().find(|p| tile_module(p.0) == Some(m)).map(|p| (p.1, p.2, p.3, p.4)).unwrap_or((PAD, PAD, W - 2.0 * PAD, CELL_H));
        control.open_detail(m, from);
        if let (Some(d), Some(px)) = (control.detail.as_mut(), std::env::var("LUMEN_CC_SCROLL").ok().and_then(|v| v.parse::<f32>().ok())) {
            d.scroll = px;
        }
        if let (Some(d), Ok(name)) = (control.detail.as_mut(), std::env::var("LUMEN_CC_BUSY")) {
            d.busy = Some((name, std::time::Instant::now(), false));
        }
        if std::env::var_os("LUMEN_CC_OPEN").is_some() {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
    layer::run(control)
}
