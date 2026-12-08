//! Music for the live wallpaper. WetOwl Desk sends its timeline over D-Bus (the
//! `io.wetowl.Desk.Timeline` signal on `/io/wetowl/Desk`: the master record's beats, bars,
//! sections, drops and energy, and where it is heard at a wall-clock moment). It is sent
//! when something changes, never per frame: the beat is worked out here, on our own clock.
//! Other players (MPRIS) give no beats: they only make the sun breathe slowly while they play.
use std::sync::{Arc, Mutex};

const DESK: &str = "org.mpris.MediaPlayer2.wetowl";
const DOOR: &str = "/io/wetowl/Desk";
const IFACE: &str = "io.wetowl.Desk";

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct Section {
    pub label: String,
    pub start_ms: f64,
    pub end_ms: f64,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct Facts {
    pub track_id: Option<i64>,
    pub title: Option<String>,
    pub beats_ms: Vec<f64>,
    pub steady: Option<(f64, f64)>,
    pub downbeats_ms: Vec<f64>,
    pub energy: Vec<u8>,
    pub drops_ms: Vec<f64>,
    pub sections: Vec<Section>,
    pub cover_rgb: Option<u32>,
}

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(default)]
pub struct Timeline {
    pub facts: Facts,
    pub playing: bool,
    pub heard_ms: f64,
    pub rate: f64,
    pub at_ms: f64,
}

/// What plays, as last heard.
#[derive(Clone, Debug, Default)]
pub enum Source {
    #[default]
    Silent,
    /// WetOwl Desk's timeline.
    Desk(Box<Timeline>),
    /// Another player plays: no beats; its cover's colour if it has one.
    Other { tint: Option<u32> },
}

impl Source {
    pub fn playing(&self) -> bool {
        match self {
            Source::Silent => false,
            Source::Desk(t) => t.playing,
            Source::Other { .. } => true,
        }
    }
}

/// The music where it is at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Moment {
    /// Beat length, ms; how far through the beat (0..1); first beat of its bar.
    pub period: f64,
    pub beat_phase: f64,
    pub downbeat: bool,
    /// Bar index and how far through it.
    pub bar: i64,
    pub bar_phase: f64,
    /// The bar's loudness, 0..1.
    pub energy: f64,
    /// Beats to the next drop, and since the last one.
    pub drop_in: Option<f64>,
    pub since_drop: Option<f64>,
    pub build: bool,
    pub breakdown: bool,
    pub tint: Option<u32>,
}

fn last_at_or_before(sorted: &[f64], ms: f64) -> Option<usize> {
    sorted.partition_point(|&t| t <= ms).checked_sub(1)
}

impl Timeline {
    /// Where the record is heard at `now_ms` (ms since the Unix epoch).
    pub fn position(&self, now_ms: f64) -> f64 {
        self.heard_ms + if self.playing { (now_ms - self.at_ms) * self.rate.max(0.0) } else { 0.0 }
    }

    pub fn moment(&self, now_ms: f64) -> Moment {
        let f = &self.facts;
        let ms = self.position(now_ms);
        let mut m = Moment { energy: 0.6, tint: f.cover_rgb, period: 500.0, ..Default::default() };
        // the beat: on the steady grid, else between the analysis's beats
        let (index, phase, period) = if let Some((origin, period)) = f.steady.filter(|s| s.1 > 50.0) {
            let k = (ms - origin) / period;
            (k.floor() as i64, k - k.floor(), period)
        } else if let Some(i) = last_at_or_before(&f.beats_ms, ms).filter(|&i| i + 1 < f.beats_ms.len()) {
            let (a, b) = (f.beats_ms[i], f.beats_ms[i + 1]);
            (i as i64, ((ms - a) / (b - a).max(1.0)).clamp(0.0, 1.0), b - a)
        } else {
            (0, (ms / 500.0).fract(), 500.0)
        };
        let _ = index;
        m.period = period / self.rate.max(0.05);
        m.beat_phase = phase;
        if let Some(i) = last_at_or_before(&f.downbeats_ms, ms) {
            let start = f.downbeats_ms[i];
            let end = f.downbeats_ms.get(i + 1).copied().unwrap_or(start + period * 4.0);
            m.bar = i as i64;
            m.bar_phase = ((ms - start) / (end - start).max(1.0)).clamp(0.0, 1.0);
            m.downbeat = ms - start < period;
            if let Some(&e) = f.energy.get(i) {
                m.energy = e as f64 / 255.0;
            }
        } else {
            m.bar_phase = ((ms / (period * 4.0)) % 1.0).abs();
            m.bar = (ms / (period * 4.0)).floor() as i64;
        }
        if let Some(&d) = f.drops_ms.iter().find(|&&d| d > ms) {
            m.drop_in = Some((d - ms) / period);
        }
        if let Some(&d) = f.drops_ms.iter().rev().find(|&&d| d <= ms) {
            m.since_drop = Some((ms - d) / period);
        }
        if let Some(s) = f.sections.iter().find(|s| ms >= s.start_ms && ms < s.end_ms) {
            m.build = s.label == "build";
            m.breakdown = matches!(s.label.as_str(), "breakdown" | "break");
        }
        m
    }

    /// A made-up record for tests (`LUMEN_WALL_FAKE_MUSIC=BPM`): 4/4 at `bpm` from `start_ms`,
    /// 48 bars round and round: a breakdown at bar 17, a build from 25, the drop at 33.
    pub fn fake(bpm: f64, start_ms: f64) -> Timeline {
        let period = 60_000.0 / bpm;
        let bar = period * 4.0;
        let rounds = 40;
        let mut f = Facts { steady: Some((0.0, period)), cover_rgb: Some(0x3a7bd5), ..Default::default() };
        for r in 0..rounds {
            let o = r as f64 * 48.0 * bar;
            for b in 0..48 {
                f.downbeats_ms.push(o + b as f64 * bar);
                f.energy.push(match b {
                    16..=23 => 90,
                    24..=31 => 170,
                    32..=47 => 235,
                    _ => 150,
                });
            }
            f.drops_ms.push(o + 32.0 * bar);
            f.sections.push(Section { label: "breakdown".into(), start_ms: o + 16.0 * bar, end_ms: o + 24.0 * bar });
            f.sections.push(Section { label: "build".into(), start_ms: o + 24.0 * bar, end_ms: o + 32.0 * bar });
            f.sections.push(Section { label: "drop".into(), start_ms: o + 32.0 * bar, end_ms: o + 48.0 * bar });
        }
        Timeline { facts: f, playing: true, heard_ms: 0.0, rate: 1.0, at_ms: start_ms }
    }
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// What plays, kept current by a thread. `wake` is called when it changes.
pub fn listen(wake: impl Fn() + Send + 'static) -> Arc<Mutex<Source>> {
    let shared = Arc::new(Mutex::new(Source::Silent));
    if let Some(bpm) = std::env::var("LUMEN_WALL_FAKE_MUSIC").ok().and_then(|v| v.parse::<f64>().ok()) {
        // start a little before the breakdown's end, so a short test sees build and drop
        let bar = 240_000.0 / bpm;
        let mut t = Timeline::fake(bpm, now_ms());
        t.heard_ms = std::env::var("LUMEN_WALL_FAKE_BAR").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(0.0) * bar;
        *shared.lock().unwrap() = Source::Desk(Box::new(t));
        return shared;
    }
    let out = shared.clone();
    let _ = std::thread::Builder::new().name("wall-music".into()).spawn(move || {
        if let Err(e) = run(&out, &wake) {
            tracing::info!("live wallpaper: no music ({e})");
        }
    });
    shared
}

fn parse(json: &str) -> Option<Timeline> {
    if json.is_empty() {
        return None;
    }
    serde_json::from_str(json).ok()
}

fn run(out: &Arc<Mutex<Source>>, wake: &dyn Fn()) -> zbus::Result<()> {
    use zbus::blocking::Connection;
    let conn = Connection::session()?;
    let set = |s: Source| {
        let mut g = out.lock().unwrap_or_else(|e| e.into_inner());
        let changed = g.playing() != s.playing() || matches!((&*g, &s), (Source::Desk(_), Source::Desk(_)));
        *g = s;
        drop(g);
        if changed {
            wake();
        }
    };
    let ask_desk = |conn: &Connection| -> Option<Option<Timeline>> {
        let reply = conn.call_method(Some(DESK), DOOR, Some(IFACE), "Timeline", &()).ok()?;
        let json: String = reply.body().deserialize().ok()?;
        Some(parse(&json))
    };
    // Signals arrive on their own connection's iterator; the other players are looked at
    // every few seconds while the Desk says nothing.
    let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface(IFACE)?.member("Timeline")?.path(DOOR)?.build();
    let signals = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(16))?;
    let (tx, rx) = std::sync::mpsc::channel::<Option<Timeline>>();
    std::thread::Builder::new().name("wall-music-signals".into()).spawn(move || {
        for msg in signals.flatten() {
            let json: String = msg.body().deserialize().unwrap_or_default();
            if tx.send(parse(&json)).is_err() {
                break;
            }
        }
    })?;
    let mut desk: Option<Timeline> = ask_desk(&conn).flatten();
    let mut other_at = std::time::Instant::now() - std::time::Duration::from_secs(60);
    let mut other: Option<Source> = None;
    let mut logged: Option<(Option<i64>, Option<String>)> = None;
    loop {
        match rx.recv_timeout(std::time::Duration::from_secs(3)) {
            Ok(t) => desk = t,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
            Err(_) => return Ok(()),
        }
        if let Some(t) = &desk {
            let id = (t.facts.track_id, t.facts.title.clone());
            if Some(&id) != logged.as_ref() {
                tracing::info!("live wallpaper: WetOwl plays {:?} ({} beats, {} sections, {} drops)", t.facts.title, t.facts.beats_ms.len(), t.facts.sections.len(), t.facts.drops_ms.len());
                logged = Some(id);
            }
        }
        if desk.as_ref().is_some_and(|t| t.playing) {
            set(Source::Desk(Box::new(desk.clone().unwrap())));
            continue;
        }
        // a Desk that went away (or paused) and the others: looked at every few seconds
        if other_at.elapsed() >= std::time::Duration::from_secs(3) {
            other_at = std::time::Instant::now();
            if desk.is_some() && ask_desk(&conn).is_none() {
                desk = None;
            }
            other = lumen_shell::mpris::all(&conn)
                .into_iter()
                .find(|p| p.playing && p.bus != DESK)
                .map(|p| Source::Other { tint: p.art.as_deref().and_then(cover_colour) });
        }
        set(match (&desk, &other) {
            (_, Some(o)) => o.clone(),
            (Some(t), None) => Source::Desk(Box::new(t.clone())),
            (None, None) => Source::Silent,
        });
    }
}

/// A cover's mean colour (file:// URLs only), 0xRRGGBB.
fn cover_colour(url: &str) -> Option<u32> {
    // mpris::read hands a local path (file:// stripped, remote covers cached)
    let path = url.strip_prefix("file://").unwrap_or(url);
    let img = image::open(path).ok()?.thumbnail(16, 16).to_rgb8();
    let n = (img.width() * img.height()).max(1) as u64;
    let s = img.pixels().fold([0u64; 3], |a, p| [a[0] + p[0] as u64, a[1] + p[1] as u64, a[2] + p[2] as u64]);
    Some((((s[0] / n) as u32) << 16) | (((s[1] / n) as u32) << 8) | (s[2] / n) as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_record_beats_and_drop() {
        let t = Timeline::fake(120.0, 0.0);
        // 120 bpm: a beat is 500 ms, a bar 2 s; the drop at bar 32 = 64 s
        let m = t.moment(1_250.0);
        assert!((m.period - 500.0).abs() < 1e-6);
        assert!((m.beat_phase - 0.5).abs() < 1e-6);
        assert_eq!(m.bar, 0);
        let b = t.moment(62_000.0);
        assert!(b.build);
        assert!((b.drop_in.unwrap() - 4.0).abs() < 1e-6);
        let d = t.moment(64_250.0);
        assert!((d.since_drop.unwrap() - 0.5).abs() < 1e-6);
        assert!(d.energy > 0.9);
    }

    #[test]
    fn paused_holds() {
        let mut t = Timeline::fake(120.0, 0.0);
        t.playing = false;
        t.heard_ms = 1000.0;
        assert_eq!(t.position(99_000.0), 1000.0);
    }
}
