//! lumen-control: a macOS Tahoe Control Center on glass, opened from the menu bar.
//!
//! Tiles: Wi-Fi, Bluetooth, Dark Mode, power mode; sliders: display brightness (through logind,
//! no root), sound (PipeWire via wpctl; the speaker icon mutes). Escape or clicking elsewhere
//! closes it.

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

const W: f32 = 340.0;
const PAD: f32 = 12.0;
const TILE_H: f32 = 64.0;
const SLIDER_H: f32 = 72.0;
const GAP: f32 = 10.0;

fn sh(cmd: &str) -> String {
    std::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// Tests set LUMEN_CC_DRY: nothing on the system changes, commands are only printed.
fn dry() -> bool {
    std::env::var_os("LUMEN_CC_DRY").is_some()
}

/// Work for the background thread: the UI thread never waits on a process or D-Bus.
enum Job {
    /// A shell command; a newer one with the same key replaces a waiting one (slider drags).
    Run(&'static str, String),
    Brightness(String, u32),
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
            };
            if seen.insert(key) {
                latest.push(j);
            }
        }
        for j in latest.into_iter().rev() {
            match j {
                Job::Run(_, cmd) => exec(&cmd),
                Job::Brightness(dev, v) => exec_brightness(&dev, v),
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
fn queue(job: Job) -> u64 {
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
    if let Some(tx) = WORKER.get() {
        let _ = tx.lock().unwrap().send((seq, job));
    }
    seq
}

/// Runs `cmd` on the worker thread. Commands sharing a `key` coalesce.
fn run_keyed(key: &'static str, cmd: &str) -> u64 {
    queue(Job::Run(key, cmd.to_string()))
}

fn run(cmd: &str) {
    run_keyed("cmd", cmd);
}

fn exec(cmd: &str) {
    if dry() {
        eprintln!("[dry] {cmd}");
        return;
    }
    let _ = std::process::Command::new("sh").arg("-c").arg(cmd).status();
}

#[derive(Default, Clone)]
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

fn exec_brightness(device: &str, value: u32) {
    if dry() {
        eprintln!("[dry] brightness {device} {value}");
        return;
    }
    let r = (|| -> zbus::Result<()> {
        let conn = zbus::blocking::Connection::system()?;
        conn.call_method(
            Some("org.freedesktop.login1"),
            "/org/freedesktop/login1/session/auto",
            Some("org.freedesktop.login1.Session"),
            "SetBrightness",
            &("backlight", device, value),
        )?;
        Ok(())
    })();
    if let Err(e) = r {
        eprintln!("brightness: {e}");
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Wifi,
    Bluetooth,
    Dark,
    Power,
    AirDrop,
    Focus,
    Brightness,
    Sound,
    SoundIcon,
    /// Now Playing (shown while a music player has a track).
    Media,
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

struct Control {
    font: Font,
    bold: Font,
    st: Status,
    hover: Option<Part>,
    /// The part the left button went down on.
    pressed: Option<Part>,
    /// A slider's value while it is dragged (wins over the polled status).
    drag: Option<f32>,
    /// When a dragged slider last reached the system (throttled).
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
}

fn part_id(p: Part) -> u64 {
    p as u64 * 10
}

/// Layout in logical px: (part, x, y, w, h).
fn layout() -> Vec<(Part, f32, f32, f32, f32)> {
    let half = (W - 2.0 * PAD - GAP) / 2.0;
    let mut v = Vec::new();
    let mut y = PAD;
    if MEDIA.load(std::sync::atomic::Ordering::Relaxed) {
        v.push((Part::Media, PAD, y, W - 2.0 * PAD, MEDIA_H));
        y += MEDIA_H + GAP;
    }
    v.push((Part::Wifi, PAD, y, half, TILE_H));
    v.push((Part::Bluetooth, PAD + half + GAP, y, half, TILE_H));
    y += TILE_H + GAP;
    v.push((Part::AirDrop, PAD, y, half, TILE_H));
    v.push((Part::Dark, PAD + half + GAP, y, half, TILE_H));
    y += TILE_H + GAP;
    v.push((Part::Focus, PAD, y, half, TILE_H));
    v.push((Part::Power, PAD + half + GAP, y, half, TILE_H));
    y += TILE_H + GAP;
    v.push((Part::Brightness, PAD, y, W - 2.0 * PAD, SLIDER_H));
    y += SLIDER_H + GAP;
    v.push((Part::Sound, PAD, y, W - 2.0 * PAD, SLIDER_H));
    v
}

fn height() -> f32 {
    layout().iter().map(|p| p.2 + p.4).fold(0.0, f32::max) + PAD
}

const TRACK_X: f32 = 16.0;
const TRACK_Y: f32 = 40.0;
const TRACK_H: f32 = 22.0;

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
    fn tile(&self, c: &mut Canvas, x: f32, y: f32, w: f32, on: f32, hover: f32, held: f32, glyph: &dyn Fn(&mut Canvas, f32, f32, [f32; 4]), title: &str, sub: &str) {
        // A glass platter that presses in while held.
        c.liquid_button(x, y, w, TILE_H, 20.0, hover, held);
        // Round icon button, blue when on (Tahoe); it swells a little while held.
        let (cx, cy) = (x + 12.0 + 18.0, y + TILE_H / 2.0);
        let r = 18.0 + held * 1.5;
        let circle = [1.0 - on, 1.0 - 0.52 * on, 1.0, 0.18 + 0.82 * on];
        let fg = [1.0, 1.0, 1.0, 0.9 + 0.1 * on];
        c.circle(cx, cy, r, circle);
        c.glass_rim(cx - r, cy - r, 2.0 * r, 2.0 * r, r, 0.5);
        glyph(c, cx, cy, fg);
        let tx = x + 12.0 + 36.0 + 10.0;
        let tw = w - (tx - x) - 8.0;
        c.text(&self.bold, &fit(&self.bold, title, 13.0, tw), tx, y + 28.0, 13.0, [1.0, 1.0, 1.0, 0.96]);
        c.text(&self.font, &fit(&self.font, sub, 11.5, tw), tx, y + 45.0, 11.5, [1.0, 1.0, 1.0, 0.6]);
    }

    /// A Tahoe Control Center slider: no knob; the whole track swells while held, and the
    /// end of the fill turns to glass.
    #[allow(clippy::too_many_arguments)]
    fn slider(&self, c: &mut Canvas, x: f32, y: f32, w: f32, title: &str, value: f32, held: f32, icon: &dyn Fn(&mut Canvas, f32, f32, [f32; 4])) {
        c.liquid_button(x, y, w, SLIDER_H, 20.0, 0.0, 0.0);
        c.text(&self.bold, title, x + 16.0, y + 26.0, 13.0, [1.0, 1.0, 1.0, 0.96]);
        let grow = held * 4.0;
        let (tx, ty, tw, th) = (x + TRACK_X - grow, y + TRACK_Y - grow / 2.0, w - 2.0 * TRACK_X + 2.0 * grow, TRACK_H + grow);
        c.rounded_rect(tx, ty, tw, th, th / 2.0, [1.0, 1.0, 1.0, 0.18]);
        let fill = (tw * value.clamp(0.0, 1.0)).max(th);
        c.rounded_rect(tx, ty, fill, th, th / 2.0, [1.0, 1.0, 1.0, 0.95]);
        icon(c, tx + 13.0 + grow / 2.0, ty + th / 2.0, [0.25, 0.25, 0.28, 1.0]);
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

// Small vector glyphs (macOS uses SF Symbols; these are simple stand-ins).
fn wifi_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    use std::f32::consts::PI;
    let (a0, a1) = (-PI * 0.75, -PI * 0.25);
    for r in [10.0f32, 6.5, 3.0] {
        c.arc(x, y + 5.0, r, a0, a1, 2.0, col);
    }
    c.circle(x, y + 5.0, 1.4, col);
}
fn airdrop_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    use std::f32::consts::PI;
    // Rings opening downwards around a dot, like the AirDrop symbol.
    for r in [9.5f32, 5.5] {
        c.arc(x, y, r, PI * 0.72, PI * 2.28, 1.8, col);
    }
    c.circle(x, y, 1.9, col);
}
fn bt_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    c.polyline(&[(x - 4.5, y - 4.0), (x + 4.5, y + 4.5), (x, y + 9.0), (x, y - 9.0), (x + 4.5, y - 4.5), (x - 4.5, y + 4.0)], 1.8, col);
}
fn moon_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    c.circle(x, y, 8.0, col);
    let bg = if col[0] > 0.95 && col[3] > 0.95 { [0.0, 0.48, 1.0, 1.0] } else { [0.32, 0.32, 0.34, 1.0] };
    c.circle(x + 4.5, y - 3.5, 7.0, bg);
}
/// Dark Mode as macOS draws it: a circle, its left half filled.
fn dark_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    c.ring(x, y, 8.0, 1.8, col);
    let mut pts = Vec::new();
    for i in 0..=16 {
        let a = std::f32::consts::FRAC_PI_2 + std::f32::consts::PI * i as f32 / 16.0;
        pts.push((x + 8.0 * a.cos(), y + 8.0 * a.sin()));
    }
    c.polygon(&pts, col);
}
fn bolt_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    c.polygon(&[(x + 2.0, y - 9.0), (x - 5.5, y + 1.5), (x - 0.5, y + 1.5), (x - 2.0, y + 9.0), (x + 5.5, y - 1.5), (x + 0.5, y - 1.5)], col);
}
fn sun_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    c.circle(x, y, 4.0, col);
    for k in 0..8 {
        let a = k as f32 * std::f32::consts::FRAC_PI_4;
        c.circle(x + a.cos() * 7.0, y + a.sin() * 7.0, 1.2, col);
    }
}
fn speaker_glyph(c: &mut Canvas, x: f32, y: f32, col: [f32; 4]) {
    use std::f32::consts::PI;
    c.polygon(&[(x - 7.0, y - 2.5), (x - 4.0, y - 2.5), (x, y - 6.0), (x, y + 6.0), (x - 4.0, y + 2.5), (x - 7.0, y + 2.5)], col);
    c.arc(x + 1.0, y, 4.0, -PI * 0.3, PI * 0.3, 1.4, col);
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

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, _w: u32, _h: u32) {
        if self.drag.is_none() {
            self.poll_status();
        }
        self.springs.frame();
        let st = self.st.clone();
        let st = &st;
        let now = self.media.now.lock().unwrap().clone();
        MEDIA.store(now.is_some(), std::sync::atomic::Ordering::Relaxed);
        for (part, x, y, w, _h) in layout() {
            let hover = self.springs.get(part_id(part) + 1, (self.hover == Some(part)) as u8 as f32);
            let held = self.springs.get(part_id(part) + 2, (self.pressed == Some(part)) as u8 as f32);
            let mut on_of = |on: bool| self.springs.get(part_id(part) + 3, on as u8 as f32);
            match part {
                Part::Wifi => {
                    let sub = if !st.wifi { "Off".to_string() } else if st.ssid.is_empty() { "Not connected".to_string() } else { st.ssid.clone() };
                    let on = on_of(st.wifi);
                    self.tile(c, x, y, w, on, hover, held, &wifi_glyph, "Wi-Fi", &sub);
                }
                Part::Bluetooth => {
                    let (on, sub) = match st.bluetooth {
                        Some(true) => (true, "On"),
                        Some(false) => (false, "Off"),
                        None => (false, "Unavailable"),
                    };
                    let on = on_of(on);
                    self.tile(c, x, y, w, on, hover, held, &bt_glyph, "Bluetooth", sub);
                }
                Part::Dark => {
                    let on = on_of(st.dark);
                    self.tile(c, x, y, w, on, hover, held, &dark_glyph, "Dark Mode", if st.dark { "On" } else { "Off" })
                }
                Part::Power => {
                    let sub = match st.power.as_str() {
                        "power-saver" => "Low Power",
                        "performance" => "High Power",
                        "balanced" => "Automatic",
                        _ => "Unavailable",
                    };
                    let on = on_of(st.power == "performance" || st.power == "power-saver");
                    self.tile(c, x, y, w, on, hover, held, &bolt_glyph, "Energy Mode", sub);
                }
                Part::AirDrop => {
                    let en = lumen_shell::localsend::enabled();
                    let on = on_of(en);
                    self.tile(c, x, y, w, on, hover, held, &airdrop_glyph, "AirDrop", if en { "Everyone" } else { "Receiving Off" });
                }
                Part::Focus => {
                    let on_ = lumen_shell::localsend::setting("focus").as_deref() == Some("on");
                    let on = on_of(on_);
                    self.tile(c, x, y, w, on, hover, held, &moon_glyph, "Focus", if on_ { "Do Not Disturb" } else { "Off" });
                }
                Part::Brightness => {
                    let polled = st.backlight.as_ref().map(|(cur, max, _)| *cur as f32 / (*max).max(1) as f32).unwrap_or(1.0);
                    let v = self.shown(part, polled);
                    self.slider(c, x, y, w, "Display", v, held, &sun_glyph);
                }
                Part::Sound => {
                    let polled = if st.muted { 0.0 } else { st.volume.unwrap_or(0.0) };
                    let v = self.shown(part, polled);
                    self.slider(c, x, y, w, if st.muted { "Sound (muted)" } else { "Sound" }, v, held, &speaker_glyph);
                }
                Part::SoundIcon => {}
                Part::Media => {
                    if let Some(n) = &now {
                        self.now_playing(c, x, y, w, hover, held, n);
                    }
                }
            }
        }
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let h = pos.and_then(|(x, y)| self.hit(x as f32, y as f32)).map(|h| h.0);
        let changed = h != self.hover;
        self.hover = h;
        changed
    }

    fn press(&mut self, x: f64, y: f64, _shell: &ShellModel) -> bool {
        let (x, y) = (x as f32, y as f32);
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

    fn animating(&self) -> bool {
        self.springs.moving() || self.pressed.is_some() || std::time::Instant::now() < self.expect_until
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        let (x, y) = (x as f32, y as f32);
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
        // Speaker icon at the left end of the sound track mutes.
        if part == Part::Sound && x < px + TRACK_X + TRACK_H && y >= py + TRACK_Y {
            part = Part::SoundIcon;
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
                _ctl.exit();
            }
            self.expect_until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
            return;
        }
        let frac = ((x - px - TRACK_X) / (pw - 2.0 * TRACK_X)).clamp(0.0, 1.0);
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
            Part::Power => {
                let next = match st.power.as_str() {
                    "balanced" => "performance",
                    "performance" => "power-saver",
                    _ => "balanced",
                };
                run(&format!("powerprofilesctl set {next}"));
            }
            // Slider presses on the track were handled as drags.
            Part::Brightness | Part::Sound => {
                let _ = (py, frac);
            }
            Part::SoundIcon => run("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle"),
            Part::AirDrop => {
                let en = lumen_shell::localsend::enabled();
                if !dry() {
                    lumen_shell::localsend::set_setting("airdrop", if en { "off" } else { "on" });
                }
            }
            Part::Focus => {
                let on = lumen_shell::localsend::setting("focus").as_deref() == Some("on");
                if !dry() {
                    lumen_shell::localsend::set_setting("focus", if on { "off" } else { "on" });
                }
            }
            Part::Media => {}
        }
        self.poll_status();
        self.expect_until = std::time::Instant::now() + std::time::Duration::from_millis(1500);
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
        // Others may change things (keys, other apps): keep in step. Not mid-drag: the polled
        // value would fight the pointer.
        if self.drag.is_none() {
            self.poll_status();
        }
        true
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_guard) = lumen_shell::single::toggle("lumen-control") else {
        return Ok(());
    };
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    lumen_shell::single::debug("lumen-control: fonts loaded");
    let worker = start_worker();
    let media = start_media();
    // Show at once: wait briefly for a first status, else start blank and fill in.
    let _ = worker.jobs.send((0, Job::Run("noop", "true".into())));
    // Show at once with the last known status; only the very first run waits for a read.
    let st = match Status::load_cache() {
        Some(st) => st,
        None => worker.status.recv_timeout(std::time::Duration::from_millis(200)).map(|s| s.1).unwrap_or_default(),
    };
    lumen_shell::single::debug("lumen-control: first status in (or timed out)");
    layer::run(Control { font, bold, st, hover: None, pressed: None, drag: None, worker, status_seq: 0, hold: Vec::new(), expect_until: std::time::Instant::now(), springs: Springs::default(), media, art: None })
}
