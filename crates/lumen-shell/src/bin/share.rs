//! lumen-share FILE…: the AirDrop share sheet. A glass sheet in the middle of the screen with
//! the files on top and the people nearby in a row below (anyone running LocalSend, or another
//! Lumen); click one to send. A ring around their picture fills as it goes, then "Sent".
//! Escape or clicking elsewhere closes (not while something is still going). See
//! plans/airdrop.md P2.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    localsend::{self as ls, Peer, SendState, Transfer},
    ui::{Canvas, Font},
};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};

const W: f32 = 560.0;
const HEAD: f32 = 96.0;
const ROW_Y: f32 = 138.0;
const CELL: f32 = 104.0;
const AV: f32 = 30.0;
const H: f32 = 268.0;
const BLUE: [f32; 4] = [0.04, 0.52, 1.0, 1.0];

struct Share {
    font: Font,
    bold: Font,
    files: Vec<PathBuf>,
    total: u64,
    thumb: Arc<Mutex<Option<Pixmap>>>,
    peers: Vec<Peer>,
    sends: HashMap<String, Arc<Transfer>>,
    /// Apple AirDrop through owly, when installed.
    apple: Option<Arc<Mutex<AppleScan>>>,
    pointer: Option<(f32, f32)>,
    receiving: bool,
    opened: Instant,
    asked: Instant,
}

/// Looking for iPhones and Macs: the Wi-Fi card switches to Apple's link (Wi-Fi pauses while
/// the sheet is open, unless AirDrop already holds it for "Everyone for 10 Minutes").
#[derive(Default)]
struct AppleScan {
    phase: Phase,
    devices: Vec<lumen_shell::apple::Device>,
    radio: Option<lumen_shell::apple::Radio>,
}

#[derive(Default, Clone, PartialEq)]
enum Phase {
    #[default]
    Idle,
    Starting,
    Looking,
    Failed(String),
}

const SCAN: &str = "apple-scan";

fn apple_peer(fp: String, alias: String) -> Peer {
    let phone = ["iPhone", "iPad"].iter().any(|k| alias.contains(k));
    Peer {
        fingerprint: fp,
        alias,
        device_type: if phone { "mobile" } else { "desktop" }.into(),
        device_model: "Apple".into(),
        ip: std::net::IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED),
        port: 0,
        https: true,
        seen: 0,
    }
}

fn scan(apple: Arc<Mutex<AppleScan>>) {
    use lumen_shell::apple;
    if !apple::link_up() {
        apple.lock().unwrap().phase = Phase::Starting;
        match apple::Radio::up() {
            Ok(r) => apple.lock().unwrap().radio = Some(r),
            Err(e) => {
                apple.lock().unwrap().phase = Phase::Failed(e);
                return;
            }
        }
    }
    apple.lock().unwrap().phase = Phase::Looking;
    // Until the sheet closes (it holds the other reference).
    while Arc::strong_count(&apple) > 1 {
        let a = apple.clone();
        apple::browse(6, move |d| {
            let mut s = a.lock().unwrap();
            if !s.devices.iter().any(|o| o.name == d.name) {
                s.devices.push(d);
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(300));
    }
}

fn human(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} bytes"),
        1_000..1_000_000 => format!("{:.0} KB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

fn ellipsize(font: &Font, text: &str, size: f32, max: f32) -> String {
    if font.width(text, size) <= max {
        return text.to_string();
    }
    let mut s = text.to_string();
    while !s.is_empty() && font.width(&format!("{s}…"), size) > max {
        s.pop();
    }
    format!("{}…", s.trim_end())
}

/// A small picture of the first file: the photo itself, else its type's icon.
fn load_thumb(path: &Path) -> Option<Pixmap> {
    let mime = ls::mime_for(path);
    if matches!(mime, "image/jpeg" | "image/png") {
        let img = image::open(path).ok()?.thumbnail(256, 256).to_rgba8();
        let (w, h) = img.dimensions();
        let mut pm = Pixmap::new(w, h)?;
        for (d, s) in pm.data_mut().chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
            let a = s[3] as u32;
            d[0] = (s[0] as u32 * a / 255) as u8;
            d[1] = (s[1] as u32 * a / 255) as u8;
            d[2] = (s[2] as u32 * a / 255) as u8;
            d[3] = s[3];
        }
        return Some(pm);
    }
    let name = match mime.split('/').next() {
        _ if mime == "application/pdf" => "application-pdf",
        Some("image") => "image-x-generic",
        Some("video") => "video-x-generic",
        Some("audio") => "audio-x-generic",
        Some("text") => "text-x-generic",
        _ if path.is_dir() => "folder",
        _ => "text-x-generic",
    };
    let p = freedesktop_icons::lookup(name).with_size(128).find()?;
    lumen_shell::ui::load_icon(&p, 128)
}

impl Share {
    fn cell_x(&self, i: usize) -> f32 {
        let n = self.peers.len().max(1) as f32;
        let row = n * CELL;
        (W - row) / 2.0 + i as f32 * CELL + CELL / 2.0
    }

    fn peer_at(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.peers.len()).find(|&i| {
            let cx = self.cell_x(i);
            (x - cx).abs() < CELL / 2.0 && y > ROW_Y && y < ROW_Y + 2.0 * AV + 50.0
        })
    }

    fn busy(&self) -> bool {
        self.sends.values().any(|t| matches!(*t.state.lock().unwrap(), SendState::Waiting | SendState::Sending))
    }

    fn start(&mut self, i: usize) {
        let Some(peer) = self.peers.get(i).cloned() else { return };
        if peer.fingerprint == SCAN {
            if let Some(a) = &self.apple {
                let idle = matches!(a.lock().unwrap().phase, Phase::Idle | Phase::Failed(_));
                if idle {
                    let a = a.clone();
                    std::thread::spawn(move || scan(a));
                }
            }
            return;
        }
        if let Some(t) = self.sends.get(&peer.fingerprint) {
            if matches!(*t.state.lock().unwrap(), SendState::Waiting | SendState::Sending | SendState::Sent) {
                return;
            }
        }
        let t = Arc::new(Transfer { state: Mutex::new(SendState::Waiting), sent: 0.into(), total: self.total });
        self.sends.insert(peer.fingerprint.clone(), t.clone());
        let files = self.files.clone();
        if let Some(name) = peer.fingerprint.strip_prefix("apple:").map(str::to_string) {
            std::thread::spawn(move || {
                use lumen_shell::apple::SendUpdate;
                let r = lumen_shell::apple::send(&name, &files, |u| match u {
                    SendUpdate::Accepted => *t.state.lock().unwrap() = SendState::Sending,
                    SendUpdate::Progress(a, _) => {
                        *t.state.lock().unwrap() = SendState::Sending;
                        t.sent.store(a, Ordering::Relaxed);
                    }
                });
                *t.state.lock().unwrap() = match r {
                    Ok(()) => {
                        t.sent.store(t.total, Ordering::Relaxed);
                        SendState::Sent
                    }
                    Err(e) if e == "declined" => SendState::Declined,
                    Err(e) => SendState::Failed(e),
                };
            });
            return;
        }
        std::thread::spawn(move || ls::send(&peer, &files, &t));
    }

    fn avatar(&self, c: &mut Canvas, p: &Peer, cx: f32, cy: f32, hover: bool) {
        let base = if hover { 0.66 } else { 0.56 };
        c.circle(cx, cy, AV, [base, base + 0.02, base + 0.07, 1.0]);
        c.glass_rim(cx - AV, cy - AV, 2.0 * AV, 2.0 * AV, AV, 0.55);
        let white = [1.0, 1.0, 1.0, 0.95];
        if p.is_phone() {
            c.ring_rect(cx - 8.0, cy - 14.0, 16.0, 28.0, 4.0, white);
            c.ring_rect(cx - 7.5, cy - 13.5, 15.0, 27.0, 3.5, white);
            c.polyline(&[(cx - 2.5, cy + 10.0), (cx + 2.5, cy + 10.0)], 1.4, white);
        } else {
            c.ring_rect(cx - 14.0, cy - 11.0, 28.0, 18.0, 2.5, white);
            c.ring_rect(cx - 13.5, cy - 10.5, 27.0, 17.0, 2.0, white);
            c.polyline(&[(cx - 18.0, cy + 10.5), (cx + 18.0, cy + 10.5)], 2.0, white);
        }
    }
}

impl Widget for Share {
    fn spec(&self) -> Spec {
        Spec { namespace: "lumen-share", layer: Layer::Overlay, anchor: Anchor::empty(), margin: (0, 0, 0, 0), exclusive_zone: -1, keyboard: true }
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        (W as u32, H as u32)
    }

    fn glass(&self, _shell: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        vec![GlassRect { x: 0, y: 0, w: w as i32, h: h as i32, radius: 26, material: Material::Slab, alpha: 1.0 }]
    }

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, _w: u32, _h: u32) {
        let white = [1.0, 1.0, 1.0, 0.96];
        let dim = [1.0, 1.0, 1.0, 0.62];
        c.glass_rim(0.0, 0.0, W, H, 26.0, 0.45);
        // The files.
        let (tx, ty, ts) = (22.0, 18.0, 60.0);
        if let Some(img) = self.thumb.lock().unwrap().as_ref() {
            let (iw, ih) = (img.width() as f32, img.height() as f32);
            let k = ts / iw.max(ih);
            let (w, h) = (iw * k, ih * k);
            c.image_rounded(img, tx + (ts - w) / 2.0, ty + (ts - h) / 2.0, w, h, 8.0);
        } else {
            c.rounded_rect(tx, ty, ts, ts, 10.0, [1.0, 1.0, 1.0, 0.16]);
        }
        let title = if self.files.len() == 1 {
            self.files[0].file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        } else {
            format!("{} files", self.files.len())
        };
        let x = tx + ts + 16.0;
        c.text(&self.bold, &ellipsize(&self.bold, &title, 16.0, W - x - 22.0), x, 44.0, 16.0, white);
        c.text(&self.font, &human(self.total), x, 66.0, 13.0, dim);
        c.rounded_rect(18.0, HEAD, W - 36.0, 1.0, 0.5, [1.0, 1.0, 1.0, 0.14]);
        c.text(&self.bold, "AirDrop", 22.0, HEAD + 26.0, 13.0, dim);
        let t = self.opened.elapsed().as_secs_f32();
        if self.peers.is_empty() {
            // Looking: three dots breathing in turn.
            let msg = if self.receiving { "Looking for people nearby…" } else { "AirDrop is off on this computer" };
            let mw = self.font.width(msg, 14.0);
            c.text(&self.font, msg, (W - mw) / 2.0, ROW_Y + 44.0, 14.0, white);
            for k in 0..3 {
                let a = 0.25 + 0.6 * (0.5 + 0.5 * (t * 4.0 - k as f32 * 0.9).sin());
                c.circle(W / 2.0 - 14.0 + k as f32 * 14.0, ROW_Y + 70.0, 3.5, [1.0, 1.0, 1.0, a]);
            }
            let hint = "Open LocalSend on the other device, on the same Wi-Fi";
            let hw = self.font.width(hint, 12.0);
            c.text(&self.font, hint, (W - hw) / 2.0, ROW_Y + 104.0, 12.0, dim);
            return;
        }
        let hovered = self.pointer.and_then(|(x, y)| self.peer_at(x, y));
        for (i, p) in self.peers.iter().enumerate() {
            let cx = self.cell_x(i);
            let cy = ROW_Y + 8.0 + AV;
            self.avatar(c, p, cx, cy, hovered == Some(i));
            let state = self.sends.get(&p.fingerprint).map(|t| (t.state.lock().unwrap().clone(), t.sent.load(Ordering::Relaxed) as f32 / t.total.max(1) as f32));
            let ring = AV + 4.5;
            let top = -std::f32::consts::FRAC_PI_2;
            match &state {
                Some((SendState::Waiting, _)) => {
                    // A short arc going round: asked, not answered yet.
                    let a = top + t * 5.0;
                    c.ring(cx, cy, ring, 3.0, [1.0, 1.0, 1.0, 0.18]);
                    c.arc(cx, cy, ring, a, a + 1.1, 3.0, BLUE);
                }
                Some((SendState::Sending, f)) => {
                    c.ring(cx, cy, ring, 3.0, [1.0, 1.0, 1.0, 0.18]);
                    c.arc(cx, cy, ring, top, top + f.clamp(0.02, 1.0) * std::f32::consts::TAU, 3.0, BLUE);
                }
                Some((SendState::Sent, _)) => c.ring(cx, cy, ring, 3.0, BLUE),
                _ => {}
            }
            let name = ellipsize(&self.font, &p.alias, 13.0, CELL - 10.0);
            let nw = self.font.width(&name, 13.0);
            c.text(&self.font, &name, cx - nw / 2.0, cy + AV + 24.0, 13.0, white);
            let (status, col) = match &state {
                Some((SendState::Waiting, _)) => ("Waiting…".to_string(), dim),
                Some((SendState::Sending, f)) => (format!("{:.0} %", f * 100.0), dim),
                Some((SendState::Sent, _)) => ("Sent".to_string(), [0.35, 0.68, 1.0, 1.0]),
                Some((SendState::Declined, _)) => ("Declined".to_string(), [1.0, 0.45, 0.42, 1.0]),
                Some((SendState::Busy, _)) => ("Busy".to_string(), [1.0, 0.45, 0.42, 1.0]),
                Some((SendState::Failed(_), _)) => ("Failed".to_string(), [1.0, 0.45, 0.42, 1.0]),
                None if p.fingerprint == SCAN => {
                    let phase = self.apple.as_ref().map(|a| a.lock().unwrap().phase.clone()).unwrap_or_default();
                    match phase {
                        Phase::Idle => ("Pauses Wi-Fi".to_string(), [1.0, 1.0, 1.0, 0.45]),
                        Phase::Starting => ("Pausing Wi-Fi…".to_string(), dim),
                        Phase::Looking => ("Looking…".to_string(), dim),
                        Phase::Failed(_) => ("Unavailable".to_string(), [1.0, 0.45, 0.42, 1.0]),
                    }
                }
                None if p.device_model == "Apple" => ("AirDrop".to_string(), [1.0, 1.0, 1.0, 0.45]),
                None => (if p.is_phone() { "Phone" } else { "Computer" }.to_string(), [1.0, 1.0, 1.0, 0.45]),
            };
            let sw = self.font.width(&status, 11.5);
            c.text(&self.font, &status, cx - sw / 2.0, cy + AV + 41.0, 11.5, col);
        }
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        self.pointer = pos.map(|(x, y)| (x as f32, y as f32));
        true
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        if let Some(i) = self.peer_at(x as f32, y as f32) {
            self.start(i);
        }
    }

    fn key(&mut self, ev: &KeyEvent, _mods: &Modifiers, _shell: &ShellModel, ctl: &Ctl) -> bool {
        match ev.keysym {
            Keysym::Escape => ctl.exit(),
            // 1…9 send to that person (keyboard use, and tests).
            k if (Keysym::_1.raw()..=Keysym::_9.raw()).contains(&k.raw()) => self.start((k.raw() - Keysym::_1.raw()) as usize),
            _ => return false,
        }
        true
    }

    fn keyboard_left(&mut self, ctl: &Ctl) {
        if !self.busy() {
            ctl.exit();
        }
    }

    fn animating(&self) -> bool {
        self.peers.is_empty() || self.busy() || self.apple.as_ref().is_some_and(|a| matches!(a.lock().unwrap().phase, Phase::Starting | Phase::Looking))
    }

    fn tick(&mut self) -> bool {
        if self.asked.elapsed().as_secs() >= 5 {
            self.asked = Instant::now();
            std::thread::spawn(ls::ask_around);
        }
        let mut peers: Vec<Peer> = ls::peers().into_iter().take(4).collect();
        if let Some(a) = &self.apple {
            let s = a.lock().unwrap();
            for d in &s.devices {
                peers.push(apple_peer(format!("apple:{}", d.name), d.name.clone()));
            }
            if s.phase != Phase::Looking || s.devices.is_empty() {
                peers.push(apple_peer(SCAN.into(), "iPhone & Mac".into()));
            }
        }
        let changed = peers.iter().map(|p| &p.fingerprint).ne(self.peers.iter().map(|p| &p.fingerprint));
        if changed {
            // Keep the order people appeared in, so nobody jumps under the pointer.
            let mut next: Vec<Peer> = self.peers.iter().filter_map(|o| peers.iter().find(|p| p.fingerprint == o.fingerprint).cloned()).collect();
            next.extend(peers.into_iter().filter(|p| !self.peers.iter().any(|o| o.fingerprint == p.fingerprint)));
            next.truncate(6);
            self.peers = next;
        }
        // Test hook: send to the first person as soon as one shows up.
        if self.sends.is_empty() && !self.peers.is_empty() && std::env::var_os("LUMEN_SHARE_TEST_SEND").is_some() {
            self.start(0);
        }
        true
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let files: Vec<PathBuf> = std::env::args().skip(1).map(PathBuf::from).filter(|p| p.is_file()).collect();
    if files.is_empty() {
        eprintln!("usage: lumen-share FILE…");
        return Ok(());
    }
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let total = files.iter().filter_map(|f| std::fs::metadata(f).ok()).map(|m| m.len()).sum();
    let thumb: Arc<Mutex<Option<Pixmap>>> = Default::default();
    {
        let (thumb, first) = (thumb.clone(), files[0].clone());
        std::thread::spawn(move || *thumb.lock().unwrap() = load_thumb(&first));
    }
    std::thread::spawn(ls::ask_around);
    let receiving = ls::receiver_running();
    let apple = lumen_shell::apple::available().then(|| Arc::new(Mutex::new(AppleScan::default())));
    // AirDrop holds Apple's link already: look right away (Wi-Fi is paused anyway).
    if let Some(a) = apple.clone().filter(|_| lumen_shell::apple::link_up()) {
        std::thread::spawn(move || scan(a));
    }
    layer::run(Share {
        font,
        bold,
        files,
        total,
        thumb,
        peers: ls::peers().into_iter().take(5).collect(),
        sends: HashMap::new(),
        apple,
        pointer: None,
        receiving,
        opened: Instant::now(),
        asked: Instant::now(),
    })
}
