//! The menu bar's layout, shared by the bar (lumen-panel) and its menus (lumen-menu), so a
//! menu opens exactly under its title.

use crate::ui::Font;

pub const HEIGHT: u32 = 30;
pub const TEXT: f32 = 13.0;
pub const MENUS: [&str; 5] = ["File", "Edit", "View", "Window", "Help"];
/// Where the first title (the app name, bold) starts.
pub const LEFT: f32 = 42.0;

/// The bar's titles: (label, bold, x where the text starts, text width). The app menu first.
pub fn titles(regular: &Font, bold: &Font, app: &str) -> Vec<(String, bool, f32, f32)> {
    let mut out = Vec::new();
    let mut x = LEFT;
    let w = bold.width(app, TEXT);
    out.push((app.to_string(), true, x, w));
    x += w + 22.0;
    for m in MENUS {
        let w = regular.width(m, TEXT);
        out.push((m.to_string(), false, x, w));
        x += w + 20.0;
    }
    out
}

/// Which title is at x (with the padding a highlight takes), if any.
pub fn title_at(titles: &[(String, bool, f32, f32)], x: f32) -> Option<usize> {
    titles.iter().position(|(_, _, tx, tw)| x >= tx - 9.0 && x <= tx + tw + 9.0)
}
