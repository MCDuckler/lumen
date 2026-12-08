//! The user's settings: `$XDG_CONFIG_HOME/lumen/settings.conf`, `key = value` lines written by
//! lumen-settings. Read at start and again whenever the file changes (checked every second);
//! options given on the command line win over the file.

use std::{path::PathBuf, time::SystemTime};

use crate::Lumen;

#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub wallpaper: Option<String>,
    pub frost: Option<usize>,
    pub lock_after: Option<u64>,
    pub tap_to_click: bool,
    pub natural_scroll: bool,
    /// libinput pointer acceleration, -1 .. 1.
    pub pointer_speed: f64,
    /// Key repeat: delay in ms and rate in keys per second.
    pub repeat_delay: i32,
    pub repeat_rate: i32,
    /// Night Shift: a warmer white point on the displays (udev: the CRTC gamma ramps).
    pub night_shift: bool,
    /// `night_shift = auto`: on from 21:00 to 07:00 local time.
    pub night_auto: bool,
    /// Its colour temperature in kelvin, 2700 (very warm) .. 6500 (neutral).
    pub night_temp: u32,
    /// Rounded black corners on the displays: their radius in logical px (0 = square).
    pub screen_corners: u32,
    /// `display.NAME = [SCALE] [left|right|above|below]` lines.
    pub displays: Vec<crate::displays::Display>,
    /// The live wallpaper's `wall_*` keys (and `location`).
    pub wall: crate::wallpaper::Config,
}

impl Settings {
    /// The white point the displays should show now (6500: neutral).
    pub fn white_kelvin(&self) -> u32 {
        let night = || {
            use chrono::Timelike;
            let h = chrono::Local::now().hour();
            !(7..21).contains(&h)
        };
        if self.night_shift || (self.night_auto && night()) {
            self.night_temp
        } else {
            6500
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            wallpaper: None,
            frost: None,
            lock_after: None,
            tap_to_click: true,
            natural_scroll: true,
            pointer_speed: 0.0,
            repeat_delay: 200,
            repeat_rate: 25,
            night_shift: false,
            night_auto: false,
            night_temp: 4000,
            screen_corners: 12,
            displays: Vec::new(),
            wall: Default::default(),
        }
    }
}

pub fn path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("lumen/settings.conf")
}

pub fn parse(text: &str) -> Settings {
    let mut s = Settings::default();
    let flag = |v: &str| matches!(v, "true" | "yes" | "on" | "1");
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim(), v.trim());
        match k {
            "wallpaper" if !v.is_empty() => s.wallpaper = Some(v.to_string()),
            "frost" => s.frost = v.parse().ok().map(|n: usize| n.clamp(1, 6)),
            "lock_after" => s.lock_after = v.parse().ok(),
            "tap_to_click" => s.tap_to_click = flag(v),
            "natural_scroll" => s.natural_scroll = flag(v),
            "pointer_speed" => s.pointer_speed = v.parse::<f64>().unwrap_or(0.0).clamp(-1.0, 1.0),
            "repeat_delay" => s.repeat_delay = v.parse::<i32>().unwrap_or(200).clamp(100, 2000),
            "repeat_rate" => s.repeat_rate = v.parse::<i32>().unwrap_or(25).clamp(1, 100),
            "night_shift" => {
                s.night_shift = flag(v);
                s.night_auto = v == "auto";
            }
            "screen_corners" => s.screen_corners = v.parse::<u32>().unwrap_or(12).min(40),
            "night_temp" => s.night_temp = v.parse::<u32>().unwrap_or(4000).clamp(2700, 6500),
            _ if k.starts_with("display.") => s.displays.push(crate::displays::parse(&k["display.".len()..], v)),
            _ => {
                crate::wallpaper::parse_key(&mut s.wall, k, v);
            }
        }
    }
    s
}

/// RGB multipliers (0..1) for a black-body white point, normalised so 6500 K is neutral
/// (Tanner Helland's fit; the range Night Shift uses is all that matters).
pub fn kelvin_rgb(k: u32) -> [f64; 3] {
    let t = k as f64 / 100.0;
    let r = if t <= 66.0 { 255.0 } else { 329.698_727_446 * (t - 60.0).powf(-0.133_204_759_2) };
    let g = if t <= 66.0 { 99.470_802_586_1 * t.ln() - 161.119_568_166_1 } else { 288.122_169_528_3 * (t - 60.0).powf(-0.075_514_849_2) };
    let b = if t >= 66.0 {
        255.0
    } else if t <= 19.0 {
        0.0
    } else {
        138.517_731_223_1 * (t - 10.0).ln() - 305.044_792_730_7
    };
    let n = |v: f64| (v / 255.0).clamp(0.0, 1.0);
    let (r0, g0, b0) = (n(r), n(g), n(b));
    // 6500 K by the same fit, to scale it to white.
    let w = [1.0, (99.470_802_586_1 * 65f64.ln() - 161.119_568_166_1) / 255.0, (138.517_731_223_1 * 55f64.ln() - 305.044_792_730_7) / 255.0];
    [(r0 / w[0]).min(1.0), (g0 / w[1]).min(1.0), (b0 / w[2]).min(1.0)]
}

/// Which options the command line set; those keep their values.
#[derive(Debug, Default, Clone)]
pub struct Pinned {
    pub wallpaper: bool,
    pub frost: bool,
    pub lock_after: bool,
}

pub struct Watch {
    pub mtime: Option<SystemTime>,
    pub pinned: Pinned,
    pub current: Settings,
    /// Bumped when the wallpaper changes, so the renderer reloads it.
    pub wallpaper_gen: u64,
}

impl Lumen {
    /// Reads the settings file if it changed since the last look (or `force`), and applies it.
    pub fn reload_settings(&mut self, force: bool) {
        let p = path();
        let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
        if !force && mtime == self.settings.mtime {
            return;
        }
        self.settings.mtime = mtime;
        let s = std::fs::read_to_string(&p).map(|t| parse(&t)).unwrap_or_default();
        let pinned = self.settings.pinned.clone();
        if !pinned.wallpaper && s.wallpaper.as_deref().map(PathBuf::from) != self.config.wallpaper {
            if let Some(w) = &s.wallpaper {
                self.config.wallpaper = Some(w.into());
                self.settings.wallpaper_gen += 1;
            }
        }
        if !pinned.frost {
            if let Some(f) = s.frost {
                self.config.blur_passes = f;
            }
        }
        if !pinned.lock_after && self.idle_lock_allowed {
            if let Some(l) = s.lock_after {
                self.config.idle_lock_secs = l;
            }
        }
        if let Some(kb) = self.seat.get_keyboard() {
            kb.change_repeat_info(s.repeat_rate, s.repeat_delay);
        }
        self.settings.current = s;
        #[cfg(feature = "udev")]
        {
            let devices = self.input_devices.clone();
            for mut d in devices {
                self.configure_device(&mut d);
            }
        }
        tracing::info!("settings applied from {}", p.display());
        self.queue_redraw();
    }

    #[cfg(feature = "udev")]
    pub fn configure_device(&self, d: &mut smithay::reexports::input::Device) {
        let s = &self.settings.current;
        if d.config_tap_finger_count() > 0 {
            let _ = d.config_tap_set_enabled(s.tap_to_click);
            let _ = d.config_tap_set_drag_enabled(true);
        }
        if d.config_scroll_has_natural_scroll() {
            let _ = d.config_scroll_set_natural_scroll_enabled(s.natural_scroll);
        }
        if d.config_accel_is_available() {
            let _ = d.config_accel_set_speed(s.pointer_speed);
        }
        // Touchpads: disable while typing, two-finger scrolling, click by finger count (macOS).
        let _ = d.config_dwt_set_enabled(true);
        if d.config_scroll_methods().contains(&smithay::reexports::input::ScrollMethod::TwoFinger) {
            let _ = d.config_scroll_set_method(smithay::reexports::input::ScrollMethod::TwoFinger);
        }
        if d.config_click_methods().contains(&smithay::reexports::input::ClickMethod::Clickfinger) {
            let _ = d.config_click_set_method(smithay::reexports::input::ClickMethod::Clickfinger);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses() {
        let s = parse("# x\nwallpaper = /a b.png\nfrost=9\ntap_to_click = false\npointer_speed = 3\nlock_after = 600\n");
        assert_eq!(s.wallpaper.as_deref(), Some("/a b.png"));
        assert_eq!(s.frost, Some(6));
        assert!(!s.tap_to_click);
        assert!(s.natural_scroll);
        assert_eq!(s.pointer_speed, 1.0);
        assert_eq!(s.lock_after, Some(600));
        assert!(!s.night_shift);
    }

    #[test]
    fn white_points() {
        let n = kelvin_rgb(6500);
        assert!(n.iter().all(|c| (c - 1.0).abs() < 0.02), "{n:?}");
        let w = kelvin_rgb(3000);
        assert!(w[0] > 0.99 && w[1] < 0.8 && w[2] < 0.5, "{w:?}");
    }
}
