//! Lumen's motion model, shared by the shell (Control Center, dock...) and the apps (lumen-ui).
//!
//! Springs are described the way Apple does (and MacShell's Spring.qml): a **response** (seconds
//! to travel most of the way; lower = snappier) and a **damping ratio** (1 = no overshoot,
//! < 1 = bouncy). Retargeting never restarts anything: the value keeps its position and
//! velocity, so a reversed motion turns smoothly instead of jumping.
//!
//! Bounce only where the gesture carried momentum (a release, a flick); things that appear or
//! disappear move critically damped. With reduced motion every spring snaps.

use std::{collections::HashMap, hash::Hash, time::Instant};

/// How a spring moves.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Params {
    /// Seconds for most of the travel (the period of the undamped oscillation).
    pub response: f32,
    /// 1 = critically damped, < 1 = overshoots.
    pub damping: f32,
}

impl Params {
    pub const fn new(response: f32, damping: f32) -> Params {
        Params { response, damping }
    }

    /// From stiffness and damping coefficient (unit mass), for old call sites.
    pub fn from_physics(stiffness: f32, damping: f32) -> Params {
        let w = stiffness.sqrt();
        Params { response: std::f32::consts::TAU / w, damping: damping / (2.0 * w) }
    }

    fn physics(self) -> (f32, f32) {
        let w = std::f32::consts::TAU / self.response.max(0.02);
        (w * w, 2.0 * self.damping * w)
    }
}

/// The named motions (see plans/glass-interaction.md). Each is a least-squares fit of a spring
/// to the matching MacShell easing curve (Qt OutBack, durations and overshoots from its QML):
/// time to 90 % within about a frame, overshoot within a few percent.
pub mod presets {
    use super::Params;
    /// Hover in and out (GlassSlider hoverT: 220 ms, OutBack 2.2).
    pub const HOVER: Params = Params::new(0.18, 0.53);
    /// Pressing down (GlassSlider pressT held: 420 ms, OutBack 3.0).
    pub const PRESS: Params = Params::new(0.33, 0.43);
    /// Springing back after a press (pressT released: 300 ms, OutBack 3.0).
    pub const RELEASE: Params = Params::new(0.25, 0.42);
    /// A sliding selection lens: the leading edge runs ahead (GlassSwitch: 300 ms, OutBack 1.7)...
    pub const LENS_LEAD: Params = Params::new(0.23, 0.65);
    /// ...and the trailing edge lags, so the lens stretches while it moves (440 ms, OutBack 0.9).
    pub const LENS_TRAIL: Params = Params::new(0.30, 0.93);
    /// Glyph buttons pressed and let go (PlayerBtn scale: 180 ms, OutBack).
    pub const PLAYER: Params = Params::new(0.15, 0.62);
    /// Shape changes: search button to field, menus opening, tile to panel.
    pub const MORPH: Params = Params::new(0.40, 0.84);
    /// Cross-fades of content.
    pub const FADE: Params = Params::new(0.20, 1.0);
    /// What the shell's springs always were (stiffness 380, damping 26).
    pub const SHELL: Params = Params::new(0.322_316, 0.666_886);
    /// Smoothing a pointer position (light point following the mouse).
    pub const POINTER: Params = Params::new(0.12, 1.0);
}

/// A spring toward `target`.
#[derive(Debug, Clone, Copy)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
    pub target: f32,
    pub params: Params,
}

impl Spring {
    pub fn new(value: f32, params: Params) -> Spring {
        Spring { value, velocity: 0.0, target: value, params }
    }

    /// Advances by `dt` seconds: semi-implicit Euler in steps of at most 1/240 s (stable at any
    /// frame rate), a stalled frame counts as at most 0.1 s.
    pub fn step(&mut self, dt: f32) {
        if reduced_motion() {
            self.snap();
            return;
        }
        let (k, c) = self.params.physics();
        let mut left = dt.clamp(0.0, 0.1);
        while left > 0.0 {
            let h = left.min(1.0 / 240.0);
            let a = k * (self.target - self.value) - c * self.velocity;
            self.velocity += a * h;
            self.value += self.velocity * h;
            left -= h;
        }
        if self.settled() {
            self.snap();
        }
    }

    /// At the target, no motion.
    pub fn snap(&mut self) {
        self.value = self.target;
        self.velocity = 0.0;
    }

    pub fn settled(&self) -> bool {
        (self.target - self.value).abs() < 0.001 && self.velocity.abs() < 0.01
    }
}

/// Springs by key, advanced together once per frame ([`Springs::frame`]).
#[derive(Debug)]
pub struct Springs<K: Hash + Eq = u64> {
    map: HashMap<K, Spring>,
    last: Option<Instant>,
    default: Params,
}

impl<K: Hash + Eq> Default for Springs<K> {
    fn default() -> Self {
        Springs::with_default(presets::SHELL)
    }
}

impl<K: Hash + Eq> Springs<K> {
    pub fn with_default(default: Params) -> Self {
        Springs { map: HashMap::new(), last: None, default }
    }

    /// Advances every spring by the time since the last call.
    pub fn frame(&mut self) {
        let now = Instant::now();
        let dt = self.last.map(|l| (now - l).as_secs_f32()).unwrap_or(0.0);
        self.last = Some(now);
        self.advance(dt);
    }

    /// Advances every spring by `dt` (tests, fixed-step callers).
    pub fn advance(&mut self, dt: f32) {
        for s in self.map.values_mut() {
            s.step(dt);
        }
    }

    /// The value of spring `key`, now heading for `target` (created there, at rest).
    pub fn get(&mut self, key: K, target: f32) -> f32 {
        let p = self.default;
        self.get_with(key, target, p)
    }

    /// Like [`get`](Self::get) with its own motion (applied from now on).
    pub fn get_with(&mut self, key: K, target: f32, params: Params) -> f32 {
        let s = self.map.entry(key).or_insert_with(|| Spring::new(target, params));
        s.target = target;
        s.params = params;
        s.value
    }

    pub fn has(&self, key: &K) -> bool {
        self.map.contains_key(key)
    }

    /// The value without touching the target (0 if unknown).
    pub fn peek(&self, key: &K) -> f32 {
        self.map.get(key).map_or(0.0, |s| s.value)
    }

    pub fn velocity(&self, key: &K) -> f32 {
        self.map.get(key).map_or(0.0, |s| s.velocity)
    }

    /// Set at once, no motion.
    pub fn snap(&mut self, key: K, value: f32) {
        let p = self.map.get(&key).map_or(self.default, |s| s.params);
        self.map.insert(key, Spring::new(value, p));
    }

    pub fn remove(&mut self, key: &K) {
        self.map.remove(key);
    }

    pub fn moving(&self) -> bool {
        self.map.values().any(|s| !s.settled())
    }
}

/// Reduced motion: `reduce_motion = on|true` in `$XDG_CONFIG_HOME/lumen/settings.conf`, or
/// `LUMEN_REDUCE_MOTION=1`. Read once per process.
pub fn reduced_motion() -> bool {
    use std::sync::OnceLock;
    static R: OnceLock<bool> = OnceLock::new();
    *R.get_or_init(|| {
        if let Some(v) = std::env::var_os("LUMEN_REDUCE_MOTION") {
            return v != "0";
        }
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".config")));
        let text = base.and_then(|b| std::fs::read_to_string(b.join("lumen/settings.conf")).ok()).unwrap_or_default();
        text.lines().filter_map(|l| l.split_once('=')).any(|(k, v)| k.trim() == "reduce_motion" && matches!(v.trim(), "on" | "true" | "1"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_preset_is_the_old_physics() {
        let (k, c) = presets::SHELL.physics();
        assert!((k - 380.0).abs() < 0.05, "{k}");
        assert!((c - 26.0).abs() < 0.01, "{c}");
        let p = Params::from_physics(380.0, 26.0);
        assert!((p.response - presets::SHELL.response).abs() < 1e-4 && (p.damping - presets::SHELL.damping).abs() < 1e-4);
    }

    #[test]
    fn critically_damped_never_overshoots_and_settles() {
        let mut s = Spring::new(0.0, Params::new(0.3, 1.0));
        s.target = 1.0;
        let mut t = 0.0;
        while !s.settled() && t < 3.0 {
            s.step(1.0 / 120.0);
            assert!(s.value <= 1.0 + 1e-4);
            t += 1.0 / 120.0;
        }
        assert!(s.settled() && t < 1.0, "settled after {t}s");
    }

    #[test]
    fn bouncy_overshoots_once_and_retarget_keeps_velocity() {
        let mut s = Spring::new(0.0, presets::RELEASE);
        s.target = 1.0;
        let mut peak: f32 = 0.0;
        for _ in 0..240 {
            s.step(1.0 / 240.0);
            peak = peak.max(s.value);
        }
        assert!(peak > 1.10 && peak < 1.30, "peak {peak}");
        let mut s = Spring::new(0.0, presets::MORPH);
        s.target = 1.0;
        for _ in 0..20 {
            s.step(1.0 / 240.0);
        }
        let (x, v) = (s.value, s.velocity);
        s.target = 0.0;
        assert_eq!((s.value, s.velocity), (x, v));
    }
}
