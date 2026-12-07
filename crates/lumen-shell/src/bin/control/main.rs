//! lumen-control: a macOS Tahoe Control Center on glass, opened from the menu bar.
//!
//! Tiles (Wi-Fi, Bluetooth, AirDrop, Focus, Energy, Timers), round buttons (Dark Mode, Night
//! Shift, Airplane Mode, Screen Recording, Screenshot), sliders (display through logind, sound
//! through wpctl), a bottom row (battery, Settings, Lock, Power). Most open into a detail
//! panel (detail.rs) with lists read on a thread (data.rs). Escape goes back, then closes.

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

pub(crate) const W: f32 = 340.0;
pub(crate) const PAD: f32 = 12.0;
const TILE_H: f32 = 64.0;
const SLIDER_H: f32 = 72.0;
pub(crate) const GAP: f32 = 10.0;

pub(crate) fn sh(cmd: &str) -> String {
    std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Tests set LUMEN_CC_DRY: nothing on the system changes, commands are only printed.
pub(crate) fn dry() -> bool {
    std::env::var_os("LUMEN_CC_DRY").is_some()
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
    pub fn draw(self, c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
        use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};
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
                c.circle(x, y, 8.0, col);
                let bg = if col[0] > 0.95 && col[3] > 0.95 { [0.0, 0.48, 1.0, 1.0] } else { [0.32, 0.32, 0.34, 1.0] };
                c.circle(x + 4.5, y - 3.5, 7.0, bg);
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
const MEDIA_H: f32 = 64.0;
/// The transport buttons' width, from the right edge of the Now Playing tile.
const MEDIA_BTN: f32 = 34.0;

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

const SMALL: f32 = 52.0;
const BOTTOM_H: f32 = 44.0;

struct Control {
    /// Open windows (app id, title), to tell background apps from ones with a window.
    windows: Vec<(String, String)>,
    font: Font,
    bold: Font,
    st: Status,
    hover: Option<Part>,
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

/// Layout in logical px: (part, x, y, w, h).
fn layout() -> Vec<(Part, f32, f32, f32, f32)> {
    let half = (W - 2.0 * PAD - GAP) / 2.0;
    let full = W - 2.0 * PAD;
    let mut v = Vec::new();
    let mut y = PAD;
    if MEDIA.load(std::sync::atomic::Ordering::Relaxed) {
        v.push((Part::Media, PAD, y, full, MEDIA_H));
        y += MEDIA_H + GAP;
    }
    for (a, b) in [(Part::Wifi, Part::Bluetooth), (Part::AirDrop, Part::Focus), (Part::Energy, Part::Timers)] {
        v.push((a, PAD, y, half, TILE_H));
        v.push((b, PAD + half + GAP, y, half, TILE_H));
        y += TILE_H + GAP;
    }
    // Five round buttons across.
    let smalls = [Part::Dark, Part::Night, Part::Airplane, Part::Record, Part::Shot];
    let step = (full - SMALL) / (smalls.len() as f32 - 1.0);
    for (i, p) in smalls.iter().enumerate() {
        v.push((*p, PAD + i as f32 * step, y, SMALL, SMALL));
    }
    y += SMALL + GAP;
    v.push((Part::Brightness, PAD, y, full, SLIDER_H));
    y += SLIDER_H + GAP;
    v.push((Part::Sound, PAD, y, full, SLIDER_H));
    y += SLIDER_H + GAP;
    // Battery on the left; Settings, Lock, Power on the right.
    v.push((Part::BatteryInfo, PAD, y, full - 3.0 * (BOTTOM_H + 8.0), BOTTOM_H));
    for (i, p) in [Part::Settings, Part::Lock, Part::PowerMenu].iter().enumerate() {
        v.push((*p, W - PAD - (3 - i) as f32 * (BOTTOM_H + 8.0) + 8.0, y, BOTTOM_H, BOTTOM_H));
    }
    v
}

fn height() -> f32 {
    layout().iter().map(|p| p.2 + p.4).fold(0.0, f32::max) + PAD
}

const TRACK_X: f32 = 16.0;
const TRACK_Y: f32 = 40.0;
const TRACK_H: f32 = 22.0;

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
    fn hit(&self, x: f32, y: f32) -> Option<(Part, f32, f32, f32)> {
        layout().into_iter().find(|&(_, px, py, pw, ph)| x >= px && x < px + pw && y >= py && y < py + ph).map(|(p, px, py, pw, _)| (p, px, py, pw))
    }

    /// Now Playing: the cover, the title and artist, ⏮ ⏯ ⏭ on the right (Tahoe's tile).
    #[allow(clippy::too_many_arguments)]
    fn now_playing(&mut self, c: &mut Canvas, x: f32, y: f32, w: f32, hover: f32, held: f32, n: &lumen_shell::mpris::NowPlaying) {
        c.liquid_button(x, y, w, MEDIA_H, 20.0, hover, held);
        let (ax, ay, side) = (x + 10.0, y + 10.0, MEDIA_H - 20.0);
        if self.art.as_ref().map(|a| &a.0) != n.art.as_ref() {
            let px = (side * c.scale) as u32;
            self.art = n.art.clone().map(|p| {
                let img = lumen_shell::ui::load_icon(std::path::Path::new(&p), px);
                (p, img)
            });
        }
        match self.art.as_ref().and_then(|a| a.1.as_ref()) {
            Some(img) => c.image_rounded(img, ax, ay, side, side, 8.0),
            None => {
                c.rounded_rect(ax, ay, side, side, 8.0, [1.0, 1.0, 1.0, 0.14]);
                // a note
                let (cx, cy) = (ax + side / 2.0, ay + side / 2.0);
                c.circle(cx - 4.0, cy + 6.0, 4.0, [1.0, 1.0, 1.0, 0.8]);
                c.polyline(&[(cx - 0.5, cy + 6.0), (cx - 0.5, cy - 9.0), (cx + 7.0, cy - 6.0)], 2.0, [1.0, 1.0, 1.0, 0.8]);
            }
        }
        let tx = ax + side + 12.0;
        let tw = w - (tx - x) - 3.0 * MEDIA_BTN - 8.0;
        let title = if n.title.is_empty() { n.identity.as_str() } else { n.title.as_str() };
        c.text(&self.bold, &fit(&self.bold, title, 13.0, tw), tx, y + 28.0, 13.0, [1.0, 1.0, 1.0, 0.96]);
        let sub = if n.artist.is_empty() { n.identity.as_str() } else { n.artist.as_str() };
        c.text(&self.font, &fit(&self.font, sub, 11.5, tw), tx, y + 45.0, 11.5, [1.0, 1.0, 1.0, 0.6]);
        // ⏮ ⏯ ⏭
        let cy = y + MEDIA_H / 2.0;
        let white = |on: bool| [1.0, 1.0, 1.0, if on { 0.95 } else { 0.3 }];
        let bx = |i: f32| x + w - 8.0 - MEDIA_BTN * (3.0 - i) + MEDIA_BTN / 2.0;
        let (px, nx) = (bx(0.0), bx(2.0));
        let pc = white(n.can_prev);
        c.polygon(&[(px + 1.0, cy - 6.0), (px + 1.0, cy + 6.0), (px - 7.0, cy)], pc);
        c.polygon(&[(px + 8.0, cy - 6.0), (px + 8.0, cy + 6.0), (px, cy)], pc);
        c.rounded_rect(px - 8.5, cy - 6.0, 2.0, 12.0, 1.0, pc);
        let mx = bx(1.0);
        if n.playing && n.can_pause {
            c.rounded_rect(mx - 6.0, cy - 8.0, 4.5, 16.0, 1.5, white(true));
            c.rounded_rect(mx + 1.5, cy - 8.0, 4.5, 16.0, 1.5, white(true));
        } else {
            c.polygon(&[(mx - 5.0, cy - 9.0), (mx - 5.0, cy + 9.0), (mx + 9.0, cy)], white(!n.playing || n.can_pause));
        }
        let nc = white(n.can_next);
        c.polygon(&[(nx - 1.0, cy - 6.0), (nx - 1.0, cy + 6.0), (nx + 7.0, cy)], nc);
        c.polygon(&[(nx - 8.0, cy - 6.0), (nx - 8.0, cy + 6.0), (nx, cy)], nc);
        c.rounded_rect(nx + 6.5, cy - 6.0, 2.0, 12.0, 1.0, nc);
    }

    #[allow(clippy::too_many_arguments)]
    fn tile(&self, c: &mut Canvas, x: f32, y: f32, w: f32, on: f32, hover: f32, held: f32, glyph: Glyph, title: &str, sub: &str, chevron: bool) {
        // A glass platter that presses in while held.
        c.liquid_button(x, y, w, TILE_H, 20.0, hover, held);
        // Round icon button, blue when on (Tahoe); it swells a little while held.
        let (cx, cy) = (x + 12.0 + 18.0, y + TILE_H / 2.0);
        let r = 18.0 + held * 1.5;
        let circle = [1.0 - on, 1.0 - 0.52 * on, 1.0, 0.18 + 0.82 * on];
        let fg = [1.0, 1.0, 1.0, 0.9 + 0.1 * on];
        c.circle(cx, cy, r, circle);
        c.glass_rim(cx - r, cy - r, 2.0 * r, 2.0 * r, r, 0.5);
        glyph.draw(c, cx, cy, fg);
        let tx = x + 12.0 + 36.0 + 10.0;
        let tw = w - (tx - x) - if chevron { 18.0 } else { 8.0 };
        c.text(&self.bold, &fit(&self.bold, title, 13.0, tw), tx, y + 28.0, 13.0, [1.0, 1.0, 1.0, 0.96]);
        c.text(&self.font, &fit(&self.font, sub, 11.5, tw), tx, y + 45.0, 11.5, [1.0, 1.0, 1.0, 0.6]);
        if chevron {
            chevron_at(c, x + w - 14.0, cy, 0.45 + 0.3 * hover);
        }
    }

    /// A round 1×1 module (macOS's small buttons): a glass disc, blue when on.
    #[allow(clippy::too_many_arguments)]
    fn small(&self, c: &mut Canvas, x: f32, y: f32, on: f32, hover: f32, held: f32, glyph: Glyph) {
        let r = SMALL / 2.0 - held * 1.5;
        let (cx, cy) = (x + SMALL / 2.0, y + SMALL / 2.0);
        c.circle(cx, cy, r, [1.0 - on, 1.0 - 0.52 * on, 1.0, 0.12 + 0.05 * hover + 0.83 * on]);
        c.glass_rim(cx - r, cy - r, 2.0 * r, 2.0 * r, r, 0.5 + 0.3 * hover);
        glyph.draw(c, cx, cy, [1.0, 1.0, 1.0, 0.95]);
    }

    /// A Tahoe Control Center slider: no knob; the whole track swells while held, and the
    /// end of the fill turns to glass. A chevron opens its detail.
    #[allow(clippy::too_many_arguments)]
    fn slider(&self, c: &mut Canvas, x: f32, y: f32, w: f32, title: &str, value: f32, held: f32, icon: Glyph, hover: f32) {
        c.liquid_button(x, y, w, SLIDER_H, 20.0, 0.0, 0.0);
        c.text(&self.bold, title, x + 16.0, y + 26.0, 13.0, [1.0, 1.0, 1.0, 0.96]);
        chevron_at(c, x + w - 16.0, y + 21.0, 0.45 + 0.3 * hover);
        let grow = held * 4.0;
        let (tx, ty, tw, th) = (x + TRACK_X - grow, y + TRACK_Y - grow / 2.0, w - 2.0 * TRACK_X + 2.0 * grow, TRACK_H + grow);
        c.rounded_rect(tx, ty, tw, th, th / 2.0, [1.0, 1.0, 1.0, 0.18]);
        let fill = (tw * value.clamp(0.0, 1.0)).max(th);
        c.rounded_rect(tx, ty, fill, th, th / 2.0, [1.0, 1.0, 1.0, 0.95]);
        icon.draw(c, tx + 13.0 + grow / 2.0, ty + th / 2.0, [0.25, 0.25, 0.28, 1.0]);
        // The leading edge: a glass bead that magnifies the boundary while dragging.
        let bead = th + 8.0;
        c.glass_lens(tx + fill - bead * 0.75, ty - 4.0, bead * 1.2, bead, bead / 2.0, 1.4, held);
        c.glass_rim(tx, ty, tw, th, th / 2.0, 0.3 + 0.5 * held);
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
    fn frac(x: f32, px: f32, pw: f32) -> f32 {
        ((x - px - TRACK_X) / (pw - 2.0 * TRACK_X)).clamp(0.0, 1.0)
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

    fn glass(&self, _shell: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        vec![GlassRect { x: 0, y: 0, w: w as i32, h: h as i32, radius: 28, material: Material::Slab }]
    }

    fn draw(&mut self, c: &mut Canvas, shell: &ShellModel, _w: u32, h: u32) {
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
        let grid_fade = if self.detail.is_some() { 1.0 - 0.97 * self.springs.peek(S_MORPH).clamp(0.0, 1.0) } else { 1.0 };
        let q = |v: f32| (v * 1024.0).round() as i32;
        for (part, x, y, w, ph) in lay {
            if prof {
                marks.push((format!("{part:?}"), std::time::Instant::now()));
            }
            let hover = self.springs.get(part_id(part) + 1, (self.hover == Some(part) && !in_detail) as u8 as f32);
            let held = self.springs.get(part_id(part) + 2, (self.pressed == Some(part)) as u8 as f32);
            let key = {
                use std::hash::{Hash, Hasher};
                let mut hs = std::collections::hash_map::DefaultHasher::new();
                sig.hash(&mut hs);
                part.hash(&mut hs);
                (q(hover), q(held), q(self.springs.peek(part_id(part) + 3))).hash(&mut hs);
                (self.hover == Some(part), self.pressed == Some(part)).hash(&mut hs);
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
            let mut on_of = |on: bool| self.springs.get(part_id(part) + 3, on as u8 as f32);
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
                    self.small(c, x, y, on, hover, held, Glyph::Dark);
                }
                Part::Night => {
                    let on = on_of(Self::night_on());
                    self.small(c, x, y, on, hover, held, Glyph::NightShift);
                }
                Part::Airplane => {
                    let ap = self.reader.lists.lock().unwrap().airplane;
                    let on = on_of(ap);
                    self.small(c, x, y, on, hover, held, Glyph::Airplane);
                }
                Part::Record => {
                    let rec = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_default()).join("lumen-recording").exists();
                    let on = on_of(rec);
                    self.small(c, x, y, on, hover, held, Glyph::Record);
                }
                Part::Shot => self.small(c, x, y, 0.0, hover, held, Glyph::Screenshot),
                Part::Brightness => {
                    let polled = st.backlight.as_ref().map(|(cur, max, _)| *cur as f32 / (*max).max(1) as f32).unwrap_or(1.0);
                    let v = self.shown(part, polled);
                    self.slider(c, x, y, w, "Display", v, held, Glyph::Sun, hover);
                }
                Part::Sound => {
                    let polled = if st.muted { 0.0 } else { st.volume.unwrap_or(0.0) };
                    let v = self.shown(part, polled);
                    self.slider(c, x, y, w, if st.muted { "Sound (muted)" } else { "Sound" }, v, held, Glyph::Speaker, hover);
                }
                Part::SoundIcon => {}
                Part::Media => {
                    if let Some(n) = &now {
                        self.now_playing(c, x, y, w, hover, held, n);
                    }
                }
                Part::BatteryInfo => {
                    let (p, text) = self.battery_text();
                    if hover > 0.01 {
                        c.rounded_rect(x, y, w, BOTTOM_H, BOTTOM_H / 2.0, [1.0, 1.0, 1.0, 0.08 * hover]);
                    }
                    Glyph::Battery(p).draw(c, x + 22.0, y + BOTTOM_H / 2.0, [1.0, 1.0, 1.0, 0.85]);
                    c.text(&self.font, &fit(&self.font, &text, 12.5, w - 48.0), x + 40.0, y + BOTTOM_H / 2.0 + 4.5, 12.5, [1.0, 1.0, 1.0, 0.8]);
                }
                Part::Settings | Part::Lock | Part::PowerMenu => {
                    let r = BOTTOM_H / 2.0 - held * 1.5;
                    let (cx, cy) = (x + BOTTOM_H / 2.0, y + BOTTOM_H / 2.0);
                    c.circle(cx, cy, r, [1.0, 1.0, 1.0, 0.12 + 0.08 * hover]);
                    c.glass_rim(cx - r, cy - r, 2.0 * r, 2.0 * r, r, 0.45 + 0.3 * hover);
                    let g = match part {
                        Part::Settings => Glyph::Gear,
                        Part::Lock => Glyph::Lock,
                        _ => Glyph::Power,
                    };
                    g.draw(c, cx, cy, [1.0, 1.0, 1.0, 0.92]);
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
        changed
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
        if let Some((part @ (Part::Brightness | Part::Sound), px, py, pw)) = hit {
            let on_speaker = part == Part::Sound && x < px + TRACK_X + TRACK_H;
            if y >= py + TRACK_Y - 6.0 && !on_speaker {
                let f = Self::frac(x, px, pw);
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
        let f = Self::frac(x as f32, px, pw);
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

    fn damage(&self) -> Option<Vec<(f32, f32, f32, f32)>> {
        self.damage.clone()
    }

    fn animating(&self) -> bool {
        std::env::var_os("LUMEN_CC_MORPH_LOOP").is_some() || self.springs.moving() || self.pressed.is_some() || std::time::Instant::now() < self.expect_until || self.detail.as_ref().is_some_and(|d| d.drag.is_some() || d.busy.is_some())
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
        // A slider drag ends where the pointer is, even outside the slider.
        if let (Some(part @ (Part::Brightness | Part::Sound)), Some(_)) = (pressed, self.drag.take()) {
            if let Some(&(_, px, _, pw, _)) = layout().iter().find(|l| l.0 == part) {
                let f = Self::frac(x, px, pw);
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
        // Speaker icon at the left end of the sound track mutes.
        if part == Part::Sound && x < px + TRACK_X + TRACK_H && y >= py + TRACK_Y {
            part = Part::SoundIcon;
        }
        // Details: a tile's text side; a slider's title row; the bottom row's battery, power.
        let opens = match part {
            Part::Wifi | Part::Bluetooth => x > px + 52.0,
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
            // the buttons on the right; elsewhere: the player's window
            let from_right = px + pw - 8.0 - x;
            let method = if from_right < 0.0 {
                "Raise"
            } else if from_right < MEDIA_BTN {
                "Next"
            } else if from_right < 2.0 * MEDIA_BTN {
                "PlayPause"
            } else if from_right < 3.0 * MEDIA_BTN {
                "Previous"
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
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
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
        windows: Vec::new(),
        font,
        bold,
        st,
        hover: None,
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
    // Tests: LUMEN_CC_OPEN=wifi|bt|sound|display|energy|timers|power opens that detail.
    if let Some(m) = std::env::var("LUMEN_CC_OPEN").ok().and_then(|s| Module::from_name(&s)) {
        control.open_detail(m, (PAD, PAD, W - 2.0 * PAD, TILE_H));
        if let (Some(d), Some(px)) = (control.detail.as_mut(), std::env::var("LUMEN_CC_SCROLL").ok().and_then(|v| v.parse::<f32>().ok())) {
            d.scroll = px;
        }
        if let (Some(d), Ok(name)) = (control.detail.as_mut(), std::env::var("LUMEN_CC_BUSY")) {
            d.busy = Some((name, std::time::Instant::now(), false));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
    layer::run(control)
}
