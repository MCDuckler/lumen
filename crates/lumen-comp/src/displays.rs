//! Where the displays sit and how they scale: settings.conf `display.NAME = [SCALE] [left|right|
//! above|below]` (e.g. `display.DP-2 = 1.5 left`); unset = the backend's own scale, to the right.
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
        let at = if i == 0 {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_values() {
        assert_eq!(parse("DP-2", "1.5 left"), Display { name: "DP-2".into(), scale: Some(1.5), side: Side::Left });
        assert_eq!(parse("DP-2", "above"), Display { name: "DP-2".into(), scale: None, side: Side::Above });
    }
}
