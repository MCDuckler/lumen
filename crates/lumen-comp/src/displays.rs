//! Where the displays sit and how they scale: settings.conf `display.NAME = [off] [SCALE] [left|right|
//! above|below] [at:X,Y] [WxH@HZ]` (`off`: connected but not used) (e.g. `display.DP-2 = 1.5 left 2560x1440@144`); unset = the
//! backend's own scale and mode, to the right. `at:X,Y` (logical points, the main display's
//! top-left = 0,0) is where Settings' arrangement map put it; it wins over the side.
//! What there is goes to $XDG_RUNTIME_DIR/lumen-displays.json for Settings.
//! The first display passed (the built-in panel) is the main one, at the origin before the
//! whole arrangement is moved so it starts at 0,0.

use smithay::output::{Output, Scale};
use smithay::utils::Point;

use crate::state::Lumen;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Side {
    #[default]
    Right,
    Left,
    Above,
    Below,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub name: String,
    pub scale: Option<f64>,
    pub side: Side,
    /// Placed by hand (Settings' map): top-left in logical points, main display at 0,0.
    pub at: Option<(i32, i32)>,
    /// Resolution and refresh (Hz) wanted; None = the display's preferred mode.
    pub mode: Option<(i32, i32, i32)>,
    /// Not driven at all (Settings › Displays › Use This Display off).
    pub off: bool,
}

/// One mode a display offers: width, height, refresh in Hz (rounded).
pub type ModeHz = (i32, i32, i32);

/// "2560x1600@240" → (2560, 1600, 240).
pub fn parse_mode(w: &str) -> Option<ModeHz> {
    let (wh, hz) = w.split_once('@').unwrap_or((w, "0"));
    let (a, b) = wh.split_once('x')?;
    Some((a.parse().ok()?, b.parse().ok()?, hz.parse::<f64>().ok()?.round() as i32))
}

/// One `display.NAME` value.
pub fn parse(name: &str, v: &str) -> Display {
    let mut d = Display { name: name.to_string(), ..Default::default() };
    for word in v.split([' ', ',']).filter(|w| !w.is_empty()) {
        match word {
            "left" => d.side = Side::Left,
            "right" => d.side = Side::Right,
            "above" => d.side = Side::Above,
            "below" => d.side = Side::Below,
            "off" => d.off = true,
            n if n.starts_with("at:") => {
                if let Some((x, y)) = n[3..].split_once(':').or_else(|| n[3..].split_once('/')) {
                    if let (Ok(x), Ok(y)) = (x.parse(), y.parse()) {
                        d.at = Some((x, y));
                    }
                }
            }
            n if n.contains('x') && n.chars().next().is_some_and(|c| c.is_ascii_digit()) => d.mode = parse_mode(n),
            n => {
                if let Ok(s) = n.parse::<f64>() {
                    d.scale = Some(s.clamp(0.5, 4.0));
                }
            }
        }
    }
    d
}

/// Sets every display's scale and position from the settings (`outputs`: each with the scale it
/// gets when the settings say nothing), then brings windows that ended up off every display back
/// onto the main one.
pub fn arrange(state: &mut Lumen, outputs: &[(Output, f64)]) {
    let conf = state.settings.current.displays.clone();
    let size = |o: &Output, scale: f64| {
        let m = o.current_mode().map(|m| m.size).unwrap_or_default();
        ((m.w as f64 / scale).round() as i32, (m.h as f64 / scale).round() as i32)
    };
    let mut placed: Vec<(Output, f64, Point<i32, smithay::utils::Logical>)> = Vec::new();
    let (mut right, mut left, mut top, mut bottom) = (0, 0, 0, 0);
    let mut main = (0, 0);
    for (i, (o, auto)) in outputs.iter().enumerate() {
        let d = conf.iter().find(|d| d.name == o.name());
        let scale = d.and_then(|d| d.scale).unwrap_or(*auto);
        let (w, h) = size(o, scale);
        let at = if let (Some(at), true) = (d.and_then(|d| d.at), i > 0) {
            at
        } else if i == 0 {
            main = (w, h);
            right = w;
            bottom = h;
            (0, 0)
        } else {
            match d.map(|d| d.side).unwrap_or_default() {
                Side::Right => {
                    right += w;
                    (right - w, 0)
                }
                Side::Left => {
                    left -= w;
                    (left, 0)
                }
                Side::Above => {
                    top -= h;
                    ((main.0 - w) / 2, top)
                }
                Side::Below => {
                    bottom += h;
                    ((main.0 - w) / 2, bottom - h)
                }
            }
        };
        placed.push((o.clone(), scale, at.into()));
    }
    let min_x = placed.iter().map(|p| p.2.x).min().unwrap_or(0);
    let min_y = placed.iter().map(|p| p.2.y).min().unwrap_or(0);
    for (o, scale, at) in &placed {
        let at = Point::from((at.x - min_x, at.y - min_y));
        if o.current_scale().fractional_scale() != *scale || o.current_location() != at {
            tracing::info!("display {}: scale {scale} at {},{}", o.name(), at.x, at.y);
        }
        o.change_current_state(None, None, Some(Scale::Fractional(*scale)), Some(at));
        state.space.map_output(o, at);
        smithay::desktop::layer_map_for_output(o).arrange();
    }
    publish(state, outputs);
    let Some(first) = outputs.first().and_then(|(o, _)| state.space.output_geometry(o)) else { return };
    let geos: Vec<_> = outputs.iter().filter_map(|(o, _)| state.space.output_geometry(o)).collect();
    let lost: Vec<_> = state
        .space
        .elements()
        .filter(|w| state.space.element_location(w).is_some_and(|loc| !geos.iter().any(|g| g.contains(loc + Point::from((40, 20))))))
        .cloned()
        .collect();
    for w in lost {
        state.space.map_element(w, first.loc + Point::from((60, 60)), false);
    }
    state.queue_redraw();
}

/// A display's name for people: "Built-in Display", or the make and model it reports.
pub fn label(o: &Output) -> String {
    let p = o.physical_properties();
    if o.name().starts_with("eDP") || o.name() == "headless" {
        return "Built-in Display".into();
    }
    let model = p.model.trim();
    if !model.is_empty() && model != o.name() {
        return model.to_string();
    }
    o.name()
}

/// Writes what Settings shows: every display, its modes and where it is.
fn publish(state: &Lumen, outputs: &[(Output, f64)]) {
    let list: Vec<serde_json::Value> = outputs
        .iter()
        .enumerate()
        .map(|(i, (o, auto))| {
            let mode = o.current_mode().unwrap_or(smithay::output::Mode { size: (0, 0).into(), refresh: 0 });
            let scale = o.current_scale().fractional_scale();
            let loc = o.current_location();
            let main = outputs[0].0.current_location();
            let modes = state.display_modes.get(&o.name()).cloned().unwrap_or_else(|| vec![(mode.size.w, mode.size.h, (mode.refresh as f64 / 1000.0).round() as i32)]);
            let mm = o.physical_properties().size;
            serde_json::json!({
                "name": o.name(),
                "label": label(o),
                "main": i == 0,
                "builtin": o.name().starts_with("eDP") || o.name() == "headless",
                "mode": [mode.size.w, mode.size.h, (mode.refresh as f64 / 1000.0).round() as i32],
                "modes": modes,
                "scale": scale,
                "auto_scale": auto,
                "at": [loc.x - main.x, loc.y - main.y],
                "size": [(mode.size.w as f64 / scale).round() as i32, (mode.size.h as f64 / scale).round() as i32],
                "mm": [mm.w, mm.h],
            })
        })
        .collect();
    let mut list = list;
    for (name, label) in &state.displays_off {
        list.push(serde_json::json!({
            "name": name, "label": label, "main": false, "builtin": name.starts_with("eDP"), "off": true,
            "mode": [0, 0, 0], "modes": [], "scale": 1.0, "auto_scale": 1.0, "at": [0, 0], "size": [0, 0], "mm": [0, 0],
        }));
    }
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_else(std::env::temp_dir);
    // Settings reads the shared file: only a session on real screens writes it, so a nested or
    // headless test compositor never replaces it with its own pretend display.
    let pretend = outputs.iter().all(|(o, _)| matches!(o.name().as_str(), "headless" | "winit"));
    let file = if pretend {
        format!("lumen-displays-{}.json", state.socket_name.to_string_lossy())
    } else {
        "lumen-displays.json".to_string()
    };
    let path = dir.join(&file);
    let tmp = dir.join(format!(".{file}.tmp"));
    if std::fs::write(&tmp, serde_json::to_vec_pretty(&list).unwrap_or_default()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_values() {
        assert_eq!(parse("DP-2", "1.5 left"), Display { name: "DP-2".into(), scale: Some(1.5), side: Side::Left, ..Default::default() });
        assert_eq!(parse("DP-2", "above"), Display { name: "DP-2".into(), scale: None, side: Side::Above, ..Default::default() });
        let d = parse("DP-1", "1.25 at:-1920:120 1920x1080@144");
        assert_eq!((d.scale, d.at, d.mode), (Some(1.25), Some((-1920, 120)), Some((1920, 1080, 144))));
        assert_eq!(parse_mode("2560x1600@239.96"), Some((2560, 1600, 240)));
    }
}
