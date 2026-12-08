//! lumen-calendar: a month view on glass, opened from the menu-bar clock. Arrows or the chevrons
//! change month, T or a click on the title goes back to today, Escape or clicking elsewhere closes.

use chrono::{Datelike, Local, NaiveDate};
use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    ui::{Canvas, Font},
};
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};

const W: f32 = 300.0;
const PAD: f32 = 16.0;
const HEAD: f32 = 52.0;
const CELL: f32 = (W - 2.0 * PAD) / 7.0;
const DAYS: [&str; 7] = ["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"];
/// Notification Center under the month: a header, then cards.
const NC_HEAD: f32 = 34.0;
const CARD: f32 = 60.0;
const CARD_GAP: f32 = 8.0;
const MAX_CARDS: usize = 5;

/// `text` cut to fit `max` px, with an ellipsis.
fn fit(font: &Font, text: &str, size: f32, max: f32) -> String {
    if font.width(text, size) <= max {
        return text.to_string();
    }
    let mut t: String = text.to_string();
    while !t.is_empty() && font.width(&format!("{t}…"), size) > max {
        t.pop();
    }
    format!("{}…", t.trim_end())
}

struct Calendar {
    font: Font,
    bold: Font,
    /// First day of the month shown.
    month: NaiveDate,
    /// Chevron under the pointer / held (0 = back, 1 = forward).
    hover: Option<usize>,
    held: Option<usize>,
    springs: lumen_shell::liquid::Springs,
    /// Past notifications, newest first.
    notes: Vec<lumen_shell::history::Entry>,
}

/// Which chevron is at (x, y).
fn chevron_at(x: f32, y: f32) -> Option<usize> {
    if y >= HEAD {
        return None;
    }
    if x > W - PAD - 58.0 && x < W - PAD - 30.0 {
        Some(0)
    } else if x >= W - PAD - 30.0 {
        Some(1)
    } else {
        None
    }
}

fn first_of(d: NaiveDate) -> NaiveDate {
    d.with_day(1).unwrap()
}

fn add_months(d: NaiveDate, n: i32) -> NaiveDate {
    let m = d.year() * 12 + d.month0() as i32 + n;
    NaiveDate::from_ymd_opt(m.div_euclid(12), m.rem_euclid(12) as u32 + 1, 1).unwrap()
}

fn days_in(d: NaiveDate) -> u32 {
    (add_months(d, 1) - d).num_days() as u32
}

impl Calendar {
    fn rows(&self) -> u32 {
        let lead = self.month.weekday().num_days_from_monday();
        (lead + days_in(self.month)).div_ceil(7)
    }

    /// Height of the month card.
    fn month_h(&self) -> f32 {
        HEAD + 26.0 + self.rows() as f32 * CELL + PAD
    }

    fn cards(&self) -> usize {
        self.notes.len().min(MAX_CARDS)
    }

    /// Where card `i` is (y), below the month and the header.
    fn card_y(&self, i: usize) -> f32 {
        self.month_h() + 12.0 + NC_HEAD + i as f32 * (CARD + CARD_GAP)
    }

    /// The "Clear" button's rect in the header.
    fn clear_rect(&self) -> (f32, f32, f32, f32) {
        (W - 64.0, self.month_h() + 12.0 + 4.0, 56.0, 24.0)
    }
}

impl Widget for Calendar {
    fn spec(&self) -> Spec {
        Spec {
            namespace: "lumen-calendar",
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::RIGHT,
            margin: (36, 10, 0, 0),
            exclusive_zone: -1,
            keyboard: true,
        }
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        let n = self.cards();
        let h = if n == 0 { self.month_h() } else { self.card_y(n) - CARD_GAP + 4.0 };
        (W as u32, h.ceil() as u32)
    }

    fn glass(&self, _shell: &ShellModel, w: u32, _h: u32) -> Vec<GlassRect> {
        // The month on one slab, each notification on its own, as in macOS's Notification Center.
        let mut v = vec![GlassRect { x: 0, y: 0, w: w as i32, h: self.month_h() as i32, radius: 26, material: Material::Slab, alpha: 1.0 }];
        for i in 0..self.cards() {
            v.push(GlassRect { x: 0, y: self.card_y(i) as i32, w: w as i32, h: CARD as i32, radius: 20, material: Material::Slab, alpha: 1.0 });
        }
        v
    }

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, _w: u32, _h: u32) {
        let white = [1.0, 1.0, 1.0, 0.96];
        let dim = [1.0, 1.0, 1.0, 0.5];
        let title = self.month.format("%B %Y").to_string();
        c.text(&self.bold, &title, PAD + 4.0, 34.0, 17.0, white);
        // Chevrons on small glass buttons; they light up under the pointer and press in.
        self.springs.frame();
        for (i, (k, x)) in [(-1.0f32, W - PAD - 44.0), (1.0, W - PAD - 12.0)].into_iter().enumerate() {
            let hover = self.springs.get(i as u64 * 10, (self.hover == Some(i)) as u8 as f32);
            let held = self.springs.get(i as u64 * 10 + 1, (self.held == Some(i)) as u8 as f32);
            let r = 13.0;
            c.liquid_button(x - r, 28.0 - r, 2.0 * r, 2.0 * r, r, hover, held);
            c.polyline(&[(x - 3.0 * k, 22.0), (x + 3.0 * k, 28.0), (x - 3.0 * k, 34.0)], 2.0, [1.0, 1.0, 1.0, 0.8 + 0.2 * hover]);
        }
        let top = HEAD;
        for (i, d) in DAYS.iter().enumerate() {
            let x = PAD + i as f32 * CELL + CELL / 2.0 - self.font.width(d, 11.0) / 2.0;
            c.text(&self.font, d, x, top + 14.0, 11.0, dim);
        }
        let today = Local::now().date_naive();
        let lead = self.month.weekday().num_days_from_monday();
        for day in 1..=days_in(self.month) {
            let i = lead + day - 1;
            let (col, row) = (i % 7, i / 7);
            let cx = PAD + col as f32 * CELL + CELL / 2.0;
            let cy = top + 26.0 + row as f32 * CELL + CELL / 2.0;
            let date = self.month.with_day(day).unwrap();
            let is_today = date == today;
            if is_today {
                c.circle(cx, cy, CELL / 2.0 - 3.0, [1.0, 0.27, 0.23, 1.0]);
            }
            let s = day.to_string();
            let font = if is_today { &self.bold } else { &self.font };
            let weekend = col >= 5;
            let color = if is_today { white } else if weekend { [1.0, 1.0, 1.0, 0.6] } else { white };
            c.text(font, &s, cx - font.width(&s, 13.0) / 2.0, cy + 4.5, 13.0, color);
        }
        // Notification Center.
        if self.cards() > 0 {
            let hy = self.month_h() + 12.0;
            c.text(&self.bold, "Notifications", 6.0, hy + 21.0, 15.0, [1.0, 1.0, 1.0, 0.92]);
            let (bx, by, bw, bh) = self.clear_rect();
            c.rounded_rect(bx, by, bw, bh, bh / 2.0, [1.0, 1.0, 1.0, 0.16]);
            c.text(&self.font, "Clear", bx + bw / 2.0 - self.font.width("Clear", 12.0) / 2.0, by + 16.0, 12.0, white);
            for (i, n) in self.notes.iter().take(MAX_CARDS).enumerate() {
                let y = self.card_y(i);
                let ago = lumen_shell::history::ago(n.when);
                let aw = self.font.width(&ago, 11.0);
                let app = fit(&self.font, &n.app.to_uppercase(), 10.5, W - 2.0 * 14.0 - aw - 10.0);
                c.text(&self.font, &app, 14.0, y + 17.0, 10.5, dim);
                c.text(&self.font, &ago, W - 14.0 - aw, y + 17.0, 11.0, dim);
                let title = if n.summary.is_empty() { n.app.clone() } else { n.summary.clone() };
                c.text(&self.bold, &fit(&self.bold, &title, 13.0, W - 28.0), 14.0, y + 35.0, 13.0, white);
                if !n.body.is_empty() {
                    c.text(&self.font, &fit(&self.font, &n.body, 12.5, W - 28.0), 14.0, y + 51.0, 12.5, [1.0, 1.0, 1.0, 0.8]);
                }
            }
        }
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let h = pos.and_then(|(x, y)| chevron_at(x as f32, y as f32));
        let changed = h != self.hover;
        self.hover = h;
        changed
    }

    fn press(&mut self, x: f64, y: f64, _shell: &ShellModel) -> bool {
        self.held = chevron_at(x as f32, y as f32);
        self.held.is_some()
    }

    fn animating(&self) -> bool {
        self.springs.moving()
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        self.held = None;
        let (x, y) = (x as f32, y as f32);
        let (bx, by, bw, bh) = self.clear_rect();
        if self.cards() > 0 && x >= bx && x <= bx + bw && y >= by && y <= by + bh {
            lumen_shell::history::clear();
            self.notes.clear();
            return;
        }
        if y < HEAD {
            if x > W - PAD - 56.0 && x < W - PAD - 30.0 {
                self.month = add_months(self.month, -1);
            } else if x >= W - PAD - 30.0 {
                self.month = add_months(self.month, 1);
            } else {
                self.month = first_of(Local::now().date_naive());
            }
        }
    }

    fn key(&mut self, ev: &KeyEvent, _mods: &Modifiers, _shell: &ShellModel, ctl: &Ctl) -> bool {
        match ev.keysym {
            Keysym::Escape => ctl.exit(),
            Keysym::Left | Keysym::Up | Keysym::Prior => self.month = add_months(self.month, -1),
            Keysym::Right | Keysym::Down | Keysym::Next => self.month = add_months(self.month, 1),
            Keysym::t | Keysym::T | Keysym::Home => self.month = first_of(Local::now().date_naive()),
            _ => return false,
        }
        true
    }

    fn keyboard_left(&mut self, ctl: &Ctl) {
        ctl.exit();
    }

    fn tick(&mut self) -> bool {
        // New notifications show up while open; times ("5m") move on.
        self.notes = lumen_shell::history::load();
        true
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let Some(_guard) = lumen_shell::single::toggle("lumen-calendar") else {
        return Ok(());
    };
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let month = std::env::args()
        .nth(1)
        .and_then(|s| NaiveDate::parse_from_str(&format!("{s}-01"), "%Y-%m-%d").ok())
        .unwrap_or_else(|| first_of(Local::now().date_naive()));
    let notes = lumen_shell::history::load();
    layer::run(Calendar { font, bold, month, hover: None, held: None, springs: Default::default(), notes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn months() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 1).unwrap();
        assert_eq!(add_months(d, 1), NaiveDate::from_ymd_opt(2027, 1, 1).unwrap());
        assert_eq!(add_months(d, -12), NaiveDate::from_ymd_opt(2025, 12, 1).unwrap());
        assert_eq!(days_in(NaiveDate::from_ymd_opt(2028, 2, 1).unwrap()), 29);
        assert_eq!(days_in(d), 31);
    }
}
