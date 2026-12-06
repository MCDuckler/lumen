//! Volume / brightness / keyboard-light keys and their HUD: a small glass pill at the top right,
//! under the menu bar (where macOS Tahoe shows it), with an icon and a level bar. The keys are
//! handled here so they work everywhere; the system calls run on a worker thread so a slow
//! wpctl or D-Bus never stalls a frame.

use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use smithay::reexports::calloop::{channel, EventLoop};
use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};

use crate::{CalloopData, Lumen};

pub const W: f32 = 260.0;
pub const H: f32 = 48.0;
pub const TOP: f32 = 38.0;
pub const RIGHT: f32 = 10.0;
/// How long it stays after the last key, then how long it fades.
const HOLD: Duration = Duration::from_millis(1400);
const FADE: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    Volume,
    Brightness,
    Keyboard,
}

#[derive(Debug, Clone, Copy)]
pub enum Job {
    Volume(i32),
    Mute,
    Brightness(i32),
    Keyboard(i32),
    /// A media key: an MPRIS method (PlayPause, Next, Previous, Stop) for the player showing.
    Media(&'static str),
}

#[derive(Debug, Clone, Copy)]
pub struct Level {
    pub kind: Kind,
    pub level: f32,
    pub muted: bool,
}

#[derive(Debug)]
pub struct Osd {
    pub shown: Level,
    pub since: Instant,
}

impl Osd {
    /// 1 while held, fading to 0; None once gone.
    pub fn alpha(&self) -> Option<f32> {
        let t = self.since.elapsed();
        if t < HOLD {
            Some(1.0)
        } else if t < HOLD + FADE {
            let k = (t - HOLD).as_secs_f32() / FADE.as_secs_f32();
            Some(1.0 - k * k)
        } else {
            None
        }
    }
}

/// What the HUD shows; equal looks share a texture.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Look {
    pub kind: Kind,
    pub level_milli: u32,
    pub muted: bool,
    pub scale_milli: u32,
}

/// Starts the worker; its results come back on the event loop.
pub fn start(event_loop: &mut EventLoop<CalloopData>) -> mpsc::Sender<Job> {
    let (jobs, rx) = mpsc::channel::<Job>();
    let (tx, results) = channel::channel::<Level>();
    let _ = event_loop.handle().insert_source(results, |ev, _, data| {
        if let channel::Event::Msg(level) = ev {
            data.state.osd = Some(Osd { shown: level, since: Instant::now() });
            data.state.queue_redraw();
        }
    });
    std::thread::Builder::new()
        .name("lumen-osd".into())
        .spawn(move || {
            while let Ok(job) = rx.recv() {
                if let Some(level) = run(job) {
                    let _ = tx.send(level);
                }
            }
        })
        .ok();
    jobs
}

fn sh(cmd: &str) -> String {
    std::process::Command::new("sh")
        .args(["-c", cmd])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn dry() -> bool {
    std::env::var_os("LUMEN_OSD_DRY").is_some()
}

/// A sysfs light (backlight or LED): (path, current, max).
fn light(class: &str, filter: impl Fn(&str) -> bool) -> Option<(std::path::PathBuf, u32, u32)> {
    let mut entries: Vec<_> = std::fs::read_dir(format!("/sys/class/{class}")).ok()?.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    entries.into_iter().find_map(|e| {
        let name = e.file_name().to_string_lossy().into_owned();
        if !filter(&name) {
            return None;
        }
        let p = e.path();
        let cur = std::fs::read_to_string(p.join("brightness")).ok()?.trim().parse().ok()?;
        let max = std::fs::read_to_string(p.join("max_brightness")).ok()?.trim().parse().ok()?;
        Some((p, cur, max))
    })
}

/// Sets a light through logind (no root needed for the active session's user).
fn set_light(class: &str, path: &std::path::Path, value: u32) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if dry() {
        eprintln!("[osd dry] {class} {name} = {value}");
        return;
    }
    let _ = std::process::Command::new("busctl")
        .args([
            "call",
            "org.freedesktop.login1",
            "/org/freedesktop/login1/session/auto",
            "org.freedesktop.login1.Session",
            "SetBrightness",
            "ssu",
            class,
            &name,
            &value.to_string(),
        ])
        .status();
}

/// 16 steps, as on macOS.
fn step(cur: u32, max: u32, dir: i32, floor: u32) -> u32 {
    let n = (cur as f32 / max.max(1) as f32 * 16.0).round() as i32;
    let n = (n + dir).clamp(0, 16);
    ((n as f32 / 16.0 * max as f32).round() as u32).max(floor).min(max)
}

fn run(job: Job) -> Option<Level> {
    match job {
        Job::Volume(_) | Job::Mute if dry() => {
            // Tests: a pretend volume in 16ths, starting at half.
            use std::sync::atomic::{AtomicI32, Ordering};
            static VOL: AtomicI32 = AtomicI32::new(8);
            let d = if let Job::Volume(d) = job { d } else { 0 };
            let v = (VOL.load(Ordering::Relaxed) + d).clamp(0, 16);
            VOL.store(v, Ordering::Relaxed);
            eprintln!("[osd dry] volume {v}/16");
            Some(Level { kind: Kind::Volume, level: v as f32 / 16.0, muted: matches!(job, Job::Mute) })
        }
        Job::Media(method) => {
            if dry() {
                eprintln!("[osd dry] media {method}");
            }
            lumen_shell::mpris::key(method);
            None
        }
        Job::Volume(dir) => {
            let sign = if dir > 0 { "+" } else { "-" };
            sh(&format!("wpctl set-mute @DEFAULT_AUDIO_SINK@ 0; wpctl set-volume -l 1.0 @DEFAULT_AUDIO_SINK@ 6.25%{sign}"));
            volume()
        }
        Job::Mute => {
            sh("wpctl set-mute @DEFAULT_AUDIO_SINK@ toggle");
            volume()
        }
        Job::Brightness(dir) => {
            let (p, cur, max) = light("backlight", |_| true)?;
            // Never fully dark: the lowest step keeps a sliver of light.
            let new = step(cur, max, dir, (max / 100).max(1));
            set_light("backlight", &p, new);
            Some(Level { kind: Kind::Brightness, level: new as f32 / max as f32, muted: false })
        }
        Job::Keyboard(dir) => {
            let (p, cur, max) = light("leds", |n| n.contains("kbd_backlight"))?;
            let new = if max <= 16 { (cur as i32 + dir).clamp(0, max as i32) as u32 } else { step(cur, max, dir, 0) };
            set_light("leds", &p, new);
            Some(Level { kind: Kind::Keyboard, level: new as f32 / max as f32, muted: false })
        }
    }
}

fn volume() -> Option<Level> {
    let v = sh("wpctl get-volume @DEFAULT_AUDIO_SINK@ 2>/dev/null");
    let level = v.split_whitespace().nth(1)?.parse::<f32>().ok()?;
    Some(Level { kind: Kind::Volume, level: level.clamp(0.0, 1.0), muted: v.contains("MUTED") })
}

impl Lumen {
    pub fn osd_key(&mut self, job: Job) {
        if let Some(tx) = &self.osd_jobs {
            let _ = tx.send(job);
        }
    }

    pub fn osd_look(&self, scale: f64) -> Option<(Look, f32)> {
        let osd = self.osd.as_ref()?;
        let a = osd.alpha()?;
        Some((
            Look {
                kind: osd.shown.kind,
                level_milli: (osd.shown.level * 1000.0).round() as u32,
                muted: osd.shown.muted,
                scale_milli: (scale * 1000.0).round() as u32,
            },
            a,
        ))
    }
}

fn paint(r: f32, g: f32, b: f32, a: f32) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8((r * 255.0) as u8, (g * 255.0) as u8, (b * 255.0) as u8, (a * 255.0) as u8);
    p.anti_alias = true;
    p
}

fn pill(x: f32, y: f32, w: f32, h: f32) -> Option<tiny_skia::Path> {
    let r = h / 2.0;
    let mut pb = PathBuilder::new();
    pb.move_to(x + r, y);
    pb.line_to(x + w - r, y);
    pb.quad_to(x + w, y, x + w, y + r);
    pb.quad_to(x + w, y + h, x + w - r, y + h);
    pb.line_to(x + r, y + h);
    pb.quad_to(x, y + h, x, y + r);
    pb.quad_to(x, y, x + r, y);
    pb.close();
    // Quads are a little boxy for a pill; good enough at 6 px, and exact enough at the ends.
    pb.finish().or_else(|| tiny_skia::Rect::from_xywh(x, y, w, h).map(PathBuilder::from_rect))
}

/// The HUD's content (the glass is drawn under it): icon on the left, level bar.
pub fn render(look: &Look) -> Option<Pixmap> {
    let s = look.scale_milli as f32 / 1000.0;
    let mut pm = Pixmap::new((W * s).ceil() as u32, (H * s).ceil() as u32)?;
    let t = Transform::from_scale(s, s);
    let white = paint(1.0, 1.0, 1.0, 0.95);
    let stroke = Stroke { width: 1.8, line_cap: tiny_skia::LineCap::Round, line_join: tiny_skia::LineJoin::Round, ..Default::default() };
    let (cx, cy) = (28.0, H / 2.0);
    let level = look.level_milli as f32 / 1000.0;
    match look.kind {
        Kind::Volume => {
            // Speaker: a box and a cone, then waves by level (or a slash when muted).
            let mut pb = PathBuilder::new();
            pb.move_to(cx - 9.0, cy - 3.5);
            pb.line_to(cx - 5.0, cy - 3.5);
            pb.line_to(cx + 0.5, cy - 8.5);
            pb.line_to(cx + 0.5, cy + 8.5);
            pb.line_to(cx - 5.0, cy + 3.5);
            pb.line_to(cx - 9.0, cy + 3.5);
            pb.close();
            if let Some(p) = pb.finish() {
                pm.fill_path(&p, &white, FillRule::Winding, t, None);
            }
            if look.muted || level <= 0.001 {
                let mut pb = PathBuilder::new();
                pb.move_to(cx + 4.5, cy - 4.0);
                pb.line_to(cx + 12.5, cy + 4.0);
                pb.move_to(cx + 12.5, cy - 4.0);
                pb.line_to(cx + 4.5, cy + 4.0);
                if let Some(p) = pb.finish() {
                    pm.stroke_path(&p, &white, &stroke, t, None);
                }
            } else {
                let waves = if level > 0.66 { 3 } else if level > 0.33 { 2 } else { 1 };
                for i in 0..waves {
                    let r = 5.5 + 4.0 * i as f32;
                    let mut pb = PathBuilder::new();
                    let a0 = -0.85f32;
                    pb.move_to(cx + 1.0 + r * a0.cos(), cy + r * a0.sin());
                    let steps = 8;
                    for k in 1..=steps {
                        let a = a0 + (2.0 * -a0) * k as f32 / steps as f32;
                        pb.line_to(cx + 1.0 + r * a.cos(), cy + r * a.sin());
                    }
                    if let Some(p) = pb.finish() {
                        pm.stroke_path(&p, &white, &Stroke { width: 1.7, ..stroke.clone() }, t, None);
                    }
                }
            }
        }
        Kind::Brightness | Kind::Keyboard => {
            // A sun: disc and rays (smaller and dotted for the keyboard light).
            let kb = look.kind == Kind::Keyboard;
            let r = if kb { 3.2 } else { 4.6 };
            if let Some(p) = PathBuilder::from_circle(cx, cy, r) {
                pm.fill_path(&p, &white, FillRule::Winding, t, None);
            }
            let mut pb = PathBuilder::new();
            for i in 0..8 {
                let a = i as f32 * std::f32::consts::FRAC_PI_4;
                let (r0, r1) = if kb { (5.6, 7.4) } else { (7.4, 10.0) };
                pb.move_to(cx + r0 * a.cos(), cy + r0 * a.sin());
                pb.line_to(cx + r1 * a.cos(), cy + r1 * a.sin());
            }
            if let Some(p) = pb.finish() {
                pm.stroke_path(&p, &white, &Stroke { width: 1.6, ..stroke.clone() }, t, None);
            }
            if kb {
                // Keyboard: a small key row under the sun.
                if let Some(r) = tiny_skia::Rect::from_xywh(cx - 8.0, cy + 10.0, 16.0, 1.6) {
                    pm.fill_rect(r, &white, t, None);
                }
            }
        }
    }
    // The level: a track and its fill, as the Control Center sliders.
    let (bx, bw, bh) = (52.0, W - 52.0 - 20.0, 6.0);
    let by = cy - bh / 2.0;
    if let Some(p) = pill(bx, by, bw, bh) {
        pm.fill_path(&p, &paint(1.0, 1.0, 1.0, 0.22), FillRule::Winding, t, None);
    }
    let fill = if look.muted { 0.0 } else { level };
    if fill > 0.0 {
        let fw = (bw * fill).max(bh);
        if let Some(p) = pill(bx, by, fw, bh) {
            pm.fill_path(&p, &white, FillRule::Winding, t, None);
        }
    }
    Some(pm)
}
