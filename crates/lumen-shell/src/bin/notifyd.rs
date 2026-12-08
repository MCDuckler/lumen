//! lumen-notifyd: the desktop notification server (org.freedesktop.Notifications) with
//! macOS-style banners on glass in the top-right corner.
//!
//! Banners stay 5 s (or the sender's timeout; 0 = until clicked). Clicking one runs its default
//! action and dismisses it. Exits quietly if another notification server owns the name.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use calloop::channel::{channel, Event as ChannelEvent, Sender};
use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    apps,
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    liquid::Springs,
    ui::{load_icon, Canvas, Font},
};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, Layer};
use zbus::zvariant::OwnedValue;

const PATH: &str = "/org/freedesktop/Notifications";
const IFACE: &str = "org.freedesktop.Notifications";

const W: f32 = 356.0;
const H: f32 = 74.0;
const GAP: f32 = 10.0;
const MAX: usize = 4;
const DEFAULT_SECS: f64 = 5.0;

enum Msg {
    Show(Note),
    Close(u32),
}

struct Note {
    id: u32,
    app: String,
    icon: String,
    summary: String,
    body: String,
    actions: Vec<String>,
    /// None: until clicked.
    timeout: Option<Duration>,
}

struct Banner {
    note: Note,
    icon: Option<Pixmap>,
    shown: Instant,
}

struct Server {
    tx: Sender<Msg>,
    next: u32,
}

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Server {
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &mut self,
        app_name: String,
        replaces_id: u32,
        app_icon: String,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let id = if replaces_id != 0 {
            replaces_id
        } else {
            self.next += 1;
            self.next
        };
        // Hints may carry the desktop entry or an image path instead of app_icon.
        let hint = |k: &str| hints.get(k).and_then(|v| String::try_from(v.try_clone().ok()?).ok());
        let icon = [Some(app_icon), hint("image-path"), hint("image_path"), hint("desktop-entry")]
            .into_iter()
            .flatten()
            .find(|s| !s.is_empty())
            .unwrap_or_default();
        let timeout = match expire_timeout {
            0 => None,
            t if t > 0 => Some(Duration::from_millis(t as u64)),
            // Banners with buttons wait for an answer (macOS "alerts"), for a while.
            _ if actions.chunks(2).any(|a| a[0] != "default") => Some(Duration::from_secs(60)),
            _ => Some(Duration::from_secs_f64(DEFAULT_SECS)),
        };
        let body = strip_markup(&body);
        lumen_shell::history::append(&app_name, &summary, &body);
        // Focus (Do Not Disturb): kept in Notification Center only; urgent ones and AirDrop
        // requests still come through, as on macOS.
        let urgent = hints.get("urgency").and_then(|v| u8::try_from(v.try_clone().ok()?).ok()) == Some(2);
        if lumen_shell::localsend::setting("focus").as_deref() == Some("on") && !urgent && app_name != "AirDrop" {
            return id;
        }
        let _ = self.tx.send(Msg::Show(Note { id, app: app_name, icon, summary, body, actions, timeout }));
        id
    }

    fn close_notification(&mut self, id: u32) {
        let _ = self.tx.send(Msg::Close(id));
    }

    fn get_capabilities(&self) -> Vec<String> {
        vec!["body".into(), "actions".into(), "icon-static".into()]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        ("Lumen".into(), "Lumen".into(), env!("CARGO_PKG_VERSION").into(), "1.2".into())
    }
}

/// Bodies may carry a little HTML (<b>, <i>, <a>); banners show plain text.
fn strip_markup(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut tag = false;
    for c in s.chars() {
        match c {
            '<' => tag = true,
            '>' if tag => tag = false,
            _ if !tag => out.push(c),
            _ => {}
        }
    }
    out.replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"").replace("&apos;", "'")
}

struct Notifs {
    banners: Vec<Banner>,
    all_apps: Vec<apps::App>,
    font: Font,
    bold: Font,
    conn: Option<zbus::blocking::Connection>,
    /// Pointer position (logical) while over the banners.
    pointer: Option<(f32, f32)>,
    springs: Springs,
}

/// The close button of a banner at (x, y): centre and radius.
fn close_button(x: f32, y: f32) -> (f32, f32, f32) {
    (x + 4.0, y + 5.0, 9.0)
}

/// Which banner is at logical y.
/// A banner's buttons (its actions other than "default"), stacked on the right as macOS
/// shows them: (key, label, rect x, y, w, h).
fn action_buttons(note: &Note, x: f32, y: f32) -> Vec<(String, String, f32, f32, f32, f32)> {
    let acts: Vec<(String, String)> = note.actions.chunks(2).filter(|a| a.len() == 2 && a[0] != "default").map(|a| (a[0].clone(), a[1].clone())).take(2).collect();
    let n = acts.len() as f32;
    let bw = 86.0;
    let bh = if n > 1.0 { 26.0 } else { 30.0 };
    let top = y + (H - (n * bh + (n - 1.0).max(0.0) * 6.0)) / 2.0;
    acts.into_iter()
        .enumerate()
        .map(|(i, (k, l))| (k, l, x + W - 12.0 - bw, top + i as f32 * (bh + 6.0), bw, bh))
        .collect()
}

fn banner_at(y: f32) -> Option<usize> {
    let i = ((y - 6.0) / (H + GAP)).floor();
    (i >= 0.0 && (y - 6.0) - i * (H + GAP) < H).then_some(i as usize)
}

impl Notifs {
    fn icon_for(&self, note: &Note) -> Option<Pixmap> {
        let path = std::path::Path::new(note.icon.strip_prefix("file://").unwrap_or(&note.icon));
        if path.is_absolute() && path.exists() {
            return load_icon(path, 72);
        }
        let by_name = |name: &str| -> Option<Pixmap> {
            if name.is_empty() {
                return None;
            }
            let app = apps::for_app_id(&self.all_apps, name).cloned().unwrap_or(apps::App {
                id: name.to_string(),
                name: name.to_string(),
                icon: Some(name.to_string()),
                exec: None,
                wm_class: None,
                actions: Vec::new(),
            });
            apps::icon_path(&app, 64).and_then(|p| load_icon(&p, 72))
        };
        by_name(&note.icon).or_else(|| by_name(&note.app)).or_else(|| by_name(&note.app.to_lowercase()))
    }

    fn show(&mut self, note: Note) {
        let icon = self.icon_for(&note);
        if let Some(b) = self.banners.iter_mut().find(|b| b.note.id == note.id) {
            b.note = note;
            b.icon = icon;
            b.shown = Instant::now();
            return;
        }
        self.banners.insert(0, Banner { note, icon, shown: Instant::now() });
        while self.banners.len() > MAX {
            if let Some(b) = self.banners.pop() {
                self.closed(b.note.id, 1);
            }
        }
    }

    /// reason: 1 expired, 2 dismissed by the user, 3 closed by CloseNotification.
    fn closed(&self, id: u32, reason: u32) {
        if let Some(c) = &self.conn {
            let _ = c.emit_signal(None::<&str>, PATH, IFACE, "NotificationClosed", &(id, reason));
        }
    }

    fn close(&mut self, id: u32, reason: u32) -> bool {
        let before = self.banners.len();
        self.banners.retain(|b| b.note.id != id);
        if self.banners.len() != before {
            self.closed(id, reason);
            return true;
        }
        false
    }
}

fn ellipsize(font: &Font, text: &str, size: f32, max: f32) -> String {
    if font.width(text, size) <= max {
        return text.to_string();
    }
    let mut s: String = text.to_string();
    while !s.is_empty() && font.width(&format!("{s}…"), size) > max {
        s.pop();
    }
    format!("{}…", s.trim_end())
}

impl Widget for Notifs {
    fn spec(&self) -> Spec {
        Spec {
            namespace: "lumen-notifications",
            layer: Layer::Overlay,
            anchor: Anchor::TOP | Anchor::RIGHT,
            margin: (40, 10, 0, 0),
            exclusive_zone: 0,
            keyboard: false,
        }
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        let n = self.banners.len();
        if n == 0 {
            return (1, 1);
        }
        (W as u32 + 40, (n as f32 * (H + GAP) + 30.0) as u32)
    }

    fn glass(&self, _shell: &ShellModel, _w: u32, _h: u32) -> Vec<GlassRect> {
        (0..self.banners.len())
            .map(|i| GlassRect { x: 20, y: 6 + (i as f32 * (H + GAP)) as i32, w: W as i32, h: H as i32, radius: 20, material: Material::Slab, alpha: 1.0 })
            .collect()
    }

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, _w: u32, _h: u32) {
        let white = [1.0, 1.0, 1.0, 0.96];
        let dim = [1.0, 1.0, 1.0, 0.6];
        self.springs.frame();
        let hovered = self.pointer.and_then(|(_, py)| banner_at(py));
        for (i, b) in self.banners.iter().enumerate() {
            let x = 20.0;
            let y = 6.0 + i as f32 * (H + GAP);
            let hover = self.springs.get(b.note.id as u64 * 4, (hovered == Some(i)) as u8 as f32);
            c.glass_rim(x, y, W, H, 20.0, 0.35 + 0.4 * hover);
            let ix = x + 14.0;
            if let Some(img) = &b.icon {
                c.image(img, ix, y + (H - 38.0) / 2.0, 38.0, 1.0);
            } else {
                c.rounded_rect(ix, y + (H - 38.0) / 2.0, 38.0, 38.0, 9.0, [1.0, 1.0, 1.0, 0.18]);
            }
            let tx = ix + 38.0 + 12.0;
            let buttons = action_buttons(&b.note, x, y);
            let tw = x + W - tx - 14.0 - if buttons.is_empty() { 0.0 } else { 86.0 + 10.0 };
            let ago = b.shown.elapsed().as_secs();
            let when = if ago < 60 { "now".to_string() } else { format!("{}m ago", ago / 60) };
            let ww = if buttons.is_empty() { self.font.width(&when, 12.0) } else { 0.0 };
            if buttons.is_empty() {
                c.text(&self.font, &when, x + W - 14.0 - ww, y + 24.0, 12.0, dim);
            }
            for (k, label, bx, by, bw, bh) in &buttons {
                let on = self.pointer.is_some_and(|(px, py)| px >= *bx && px <= bx + bw && py >= *by && py <= by + bh);
                let primary = k == &buttons[0].0;
                let fill = if primary { [0.04, 0.52, 1.0, if on { 1.0 } else { 0.88 }] } else { [1.0, 1.0, 1.0, if on { 0.3 } else { 0.18 }] };
                c.rounded_rect(*bx, *by, *bw, *bh, bh / 2.0, fill);
                c.glass_rim(*bx, *by, *bw, *bh, bh / 2.0, 0.5);
                let lw = self.font.width(label, 12.5);
                c.text(&self.font, &ellipsize(&self.font, label, 12.5, bw - 12.0), bx + (bw - lw.min(bw - 12.0)) / 2.0, by + bh / 2.0 + 4.5, 12.5, white);
            }
            let title = if b.note.summary.is_empty() { b.note.app.clone() } else { b.note.summary.clone() };
            let title = ellipsize(&self.bold, &title, 14.0, tw - ww - 8.0);
            c.text(&self.bold, &title, tx, y + 24.0, 14.0, white);
            // Two body lines, wrapped on words.
            let mut lines: Vec<String> = Vec::new();
            let mut cur = String::new();
            for word in b.note.body.split_whitespace() {
                let next = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
                if self.font.width(&next, 13.0) > tw && !cur.is_empty() {
                    lines.push(std::mem::replace(&mut cur, word.to_string()));
                } else {
                    cur = next;
                }
            }
            if !cur.is_empty() {
                lines.push(cur);
            }
            if lines.len() > 2 {
                lines.truncate(2);
                lines[1] = ellipsize(&self.font, &format!("{}…", lines[1]), 13.0, tw);
            }
            for (k, l) in lines.iter().enumerate() {
                c.text(&self.font, &ellipsize(&self.font, l, 13.0, tw), tx, y + 43.0 + k as f32 * 17.0, 13.0, [1.0, 1.0, 1.0, 0.82]);
            }
            // The close button fades in on hover: a small glass disc with a cross.
            if hover > 0.01 {
                let (cx, cy, r) = close_button(x, y);
                let on = self.pointer.is_some_and(|(px, py)| (px - cx).hypot(py - cy) <= r + 2.0);
                c.circle(cx, cy, r, [0.32, 0.32, 0.36, 0.92 * hover]);
                c.glass_rim(cx - r, cy - r, 2.0 * r, 2.0 * r, r, 0.7 * hover);
                let g = 3.0;
                let col = [1.0, 1.0, 1.0, (0.75 + 0.25 * on as u8 as f32) * hover];
                c.polyline(&[(cx - g, cy - g), (cx + g, cy + g)], 1.5, col);
                c.polyline(&[(cx + g, cy - g), (cx - g, cy + g)], 1.5, col);
            }
        }
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        self.pointer = pos.map(|(x, y)| (x as f32, y as f32));
        true
    }

    fn animating(&self) -> bool {
        self.springs.moving()
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        let (x, y) = (x as f32, y as f32);
        // The close button sits on the corner, partly above the banner.
        for (i, b) in self.banners.iter().enumerate() {
            let (cx, cy, r) = close_button(20.0, 6.0 + i as f32 * (H + GAP));
            if (x - cx).hypot(y - cy) <= r + 2.0 {
                let id = b.note.id;
                self.close(id, 2);
                return;
            }
        }
        let Some(i) = banner_at(y) else {
            return;
        };
        let Some(b) = self.banners.get(i) else {
            return;
        };
        let id = b.note.id;
        // A button: its action, then the banner goes.
        let by0 = 6.0 + i as f32 * (H + GAP);
        if let Some((key, ..)) = action_buttons(&b.note, 20.0, by0).into_iter().find(|(_, _, bx, by, bw, bh)| x >= *bx && x <= bx + bw && y >= *by && y <= by + bh) {
            if let Some(c) = &self.conn {
                let _ = c.emit_signal(None::<&str>, PATH, IFACE, "ActionInvoked", &(id, key.as_str()));
            }
            self.close(id, 2);
            return;
        }
        if b.note.actions.chunks(2).any(|a| a[0] == "default") {
            if let Some(c) = &self.conn {
                let _ = c.emit_signal(None::<&str>, PATH, IFACE, "ActionInvoked", &(id, "default"));
            }
        }
        self.close(id, 2);
    }

    fn tick(&mut self) -> bool {
        let expired: Vec<u32> = self
            .banners
            .iter()
            .enumerate()
            // A banner under the pointer stays (macOS).
            .filter(|(i, _)| self.pointer.and_then(|(_, py)| banner_at(py)) != Some(*i))
            .map(|(_, b)| b)
            .filter(|b| b.note.timeout.is_some_and(|t| b.shown.elapsed() >= t))
            .map(|b| b.note.id)
            .collect();
        let mut changed = false;
        for id in expired {
            changed |= self.close(id, 1);
        }
        // "now" turns into "1m ago".
        changed || !self.banners.is_empty()
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let (tx, rx) = channel::<Msg>();
    let conn = zbus::blocking::connection::Builder::session()?
        .serve_at(PATH, Server { tx, next: 0 })?
        .build()?;
    let flags = zbus::fdo::RequestNameFlags::DoNotQueue.into();
    match conn.request_name_with_flags(IFACE, flags) {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) | Ok(zbus::fdo::RequestNameReply::AlreadyOwner) => {}
        _ => {
            eprintln!("lumen-notifyd: another notification server is running");
            return Ok(());
        }
    }
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let widget = Notifs { banners: Vec::new(), all_apps: apps::all(), font, bold, conn: Some(conn.clone()), pointer: None, springs: Springs::default() };
    layer::run_with(widget, move |handle| {
        handle
            .insert_source(rx, |event, _, app| {
                if let ChannelEvent::Msg(msg) = event {
                    let w = app.widget_mut();
                    match msg {
                        Msg::Show(note) => w.show(note),
                        Msg::Close(id) => {
                            w.close(id, 3);
                        }
                    }
                    app.redraw();
                }
            })
            .map_err(|e| e.error)?;
        Ok(())
    })?;
    drop(conn);
    Ok(())
}
