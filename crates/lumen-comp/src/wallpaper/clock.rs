//! The time of day as the live wallpaper sees it: the sun's height over the horizon here,
//! worked out locally (no network), and what that does to the picture.

/// Seconds since the Unix epoch now, or the test clock (`LUMEN_WALL_TIME=HH:MM` holds a time
/// of day today; `LUMEN_WALL_DAYLAPSE=S` runs a whole day in S seconds from midnight).
pub fn now_unix() -> f64 {
    let real = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs_f64()).unwrap_or(0.0);
    let midnight = || {
        use chrono::{Local, TimeZone};
        let today = Local::now().date_naive().and_hms_opt(0, 0, 0).unwrap();
        Local.from_local_datetime(&today).single().map(|t| t.timestamp() as f64).unwrap_or(real)
    };
    if let Some(t) = std::env::var("LUMEN_WALL_TIME").ok().and_then(|v| {
        let (h, m) = v.split_once(':')?;
        Some(h.parse::<f64>().ok()? * 3600.0 + m.parse::<f64>().ok()? * 60.0)
    }) {
        return midnight() + t;
    }
    if let Some(s) = std::env::var("LUMEN_WALL_DAYLAPSE").ok().and_then(|v| v.parse::<f64>().ok()).filter(|s| *s > 0.0) {
        static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let k = START.get_or_init(std::time::Instant::now).elapsed().as_secs_f64() / s;
        return midnight() + k.fract() * 86400.0;
    }
    real
}

/// Where the sun is reckoned from when settings name no `location`: the timezone's
/// meridian (15° a UTC hour) at a middle-European latitude.
pub fn default_location() -> (f64, f64) {
    use chrono::Offset;
    let offset_h = chrono::Local::now().offset().fix().local_minus_utc() as f64 / 3600.0;
    // the zone's offset includes summer time: the meridian is the standard one
    let dst = {
        use chrono::Datelike;
        let m = chrono::Local::now().month();
        (4..=9).contains(&m) && offset_h >= 1.0
    };
    (50.0, (offset_h - if dst { 1.0 } else { 0.0 }) * 15.0)
}

/// The sun's elevation in degrees at `lat`, `lon` (degrees, east positive) and `unix` time
/// (the usual low-precision almanac: good to a fraction of a degree).
pub fn elevation(lat: f64, lon: f64, unix: f64) -> f64 {
    let n = unix / 86400.0 + 2440587.5 - 2451545.0;
    let rad = std::f64::consts::PI / 180.0;
    let l = (280.460 + 0.985_647_4 * n).rem_euclid(360.0);
    let g = ((357.528 + 0.985_600_3 * n).rem_euclid(360.0)) * rad;
    let lambda = (l + 1.915 * g.sin() + 0.020 * (2.0 * g).sin()) * rad;
    let eps = (23.439 - 0.000_000_4 * n) * rad;
    let ra = (eps.cos() * lambda.sin()).atan2(lambda.cos());
    let dec = (eps.sin() * lambda.sin()).asin();
    let gmst = (18.697_374_558 + 24.065_709_824_419_08 * n).rem_euclid(24.0);
    let h = (gmst * 15.0 + lon) * rad - ra;
    let lat = lat * rad;
    (lat.sin() * dec.sin() + lat.cos() * dec.cos() * h.cos()).asin() / rad
}

/// What the sun's height does to the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Daylight {
    /// 0 = the night picture, 1 = the day picture.
    pub day: f32,
    /// Golden hour, 0..1: warm light around sunrise and sunset.
    pub golden: f32,
    /// Blue hour, 0..1: the deep blue before sunrise and after sunset.
    pub blue: f32,
    /// How far the sun sits lower than in the pictures, image px (it rises and sets).
    pub sink: f32,
}

impl Daylight {
    pub const DAY: Daylight = Daylight { day: 1.0, golden: 0.0, blue: 0.0, sink: 0.0 };
    pub const NIGHT: Daylight = Daylight { day: 0.0, golden: 0.0, blue: 0.0, sink: 0.0 };

    /// From the sun's elevation in degrees. Noon and midnight are the two pictures exactly.
    pub fn at(elevation: f64) -> Daylight {
        let e = elevation as f32;
        let smooth = |a: f32, b: f32, x: f32| {
            let t = ((x - a) / (b - a)).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        };
        let day = smooth(-6.0, 7.0, e);
        let golden = (-((e - 2.0) / 5.0).powi(2)).exp();
        let blue = (-((e + 7.0) / 3.5).powi(2)).exp() * (1.0 - day);
        // low over the horizon the sun sits low on the screen too
        let sink = 300.0 * (-(e / 8.0).powi(2)).exp();
        Daylight { day, golden, blue, sink }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn noon_high_midnight_low() {
        // 2026-06-21 at 50 N 0 E: noon about 63.4°, midnight about -16.6°
        let noon = 1_782_043_200.0; // 2026-06-21 12:00 UTC
        let e = elevation(50.0, 0.0, noon);
        assert!((e - 63.4).abs() < 1.0, "{e}");
        let m = elevation(50.0, 0.0, noon + 43_200.0);
        assert!((m + 16.6).abs() < 1.0, "{m}");
    }

    #[test]
    fn pictures_at_noon_and_midnight() {
        assert_eq!(Daylight::at(60.0).day, 1.0);
        assert!(Daylight::at(60.0).golden < 0.01);
        assert_eq!(Daylight::at(-30.0).day, 0.0);
        assert!(Daylight::at(-30.0).blue < 0.01);
    }
}
