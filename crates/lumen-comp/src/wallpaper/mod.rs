//! The live wallpaper: GNOME's "Dithered Sun" drawn from code (a radial ramp fitted to the
//! picture, under the same chunky ordered dither), moving with the time of day and with the
//! music WetOwl Desk plays. See plans/live-wallpaper.md.
//!
//! Cheap by design: it never sets `animating` (that redraws at the panel's rate and drops the
//! blur cache). A timer ([tick]) decides when a new picture is due: about once a minute for the
//! time of day alone, 30–60 times a second only while music plays and the desktop is seen. Each
//! picture is one shader pass into the wallpaper texture the renderer already draws.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use smithay::backend::allocator::Fourcc;
use smithay::backend::renderer::gles::{GlesError, GlesRenderer, GlesTexProgram, GlesTexture, Uniform, UniformName, UniformType};
use smithay::backend::renderer::{Bind, Frame, ImportMem, Offscreen, Renderer, Texture};
use smithay::utils::{Buffer as BufferCoord, Physical, Rectangle, Size, Transform};

pub mod clock;
pub mod music;
mod shader;
mod stops;

use clock::Daylight;

/// The picture's square, its sun's centre and its dither cell, in its own px.
const SIDE: f32 = 4096.0;
const CENTRE: (f32, f32) = (2048.0, 2938.0);
const CELL: f32 = 8.0;
/// The ramp: this many texels over this many px of radius.
const RAMP_N: usize = 1024;
const RAMP_PX: f32 = 4096.0;
/// The dither's step per channel (0..255), night and day picture: fitted to the pictures'
/// grain (tools/wallpaper/fit.py, the residual's spread).
const Q_NIGHT: [f32; 3] = [16.0, 14.0, 14.0];
const Q_DAY: [f32; 3] = [32.0, 23.0, 27.0];
/// Motion without music: the rings' wave height (image px), one wave out every this many
/// seconds, drawn this many times a second (the dither's 8 px cells hide the steps). With
/// music the wave grows by up to FLOW_MUSIC.
const FLOW_IDLE: f32 = 26.0;
const FLOW_IDLE_SECS: f64 = 30.0;
const FLOW_MUSIC: f32 = 70.0;
const IDLE_FPS: f64 = 12.0;
/// The colours wander once round this often, at most HUE_SWING either way.
const HUE_SECS: f32 = 300.0;
const HUE_SWING: f32 = 0.22;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Daytime {
    /// From the sun's height where we are.
    Sun,
    /// Night picture when the desktop is dark, day picture when light.
    Scheme,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Battery {
    /// On battery as on mains.
    Full,
    /// 30 frames a second, the beat's breath only.
    Calm,
    /// No music on battery: the time of day only.
    Still,
}

/// `wall_*` settings.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// `wall_live = off`: a still picture (no music, no time of day after the first).
    pub live: bool,
    pub music: bool,
    /// How much the music moves it, 0..1.
    pub strength: f32,
    pub daytime: Daytime,
    pub location: Option<(f64, f64)>,
    pub battery: Battery,
    /// Frames a second while music plays on mains.
    pub fps: u32,
    /// `wall_motion`: the rings drift outward and the colours wander even without music
    /// (a few frames a second; on mains, or on battery when `wall_battery = full`).
    pub motion: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config { live: true, music: true, strength: 0.5, daytime: Daytime::Sun, location: None, battery: Battery::Calm, fps: 60, motion: true }
    }
}

/// One `key = value` line of settings.conf; false when the key isn't the wallpaper's.
pub fn parse_key(c: &mut Config, k: &str, v: &str) -> bool {
    let flag = |v: &str| matches!(v, "true" | "yes" | "on" | "1");
    match k {
        "wall_live" => c.live = flag(v),
        "wall_music" => c.music = flag(v),
        "wall_strength" => c.strength = v.parse::<f32>().unwrap_or(0.5).clamp(0.0, 1.0),
        "wall_daytime" => c.daytime = if v == "sun" { Daytime::Sun } else { Daytime::Scheme },
        "wall_battery" => {
            c.battery = match v {
                "full" => Battery::Full,
                "still" => Battery::Still,
                _ => Battery::Calm,
            }
        }
        "wall_motion" => c.motion = flag(v),
        "wall_fps" => c.fps = v.parse::<u32>().unwrap_or(60).clamp(10, 120),
        "location" => {
            c.location = v.split_once(',').and_then(|(a, b)| Some((a.trim().parse().ok()?, b.trim().parse().ok()?)));
        }
        _ => return false,
    }
    true
}

/// Which sun `wallpaper = …` asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Variant {
    /// Day or night by the clock (or the colour scheme).
    Auto,
    Day,
    Night,
}

/// The sun `wallpaper` names: `sun`, `sun:day`, `sun:night`, or `gnome` while GNOME's own is
/// Dithered Sun. None: a picture from a file.
pub fn variant(wallpaper: Option<&std::path::Path>) -> Option<Variant> {
    match wallpaper?.to_str()? {
        "sun" => Some(Variant::Auto),
        "sun:day" => Some(Variant::Day),
        "sun:night" => Some(Variant::Night),
        "gnome" if host().gnome_is_sun => Some(Variant::Auto),
        _ => None,
    }
}

/// What the desktop around us is like, looked at now and then (it costs process spawns).
#[derive(Clone, Copy, Debug)]
struct Host {
    gnome_is_sun: bool,
    dark: bool,
    mains: bool,
    saver: bool,
    at: Option<Instant>,
}

static HOST: Mutex<Host> = Mutex::new(Host { gnome_is_sun: false, dark: true, mains: true, saver: false, at: None });

fn host() -> Host {
    let mut h = HOST.lock().unwrap_or_else(|e| e.into_inner());
    if h.at.is_none_or(|t| t.elapsed() > Duration::from_secs(30)) {
        let gs = |schema: &str, key: &str| {
            std::process::Command::new("gsettings")
                .args(["get", schema, key])
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().trim_matches('\'').to_string())
                .unwrap_or_default()
        };
        h.dark = gs("org.gnome.desktop.interface", "color-scheme").contains("dark");
        let uri = gs("org.gnome.desktop.background", if h.dark { "picture-uri-dark" } else { "picture-uri" });
        h.gnome_is_sun = uri.contains("dithered-sun");
        let (mains, saver) = power();
        h.mains = mains;
        h.saver = saver;
        h.at = Some(Instant::now());
    }
    *h
}

/// On mains, and whether the machine wants to save power (power-saver profile, or a battery
/// under 20 %).
fn power() -> (bool, bool) {
    let mut mains = None;
    let mut low = false;
    if let Ok(dir) = std::fs::read_dir("/sys/class/power_supply") {
        for e in dir.flatten() {
            let p = e.path();
            let read = |f: &str| std::fs::read_to_string(p.join(f)).map(|s| s.trim().to_string()).unwrap_or_default();
            match read("type").as_str() {
                "Mains" => mains = Some(mains.unwrap_or(false) || read("online") == "1"),
                "Battery" => low |= read("capacity").parse::<u32>().is_ok_and(|c| c < 20) && read("status") != "Charging",
                _ => {}
            }
        }
    }
    let profile = std::fs::read_to_string("/sys/firmware/acpi/platform_profile").unwrap_or_default();
    let saver = matches!(profile.trim(), "low-power" | "quiet");
    let mains = mains.unwrap_or(true);
    (mains, !mains && (saver || low))
}

/// The time-of-day picture: everything that goes into the ramp and the sun's place.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    pub light: Daylight,
}

impl Look {
    /// Equal to the eye (the ramp's 8 bits): no new picture needed.
    fn key(&self) -> [i32; 4] {
        let l = &self.light;
        [(l.day * 400.0) as i32, (l.golden * 200.0) as i32, (l.blue * 200.0) as i32, l.sink as i32]
    }
}

struct Live {
    music: Option<Arc<Mutex<music::Source>>>,
    /// Bumped when a new picture is due.
    frame: u64,
    look: Look,
    look_gen: u64,
    /// The music's presence, eased 0..1 (it fades in and out over ~1.5 s).
    amount: f32,
    playing: bool,
    calm: bool,
    strength: f32,
    last: Instant,
    /// The rings' outward flow: phase (radians) and height (image px), and the colours'
    /// wander (radians of hue), all eased so nothing jumps.
    flow: f64,
    flow_amp: f32,
    hue: f32,
    /// A hue kick (radians) that decays: the drop's.
    kick: f32,
}

static LIVE: Mutex<Option<Live>> = Mutex::new(None);

fn daylight(variant: Variant, cfg: &Config, h: &Host) -> Daylight {
    match variant {
        Variant::Day => Daylight::DAY,
        Variant::Night => Daylight::NIGHT,
        Variant::Auto if cfg.daytime == Daytime::Sun => {
            let (lat, lon) = cfg.location.unwrap_or_else(clock::default_location);
            Daylight::at(clock::elevation(lat, lon, clock::now_unix()))
        }
        Variant::Auto => {
            if h.dark {
                Daylight::NIGHT
            } else {
                Daylight::DAY
            }
        }
    }
}

/// The wallpaper's clock: called by a timer; returns when to be called again. Asks for a
/// redraw only when the picture changes.
pub fn tick(state: &mut crate::Lumen) -> Duration {
    let idle = Duration::from_secs(1);
    let Some(variant) = variant(state.config.wallpaper.as_deref()) else {
        *LIVE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Duration::from_secs(2);
    };
    let cfg = state.settings.current.wall.clone();
    let h = host();
    let mut g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let fresh = g.is_none();
    let live = g.get_or_insert_with(|| Live {
        music: None,
        frame: 1,
        look: Look { light: daylight(variant, &cfg, &h) },
        look_gen: 1,
        amount: 0.0,
        playing: false,
        calm: false,
        strength: cfg.strength,
        last: Instant::now(),
        flow: 0.0,
        flow_amp: 0.0,
        hue: 0.0,
        kick: 0.0,
    });
    let dt = live.last.elapsed().as_secs_f32().min(0.5);
    live.last = Instant::now();
    let mut due = fresh;
    // time of day (a still wallpaper keeps the first)
    if cfg.live || fresh {
        let look = Look { light: daylight(variant, &cfg, &h) };
        if look.key() != live.look.key() {
            live.look = look;
            live.look_gen += 1;
            due = true;
        }
    }
    // music: only while live, wanted, allowed by the power policy and seen
    let still = !cfg.live || (!h.mains && (cfg.battery == Battery::Still || h.saver));
    if cfg.music && !still && live.music.is_none() {
        live.music = Some(music::listen(|| {}));
    }
    // a full-screen or zoomed window hides the wallpaper (the menu bar strip shows only frost)
    let seen = !state.lock.is_locked() && state.space.outputs().any(|o| !state.fullscreen_on(o) && !state.maximized_on(o));
    let playing = !still && seen && cfg.music && live.music.as_ref().is_some_and(|m| m.lock().unwrap_or_else(|e| e.into_inner()).playing());
    live.playing = playing;
    live.calm = !h.mains && cfg.battery != Battery::Full;
    live.strength = cfg.strength;
    let target = if playing { 1.0 } else { 0.0 };
    let was = live.amount;
    live.amount += (target - live.amount).clamp(-dt / 1.5, dt / 1.5);
    if live.amount > 0.0 || was > 0.0 {
        due = true;
    }
    // motion: the rings flow outward, the colours wander; with WetOwl a wave a bar
    let moving = cfg.live && cfg.motion && seen && !h.saver && (h.mains || cfg.battery == Battery::Full);
    let source = live.music.as_ref().filter(|_| playing).map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone());
    let (speed, height) = match &source {
        Some(music::Source::Desk(t)) => {
            let m = t.moment(music::now_ms());
            (std::f64::consts::TAU * 1000.0 / (4.0 * m.period.max(150.0)), FLOW_IDLE + FLOW_MUSIC * live.strength * (0.4 + m.energy as f32))
        }
        Some(music::Source::Other { .. }) => (std::f64::consts::TAU / 9.0, FLOW_IDLE + 0.6 * FLOW_MUSIC * live.strength),
        _ => (std::f64::consts::TAU / FLOW_IDLE_SECS, FLOW_IDLE),
    };
    let height = if moving { height } else { 0.0 };
    let was_amp = live.flow_amp;
    live.flow_amp += (height - live.flow_amp).clamp(-dt * 30.0, dt * 30.0);
    if live.flow_amp > 0.0 {
        live.flow = (live.flow + speed * dt as f64) % (std::f64::consts::TAU * 1000.0);
        live.hue = (live.hue + dt * std::f32::consts::TAU / HUE_SECS) % std::f32::consts::TAU;
    }
    if let Some(music::Source::Desk(t)) = &source {
        let m = t.moment(music::now_ms());
        if m.since_drop.is_some_and(|s| s < 0.25) {
            live.kick = 0.35;
        }
    }
    live.kick *= (-dt / 3.0).exp();
    if live.kick < 0.005 {
        live.kick = 0.0;
    }
    if live.flow_amp > 0.0 || was_amp > 0.0 || live.kick > 0.0 {
        due = true;
    }
    let fps = if live.calm { cfg.fps.min(30) } else { cfg.fps };
    let next = if live.amount > 0.0 || playing {
        Duration::from_secs_f64(1.0 / fps as f64)
    } else if live.flow_amp > 0.0 {
        Duration::from_secs_f64(1.0 / IDLE_FPS)
    } else {
        idle
    };
    if due {
        live.frame += 1;
        drop(g);
        state.queue_redraw();
    }
    next
}

/// Everything one picture is drawn from.
#[derive(Clone, Copy, Debug)]
pub struct Params {
    pub look: Look,
    pub look_gen: u64,
    pub sun: [f32; 3],
    pub q: [f32; 3],
    pub fx1: [f32; 4],
    pub fx2: [f32; 4],
    pub tint: [f32; 4],
    /// Flow phase (radians), flow height (image px), hue turn (radians), -.
    pub fx3: [f32; 4],
}

impl Params {
    pub fn still(look: Look) -> Params {
        let d = look.light.day;
        let q = [0, 1, 2].map(|i| Q_NIGHT[i] + (Q_DAY[i] - Q_NIGHT[i]) * d);
        Params {
            look,
            look_gen: 0,
            sun: [CENTRE.0, CENTRE.1 + look.light.sink, 1.0],
            q,
            fx1: [0.0; 4],
            fx2: [0.0, 0.0, 1.0, 0.0],
            tint: [1.0, 1.0, 1.0, 0.0],
            fx3: [0.0; 4],
        }
    }
}

/// The picture due now (its frame number and what to draw it from).
pub fn current() -> Option<(u64, Params)> {
    let g = LIVE.lock().unwrap_or_else(|e| e.into_inner());
    let live = g.as_ref()?;
    let mut p = Params::still(live.look);
    p.look_gen = live.look_gen;
    if live.flow_amp > 0.0 || live.kick > 0.0 {
        let swing = HUE_SWING * (live.flow_amp / FLOW_IDLE).min(1.0);
        p.fx3 = [(live.flow % std::f64::consts::TAU) as f32, live.flow_amp, swing * live.hue.sin() + live.kick, 0.0];
    }
    if live.amount > 0.0 {
        let source = live.music.as_ref().map(|m| m.lock().unwrap_or_else(|e| e.into_inner()).clone()).unwrap_or_default();
        music_fx(&mut p, &source, live.amount * live.strength * 2.0, live.calm);
    }
    Some((live.frame, p))
}

fn smoothstep(a: f32, b: f32, x: f32) -> f32 {
    let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// What the music does to the picture now. `k` = presence × strength (1 = the default).
fn music_fx(p: &mut Params, source: &music::Source, k: f32, calm: bool) {
    let rgb = |c: u32| [((c >> 16) & 255) as f32 / 255.0, ((c >> 8) & 255) as f32 / 255.0, (c & 255) as f32 / 255.0];
    match source {
        music::Source::Silent => {}
        music::Source::Other { tint } => {
            // no beats: a slow breath, the cover's colour in the mid rings
            let t = music::now_ms() / 1000.0;
            p.fx1[0] = k * 0.012 * (0.5 + 0.5 * (t * std::f64::consts::TAU * 0.2).sin() as f32);
            if let Some(c) = tint {
                let c = rgb(*c);
                p.tint = [c[0], c[1], c[2], 0.4 * k.min(1.0)];
            }
        }
        music::Source::Desk(t) => {
            let m = t.moment(music::now_ms());
            let beat_ms = (m.beat_phase * m.period) as f32;
            // the beat: a quick swell, then a decay over most of the beat
            let attack = 30.0;
            let env = if beat_ms < attack { beat_ms / attack } else { (-(beat_ms - attack) / (0.35 * m.period as f32)).exp() };
            let half = if m.breakdown { 0.5 } else { 1.0 };
            let accent = if m.downbeat { 1.6 } else { 1.0 };
            p.fx1[0] = k * 0.02 * env * accent * half * (0.5 + m.energy as f32);
            if let Some(c) = m.tint {
                let c = rgb(c);
                p.tint = [c[0], c[1], c[2], 0.35 * k.min(1.0)];
            }
            if m.breakdown {
                p.fx2[2] = 1.0 - 0.2 * k.min(1.0);
            }
            if calm {
                return;
            }
            // the build: rings draw in toward the core, colour rises
            let build = match m.drop_in {
                Some(d) if d > 0.0 && d <= 16.0 => 1.0 - d as f32 / 16.0,
                _ if m.build => 0.4,
                _ => 0.0,
            };
            p.fx1[1] = k * 0.1 * build;
            p.fx2[2] += 0.15 * k.min(1.0) * build;
            // a ripple out through the rings at the start of every 8-bar phrase
            if m.bar.rem_euclid(8) == 0 {
                p.fx1[2] = m.bar_phase as f32 * 3600.0;
                p.fx1[3] = k * 1.8 * (1.0 - m.bar_phase as f32);
            }
            // the drop: one bright ring out from the core, and the core flares
            if let Some(s) = m.since_drop.filter(|s| *s < 8.0) {
                let s = s as f32;
                p.fx2[0] = s / 6.0 * 3800.0;
                p.fx2[1] = k * 0.35 * (1.0 - s / 6.0).max(0.0);
                p.fx2[3] = k * 0.25 * (-s / 2.0).exp();
            }
        }
    }
}

/// The ramp for `look`: RAMP_N RGBA texels over RAMP_PX px of radius. Alpha: how much the
/// mid rings take the record's colour.
pub fn ramp(look: &Look) -> Vec<u8> {
    let l = &look.light;
    let mut out = Vec::with_capacity(RAMP_N * 4);
    for i in 0..RAMP_N {
        let r = i as f32 / (RAMP_N - 1) as f32 * RAMP_PX;
        let n = oklab(sample(stops::NIGHT, r));
        let d = oklab(sample(stops::DAY, r));
        // Night comes in from the outside: the sky darkens first, the sun last (an even
        // blend would pass every ring through brown).
        let w = (r / 3000.0).min(1.0);
        let local = smoothstep(0.0, 1.0, (l.day - 0.55 * w) / 0.45);
        let mut lab = [0, 1, 2].map(|j| n[j] + (d[j] - n[j]) * local);
        let mut c = linear_srgb(lab);
        // the sun itself sets through ember red, not through grey
        let ember_k = (1.0 - (2.0 * local - 1.0).powi(2)).max(0.0).sqrt() * (1.0 - smoothstep(0.08, 0.4, w));
        if ember_k > 0.0 {
            let ember = [1.0, 0.16, 0.035];
            let bright = (c[0] + c[1] + c[2]) / 3.0;
            let e = ember.map(|v| v * (0.35 + 0.65 * bright).min(1.0));
            c = [0, 1, 2].map(|j| c[j] + (e[j] - c[j]) * 0.75 * ember_k);
        }
        // golden hour: a sunset's colours, gold at the sun, coral, rose at the edge
        if l.golden > 0.0 {
            let gold = [1.0, 0.64, 0.19];
            let coral = [1.0, 0.21, 0.16];
            let violet = [0.62, 0.12, 0.30];
            let sunset: [f32; 3] = if w < 0.5 {
                let t = w / 0.5;
                [0, 1, 2].map(|j| gold[j] + (coral[j] - gold[j]) * t)
            } else {
                let t = (w - 0.5) / 0.5;
                [0, 1, 2].map(|j| coral[j] + (violet[j] - coral[j]) * t)
            };
            // the sky and the outer rings; the sun has its ember
            let g = 0.38 * l.golden * smoothstep(0.15, 0.45, w);
            c = [0, 1, 2].map(|j| c[j] + (sunset[j] - c[j]) * g);
        }
        // blue hour: the field goes deep blue-violet
        if l.blue > 0.0 {
            let w = 0.5 * l.blue * smoothstep(1500.0, 2600.0, r);
            let indigo = [0.022, 0.014, 0.10];
            c = [0, 1, 2].map(|j| c[j] + (indigo[j] - c[j]) * w);
        }
        lab = oklab_from_linear(c);
        let s = srgb_from_oklab(lab);
        let mid = smoothstep(400.0, 900.0, r) * (1.0 - smoothstep(1800.0, 2600.0, r));
        out.extend_from_slice(&[s[0], s[1], s[2], (mid * 255.0) as u8]);
    }
    out
}

fn sample(stops: &[(f32, [f32; 3])], r: f32) -> [f32; 3] {
    let i = stops.partition_point(|s| s.0 <= r);
    if i == 0 {
        return stops[0].1;
    }
    if i >= stops.len() {
        return stops[stops.len() - 1].1;
    }
    let (a, b) = (stops[i - 1], stops[i]);
    let t = (r - a.0) / (b.0 - a.0).max(1e-3);
    [0, 1, 2].map(|j| a.1[j] + (b.1[j] - a.1[j]) * t)
}

fn to_linear(v: f32) -> f32 {
    let v = (v / 255.0).clamp(0.0, 1.0);
    if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
}

fn to_srgb(v: f32) -> u8 {
    let v = v.clamp(0.0, 1.0);
    let s = if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 };
    (s * 255.0).round() as u8
}

fn oklab_from_linear(c: [f32; 3]) -> [f32; 3] {
    let l = 0.412_221_47 * c[0] + 0.536_332_55 * c[1] + 0.051_445_995 * c[2];
    let m = 0.211_903_5 * c[0] + 0.680_699_5 * c[1] + 0.107_396_96 * c[2];
    let s = 0.088_302_46 * c[0] + 0.281_718_85 * c[1] + 0.629_978_7 * c[2];
    let (l, m, s) = (l.max(0.0).cbrt(), m.max(0.0).cbrt(), s.max(0.0).cbrt());
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

fn oklab(srgb: [f32; 3]) -> [f32; 3] {
    oklab_from_linear(srgb.map(to_linear))
}

fn linear_srgb(lab: [f32; 3]) -> [f32; 3] {
    let l = lab[0] + 0.396_337_78 * lab[1] + 0.215_803_76 * lab[2];
    let m = lab[0] - 0.105_561_346 * lab[1] - 0.063_854_17 * lab[2];
    let s = lab[0] - 0.089_484_18 * lab[1] - 1.291_485_5 * lab[2];
    let (l, m, s) = (l * l * l, m * m * m, s * s * s);
    [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ]
}

fn srgb_from_oklab(lab: [f32; 3]) -> [u8; 3] {
    linear_srgb(lab).map(to_srgb)
}

fn bayer(x: f32, y: f32) -> f32 {
    let b2 = |x: f32, y: f32| {
        let (x, y) = (x.rem_euclid(2.0), y.rem_euclid(2.0));
        (x * 0.5 + y * y * 0.75).fract()
    };
    b2(x, y) + b2((x * 0.5).floor(), (y * 0.5).floor()) * 0.25
}

/// The shader's twin on the CPU (the lock screen's copy and the wallpaper colour), without
/// the music.
pub fn shade(w: u32, h: u32, p: &Params, ramp: &[u8]) -> image::RgbaImage {
    let k = (w as f32 / SIDE).max(h as f32 / SIDE);
    image::RgbaImage::from_fn(w, h, |x, y| {
        let ix = (x as f32 + 0.5 - 0.5 * w as f32) / k + SIDE / 2.0;
        let iy = (y as f32 + 0.5 - 0.5 * h as f32) / k + SIDE / 2.0;
        let (cx, cy) = ((ix / CELL).floor(), (iy / CELL).floor());
        let r = (((cx + 0.5) * CELL - p.sun[0]).powi(2) + ((cy + 0.5) * CELL - p.sun[1]).powi(2)).sqrt() * p.sun[2];
        let f = (r / RAMP_PX).clamp(0.0, 1.0) * (RAMP_N - 1) as f32;
        let (i0, t) = (f.floor() as usize, f.fract());
        let i1 = (i0 + 1).min(RAMP_N - 1);
        let t0 = bayer(cy, cx) + 1.0 / 32.0;
        let px = [0, 1, 2].map(|j| {
            let c = ramp[i0 * 4 + j] as f32 * (1.0 - t) + ramp[i1 * 4 + j] as f32 * t;
            ((c / p.q[j] + t0).floor() * p.q[j]).clamp(0.0, 255.0) as u8
        });
        image::Rgba([px[0], px[1], px[2], 255])
    })
}

/// The GPU side, one per output's pipeline: the program, the ramp, the picture.
#[derive(Default)]
pub struct Target {
    program: Option<GlesTexProgram>,
    ramp: Option<(u64, GlesTexture)>,
    tex: Option<GlesTexture>,
    size: Size<i32, Physical>,
    /// The frame drawn last (0: none): the blur under glass is current while this holds.
    pub drawn: u64,
    /// The look the lock screen's copy and the wallpaper colour were made for.
    copied: u64,
}

impl Target {
    /// The picture for an output of `size`, drawn again when a new frame is due.
    pub fn picture(&mut self, renderer: &mut GlesRenderer, size: Size<i32, Physical>) -> Option<GlesTexture> {
        let (frame, p) = current()?;
        if self.size != size {
            self.tex = None;
            self.size = size;
        }
        if self.tex.is_some() && frame == self.drawn {
            return self.tex.clone();
        }
        match self.draw(renderer, size, &p) {
            Ok(()) => self.drawn = frame,
            Err(e) => {
                tracing::warn!("live wallpaper: {e:?}");
                return None;
            }
        }
        if self.copied != p.look_gen {
            self.copied = p.look_gen;
            copy_out(size, Params::still(p.look));
        }
        self.tex.clone()
    }

    fn draw(&mut self, renderer: &mut GlesRenderer, size: Size<i32, Physical>, p: &Params) -> Result<(), GlesError> {
        if self.program.is_none() {
            let u = [
                UniformName::new("u_size", UniformType::_2f),
                UniformName::new("u_map", UniformType::_4f),
                UniformName::new("u_sun", UniformType::_3f),
                UniformName::new("u_q", UniformType::_3f),
                UniformName::new("u_fx1", UniformType::_4f),
                UniformName::new("u_fx2", UniformType::_4f),
                UniformName::new("u_tint", UniformType::_4f),
                UniformName::new("u_fx3", UniformType::_4f),
            ];
            self.program = Some(renderer.compile_custom_texture_shader(shader::SUN, &u)?);
        }
        if self.ramp.as_ref().is_none_or(|(g, _)| *g != p.look_gen) {
            let bytes = ramp(&p.look);
            let t = renderer.import_memory(&bytes, Fourcc::Abgr8888, Size::<i32, BufferCoord>::from((RAMP_N as i32, 1)), false)?;
            self.ramp = Some((p.look_gen, t));
        }
        if self.tex.is_none() {
            self.tex = Some(Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, Size::<i32, BufferCoord>::from((size.w.max(1), size.h.max(1))))?);
        }
        let (Some(program), Some((_, ramp)), Some(tex)) = (self.program.as_ref(), self.ramp.as_ref(), self.tex.as_mut()) else {
            return Ok(());
        };
        let k = (size.w as f32 / SIDE).max(size.h as f32 / SIDE);
        let uniforms = [
            Uniform::new("u_size", [size.w as f32, size.h as f32]),
            Uniform::new("u_map", [k, CELL, RAMP_PX, 0.0]),
            Uniform::new("u_sun", p.sun),
            Uniform::new("u_q", p.q),
            Uniform::new("u_fx1", p.fx1),
            Uniform::new("u_fx2", p.fx2),
            Uniform::new("u_tint", p.tint),
            Uniform::new("u_fx3", p.fx3),
        ];
        let ramp_size = ramp.size().to_f64();
        let mut fb = renderer.bind(tex)?;
        let mut frame = renderer.render(&mut fb, size, Transform::Normal)?;
        let dst = Rectangle::<i32, Physical>::from_size(size);
        frame.render_texture_from_to(ramp, Rectangle::from_size(ramp_size), dst, &[dst], &[], Transform::Normal, 1.0, Some(program), &uniforms)?;
        let _ = frame.finish()?;
        Ok(())
    }
}

/// The still picture on the CPU, off the frame: the wallpaper colour for glass borders and
/// the lock screen's copy (`$XDG_RUNTIME_DIR/lumen/wallpaper.png`).
fn copy_out(size: Size<i32, Physical>, p: Params) {
    let _ = std::thread::Builder::new().name("wall-copy".into()).spawn(move || {
        let r = ramp(&p.look);
        crate::glass::set_wallpaper_colour(&shade(64, 64, &p, &r));
        let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::PathBuf::from(d).join("lumen")) else {
            return;
        };
        let img = shade(size.w.max(1) as u32, size.h.max(1) as u32, &p, &r);
        let _ = std::fs::create_dir_all(&dir);
        let tmp = dir.join("wallpaper.png.tmp");
        if img.save_with_format(&tmp, image::ImageFormat::Png).is_ok() {
            let _ = std::fs::rename(&tmp, dir.join("wallpaper.png"));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_parse() {
        let mut c = Config::default();
        assert!(parse_key(&mut c, "wall_music", "off"));
        assert!(!c.music);
        assert!(parse_key(&mut c, "wall_motion", "off"));
        assert!(!c.motion);
        assert!(parse_key(&mut c, "location", "48.8, 9.2"));
        assert_eq!(c.location, Some((48.8, 9.2)));
        assert!(!parse_key(&mut c, "frost", "5"));
    }

    #[test]
    fn ramp_ends_are_the_pictures() {
        // night at noon/midnight: the ramp is the fitted night picture's colours
        let r = ramp(&Look { light: Daylight::NIGHT });
        let field = &r[(RAMP_N - 1) * 4..RAMP_N * 4 - 1];
        let want = sample(stops::NIGHT, RAMP_PX);
        for j in 0..3 {
            assert!((field[j] as f32 - want[j]).abs() <= 1.5, "{field:?} {want:?}");
        }
        let d = ramp(&Look { light: Daylight::DAY });
        let core = &d[0..3];
        assert!(core.iter().all(|&v| v > 240), "{core:?}");
    }

    #[test]
    fn bayer_matches_the_matrix() {
        let m = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
        for y in 0..4 {
            for x in 0..4 {
                assert_eq!((bayer(x as f32, y as f32) * 16.0).round() as i32, m[y][x]);
            }
        }
    }
}
