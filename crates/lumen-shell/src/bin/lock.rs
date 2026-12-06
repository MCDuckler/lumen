//! lumen-lock: the lock screen (ext-session-lock-v1), macOS style: date and a big clock on the
//! wallpaper, the user's picture and name, and a password field. Passwords are checked with PAM
//! (service `lumen-lock` if installed, else `system-auth`, like GNOME's lock screen).
//!
//! The compositor shows nothing of the session while locked; if this client dies the screen
//! stays black and a key press starts it again.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calloop::{
    channel::{channel, Event as ChannelEvent, Sender},
    timer::{TimeoutAction, Timer},
    EventLoop,
};
use calloop_wayland_source::WaylandSource;
use chrono::Local;
use lumen_shell::{
    mpris::NowPlaying,
    ui::{Canvas, Font},
};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
        Capability, SeatHandler, SeatState,
    },
    session_lock::{SessionLock, SessionLockHandler, SessionLockState, SessionLockSurface, SessionLockSurfaceConfigure},
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
    Connection, QueueHandle,
};

const SHAKE_SECS: f32 = 0.5;
/// The Now Playing card under the clock (macOS/iOS lock screen).
const CARD_W: f32 = 380.0;
const CARD_H: f32 = 76.0;

/// What plays, kept fresh by a thread (D-Bus never blocks a frame): the track and its cover.
struct Media {
    now: Arc<Mutex<Option<(NowPlaying, Option<Pixmap>)>>>,
    /// Bumped on every change, so the lock screen knows to redraw.
    version: Arc<AtomicU64>,
    seen: u64,
    cmds: std::sync::mpsc::Sender<String>,
}

fn start_media() -> Media {
    let now: Arc<Mutex<Option<(NowPlaying, Option<Pixmap>)>>> = Default::default();
    let version = Arc::new(AtomicU64::new(0));
    let (cmds, rx) = std::sync::mpsc::channel::<String>();
    let (n, v) = (now.clone(), version.clone());
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let mut last: Option<NowPlaying> = None;
        let mut cover: Option<(String, Option<Pixmap>)> = None;
        loop {
            match rx.recv_timeout(Duration::from_millis(1000)) {
                Ok(method) => {
                    if let Some(p) = &last {
                        lumen_shell::mpris::command(&conn, &p.bus, &method);
                    }
                    std::thread::sleep(Duration::from_millis(150));
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
            let cur = lumen_shell::mpris::current(&conn).filter(|p| !p.title.is_empty());
            if cur == last {
                continue;
            }
            let art = cur.as_ref().and_then(|p| p.art.clone());
            if cover.as_ref().map(|c| &c.0) != art.as_ref() {
                cover = art.map(|a| {
                    let path = a.strip_prefix("file://").unwrap_or(&a).to_string();
                    let img = lumen_shell::ui::load_icon(std::path::Path::new(&path), 128);
                    (a, img)
                });
            }
            *n.lock().unwrap() = cur.clone().map(|p| (p, cover.as_ref().and_then(|c| c.1.clone())));
            last = cur;
            v.fetch_add(1, Ordering::Relaxed);
        }
    });
    Media { now, version, seen: u64::MAX, cmds }
}

/// Where the card sits on a screen of `w`×`h` (logical), below the clock.
fn card_rect(w: f32, h: f32) -> (f32, f32) {
    let top = (h * 0.09).max(48.0);
    let clock_size = (h * 0.14).clamp(72.0, 150.0);
    ((w - CARD_W) / 2.0, top + 26.0 + clock_size * 0.92 + 34.0)
}

/// The card's buttons: (method, centre x) for previous, play/pause, next.
fn card_buttons(x: f32) -> [(&'static str, f32); 3] {
    let r = x + CARD_W - 22.0;
    [("Previous", r - 84.0), ("PlayPause", r - 48.0), ("Next", r - 12.0)]
}
const MAX_LEN: usize = 512;

#[derive(PartialEq)]
enum Phase {
    Typing,
    Checking,
    Wrong(Instant),
}

struct Surface {
    lock: SessionLockSurface,
    output: wl_output::WlOutput,
    size: (u32, u32),
}

struct Lock {
    registry_state: RegistryState,
    seat_state: SeatState,
    output_state: OutputState,
    compositor: CompositorState,
    shm: Shm,
    pool: SlotPool,
    session: Option<SessionLock>,
    surfaces: Vec<Surface>,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    password: String,
    phase: Phase,
    auth: Sender<String>,
    font: Font,
    bold: Font,
    wallpaper: Option<Pixmap>,
    avatar: Option<Pixmap>,
    user: String,
    full_name: String,
    exit: bool,
    media: Media,
    pointer: Option<wl_pointer::WlPointer>,
}

impl Lock {
    fn clear_password(&mut self) {
        // Overwrite before dropping the bytes.
        let len = self.password.len();
        self.password.clear();
        self.password.extend(std::iter::repeat_n('\0', len));
        self.password.clear();
    }

    fn submit(&mut self) {
        if self.phase == Phase::Checking || self.password.is_empty() {
            return;
        }
        self.phase = Phase::Checking;
        let _ = self.auth.send(std::mem::take(&mut self.password));
    }

    fn auth_result(&mut self, ok: bool) {
        if ok {
            if let Some(s) = &self.session {
                s.unlock();
            }
            self.exit = true;
        } else {
            self.phase = Phase::Wrong(Instant::now());
        }
        self.draw_all();
    }

    fn media_changed(&mut self) -> bool {
        let v = self.media.version.load(Ordering::Relaxed);
        let changed = v != self.media.seen;
        self.media.seen = v;
        changed
    }

    fn click(&mut self, i: usize, x: f32, y: f32) {
        let Some(s) = self.surfaces.get(i) else { return };
        let (w, h) = (s.size.0 as f32, s.size.1 as f32);
        let (cx, cy) = card_rect(w, h);
        if self.media.now.lock().unwrap().is_none() || y < cy || y > cy + CARD_H {
            return;
        }
        if let Some((m, _)) = card_buttons(cx).into_iter().find(|(_, bx)| (x - bx).abs() < 16.0) {
            let _ = self.media.cmds.send(m.to_string());
        }
    }

    fn animating(&self) -> bool {
        matches!(self.phase, Phase::Wrong(t) if t.elapsed().as_secs_f32() < SHAKE_SECS) || self.phase == Phase::Checking
    }

    fn draw_all(&mut self) {
        for i in 0..self.surfaces.len() {
            self.draw(i);
        }
    }

    fn draw(&mut self, i: usize) {
        let (w, h) = self.surfaces[i].size;
        if w == 0 || h == 0 {
            return;
        }
        let scale = self.output_state.info(&self.surfaces[i].output).map(|o| o.scale_factor).unwrap_or(1).max(1) as u32;
        let mut c = Canvas::new(w, h, scale);
        let (wf, hf) = (w as f32, h as f32);
        match &self.wallpaper {
            Some(wp) => c.cover(wp),
            None => c.fill([0.12, 0.13, 0.18, 1.0]),
        }
        c.fill([0.0, 0.0, 0.0, 0.12]);
        let white = [1.0, 1.0, 1.0, 0.95];
        let centred = |c: &mut Canvas, f: &Font, t: &str, y: f32, size: f32, color: [f32; 4]| {
            let tw = f.width(t, size);
            c.text(f, t, (wf - tw) / 2.0, y, size, color);
        };

        // Date and clock, as on the macOS lock screen.
        let now = Local::now();
        let date = now.format("%A %-d %B").to_string();
        let top = (hf * 0.09).max(48.0);
        centred(&mut c, &self.bold, &date, top + 22.0, 22.0, [1.0, 1.0, 1.0, 0.86]);
        let clock_size = (hf * 0.14).clamp(72.0, 150.0);
        centred(&mut c, &self.bold, &now.format("%H:%M").to_string(), top + 26.0 + clock_size * 0.92, clock_size, white);

        // Now Playing: cover, title and artist, and the transport, on a glass card.
        if let Some((np, cover)) = self.media.now.lock().unwrap().clone() {
            let (x, y) = card_rect(wf, hf);
            c.rounded_rect(x, y, CARD_W, CARD_H, 22.0, [1.0, 1.0, 1.0, 0.18]);
            c.glass_rim(x, y, CARD_W, CARD_H, 22.0, 0.7);
            let (ax, ay, a) = (x + 12.0, y + 12.0, CARD_H - 24.0);
            match &cover {
                Some(img) => c.image_rounded(img, ax, ay, a, a, 10.0),
                None => {
                    c.rounded_rect(ax, ay, a, a, 10.0, [1.0, 1.0, 1.0, 0.2]);
                    centred_at(&mut c, &self.bold, "♪", ax + a / 2.0, ay + a / 2.0 + 9.0, 24.0, white);
                }
            }
            let tx = ax + a + 12.0;
            let max = card_buttons(x)[0].1 - 22.0 - tx;
            c.text(&self.bold, &fit(&self.bold, &np.title, 15.0, max), tx, y + 34.0, 15.0, white);
            let sub = if np.artist.is_empty() { np.identity.clone() } else { np.artist.clone() };
            c.text(&self.font, &fit(&self.font, &sub, 13.0, max), tx, y + 54.0, 13.0, [1.0, 1.0, 1.0, 0.72]);
            let by = y + CARD_H / 2.0;
            for (m, bx) in card_buttons(x) {
                let can = match m {
                    "Previous" => np.can_prev,
                    "Next" => np.can_next,
                    _ => true,
                };
                let col = [1.0, 1.0, 1.0, if can { 0.95 } else { 0.35 }];
                match m {
                    "PlayPause" if np.playing => {
                        c.rounded_rect(bx - 6.0, by - 8.0, 4.0, 16.0, 1.2, col);
                        c.rounded_rect(bx + 2.0, by - 8.0, 4.0, 16.0, 1.2, col);
                    }
                    "PlayPause" => c.polygon(&[(bx - 5.0, by - 9.0), (bx + 8.0, by), (bx - 5.0, by + 9.0)], col),
                    "Next" => {
                        c.polygon(&[(bx - 9.0, by - 6.5), (bx, by), (bx - 9.0, by + 6.5)], col);
                        c.polygon(&[(bx - 1.0, by - 6.5), (bx + 8.0, by), (bx - 1.0, by + 6.5)], col);
                    }
                    _ => {
                        c.polygon(&[(bx + 9.0, by - 6.5), (bx, by), (bx + 9.0, by + 6.5)], col);
                        c.polygon(&[(bx + 1.0, by - 6.5), (bx - 8.0, by), (bx + 1.0, by + 6.5)], col);
                    }
                }
            }
        }

        // User, name, password field near the bottom.
        let shake = match self.phase {
            Phase::Wrong(t) => {
                let p = t.elapsed().as_secs_f32() / SHAKE_SECS;
                if p < 1.0 {
                    (p * std::f32::consts::TAU * 4.0).sin() * 12.0 * (1.0 - p)
                } else {
                    0.0
                }
            }
            _ => 0.0,
        };
        let r = 26.0;
        let cy = hf - 180.0;
        match &self.avatar {
            Some(img) => {
                c.circle(wf / 2.0, cy, r + 1.5, [1.0, 1.0, 1.0, 0.35]);
                c.image_circle(img, wf / 2.0, cy, r);
            }
            None => {
                c.circle(wf / 2.0, cy, r, [0.55, 0.57, 0.62, 0.9]);
                let initial: String = self.full_name.chars().take(1).collect::<String>().to_uppercase();
                centred(&mut c, &self.bold, &initial, cy + 8.5, 24.0, white);
            }
        }
        centred(&mut c, &self.bold, &self.full_name, cy + r + 26.0, 15.0, white);

        let (pw, ph) = (220.0, 34.0);
        let (px, py) = ((wf - pw) / 2.0 + shake, cy + r + 44.0);
        c.rounded_rect(px, py, pw, ph, ph / 2.0, [1.0, 1.0, 1.0, 0.22]);
        // Glass edge: light on the top-left, a faint bounce on the bottom-right.
        c.glass_rim(px, py, pw, ph, ph / 2.0, 0.8);
        let n = self.password.chars().count();
        if self.phase == Phase::Checking {
            // A slow pulse while PAM thinks.
            let t = Instant::now().duration_since(START.with(|s| *s)).as_secs_f32();
            for k in 0..3 {
                let a = 0.35 + 0.6 * ((t * 4.0 - k as f32 * 0.7).sin() * 0.5 + 0.5);
                c.circle(wf / 2.0 - 12.0 + k as f32 * 12.0, py + ph / 2.0, 3.0, [1.0, 1.0, 1.0, a]);
            }
        } else if n == 0 {
            let hint = if matches!(self.phase, Phase::Wrong(_)) { "Incorrect password" } else { "Enter Password" };
            let tw = self.font.width(hint, 13.0);
            c.text(&self.font, hint, px + (pw - tw) / 2.0, py + ph / 2.0 + 4.5, 13.0, [1.0, 1.0, 1.0, 0.6]);
        } else {
            let shown = n.min(22);
            let step = 9.0;
            let x0 = px + 16.0;
            for k in 0..shown {
                c.circle(x0 + k as f32 * step, py + ph / 2.0, 3.2, white);
            }
        }
        // Return arrow inside the field.
        let ax = px + pw - 20.0;
        let ay = py + ph / 2.0;
        c.circle(ax, ay, 10.0, [1.0, 1.0, 1.0, if n > 0 { 0.3 } else { 0.12 }]);
        c.polyline(&[(ax - 4.0, ay), (ax + 4.0, ay)], 1.6, white);
        c.polyline(&[(ax, ay - 4.0), (ax + 4.0, ay), (ax, ay + 4.0)], 1.6, white);

        let (bw, bh) = ((w * scale) as i32, (h * scale) as i32);
        let Ok((buffer, bytes)) = self.pool.create_buffer(bw, bh, bw * 4, wl_shm::Format::Argb8888) else {
            return;
        };
        c.write_argb(bytes);
        let surface = self.surfaces[i].lock.wl_surface();
        surface.set_buffer_scale(scale as i32);
        surface.damage_buffer(0, 0, bw, bh);
        if buffer.attach_to(surface).is_ok() {
            surface.commit();
        }
    }

    fn key(&mut self, event: KeyEvent) {
        if self.phase == Phase::Checking {
            return;
        }
        match event.keysym {
            Keysym::Return | Keysym::KP_Enter => self.submit(),
            Keysym::BackSpace => {
                self.password.pop();
            }
            Keysym::Escape => self.clear_password(),
            _ => {
                if let Some(t) = event.utf8.filter(|t| t.chars().all(|ch| !ch.is_control())) {
                    if self.password.len() + t.len() <= MAX_LEN {
                        self.password.push_str(&t);
                        if matches!(self.phase, Phase::Wrong(_)) {
                            self.phase = Phase::Typing;
                        }
                    }
                }
            }
        }
        self.draw_all();
    }
}

fn centred_at(c: &mut Canvas, f: &Font, t: &str, cx: f32, y: f32, size: f32, color: [f32; 4]) {
    let w = f.width(t, size);
    c.text(f, t, cx - w / 2.0, y, size, color);
}

fn fit(font: &Font, text: &str, size: f32, max: f32) -> String {
    if font.width(text, size) <= max {
        return text.to_string();
    }
    let mut s = text.to_string();
    while !s.is_empty() && font.width(&format!("{s}…"), size) > max {
        s.pop();
    }
    format!("{}…", s.trim_end())
}

thread_local! {
    static START: Instant = Instant::now();
}

/// Checks `password` for `user` with PAM.
fn pam_check(user: &str, password: &str) -> bool {
    let service = if std::path::Path::new("/etc/pam.d/lumen-lock").exists() { "lumen-lock" } else { "system-auth" };
    let Ok(mut client) = pam::Client::with_password(service) else {
        eprintln!("lumen-lock: PAM service {service} unavailable");
        return false;
    };
    client.conversation_mut().set_credentials(user, password);
    client.authenticate().is_ok()
}

fn user_info() -> (String, String) {
    let user = std::env::var("USER").unwrap_or_default();
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let gecos = passwd
        .lines()
        .find(|l| l.split(':').next() == Some(user.as_str()))
        .and_then(|l| l.split(':').nth(4))
        .and_then(|g| g.split(',').next())
        .filter(|g| !g.trim().is_empty())
        .map(str::to_string);
    let full = gecos.unwrap_or_else(|| user.clone());
    (user, full)
}

fn load_rgba(path: &std::path::Path) -> Option<Pixmap> {
    let img = image::open(path).ok()?.to_rgba8();
    let mut pm = Pixmap::new(img.width(), img.height())?;
    for (d, s) in pm.data_mut().chunks_exact_mut(4).zip(img.as_raw().chunks_exact(4)) {
        let a = s[3] as u16;
        d[0] = (s[0] as u16 * a / 255) as u8;
        d[1] = (s[1] as u16 * a / 255) as u8;
        d[2] = (s[2] as u16 * a / 255) as u8;
        d[3] = s[3];
    }
    Some(pm)
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(debug_assertions)]
    let test_password: Option<String> = {
        let args: Vec<String> = std::env::args().collect();
        args.iter().position(|a| a == "--test-password").and_then(|i| args.get(i + 1).cloned())
    };

    let conn = Connection::connect_to_env()?;
    let (globals, mut event_queue) = registry_queue_init::<Lock>(&conn)?;
    let qh = event_queue.handle();
    let mut event_loop: EventLoop<Lock> = EventLoop::try_new()?;

    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_default();
    let wallpaper = load_rgba(&runtime.join("lumen/wallpaper.png"));
    let (user, full_name) = user_info();
    let avatar = [format!("/var/lib/AccountsService/icons/{user}"), format!("{}/.face", std::env::var("HOME").unwrap_or_default())]
        .iter()
        .find_map(|p| load_rgba(std::path::Path::new(p)));

    // Passwords go to a worker thread; results come back on the loop.
    let (result_tx, result_rx) = channel::<bool>();
    let (auth_tx, auth_rx) = std::sync::mpsc::channel::<String>();
    let auth_user = user.clone();
    std::thread::spawn(move || {
        for mut pw in auth_rx {
            #[cfg(debug_assertions)]
            let ok = match &test_password {
                Some(t) => {
                    std::thread::sleep(Duration::from_millis(400));
                    *t == pw
                }
                None => pam_check(&auth_user, &pw),
            };
            #[cfg(not(debug_assertions))]
            let ok = pam_check(&auth_user, &pw);
            // Wipe the copy before it is dropped.
            unsafe { pw.as_bytes_mut().fill(0) };
            if result_tx.send(ok).is_err() {
                break;
            }
        }
    });
    let (auth, auth_in) = channel::<String>();
    event_loop.handle().insert_source(auth_in, move |e, _, _| {
        if let ChannelEvent::Msg(pw) = e {
            let _ = auth_tx.send(pw);
        }
    })?;
    event_loop.handle().insert_source(result_rx, |e, _, lock| {
        if let ChannelEvent::Msg(ok) = e {
            lock.auth_result(ok);
        }
    })?;

    let shm = Shm::bind(&globals, &qh)?;
    let pool = SlotPool::new(1024 * 1024 * 16, &shm)?;
    let mut lock = Lock {
        registry_state: RegistryState::new(&globals),
        seat_state: SeatState::new(&globals, &qh),
        output_state: OutputState::new(&globals, &qh),
        compositor: CompositorState::bind(&globals, &qh)?,
        shm,
        pool,
        session: None,
        surfaces: Vec::new(),
        keyboard: None,
        password: String::new(),
        phase: Phase::Typing,
        auth,
        font,
        bold,
        wallpaper,
        avatar,
        user,
        full_name,
        exit: false,
        media: start_media(),
        pointer: None,
    };
    // Learn the outputs before asking for surfaces on them.
    event_queue.roundtrip(&mut lock)?;
    let session = SessionLockState::new(&globals, &qh).lock(&qh)?;
    for output in lock.output_state.outputs() {
        let surface = lock.compositor.create_surface(&qh);
        let ls = session.create_lock_surface(surface, &output, &qh);
        lock.surfaces.push(Surface { lock: ls, output, size: (0, 0) });
    }
    lock.session = Some(session);

    WaylandSource::new(conn.clone(), event_queue).insert(event_loop.handle()).map_err(|e| e.error)?;
    let mut last_minute = Local::now().format("%H:%M").to_string();
    event_loop.handle().insert_source(Timer::from_duration(Duration::from_millis(33)), move |_, _, lock| {
        let minute = Local::now().format("%H:%M").to_string();
        if lock.animating() || minute != last_minute || lock.media_changed() {
            last_minute = minute;
            lock.draw_all();
        }
        TimeoutAction::ToDuration(Duration::from_millis(33))
    })?;
    while !lock.exit {
        event_loop.dispatch(Duration::from_millis(250), &mut lock)?;
        let _ = conn.flush();
    }
    let _ = conn.roundtrip();
    let _ = &lock.user;
    Ok(())
}

impl SessionLockHandler for Lock {
    fn locked(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {}

    fn finished(&mut self, _: &Connection, _: &QueueHandle<Self>, _: SessionLock) {
        eprintln!("lumen-lock: the compositor refused or ended the lock");
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, surface: SessionLockSurface, configure: SessionLockSurfaceConfigure, _: u32) {
        if let Some(i) = self.surfaces.iter().position(|s| s.lock.wl_surface() == surface.wl_surface()) {
            self.surfaces[i].size = configure.new_size;
            self.draw(i);
        }
    }
}

impl CompositorHandler for Lock {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {
        self.draw_all();
    }
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Lock {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, qh: &QueueHandle<Self>, output: wl_output::WlOutput) {
        // A screen plugged in while locked gets a lock surface too.
        if let Some(session) = &self.session {
            let surface = self.compositor.create_surface(qh);
            let ls = session.create_lock_surface(surface, &output, qh);
            self.surfaces.push(Surface { lock: ls, output, size: (0, 0) });
        }
    }
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, output: wl_output::WlOutput) {
        self.surfaces.retain(|s| s.output != output);
    }
}

impl SeatHandler for Lock {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seat_state
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seat_state.get_keyboard(qh, &seat, None).ok();
        }
        if capability == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seat_state.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, capability: Capability) {
        if capability == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() {
                k.release();
            }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl KeyboardHandler for Lock {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key(event);
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, event: KeyEvent) {
        self.key(event);
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: RawModifiers, _: u32) {}
}

impl PointerHandler for Lock {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            if let PointerEventKind::Press { button: 0x110, .. } = e.kind {
                if let Some(i) = self.surfaces.iter().position(|s| s.lock.wl_surface() == &e.surface) {
                    self.click(i, e.position.0 as f32, e.position.1 as f32);
                }
            }
        }
    }
}

impl ShmHandler for Lock {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Lock {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Lock);
smithay_client_toolkit::delegate_dispatch2!(Lock);
