//! lumen-menu: the menu-bar menus (the app menu, File, Edit, View, Window, Help) as glass
//! dropdowns under their titles, as on macOS. Opened by a click on a title (`lumen-menu INDEX`).
//! While one is open, moving over another title switches to it; arrows move, Return picks,
//! Escape or a click anywhere else closes. Commands go to the active window through
//! lumen_shell_v1 (close, minimise, zoom, the Edit shortcuts...).

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    apps::{self, App},
    layer::{self, Action, Ctl, GlassRect, ShellModel, Spec, Widget},
    liquid::Springs,
    menubar::{self, HEIGHT, TEXT},
    ui::{Canvas, Font},
};
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};

// macOS Tahoe menu metrics (pt): 22 rows, 5 pt inset around the rows, the text 20 pt in from
// the panel's edge (a checkmark column), separators 11 pt tall inset 10.
const ROW: f32 = 22.0;
const SEP: f32 = 11.0;
const PAD: f32 = 5.0;
const RADIUS: f32 = 11.0;
const MIN_W: f32 = 200.0;
const TEXT_X: f32 = 22.0;
const ACCENT: [f32; 4] = [0.04, 0.52, 1.0, 1.0];
/// Room around the panel inside the surface (its edge highlight, a hair of slack).
const MARGIN: f32 = 2.0;
/// The panel's gap under the menu bar.
const DROP: f32 = 4.0;

#[derive(Clone)]
enum Do {
    Win(Action),
    /// Start another copy of the app (New Window).
    Launch,
    /// Raise another window of the app.
    Activate(u32),
    /// Dock menu: start the dock's app, do something to its windows, keep it or not.
    LaunchDock,
    /// One of the dock app's desktop actions ("Listen").
    DockAction(usize),
    AppWin(u32, Action),
    Pin(bool),
    /// A tray item's menu entry (DBusMenu id).
    Tray(i32),
    /// The dock app's music player: an MPRIS method (PlayPause, Next).
    Media(&'static str),
    Nothing,
}

/// A tray icon's menu: the app's DBusMenu, hung under the icon.
struct TrayAt {
    bus: String,
    path: String,
    cx: f32,
    title: String,
    entries: Vec<lumen_shell::sni::MenuEntry>,
}

/// A menu for a dock icon: the app, the icon's centre in the dock, the dock's width, and how far
/// the menu's bottom sits above the screen's bottom edge.
struct DockAt {
    app: App,
    cx: f32,
    dock_w: f32,
    bottom: f32,
    /// The app's music player, if it has one with a track.
    player: Option<lumen_shell::mpris::NowPlaying>,
    /// Kept in the dock (read once: the lookup can run gsettings).
    kept: bool,
}

#[derive(Clone)]
enum Item {
    Row { label: String, keys: &'static str, what: Do, enabled: bool, checked: bool },
    Sep,
}

fn row(label: impl Into<String>, keys: &'static str, what: Do, enabled: bool) -> Item {
    Item::Row { label: label.into(), keys, what, enabled, checked: false }
}

struct Menu {
    regular: Font,
    /// The menu bar's title face (the panel's), so the copy drawn on the pill lines up.
    bar: Font,
    bold: Font,
    /// For the ⌘ ⇧ ⌃ glyphs Geist lacks.
    symbols: Font,
    apps: Vec<App>,
    open: usize,
    selected: Option<usize>,
    /// Where the pointer is (logical).
    pointer: Option<(f32, f32)>,
    springs: Springs,
    /// The menu panel as last drawn (x, y, w, h) and the bar titles.
    panel: (f32, f32, f32, f32),
    titles: Vec<(String, bool, f32, f32)>,
    dock: Option<DockAt>,
    tray: Option<TrayAt>,
}

impl Menu {
    /// A dock icon's menu, as on macOS: its windows, then Keep in Dock, Show, Hide, Quit.
    fn dock_items(&self, d: &DockAt, shell: &ShellModel) -> Vec<Item> {
        let mine: Vec<_> = shell
            .toplevels
            .iter()
            .filter(|t| apps::for_app_id(&self.apps, &t.app_id).map(|a| a.id.as_str()).unwrap_or(t.app_id.as_str()) == d.app.id)
            .collect();
        let kept = d.kept;
        let mut v = Vec::new();
        // Its music first, as macOS's Music menu: what plays and the transport.
        if let Some(p) = &d.player {
            let what = if p.artist.is_empty() { p.title.clone() } else { format!("{} – {}", p.title, p.artist) };
            v.push(row(&what, "", Do::Nothing, false));
            v.push(row(if p.playing { "Pause" } else { "Play" }, "", Do::Media("PlayPause"), !p.playing || p.can_pause));
            v.push(row("Next", "", Do::Media("Next"), p.can_next));
            v.push(Item::Sep);
        }
        for t in &mine {
            let label = if t.title.is_empty() { d.app.name.clone() } else { t.title.clone() };
            v.push(Item::Row { label, keys: "", what: Do::Activate(t.id), enabled: true, checked: t.id == shell.active });
        }
        if !mine.is_empty() {
            v.push(Item::Sep);
        }
        v.push(row("New Window", "", Do::LaunchDock, true));
        // the app's own shortcuts from its desktop file (WetOwl Desk: Listen)
        for (i, (name, _)) in d.app.actions.iter().enumerate() {
            v.push(row(name, "", Do::DockAction(i), true));
        }
        v.push(Item::Sep);
        v.push(Item::Row { label: "Keep in Dock".into(), keys: "", what: Do::Pin(!kept), enabled: true, checked: kept });
        if let Some(t) = mine.first() {
            v.push(Item::Sep);
            v.push(row("Hide", "", Do::AppWin(t.id, Action::HideApp), true));
            v.push(row("Quit", "", Do::AppWin(t.id, Action::QuitApp), true));
        }
        v
    }

    fn app(&self, shell: &ShellModel) -> (String, Option<App>) {
        match shell.active() {
            Some(t) => {
                let app = apps::for_app_id(&self.apps, &t.app_id).cloned();
                (app.as_ref().map(|a| a.name.clone()).unwrap_or_else(|| apps::pretty(&t.app_id)), app)
            }
            None => ("Lumen".into(), None),
        }
    }

    fn tray_items(t: &TrayAt) -> Vec<Item> {
        let mut v: Vec<Item> = Vec::new();
        for e in &t.entries {
            if e.separator {
                if !matches!(v.last(), None | Some(Item::Sep)) {
                    v.push(Item::Sep);
                }
                continue;
            }
            let label = if e.depth > 0 { format!("    {}", e.label) } else { e.label.clone() };
            v.push(Item::Row { label, keys: "", what: Do::Tray(e.id), enabled: e.enabled, checked: e.checked == Some(true) });
        }
        if matches!(v.last(), Some(Item::Sep)) {
            v.pop();
        }
        if v.is_empty() {
            v.push(row(if t.title.is_empty() { "No menu".to_string() } else { t.title.clone() }, "", Do::Nothing, false));
        }
        v
    }

    fn items(&self, shell: &ShellModel) -> Vec<Item> {
        if let Some(t) = &self.tray {
            return Self::tray_items(t);
        }
        if let Some(d) = &self.dock {
            return self.dock_items(d, shell);
        }
        let (name, app) = self.app(shell);
        let win = shell.active().is_some();
        match self.open {
            0 => vec![
                row(format!("About {name}"), "", Do::Nothing, false),
                Item::Sep,
                row(format!("Hide {name}"), "⌘H", Do::Win(Action::HideApp), win),
                Item::Sep,
                row(format!("Quit {name}"), "⌘Q", Do::Win(Action::QuitApp), win),
            ],
            1 => vec![
                row("New Window", "⌘N", Do::Launch, app.is_some()),
                row("New Tab", "⌘T", Do::Win(Action::NewTab), win),
                Item::Sep,
                row("Close Window", "⌘W", Do::Win(Action::Close), win),
            ],
            2 => vec![
                row("Undo", "⌘Z", Do::Win(Action::Undo), win),
                row("Redo", "⇧⌘Z", Do::Win(Action::Redo), win),
                Item::Sep,
                row("Cut", "⌘X", Do::Win(Action::Cut), win),
                row("Copy", "⌘C", Do::Win(Action::Copy), win),
                row("Paste", "⌘V", Do::Win(Action::Paste), win),
                row("Select All", "⌘A", Do::Win(Action::SelectAll), win),
                Item::Sep,
                row("Find…", "⌘F", Do::Win(Action::Find), win),
            ],
            3 => vec![row("Enter Full Screen", "⌃⌘F", Do::Win(Action::Fullscreen), win)],
            4 => {
                let mut v = vec![
                    row("Minimize", "⌘M", Do::Win(Action::Minimize), win),
                    row("Zoom", "", Do::Win(Action::Zoom), win),
                    Item::Sep,
                    row("Bring All to Front", "", Do::Win(Action::Front), win),
                ];
                // The app's windows, the active one ticked.
                if let Some(active) = shell.active() {
                    let mine: Vec<_> = shell.toplevels.iter().filter(|t| t.app_id == active.app_id).collect();
                    if !mine.is_empty() {
                        v.push(Item::Sep);
                        for t in mine {
                            let label = if t.title.is_empty() { name.clone() } else { t.title.clone() };
                            v.push(Item::Row { label, keys: "", what: Do::Activate(t.id), enabled: true, checked: t.id == active.id });
                        }
                    }
                }
                v
            }
            _ => vec![row(format!("{name} Help"), "", Do::Nothing, false)],
        }
    }

    /// The panel's size for `items`.
    fn size_for(&self, items: &[Item]) -> (f32, f32) {
        let mut w: f32 = MIN_W;
        let mut h = 2.0 * PAD;
        for it in items {
            match it {
                Item::Row { label, keys, .. } => {
                    let lw = self.regular.width(label, TEXT) + TEXT_X + 16.0;
                    let kw = if keys.is_empty() { 0.0 } else { self.symbols.width(keys, TEXT) + 32.0 };
                    w = w.max(lw + kw + 12.0);
                    h += ROW;
                }
                Item::Sep => h += SEP,
            }
        }
        (w.min(420.0).ceil(), h)
    }

    /// The row index under (x, y), if it can be picked.
    fn row_at(&self, items: &[Item], x: f32, y: f32) -> Option<usize> {
        let (px, py, pw, _) = self.panel;
        if x < px || x > px + pw {
            return None;
        }
        let mut ry = py + PAD;
        for (i, it) in items.iter().enumerate() {
            let h = if matches!(it, Item::Sep) { SEP } else { ROW };
            if y >= ry && y < ry + h {
                return matches!(it, Item::Row { enabled: true, .. }).then_some(i);
            }
            ry += h;
        }
        None
    }

    fn step(&mut self, items: &[Item], dir: i32) {
        let n = items.len() as i32;
        let mut i = self.selected.map(|s| s as i32).unwrap_or(if dir > 0 { -1 } else { n });
        for _ in 0..n {
            i += dir;
            if i < 0 || i >= n {
                i = i.rem_euclid(n);
            }
            if matches!(items[i as usize], Item::Row { enabled: true, .. }) {
                self.selected = Some(i as usize);
                return;
            }
        }
    }

    fn switch(&mut self, to: usize) {
        if to != self.open {
            self.open = to;
            self.selected = None;
        }
    }

    fn run(&self, item: &Item, shell: &ShellModel, ctl: &Ctl) {
        let Item::Row { what, enabled: true, .. } = item else {
            return;
        };
        match what {
            Do::Win(a) => {
                if let Some(t) = shell.active() {
                    ctl.window_action(t.id, *a);
                }
            }
            Do::Launch => {
                if let (_, Some(app)) = self.app(shell) {
                    apps::launch(&app);
                }
            }
            Do::Activate(id) => ctl.activate(*id),
            Do::LaunchDock => {
                if let Some(d) = &self.dock {
                    apps::launch(&d.app);
                }
            }
            Do::DockAction(i) => {
                if let Some(d) = &self.dock {
                    apps::launch_action(&d.app, *i);
                }
            }
            Do::AppWin(id, a) => ctl.window_action(*id, *a),
            Do::Pin(keep) => {
                if let Some(d) = &self.dock {
                    apps::set_pinned(&self.apps, &d.app.id, *keep);
                }
            }
            Do::Media(m) => {
                if let Some(p) = self.dock.as_ref().and_then(|d| d.player.as_ref()) {
                    if let Ok(conn) = zbus::blocking::Connection::session() {
                        lumen_shell::mpris::command(&conn, &p.bus, m);
                    }
                }
            }
            Do::Tray(id) => {
                if let Some(t) = &self.tray {
                    lumen_shell::sni::menu_clicked(&t.bus, &t.path, *id);
                }
            }
            Do::Nothing => {}
        }
        ctl.exit();
    }
}

impl Widget for Menu {
    fn spec(&self) -> Spec {
        // The whole screen takes input while a menu is open: a click anywhere else closes it
        // (and goes nowhere, as on macOS).
        // Only as big as the menu (a full-screen surface cost ~15 ms a frame): the compositor
        // closes it on a press anywhere else, as a popup grab. Menu-bar menus take the bar's
        // strip too, so moving over another title switches to its menu.
        let (anchor, margin) = if let Some(d) = &self.dock {
            (Anchor::BOTTOM, (0, 0, (d.bottom - MARGIN).max(0.0) as i32, 0))
        } else if let Some(t) = &self.tray {
            (Anchor::TOP | Anchor::LEFT, (0, 0, 0, ((t.cx - 12.0 - MARGIN).max(6.0)) as i32))
        } else {
            (Anchor::TOP | Anchor::LEFT | Anchor::RIGHT, (0, 0, 0, 0))
        };
        Spec { namespace: "lumen-menu", layer: Layer::Overlay, anchor, margin, exclusive_zone: -1, keyboard: true }
    }

    fn size(&self, shell: &ShellModel) -> (u32, u32) {
        let (w, h) = self.size_for(&self.items(shell));
        if let Some(d) = &self.dock {
            // Centred on the screen like the dock; the menu sits over its icon, off centre.
            let off = (d.cx - d.dock_w / 2.0).abs();
            ((2.0 * off + w + 2.0 * MARGIN).ceil() as u32, (h + 2.0 * MARGIN).ceil() as u32)
        } else if self.tray.is_some() {
            ((w + 2.0 * MARGIN).ceil() as u32, (HEIGHT as f32 + DROP + h + MARGIN).ceil() as u32)
        } else {
            (0, (HEIGHT as f32 + DROP + h + MARGIN).ceil() as u32)
        }
    }

    fn glass(&self, _shell: &ShellModel, _w: u32, _h: u32) -> Vec<GlassRect> {
        let mut out = Vec::new();
        // The open title is lifted on a small glass pill, the menu hangs under it.
        if let Some((_, _, tx, tw)) = self.titles.get(self.open).filter(|_| self.dock.is_none() && self.tray.is_none()) {
            out.push(GlassRect { x: (tx - 9.0).round() as i32, y: 4, w: (tw + 18.0).round() as i32, h: HEIGHT as i32 - 8, radius: 8, material: Material::Clear, alpha: 1.0 });
        }
        let (x, y, w, h) = self.panel;
        if w > 1.0 && h > 1.0 {
            out.push(GlassRect { x: x.round() as i32, y: y.round() as i32, w: w.round() as i32, h: h.round() as i32, radius: RADIUS as u32, material: Material::Slab, alpha: 1.0 });
        }
        out
    }

    fn draw(&mut self, c: &mut Canvas, shell: &ShellModel, sw: u32, sh: u32) {
        self.springs.frame();
        let items = self.items(shell);
        let (w, h) = self.size_for(&items);
        // macOS shows menus at once and fades them in over a few frames: no unfolding.
        let a = self.springs.get(2, 1.0).clamp(0.0, 1.0);
        let hh = h;
        let (x, y) = if self.tray.is_some() {
            // Under its icon, as macOS menu-bar extras.
            (MARGIN, HEIGHT as f32 + DROP)
        } else if let Some(d) = &self.dock {
            // Above the icon.
            let off = d.cx - d.dock_w / 2.0;
            (sw as f32 / 2.0 + off - w / 2.0, sh as f32 - MARGIN - hh)
        } else {
            let (name, _) = self.app(shell);
            self.titles = menubar::titles(&self.bar, &self.bold, &name);
            let Some((title, bold, tx, _)) = self.titles.get(self.open).cloned() else {
                return;
            };
            // The title again on its pill (the glass under it blurs the bar's own text).
            let base = HEIGHT as f32 / 2.0 + TEXT * 0.36;
            let font = if bold { &self.bold } else { &self.bar };
            // Dark over a light backdrop, as the bar's own text.
            let v = if shell.backdrop.is_some_and(|l| l > 160) { 0.08 } else { 1.0 };
            c.text(font, &title, tx, base, TEXT, [v, v, v, 1.0]);
            ((tx - 9.0).min(sw as f32 - w - 6.0).max(6.0), HEIGHT as f32 + DROP)
        };
        self.panel = (x, y, w, hh);
        // macOS's dark menu material: a deep translucent grey over the blur, a hairline light
        // rim inside a dark outline.
        c.rounded_rect(x, y, w, hh, RADIUS, [0.12, 0.12, 0.13, 0.62 * a]);
        {
            // Brighter along the top, as light from above.
            let sc = c.scale;
            let (top, bot) = (y * sc, (y + hh) * sc);
            lumen_shell::ui::stroke_rrect(&mut c.pixmap, x * sc, y * sc, w * sc, hh * sc, RADIUS * sc, sc, [1.0, 1.0, 1.0], |_, py| {
                let t = ((py - top) / (bot - top)).clamp(0.0, 1.0);
                (0.20 - 0.12 * t) * a
            });
        }
        let mut ry = y + PAD;
        for (i, it) in items.iter().enumerate() {
            if ry + ROW > y + hh + 1.0 {
                break;
            }
            match it {
                Item::Sep => {
                    c.rounded_rect(x + 10.0 + PAD, ry + SEP / 2.0 - 0.5, w - 20.0 - 2.0 * PAD, 1.0, 0.5, [1.0, 1.0, 1.0, 0.12 * a]);
                    ry += SEP;
                }
                Item::Row { label, keys, enabled, checked, .. } => {
                    let sel = self.selected == Some(i) && *enabled;
                    if sel {
                        c.rounded_rect(x + PAD, ry, w - 2.0 * PAD, ROW, 6.0, [ACCENT[0], ACCENT[1], ACCENT[2], a]);
                    }
                    let alpha = if *enabled { 0.92 } else { 0.28 } * a;
                    let col = [1.0, 1.0, 1.0, if sel { a } else { alpha }];
                    let tb = ry + ROW / 2.0 + TEXT * 0.36;
                    if *checked {
                        c.polyline(&[(x + 9.5, ry + 11.5), (x + 12.5, ry + 14.5), (x + 17.0, ry + 8.0)], 1.5, col);
                    }
                    c.text(&self.regular, label, x + TEXT_X, tb, TEXT, col);
                    if !keys.is_empty() {
                        let kw = self.symbols.width(keys, TEXT);
                        let kc = [1.0, 1.0, 1.0, if sel { a } else { 0.45 * a }];
                        c.text(&self.symbols, keys, x + w - 12.0 - kw, tb, TEXT, kc);
                    }
                    ry += ROW;
                }
            }
        }
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, shell: &ShellModel) -> bool {
        self.pointer = pos.map(|(x, y)| (x as f32, y as f32));
        let Some((x, y)) = self.pointer else {
            return false;
        };
        // Over the bar: another title opens its menu.
        if y < HEIGHT as f32 && self.dock.is_none() && self.tray.is_none() {
            if let Some(i) = menubar::title_at(&self.titles, x) {
                self.switch(i);
            }
            return true;
        }
        let items = self.items(shell);
        let at = self.row_at(&items, x, y);
        if at.is_some() || !(x >= self.panel.0 && x <= self.panel.0 + self.panel.2) {
            self.selected = at;
        }
        true
    }

    fn click(&mut self, x: f64, y: f64, shell: &ShellModel, ctl: &Ctl) {
        let (x, y) = (x as f32, y as f32);
        let items = self.items(shell);
        if let Some(i) = self.row_at(&items, x, y) {
            self.run(&items[i], shell, ctl);
            return;
        }
        let (px, py, pw, ph) = self.panel;
        let inside = x >= px && x <= px + pw && y >= py && y <= py + ph;
        // A separator or disabled row keeps the menu; anything else closes it.
        if !inside {
            ctl.exit();
        }
    }

    fn key(&mut self, ev: &KeyEvent, _mods: &Modifiers, shell: &ShellModel, ctl: &Ctl) -> bool {
        let items = self.items(shell);
        match ev.keysym {
            Keysym::Escape => ctl.exit(),
            Keysym::Down => self.step(&items, 1),
            Keysym::Up => self.step(&items, -1),
            Keysym::Left | Keysym::Right if self.dock.is_some() || self.tray.is_some() => {}
            Keysym::Left => self.switch((self.open + self.titles.len().max(1) - 1) % self.titles.len().max(1)),
            Keysym::Right => self.switch((self.open + 1) % self.titles.len().max(1)),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                if let Some(i) = self.selected {
                    self.run(&items[i], shell, ctl);
                }
            }
            _ => return false,
        }
        true
    }

    fn keyboard_left(&mut self, ctl: &Ctl) {
        ctl.exit();
    }

    fn animating(&self) -> bool {
        self.springs.moving()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let open: usize = args.first().and_then(|a| a.parse().ok()).unwrap_or(0);
    let all = apps::all();
    // lumen-menu --dock APP_ID ICON_CX DOCK_W BOTTOM
    let dock = (args.first().map(String::as_str) == Some("--dock")).then(|| {
        let f = |i: usize| args.get(i).and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0);
        let id = args.get(1).cloned().unwrap_or_default();
        let app = all.iter().find(|a| a.id == id).cloned().unwrap_or(App { id: id.clone(), name: apps::pretty(&id), icon: None, exec: None, wm_class: None, actions: Vec::new() });
        // A quick look for its player (D-Bus, before the menu shows; a few ms).
        let player = zbus::blocking::Connection::session()
            .ok()
            .and_then(|c| lumen_shell::mpris::all(&c).into_iter().find(|p| lumen_shell::mpris::is_app(p, &app.id, &app.name)));
        let kept = apps::pinned(&all).iter().any(|a| a.id == app.id);
        DockAt { app, cx: f(2), dock_w: f(3), bottom: f(4), player, kept }
    });
    // lumen-menu --sni BUS MENU_PATH ICON_CX TITLE
    let tray = (args.first().map(String::as_str) == Some("--sni")).then(|| {
        let (bus, path) = (args.get(1).cloned().unwrap_or_default(), args.get(2).cloned().unwrap_or_default());
        let entries = lumen_shell::sni::menu(&bus, &path);
        TrayAt { cx: args.get(3).and_then(|v| v.parse().ok()).unwrap_or(0.0), title: args.get(4).cloned().unwrap_or_default(), bus, path, entries }
    });
    // The menu bar has no app menus any more (MacShell-style bar, logo only on the left): only
    // the dock's and the tray icons' menus remain.
    if dock.is_none() && tray.is_none() {
        return Ok(());
    }
    // One menu at a time: a click on a title while its menu is open closes it.
    let Some(_guard) = lumen_shell::single::toggle("lumen-menu") else {
        return Ok(());
    };
    let regular = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bar = Font::load("Geist:medium").or_else(|| Font::load("Geist")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let symbols = Font::load("Adwaita Sans").or_else(|| Font::load("DejaVu Sans")).ok_or("no symbol font")?;
    let mut springs = Springs::default();
    springs.snap(2, 0.0);
    let selected = std::env::var("LUMEN_TEST_MENU_ROW").ok().and_then(|v| v.parse().ok());
    layer::run(Menu {
        regular,
        bar,
        bold,
        symbols,
        apps: all,
        open,
        selected,
        pointer: None,
        springs,
        panel: (0.0, 0.0, 0.0, 0.0),
        titles: Vec::new(),
        dock,
        tray,
    })
}
