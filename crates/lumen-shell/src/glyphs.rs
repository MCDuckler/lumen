//! MacShell's glyphs (MIT, (c) 2026 Rickky; see assets/glyphs/README.md), drawn in any colour at
//! any size. Rendered once per (name, pixel size, colour) and kept.

use std::{cell::RefCell, collections::HashMap};

use resvg::tiny_skia::{Pixmap, Transform};

use crate::ui::Canvas;

const TABLE: &[(&str, &str)] = &[
    ("airplane", include_str!("../assets/glyphs/airplane.svg")),
    ("airplay", include_str!("../assets/glyphs/airplay.svg")),
    ("antifa", include_str!("../assets/glyphs/antifa.svg")),
    ("appstore", include_str!("../assets/glyphs/appstore.svg")),
    ("arch", include_str!("../assets/glyphs/arch.svg")),
    ("bell", include_str!("../assets/glyphs/bell.svg")),
    ("bluetooth", include_str!("../assets/glyphs/bluetooth.svg")),
    ("bluetooth_off", include_str!("../assets/glyphs/bluetooth_off.svg")),
    ("bolt", include_str!("../assets/glyphs/bolt.svg")),
    ("camera", include_str!("../assets/glyphs/camera.svg")),
    ("cc", include_str!("../assets/glyphs/cc.svg")),
    ("check", include_str!("../assets/glyphs/check.svg")),
    ("chevL", include_str!("../assets/glyphs/chevL.svg")),
    ("chevR", include_str!("../assets/glyphs/chevR.svg")),
    ("clipboard", include_str!("../assets/glyphs/clipboard.svg")),
    ("close", include_str!("../assets/glyphs/close.svg")),
    ("coffee", include_str!("../assets/glyphs/coffee.svg")),
    ("contrast", include_str!("../assets/glyphs/contrast.svg")),
    ("doc", include_str!("../assets/glyphs/doc.svg")),
    ("dots", include_str!("../assets/glyphs/dots.svg")),
    ("ethernet", include_str!("../assets/glyphs/ethernet.svg")),
    ("folder", include_str!("../assets/glyphs/folder.svg")),
    ("gamepad", include_str!("../assets/glyphs/gamepad.svg")),
    ("gear", include_str!("../assets/glyphs/gear.svg")),
    ("headphones", include_str!("../assets/glyphs/headphones.svg")),
    ("layers", include_str!("../assets/glyphs/layers.svg")),
    ("link", include_str!("../assets/glyphs/link.svg")),
    ("lock", include_str!("../assets/glyphs/lock.svg")),
    ("logout", include_str!("../assets/glyphs/logout.svg")),
    ("m_about", include_str!("../assets/glyphs/m_about.svg")),
    ("m_lock", include_str!("../assets/glyphs/m_lock.svg")),
    ("m_logout", include_str!("../assets/glyphs/m_logout.svg")),
    ("m_power", include_str!("../assets/glyphs/m_power.svg")),
    ("m_restart", include_str!("../assets/glyphs/m_restart.svg")),
    ("m_settings", include_str!("../assets/glyphs/m_settings.svg")),
    ("m_sleep", include_str!("../assets/glyphs/m_sleep.svg")),
    ("mic", include_str!("../assets/glyphs/mic.svg")),
    ("monitor", include_str!("../assets/glyphs/monitor.svg")),
    ("moon", include_str!("../assets/glyphs/moon.svg")),
    ("next", include_str!("../assets/glyphs/next.svg")),
    ("nightshift", include_str!("../assets/glyphs/nightshift.svg")),
    ("note", include_str!("../assets/glyphs/note.svg")),
    ("pause", include_str!("../assets/glyphs/pause.svg")),
    ("photo", include_str!("../assets/glyphs/photo.svg")),
    ("play", include_str!("../assets/glyphs/play.svg")),
    ("power", include_str!("../assets/glyphs/power.svg")),
    ("prev", include_str!("../assets/glyphs/prev.svg")),
    ("record", include_str!("../assets/glyphs/record.svg")),
    ("restart", include_str!("../assets/glyphs/restart.svg")),
    ("return", include_str!("../assets/glyphs/return.svg")),
    ("search", include_str!("../assets/glyphs/search.svg")),
    ("smile", include_str!("../assets/glyphs/smile.svg")),
    ("speaker_0", include_str!("../assets/glyphs/speaker_0.svg")),
    ("speaker_1", include_str!("../assets/glyphs/speaker_1.svg")),
    ("speaker_2", include_str!("../assets/glyphs/speaker_2.svg")),
    ("speaker_3", include_str!("../assets/glyphs/speaker_3.svg")),
    ("stoprec", include_str!("../assets/glyphs/stoprec.svg")),
    ("sun_0", include_str!("../assets/glyphs/sun_0.svg")),
    ("sun_1", include_str!("../assets/glyphs/sun_1.svg")),
    ("sun_2", include_str!("../assets/glyphs/sun_2.svg")),
    ("sun_3", include_str!("../assets/glyphs/sun_3.svg")),
    ("volume_0", include_str!("../assets/glyphs/volume_0.svg")),
    ("volume_1", include_str!("../assets/glyphs/volume_1.svg")),
    ("volume_2", include_str!("../assets/glyphs/volume_2.svg")),
    ("volume_3", include_str!("../assets/glyphs/volume_3.svg")),
    ("wifi_0", include_str!("../assets/glyphs/wifi_0.svg")),
    ("wifi_1", include_str!("../assets/glyphs/wifi_1.svg")),
    ("wifi_2", include_str!("../assets/glyphs/wifi_2.svg")),
    ("wifi_3", include_str!("../assets/glyphs/wifi_3.svg")),
    ("wifi_off", include_str!("../assets/glyphs/wifi_off.svg")),
];

thread_local! {
    static CACHE: RefCell<HashMap<(&'static str, u32, u32), Option<Pixmap>>> = RefCell::new(HashMap::new());
}

/// True when MacShell has a glyph called `name`.
pub fn has(name: &str) -> bool {
    TABLE.iter().any(|(n, _)| *n == name)
}

/// Draws glyph `name` (an 18 x 18 design) `size` logical px across, centred on (cx, cy), in
/// `col` (its alpha applied when drawn).
/// The glyph's white in `ink`, except inside <mask> (a mask's white is "show", not a colour:
/// recoloured black, it hid the whole glyph with dark ink).
fn recolour(svg: &str, ink: &str) -> String {
    let mut out = String::with_capacity(svg.len());
    let mut rest = svg;
    while let Some(i) = rest.find("<mask") {
        out.push_str(&rest[..i].replace("#fff", ink));
        let end = rest[i..].find("</mask>").map(|j| i + j + "</mask>".len()).unwrap_or(rest.len());
        out.push_str(&rest[i..end]);
        rest = &rest[end..];
    }
    out.push_str(&rest.replace("#fff", ink));
    out
}

pub fn draw(c: &mut Canvas, name: &str, cx: f32, cy: f32, size: f32, col: [f32; 4]) {
    let Some(&(key, svg)) = TABLE.iter().find(|(n, _)| *n == name) else { return };
    let px = (size * c.scale).round().max(1.0) as u32;
    let rgb = ((col[0].clamp(0.0, 1.0) * 255.0).round() as u32) << 16 | ((col[1].clamp(0.0, 1.0) * 255.0).round() as u32) << 8 | (col[2].clamp(0.0, 1.0) * 255.0).round() as u32;
    CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if cache.len() > 512 {
            cache.clear();
        }
        let pm = cache.entry((key, px, rgb)).or_insert_with(|| {
            let data = recolour(svg, &format!("#{rgb:06x}"));
            let tree = resvg::usvg::Tree::from_data(data.as_bytes(), &resvg::usvg::Options::default()).ok()?;
            let mut pm = Pixmap::new(px, px)?;
            let k = px as f32 / 18.0;
            resvg::render(&tree, Transform::from_scale(k, k), &mut pm.as_mut());
            Some(pm)
        });
        if let Some(pm) = pm {
            let x0 = ((cx - size / 2.0) * c.scale).round() as i32;
            let y0 = ((cy - size / 2.0) * c.scale).round() as i32;
            c.blit(pm, x0, y0, col[3]);
        }
    });
}
