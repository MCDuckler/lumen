//! lumen-launcher: the search field of Activities (Super, the top-left corner, Super+Space),
//! on glass above the window overview. It grows in as a droplet, widens and drops a results
//! panel while you type, and melts away when Activities closes. Type to filter apps; a plain
//! arithmetic query shows its result. Return launches, arrows move, Escape clears the text,
//! then closes.

use std::collections::HashMap;

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    apps::{self, App},
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    liquid::Springs,
    ui::{load_icon, Canvas, Font},
};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};

/// Widest (with results); the empty field is narrower.
const W: u32 = 680;
const PILL_W: f32 = 440.0;
const FIELD: f32 = 44.0;
const ROW: f32 = 44.0;
const MAX_ROWS: usize = 8;
const RADIUS: f32 = 22.0;
/// Below the menu bar, in the room the overview leaves free.
const TOP: i32 = 44;

/// Spring ids.
const S_SELECT: u64 = 1;
const S_APPEAR: u64 = 10;
const S_WIDTH: u64 = 11;
const S_HEIGHT: u64 = 12;

enum Hit {
    App(App),
    Calc(String),
    File(lumen_shell::files::Entry),
}

struct Launcher {
    all: Vec<App>,
    query: String,
    hits: Vec<Hit>,
    selected: usize,
    icons: HashMap<String, Option<Pixmap>>,
    font: Font,
    bold: Font,
    springs: Springs,
    leaving: bool,
    test_query: Option<String>,
    /// The panel as last drawn (x, y, w, h, radius): glass and input follow it.
    panel: (f32, f32, f32, f32, f32),
    /// File names in the user folders (a fresher list arrives from a thread).
    files: Vec<lumen_shell::files::Entry>,
    fresh_files: std::sync::mpsc::Receiver<Vec<lumen_shell::files::Entry>>,
}

impl Launcher {
    fn refresh(&mut self) {
        self.hits.clear();
        self.selected = 0;
        let q = self.query.trim().to_lowercase();
        if q.is_empty() {
            return;
        }
        if let Some(v) = calc(&q) {
            self.hits.push(Hit::Calc(format_num(v)));
        }
        let mut scored: Vec<(i32, &App)> = self.all.iter().filter_map(|a| score(&a.name.to_lowercase(), &q).map(|s| (s, a))).collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        // Apps first, then files (at least three rows for them when there are any).
        let file_hits = lumen_shell::files::search(&self.files, &q, MAX_ROWS);
        // Letters scattered through an app's name lose to files that really match.
        if !file_hits.is_empty() {
            scored.retain(|(sc, _)| *sc > 100);
        }
        let room = MAX_ROWS - self.hits.len();
        let apps_n = if file_hits.is_empty() { room } else { room.saturating_sub(file_hits.len().min(3)) };
        for (_, a) in scored.into_iter().take(apps_n) {
            self.hits.push(Hit::App(a.clone()));
        }
        for f in file_hits.into_iter().take(MAX_ROWS - self.hits.len()) {
            self.hits.push(Hit::File(f.clone()));
        }
    }

    fn icon(&mut self, app: &App) -> Option<Pixmap> {
        self.icons
            .entry(app.id.clone())
            .or_insert_with(|| apps::icon_path(app, 64).and_then(|p| load_icon(&p, 64)))
            .clone()
    }

    fn activate(&mut self, ctl: &Ctl) {
        match self.hits.get(self.selected) {
            Some(Hit::App(a)) => apps::launch(a),
            Some(Hit::Calc(v)) => {
                // Copy the result, like Spotlight.
                let _ = std::process::Command::new("wl-copy").arg(v).spawn();
            }
            Some(Hit::File(f)) => {
                let _ = std::process::Command::new("xdg-open").arg(&f.path).spawn();
            }
            None => return,
        }
        ctl.exit();
    }

    fn rows(&self) -> usize {
        self.hits.len().min(MAX_ROWS)
    }

    /// Height of the panel when settled.
    fn target_h(&self) -> f32 {
        let rows = self.rows();
        FIELD + if rows > 0 { 6.0 + rows as f32 * ROW + 8.0 } else { 0.0 }
    }
}

/// Lower is no match. Prefix beats word start beats substring beats subsequence.
fn score(name: &str, q: &str) -> Option<i32> {
    if name.starts_with(q) {
        return Some(400 - name.len() as i32);
    }
    if name.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(q)) {
        return Some(300 - name.len() as i32);
    }
    if name.contains(q) {
        return Some(200 - name.len() as i32);
    }
    let mut it = name.chars();
    if q.chars().all(|c| it.any(|n| n == c)) {
        return Some(100 - name.len() as i32);
    }
    None
}

fn format_num(v: f64) -> String {
    if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        let s = format!("{v:.10}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// A small arithmetic evaluator: + - * / ^ %, parentheses, decimals. Needs at least one operator.
fn calc(q: &str) -> Option<f64> {
    let s: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).map(|c| if c == ',' { '.' } else { c }).collect();
    if !s.iter().any(|c| "+-*/^%x×÷".contains(*c)) || !s.iter().any(|c| c.is_ascii_digit()) {
        return None;
    }
    if !s.iter().all(|c| c.is_ascii_digit() || "+-*/^%().x×÷".contains(*c)) {
        return None;
    }
    struct P {
        s: Vec<char>,
        i: usize,
    }
    impl P {
        fn peek(&self) -> Option<char> {
            self.s.get(self.i).copied()
        }
        fn expr(&mut self) -> Option<f64> {
            let mut v = self.term()?;
            while let Some(c) = self.peek() {
                match c {
                    '+' => {
                        self.i += 1;
                        v += self.term()?
                    }
                    '-' => {
                        self.i += 1;
                        v -= self.term()?
                    }
                    _ => break,
                }
            }
            Some(v)
        }
        fn term(&mut self) -> Option<f64> {
            let mut v = self.power()?;
            while let Some(c) = self.peek() {
                match c {
                    '*' | 'x' | '×' => {
                        self.i += 1;
                        v *= self.power()?
                    }
                    '/' | '÷' => {
                        self.i += 1;
                        v /= self.power()?
                    }
                    '%' => {
                        self.i += 1;
                        v %= self.power()?
                    }
                    _ => break,
                }
            }
            Some(v)
        }
        fn power(&mut self) -> Option<f64> {
            let b = self.unary()?;
            if self.peek() == Some('^') {
                self.i += 1;
                return Some(b.powf(self.power()?));
            }
            Some(b)
        }
        fn unary(&mut self) -> Option<f64> {
            match self.peek()? {
                '-' => {
                    self.i += 1;
                    Some(-self.unary()?)
                }
                '+' => {
                    self.i += 1;
                    self.unary()
                }
                '(' => {
                    self.i += 1;
                    let v = self.expr()?;
                    (self.peek() == Some(')')).then(|| self.i += 1)?;
                    Some(v)
                }
                _ => {
                    let start = self.i;
                    while self.peek().is_some_and(|c| c.is_ascii_digit() || c == '.') {
                        self.i += 1;
                    }
                    self.s[start..self.i].iter().collect::<String>().parse().ok()
                }
            }
        }
    }
    let mut p = P { s, i: 0 };
    let v = p.expr()?;
    (p.i == p.s.len() && v.is_finite()).then_some(v)
}

impl Widget for Launcher {
    fn spec(&self) -> Spec {
        Spec {
            namespace: "lumen-launcher",
            layer: Layer::Overlay,
            anchor: Anchor::TOP,
            margin: (TOP, 0, 0, 0),
            exclusive_zone: -1,
            keyboard: true,
        }
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        // Big enough for where the panel is going and where it still is.
        let h = self.target_h().max(self.panel.3).max(FIELD);
        (W, h.ceil() as u32 + 2)
    }

    fn glass(&self, _shell: &ShellModel, _w: u32, _h: u32) -> Vec<GlassRect> {
        let (x, y, w, h, r) = self.panel;
        if w < 2.0 || h < 2.0 {
            return Vec::new();
        }
        vec![GlassRect { x: x.round() as i32, y: y.round() as i32, w: w.round() as i32, h: h.round() as i32, radius: r.round() as u32, material: Material::Slab }]
    }

    fn input(&self, _shell: &ShellModel, _w: u32, _h: u32) -> Option<Vec<(i32, i32, i32, i32)>> {
        let (x, y, w, h, _) = self.panel;
        Some(vec![(x as i32, y as i32, w.ceil() as i32, h.ceil() as i32)])
    }

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, sw: u32, _h: u32) {
        self.springs.frame();
        // Appear: 0 = nothing, 1 = in place (with the springs' little overshoot).
        let k = self.springs.get(S_APPEAR, if self.leaving { 0.0 } else { 1.0 }).max(0.0);
        let want_w = if self.query.is_empty() { PILL_W } else { W as f32 - 4.0 };
        let pw = self.springs.get(S_WIDTH, want_w);
        let ph = self.springs.get(S_HEIGHT, self.target_h());
        // A droplet that swells into the pill: first round, then stretching out.
        let d = FIELD * (k * 1.6).min(1.0);
        let w = (d + (pw - FIELD) * k).max(0.0);
        let h = (d + (ph - FIELD) * k.min(1.0)).max(0.0);
        let x = (sw as f32 - w) / 2.0;
        let y = (FIELD - d) / 2.0;
        let r = RADIUS.min(d / 2.0);
        self.panel = (x, y, w, h, r);
        let a = ((k - 0.55) / 0.45).clamp(0.0, 1.0);
        if a <= 0.01 {
            return;
        }
        let white = [1.0, 1.0, 1.0, 0.96 * a];
        let dim = [1.0, 1.0, 1.0, 0.5 * a];
        // Magnifier and text, centred while empty (like GNOME), left once typing.
        let empty = self.query.is_empty();
        let text_w = if empty { self.font.width("Search", 17.0) } else { 0.0 };
        let left = if empty { x + (w - text_w - 26.0) / 2.0 } else { x + 18.0 };
        let mid = FIELD / 2.0;
        c.ring(left + 7.0, mid - 1.5, 6.0, 1.8, dim);
        c.rounded_rect(left + 11.5, mid + 3.0, 5.0, 2.0, 1.0, dim);
        let tx = left + 26.0;
        let base = mid + 6.0;
        if empty {
            c.text(&self.font, "Search", tx, base, 17.0, dim);
        } else {
            let adv = c.text(&self.font, &self.query, tx, base, 17.0, white);
            c.rounded_rect(tx + adv + 2.0, base - 16.0, 2.0, 21.0, 1.0, [0.2, 0.55, 1.0, a]);
        }
        let n = self.rows();
        if n == 0 || h <= FIELD + 2.0 {
            return;
        }
        // Darker under the results so they read over busy windows; the field stays clear glass.
        let ry0 = FIELD;
        let rh = (y + h - ry0).max(0.0);
        if rh > 1.0 {
            // Square top (it meets the field), rounded bottom like the glass.
            let bot = ry0 + rh;
            let rr = r.min(rh);
            let mut pts = vec![(x, ry0), (x + w, ry0)];
            for i in 0..=8 {
                let t = std::f32::consts::FRAC_PI_2 * i as f32 / 8.0;
                pts.push((x + w - rr + rr * t.cos(), bot - rr + rr * t.sin()));
            }
            for i in 0..=8 {
                let t = std::f32::consts::FRAC_PI_2 * (1.0 + i as f32 / 8.0);
                pts.push((x + rr + rr * t.cos(), bot - rr + rr * t.sin()));
            }
            c.polygon(&pts, [0.06, 0.06, 0.07, 0.55 * a]);
        }
        c.rounded_rect(x + 14.0, FIELD, w - 28.0, 1.0, 0.5, [1.0, 1.0, 1.0, 0.12 * a]);
        let top = FIELD + 6.0;
        let bottom = y + h - 4.0;
        // The selection glides between rows on a spring and stretches while it travels.
        let target = top + self.selected as f32 * ROW;
        let sy = self.springs.get(S_SELECT, target);
        let m = ((sy - target).abs() / ROW).clamp(0.0, 1.0);
        let (hx, hy, hw, hh) = (x + 7.0 + 3.0 * m, sy - 5.0 * m, w - 14.0 - 6.0 * m, ROW + 10.0 * m);
        if hy + hh <= bottom + 1.0 {
            c.rounded_rect(hx, hy, hw, hh, 12.0, [0.2, 0.5, 1.0, 0.85 * a]);
            c.glass_rim(hx, hy, hw, hh, 12.0, 0.55 * a);
        }
        for i in 0..n {
            let ry = top + i as f32 * ROW;
            // Rows show as the panel opens over them.
            let ra = a * ((bottom - ry) / ROW).clamp(0.0, 1.0);
            if ra <= 0.01 {
                break;
            }
            let (label, icon) = match &self.hits[i] {
                Hit::App(app) => {
                    let app = app.clone();
                    (app.name.clone(), self.icon(&app))
                }
                Hit::Calc(v) => (format!("= {v}"), None),
                Hit::File(f) => {
                    let key = format!("file:{}", lumen_shell::files::icon_name(f));
                    let name = lumen_shell::files::icon_name(f);
                    let img = self
                        .icons
                        .entry(key)
                        .or_insert_with(|| {
                            ["Adwaita", "hicolor"].iter().find_map(|t| freedesktop_icons::lookup(name).with_size(64).with_theme(t).find()).and_then(|p| load_icon(&p, 64))
                        })
                        .clone();
                    (f.name.clone(), img)
                }
            };
            if let Some(img) = &icon {
                c.image(img, x + 18.0, ry + 7.0, 30.0, ra);
            } else if matches!(self.hits[i], Hit::Calc(_)) {
                c.rounded_rect(x + 18.0, ry + 7.0, 30.0, 30.0, 7.0, [1.0, 0.62, 0.1, ra]);
                c.text(&self.bold, "=", x + 27.0, ry + 29.0, 20.0, [1.0, 1.0, 1.0, ra]);
            }
            let font = if matches!(self.hits[i], Hit::Calc(_)) { &self.bold } else { &self.font };
            if let Hit::File(f) = &self.hits[i] {
                // The name, and where it is under it (home as ~).
                let home = std::env::var("HOME").unwrap_or_default();
                let at = f.path.parent().map(|p| p.display().to_string().replacen(&home, "~", 1)).unwrap_or_default();
                c.text(font, &label, x + 60.0, ry + ROW / 2.0 - 1.0, 15.0, [1.0, 1.0, 1.0, 0.96 * ra]);
                c.text(&self.font, &at, x + 60.0, ry + ROW / 2.0 + 14.0, 11.5, [1.0, 1.0, 1.0, 0.55 * ra]);
            } else {
                c.text(font, &label, x + 60.0, ry + ROW / 2.0 + 6.0, 16.0, [1.0, 1.0, 1.0, 0.96 * ra]);
            }
        }
    }

    fn key(&mut self, ev: &KeyEvent, mods: &Modifiers, _shell: &ShellModel, ctl: &Ctl) -> bool {
        match ev.keysym {
            Keysym::Escape => {
                // First Escape clears the search, the next one leaves.
                if self.query.is_empty() {
                    ctl.exit();
                    false
                } else {
                    self.query.clear();
                    self.refresh();
                    true
                }
            }
            Keysym::Return | Keysym::KP_Enter => {
                self.activate(ctl);
                false
            }
            Keysym::Down | Keysym::Tab => {
                if self.rows() > 0 {
                    self.selected = (self.selected + 1) % self.rows();
                }
                true
            }
            Keysym::Up | Keysym::ISO_Left_Tab => {
                if self.rows() > 0 {
                    self.selected = (self.selected + self.rows() - 1) % self.rows();
                }
                true
            }
            Keysym::BackSpace => {
                if mods.ctrl {
                    self.query.clear();
                } else {
                    self.query.pop();
                }
                self.refresh();
                true
            }
            _ => match &ev.utf8 {
                Some(t) if !mods.ctrl && !mods.logo && t.chars().all(|c| !c.is_control()) && !t.is_empty() => {
                    self.query.push_str(t);
                    self.refresh();
                    true
                }
                _ => false,
            },
        }
    }

    fn click(&mut self, _x: f64, y: f64, _shell: &ShellModel, ctl: &Ctl) {
        let top = FIELD + 6.0;
        if (y as f32) >= top {
            let i = ((y as f32 - top) / ROW) as usize;
            if i < self.rows() {
                self.selected = i;
                self.activate(ctl);
            }
        }
    }

    fn animating(&self) -> bool {
        self.springs.moving()
    }

    fn tick(&mut self) -> bool {
        if let Ok(f) = self.fresh_files.try_recv() {
            self.files = f;
            if !self.query.is_empty() {
                let sel = self.selected;
                self.refresh();
                self.selected = sel.min(self.rows().saturating_sub(1));
                return true;
            }
        }
        // Tests: LUMEN_TEST_QUERY is "typed" a second after opening.
        if let Some(q) = self.test_query.take() {
            self.query = q;
            self.refresh();
            return true;
        }
        false
    }

    fn leave(&mut self) -> bool {
        self.leaving = true;
        true
    }

    fn keyboard_left(&mut self, ctl: &Ctl) {
        ctl.exit();
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The compositor opens and closes it with Activities; a newer one replaces one that is
    // still melting away.
    let _guard = lumen_shell::single::replace("lumen-launcher");
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let mut all = apps::all();
    // Lumen's own Settings, next to the binary.
    if let Some(dir) = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())) {
        let bin = dir.join("lumen-settings");
        if bin.exists() {
            all.push(apps::App {
                id: "lumen-settings".into(),
                name: "Lumen Settings".into(),
                icon: Some("preferences-system".into()),
                exec: Some(bin.display().to_string()),
                wm_class: None,
            });
        }
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    let mut springs = Springs::default();
    springs.snap(S_APPEAR, 0.0);
    springs.snap(S_WIDTH, PILL_W);
    springs.snap(S_HEIGHT, FIELD);
    let (files, stale) = lumen_shell::files::cached();
    let (tx, fresh_files) = std::sync::mpsc::channel();
    if stale {
        std::thread::spawn(move || {
            let _ = tx.send(lumen_shell::files::build());
        });
    }
    let mut launcher = Launcher {
        all,
        query: String::new(),
        hits: Vec::new(),
        selected: 0,
        icons: HashMap::new(),
        font,
        bold,
        springs,
        leaving: false,
        test_query: std::env::var("LUMEN_TEST_QUERY").ok(),
        panel: (0.0, 0.0, 0.0, 0.0, 0.0),
        files,
        fresh_files,
    };
    // `--overview` (from the compositor) changes nothing here; any other argument is a query
    // to start with (tests).
    if let Some(q) = std::env::args().skip(1).find(|a| a != "--overview") {
        // For tests: start with a query.
        launcher.query = q;
        launcher.refresh();
    }
    layer::run(launcher)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn calculator() {
        assert_eq!(calc("2+3*4"), Some(14.0));
        assert_eq!(calc("(2+3)*4"), Some(20.0));
        assert_eq!(calc("2^10"), Some(1024.0));
        assert_eq!(calc("1,5*2"), Some(3.0));
        assert_eq!(calc("-3+5"), Some(2.0));
        assert_eq!(calc("firefox"), None);
        assert_eq!(calc("42"), None);
        assert_eq!(format_num(0.1 + 0.2), "0.3");
    }

    #[test]
    fn scoring() {
        assert!(score("firefox", "fi").unwrap() > score("unifi", "fi").unwrap());
        assert!(score("gnome calculator", "calc").is_some());
        assert!(score("terminal", "trm").is_some());
        assert!(score("terminal", "xyz").is_none());
    }
}
