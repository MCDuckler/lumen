//! lumen-polkit: Lumen's polkit authentication agent. When an app asks for something that needs
//! a password (installing a system service, mounting a disk, `pkexec`), polkitd asks the agent
//! registered for this session; without one the request just fails.
//!
//! Two parts in one binary:
//! - the agent (no arguments): registers on the system bus for this session and, for each
//!   request, talks to polkit's own helper (`/run/polkit/agent-helper.socket`, or the setuid
//!   `polkit-agent-helper-1`), which runs PAM. The agent never checks a password itself.
//! - the dialog (`--dialog`): a glass sheet in the middle of the screen with the request's
//!   message and a password field. It talks to the agent over its stdin/stdout, one line each:
//!   in: `prompt TEXT`, `info TEXT`, `error TEXT`, `wrong`, `busy`; out: `pw SECRET`, `cancel`.
//!
//! `lumen-polkit --dialog --demo` shows the dialog alone (it prints what you type, checks nothing).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use calloop::channel::{channel, Event as ChannelEvent};
use lumen_protocols::client::lumen_glass_v1::Material;
use lumen_shell::{
    layer::{self, Ctl, GlassRect, ShellModel, Spec, Widget},
    ui::{Canvas, Font},
};
use resvg::tiny_skia::Pixmap;
use smithay_client_toolkit::{
    seat::keyboard::{KeyEvent, Keysym, Modifiers},
    shell::wlr_layer::{Anchor, Layer},
};
use zbus::zvariant::{OwnedValue, Value};

const AGENT_PATH: &str = "/org/lumen/PolicyKit1/AuthenticationAgent";
const HELPER_SOCKET: &str = "/run/polkit/agent-helper.socket";
const HELPER_BIN: &str = "/usr/lib/polkit-1/polkit-agent-helper-1";

// ---------------------------------------------------------------------------------------------
// The agent
// ---------------------------------------------------------------------------------------------

#[derive(Debug, zbus::DBusError)]
#[zbus(prefix = "org.freedesktop.PolicyKit1.Error")]
enum PkError {
    #[zbus(error)]
    ZBus(zbus::Error),
    Failed(String),
    Cancelled(String),
}

/// Open requests by cookie: the dialog to close when polkitd cancels one.
type Open = Arc<Mutex<HashMap<String, Arc<Mutex<Child>>>>>;

struct Agent {
    open: Open,
}

#[zbus::interface(name = "org.freedesktop.PolicyKit1.AuthenticationAgent")]
impl Agent {
    async fn begin_authentication(
        &self,
        action_id: String,
        message: String,
        _icon_name: String,
        details: HashMap<String, String>,
        cookie: String,
        identities: Vec<(String, HashMap<String, OwnedValue>)>,
    ) -> Result<(), PkError> {
        log(&format!("request {action_id}: {message:?}"));
        let users = users_of(&identities);
        let Some(user) = pick_user(&users) else {
            return Err(PkError::Failed("no user to authenticate as".into()));
        };
        let (tx, rx) = async_channel::bounded::<Result<(), PkError>>(1);
        let open = self.open.clone();
        std::thread::spawn(move || {
            let r = authenticate(&open, &action_id, &message, &details, &cookie, &user);
            open.lock().unwrap().remove(&cookie);
            let _ = tx.send_blocking(r);
        });
        rx.recv().await.unwrap_or_else(|_| Err(PkError::Failed("agent thread died".into())))
    }

    fn cancel_authentication(&self, cookie: String) {
        log("request cancelled by polkitd");
        if let Some(child) = self.open.lock().unwrap().remove(&cookie) {
            let _ = child.lock().unwrap().kill();
        }
    }
}

fn log(msg: &str) {
    eprintln!("[lumen-polkit {}] {msg}", chrono::Local::now().format("%H:%M:%S"));
}

/// The user names the request may authenticate as, in polkit's order (groups expanded).
fn users_of(identities: &[(String, HashMap<String, OwnedValue>)]) -> Vec<String> {
    let mut out = Vec::new();
    for (kind, props) in identities {
        let id = props.get(if kind == "unix-group" { "gid" } else { "uid" }).and_then(|v| u32::try_from(v).ok());
        let Some(id) = id else { continue };
        let names = match kind.as_str() {
            "unix-user" => user_name(id).into_iter().collect(),
            "unix-group" => group_members(id),
            _ => Vec::new(),
        };
        for n in names {
            if !out.contains(&n) {
                out.push(n);
            }
        }
    }
    out
}

/// Ourselves when allowed (the usual case: an admin in wheel), else the first one (root).
fn pick_user(users: &[String]) -> Option<String> {
    let me = std::env::var("USER").unwrap_or_default();
    users.iter().find(|u| **u == me).or(users.first()).cloned()
}

fn user_name(uid: u32) -> Option<String> {
    // SAFETY: getpwuid returns a pointer into static storage or null; copied out at once.
    unsafe {
        let pw = libc::getpwuid(uid);
        (!pw.is_null()).then(|| std::ffi::CStr::from_ptr((*pw).pw_name).to_string_lossy().into_owned())
    }
}

fn group_members(gid: u32) -> Vec<String> {
    // SAFETY: as above; gr_mem is a null-terminated array of C strings.
    unsafe {
        let gr = libc::getgrgid(gid);
        if gr.is_null() {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut p = (*gr).gr_mem;
        while !p.is_null() && !(*p).is_null() {
            out.push(std::ffi::CStr::from_ptr(*p).to_string_lossy().into_owned());
            p = p.add(1);
        }
        out
    }
}

/// Talks to polkit's helper: a socket (polkit ≥ 126, systemd-activated) or the setuid binary.
struct Helper {
    reader: Box<dyn BufRead + Send>,
    writer: Box<dyn Write + Send>,
    child: Option<Child>,
}

impl Helper {
    fn start(user: &str, cookie: &str) -> std::io::Result<Helper> {
        let mut h = match UnixStream::connect(HELPER_SOCKET) {
            Ok(s) => {
                let r = s.try_clone()?;
                let mut h = Helper { reader: Box::new(BufReader::new(r)), writer: Box::new(s), child: None };
                writeln!(h.writer, "{user}")?;
                h
            }
            Err(_) => {
                let mut child = Command::new(HELPER_BIN).arg(user).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
                let (w, r) = (child.stdin.take().unwrap(), child.stdout.take().unwrap());
                Helper { reader: Box::new(BufReader::new(r)), writer: Box::new(w), child: Some(child) }
            }
        };
        writeln!(h.writer, "{cookie}")?;
        h.writer.flush()?;
        Ok(h)
    }

    fn line(&mut self) -> Option<String> {
        let mut s = String::new();
        match self.reader.read_line(&mut s) {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(s.trim_end_matches('\n').to_string()),
        }
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if let Some(c) = &mut self.child {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

fn say(to: &mut ChildStdin, msg: &str) -> bool {
    writeln!(to, "{}", msg.replace('\n', " ")).and_then(|_| to.flush()).is_ok()
}

/// One request, start to end: shows the dialog, runs PAM rounds through the helper until it
/// says SUCCESS or the person cancels.
fn authenticate(open: &Open, action: &str, message: &str, details: &HashMap<String, String>, cookie: &str, user: &str) -> Result<(), PkError> {
    let exe = std::env::current_exe().map_err(|e| PkError::Failed(e.to_string()))?;
    let program = details.get("polkit.command_line").or(details.get("command_line")).cloned().unwrap_or_default();
    let mut child = Command::new(exe)
        .args(["--dialog", "--message", message, "--action", action, "--user", user, "--program", &program])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| PkError::Failed(format!("dialog: {e}")))?;
    let mut to_dialog = child.stdin.take().unwrap();
    let mut from_dialog = BufReader::new(child.stdout.take().unwrap());
    let child = Arc::new(Mutex::new(child));
    open.lock().unwrap().insert(cookie.to_string(), child.clone());
    let finish = |child: &Arc<Mutex<Child>>| {
        let mut c = child.lock().unwrap();
        let _ = c.kill();
        let _ = c.wait();
    };

    // PAM rounds: a wrong password ends a helper session with FAILURE; start a new one.
    loop {
        let mut helper = match Helper::start(user, cookie) {
            Ok(h) => h,
            Err(e) => {
                finish(&child);
                return Err(PkError::Failed(format!("polkit helper: {e}")));
            }
        };
        let ok = loop {
            let Some(line) = helper.line() else { break false };
            let (kind, text) = line.split_once(' ').unwrap_or((line.as_str(), ""));
            match kind {
                "PAM_PROMPT_ECHO_OFF" | "PAM_PROMPT_ECHO_ON" => {
                    log(&format!("helper asks: {kind} {text:?}"));
                    say(&mut to_dialog, &format!("prompt {}", text.trim()));
                    let mut answer = String::new();
                    if from_dialog.read_line(&mut answer).unwrap_or(0) == 0 || !answer.starts_with("pw ") {
                        finish(&child);
                        return Err(PkError::Cancelled("dismissed".into()));
                    }
                    let secret = answer.trim_end_matches('\n').strip_prefix("pw ").unwrap_or("");
                    let sent = writeln!(helper.writer, "{secret}").and_then(|_| helper.writer.flush());
                    // Overwrite our copy before it is freed.
                    // SAFETY: zero bytes are valid UTF-8.
                    unsafe { answer.as_bytes_mut().fill(0) };
                    if sent.is_err() {
                        break false;
                    }
                    say(&mut to_dialog, "busy");
                }
                "PAM_TEXT_INFO" => {
                    say(&mut to_dialog, &format!("info {text}"));
                }
                "PAM_ERROR_MSG" => {
                    say(&mut to_dialog, &format!("error {text}"));
                }
                "SUCCESS" => break true,
                "FAILURE" => break false,
                other => log(&format!("helper said {other:?}")),
            }
        };
        drop(helper);
        if ok {
            log("authenticated");
            finish(&child);
            return Ok(());
        }
        if !say(&mut to_dialog, "wrong") || child.lock().unwrap().try_wait().ok().flatten().is_some() {
            finish(&child);
            return Err(PkError::Cancelled("dismissed".into()));
        }
    }
}

/// This login session's id, which polkitd wants with the registration.
fn session_id(system: &zbus::blocking::Connection) -> Option<String> {
    if let Ok(id) = std::env::var("XDG_SESSION_ID") {
        return Some(id);
    }
    // Started outside the session (a systemd user unit): the user's display session.
    let user: zbus::zvariant::OwnedObjectPath = system
        .call_method(Some("org.freedesktop.login1"), "/org/freedesktop/login1", Some("org.freedesktop.login1.Manager"), "GetUser", &(unsafe { libc::getuid() }))
        .ok()?
        .body()
        .deserialize()
        .ok()?;
    let reply = system
        .call_method(Some("org.freedesktop.login1"), user.as_str(), Some("org.freedesktop.DBus.Properties"), "Get", &("org.freedesktop.login1.User", "Display"))
        .ok()?;
    let v: OwnedValue = reply.body().deserialize().ok()?;
    let (id, _path): (String, zbus::zvariant::OwnedObjectPath) = v.try_into().ok()?;
    (!id.is_empty()).then_some(id)
}

fn run_agent() -> Result<(), Box<dyn std::error::Error>> {
    let system = zbus::blocking::Connection::system()?;
    let session = session_id(&system).ok_or("no logind session to register for")?;
    system.object_server().at(AGENT_PATH, Agent { open: Default::default() })?;
    let locale = std::env::var("LC_ALL").or_else(|_| std::env::var("LANG")).unwrap_or_else(|_| "en_US.UTF-8".into());
    let subject: (&str, HashMap<&str, Value>) = ("unix-session", HashMap::from([("session-id", Value::from(session.as_str()))]));
    system.call_method(
        Some("org.freedesktop.PolicyKit1"),
        "/org/freedesktop/PolicyKit1/Authority",
        Some("org.freedesktop.PolicyKit1.Authority"),
        "RegisterAuthenticationAgent",
        &(subject, locale.as_str(), AGENT_PATH),
    )?;
    log(&format!("registered for session {session}"));
    loop {
        std::thread::park();
    }
}

// ---------------------------------------------------------------------------------------------
// The dialog
// ---------------------------------------------------------------------------------------------

const W: f32 = 400.0;
const PAD: f32 = 24.0;
const ICON: f32 = 56.0;
const FIELD_H: f32 = 34.0;
const BTN_H: f32 = 32.0;
const SHAKE_SECS: f32 = 0.5;
const MAX_LEN: usize = 512;
const BLUE: [f32; 4] = [0.04, 0.52, 1.0, 1.0];

#[derive(PartialEq, Clone, Copy)]
enum Phase {
    /// Waiting for the helper's first prompt.
    Starting,
    Typing,
    Checking,
}

struct Dialog {
    font: Font,
    bold: Font,
    message: Vec<String>,
    program: String,
    action: String,
    user: String,
    full_name: String,
    avatar: Option<Pixmap>,
    prompt: String,
    /// The latest PAM info/error line, shown under the field.
    note: Option<(String, bool)>,
    password: String,
    phase: Phase,
    wrong_at: Option<Instant>,
    demo: bool,
    hover: Option<usize>,
    started: Instant,
}

impl Dialog {
    fn height(&self) -> f32 {
        self.field_y() + FIELD_H + 18.0 + if self.note.is_some() { 20.0 } else { 0.0 } + BTN_H + PAD
    }

    fn text_y(&self) -> f32 {
        PAD + ICON + 34.0
    }

    fn field_y(&self) -> f32 {
        let mut y = self.text_y() + 14.0 + self.message.len() as f32 * 19.0;
        if !self.program.is_empty() {
            y += 20.0;
        }
        y + 56.0
    }

    fn buttons(&self) -> [(f32, f32, f32, f32); 2] {
        let y = self.height() - PAD - BTN_H;
        let bw = (W - 2.0 * PAD - 12.0) / 2.0;
        [(PAD, y, bw, BTN_H), (PAD + bw + 12.0, y, bw, BTN_H)]
    }

    fn button_at(&self, x: f32, y: f32) -> Option<usize> {
        self.buttons().iter().position(|&(bx, by, bw, bh)| x >= bx && x <= bx + bw && y >= by && y <= by + bh)
    }

    fn send(&self, line: &str) {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    }

    fn submit(&mut self) {
        if self.phase != Phase::Typing || self.password.is_empty() {
            return;
        }
        if self.demo {
            eprintln!("demo: would send {} characters", self.password.chars().count());
            self.clear_password();
            self.wrong_at = Some(Instant::now());
            return;
        }
        self.send(&format!("pw {}", self.password));
        self.clear_password();
        self.phase = Phase::Checking;
    }

    fn cancel(&self) -> ! {
        self.send("cancel");
        std::process::exit(0);
    }

    fn clear_password(&mut self) {
        // SAFETY: zero bytes are valid UTF-8.
        unsafe { self.password.as_bytes_mut().fill(0) };
        self.password.clear();
    }

    fn from_agent(&mut self, line: &str) {
        let (kind, text) = line.split_once(' ').unwrap_or((line, ""));
        match kind {
            "prompt" => {
                self.prompt = text.trim_end_matches(':').trim().to_string();
                self.phase = Phase::Typing;
            }
            "info" => self.note = Some((text.to_string(), false)),
            "error" => self.note = Some((text.to_string(), true)),
            "busy" => self.phase = Phase::Checking,
            "wrong" => {
                self.wrong_at = Some(Instant::now());
                self.phase = Phase::Starting;
            }
            _ => {}
        }
    }

    fn shake(&self) -> f32 {
        match self.wrong_at {
            Some(t) if t.elapsed().as_secs_f32() < SHAKE_SECS => {
                let p = t.elapsed().as_secs_f32() / SHAKE_SECS;
                (p * std::f32::consts::TAU * 4.0).sin() * 12.0 * (1.0 - p)
            }
            _ => 0.0,
        }
    }
}

/// `text` broken into lines of at most `max` px.
fn wrap(font: &Font, text: &str, size: f32, max: f32) -> Vec<String> {
    let mut lines = Vec::new();
    for para in text.lines() {
        let mut cur = String::new();
        for word in para.split_whitespace() {
            let next = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
            if font.width(&next, size) > max && !cur.is_empty() {
                lines.push(std::mem::replace(&mut cur, word.to_string()));
            } else {
                cur = next;
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    lines.truncate(6);
    lines
}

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

fn centred(c: &mut Canvas, f: &Font, t: &str, y: f32, size: f32, color: [f32; 4]) {
    let w = f.width(t, size);
    c.text(f, t, (W - w) / 2.0, y, size, color);
}

/// A padlock, drawn: shackle arc over a rounded body.
fn padlock(c: &mut Canvas, cx: f32, cy: f32) {
    let white = [1.0, 1.0, 1.0, 0.95];
    c.rounded_rect(cx - ICON / 2.0, cy - ICON / 2.0, ICON, ICON, 14.0, [1.0, 1.0, 1.0, 0.16]);
    c.arc(cx, cy - 4.0, 9.0, std::f32::consts::PI, std::f32::consts::TAU, 3.2, white);
    c.polyline(&[(cx - 9.0, cy - 4.0), (cx - 9.0, cy + 1.0)], 3.2, white);
    c.polyline(&[(cx + 9.0, cy - 4.0), (cx + 9.0, cy + 1.0)], 3.2, white);
    c.rounded_rect(cx - 14.0, cy, 28.0, 20.0, 5.0, white);
    c.circle(cx, cy + 9.0, 2.6, [0.1, 0.1, 0.12, 0.8]);
}

impl Widget for Dialog {
    fn spec(&self) -> Spec {
        Spec { namespace: "lumen-polkit", layer: Layer::Overlay, anchor: Anchor::empty(), margin: (0, 0, 0, 0), exclusive_zone: -1, keyboard: true }
    }

    fn size(&self, _shell: &ShellModel) -> (u32, u32) {
        (W as u32, self.height().ceil() as u32)
    }

    fn glass(&self, _shell: &ShellModel, w: u32, h: u32) -> Vec<GlassRect> {
        let mut v = vec![GlassRect::new(0, 0, w as i32, h as i32, 26, Material::Slab)];
        for (x, y, bw, bh) in self.buttons() {
            v.push(GlassRect::new(x as i32, y as i32, bw as i32, bh as i32, (bh / 2.0) as u32, Material::Button));
        }
        v
    }

    fn draw(&mut self, c: &mut Canvas, _shell: &ShellModel, _w: u32, h: u32) {
        let white = [1.0, 1.0, 1.0, 0.96];
        let dim = [1.0, 1.0, 1.0, 0.62];
        c.glass_rim(0.0, 0.0, W, h as f32, 26.0, 0.45);
        padlock(c, W / 2.0, PAD + ICON / 2.0);
        centred(c, &self.bold, "Authentication Required", PAD + ICON + 30.0 - 6.0, 16.0, white);
        let mut y = self.text_y() + 14.0;
        for l in &self.message {
            centred(c, &self.font, l, y, 13.0, white);
            y += 19.0;
        }
        if !self.program.is_empty() {
            let p = fit(&self.font, &self.program, 12.0, W - 2.0 * PAD);
            centred(c, &self.font, &p, y + 2.0, 12.0, dim);
        }

        // Who: avatar and name, then the field.
        let fy = self.field_y();
        let (ar, ay) = (14.0, fy - 26.0);
        let name = format!("{} ({})", self.full_name, self.user);
        let nw = self.bold.width(&name, 13.0);
        let ax = (W - nw - 2.0 * ar - 8.0) / 2.0 + ar;
        match &self.avatar {
            Some(img) => c.image_circle(img, ax, ay, ar),
            None => {
                c.circle(ax, ay, ar, [0.55, 0.57, 0.62, 0.9]);
                let i: String = self.full_name.chars().take(1).collect::<String>().to_uppercase();
                let iw = self.bold.width(&i, 13.0);
                c.text(&self.bold, &i, ax - iw / 2.0, ay + 4.5, 13.0, white);
            }
        }
        c.text(&self.bold, &name, ax + ar + 8.0, ay + 4.5, 13.0, white);

        let (fx, fw) = (PAD + self.shake(), W - 2.0 * PAD);
        c.rounded_rect(fx, fy, fw, FIELD_H, FIELD_H / 2.0, [1.0, 1.0, 1.0, 0.18]);
        c.glass_rim(fx, fy, fw, FIELD_H, FIELD_H / 2.0, 0.7);
        let n = self.password.chars().count();
        let mid = fy + FIELD_H / 2.0;
        if self.phase != Phase::Typing {
            let t = self.started.elapsed().as_secs_f32();
            for k in 0..3 {
                let a = 0.35 + 0.6 * ((t * 4.0 - k as f32 * 0.7).sin() * 0.5 + 0.5);
                c.circle(W / 2.0 - 12.0 + k as f32 * 12.0, mid, 3.0, [1.0, 1.0, 1.0, a]);
            }
        } else if n == 0 {
            let wrong = self.wrong_at.is_some_and(|t| t.elapsed().as_secs_f32() < 3.0);
            let hint = if wrong { "Incorrect password, try again".to_string() } else if self.prompt.is_empty() { "Password".to_string() } else { self.prompt.clone() };
            c.text(&self.font, &hint, fx + 16.0, mid + 4.5, 13.0, [1.0, 1.0, 1.0, 0.55]);
        } else {
            for k in 0..n.min(34) {
                c.circle(fx + 18.0 + k as f32 * 9.0, mid, 3.2, white);
            }
        }
        if let Some((note, err)) = &self.note {
            let col = if *err { [1.0, 0.5, 0.47, 1.0] } else { dim };
            centred(c, &self.font, &fit(&self.font, note, 12.0, W - 2.0 * PAD), fy + FIELD_H + 18.0, 12.0, col);
        }

        // Cancel, Authenticate (the default, blue).
        let [cancel, ok] = self.buttons();
        let hover = |i: usize| if self.hover == Some(i) { 0.08 } else { 0.0 };
        c.rounded_rect(cancel.0, cancel.1, cancel.2, cancel.3, BTN_H / 2.0, [1.0, 1.0, 1.0, 0.14 + hover(0)]);
        let can = self.phase == Phase::Typing && !self.password.is_empty();
        let blue = [BLUE[0], BLUE[1], BLUE[2], if can { 0.92 } else { 0.45 } + hover(1)];
        c.rounded_rect(ok.0, ok.1, ok.2, ok.3, BTN_H / 2.0, blue);
        for ((x, y, bw, bh), label) in [(cancel, "Cancel"), (ok, "Authenticate")] {
            let lw = self.bold.width(label, 13.0);
            c.text(&self.bold, label, x + (bw - lw) / 2.0, y + bh / 2.0 + 4.5, 13.0, white);
        }
        let _ = &self.action;
    }

    fn click(&mut self, x: f64, y: f64, _shell: &ShellModel, _ctl: &Ctl) {
        match self.button_at(x as f32, y as f32) {
            Some(0) => self.cancel(),
            Some(_) => self.submit(),
            None => {}
        }
    }

    fn hover(&mut self, pos: Option<(f64, f64)>, _shell: &ShellModel) -> bool {
        let h = pos.and_then(|(x, y)| self.button_at(x as f32, y as f32));
        let changed = h != self.hover;
        self.hover = h;
        changed
    }

    fn key(&mut self, event: &KeyEvent, _mods: &Modifiers, _shell: &ShellModel, _ctl: &Ctl) -> bool {
        match event.keysym {
            Keysym::Escape => self.cancel(),
            Keysym::Return | Keysym::KP_Enter => self.submit(),
            Keysym::BackSpace => {
                self.password.pop();
            }
            _ if self.phase == Phase::Typing => {
                if let Some(t) = event.utf8.as_ref().filter(|t| t.chars().all(|ch| !ch.is_control())) {
                    if self.password.len() + t.len() <= MAX_LEN {
                        self.password.push_str(t);
                    }
                }
            }
            _ => {}
        }
        true
    }

    // Focus stays here: an auth dialog that vanishes when you click elsewhere would cancel
    // the request behind your back.
    fn keyboard_left(&mut self, _ctl: &Ctl) {}

    fn animating(&self) -> bool {
        self.phase != Phase::Typing || self.wrong_at.is_some_and(|t| t.elapsed().as_secs_f32() < SHAKE_SECS)
    }
}

fn arg(name: &str) -> String {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned().unwrap_or_default()
}

fn full_name(user: &str) -> String {
    std::fs::read_to_string("/etc/passwd")
        .unwrap_or_default()
        .lines()
        .find(|l| l.split(':').next() == Some(user))
        .and_then(|l| l.split(':').nth(4))
        .and_then(|g| g.split(',').next())
        .filter(|g| !g.trim().is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| user.to_string())
}

fn run_dialog() -> Result<(), Box<dyn std::error::Error>> {
    let demo = std::env::args().any(|a| a == "--demo");
    let font = Font::load("Geist").or_else(|| Font::load("sans")).ok_or("no font")?;
    let bold = Font::load("Geist:bold").or_else(|| Font::load("sans:bold")).ok_or("no font")?;
    let mut message = arg("--message");
    let mut user = arg("--user");
    if demo {
        if message.is_empty() {
            message = "Authentication is needed to run `/usr/bin/eac-setup` as the super user".into();
        }
        if user.is_empty() {
            user = std::env::var("USER").unwrap_or_default();
        }
    }
    let home = if user == "root" { "/root".to_string() } else { format!("/home/{user}") };
    let avatar = [format!("/var/lib/AccountsService/icons/{user}"), format!("{home}/.face")]
        .iter()
        .find_map(|p| lumen_shell::ui::load_icon(std::path::Path::new(p), 64));
    let dialog = Dialog {
        message: wrap(&font, &message, 13.0, W - 2.0 * PAD),
        program: arg("--program"),
        action: arg("--action"),
        full_name: full_name(&user),
        user,
        avatar,
        prompt: String::new(),
        note: None,
        password: String::new(),
        phase: if demo { Phase::Typing } else { Phase::Starting },
        wrong_at: None,
        demo,
        hover: None,
        started: Instant::now(),
        font,
        bold,
    };
    let (tx, rx) = channel::<Option<String>>();
    if !demo {
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines() {
                let Ok(line) = line else { break };
                if tx.send(Some(line)).is_err() {
                    return;
                }
            }
            // The agent went away (request done or cancelled): close.
            let _ = tx.send(None);
        });
    }
    layer::run_with(dialog, move |handle| {
        handle
            .insert_source(rx, |event, _, app| {
                if let ChannelEvent::Msg(msg) = event {
                    match msg {
                        Some(line) => app.widget_mut().from_agent(&line),
                        None => std::process::exit(0),
                    }
                    app.redraw();
                }
            })
            .map_err(|e| e.error)?;
        Ok(())
    })
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args().any(|a| a == "--dialog") {
        return run_dialog();
    }
    run_agent()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_self_then_first() {
        std::env::set_var("USER", "alice");
        assert_eq!(pick_user(&["root".into(), "alice".into()]).as_deref(), Some("alice"));
        assert_eq!(pick_user(&["root".into(), "bob".into()]).as_deref(), Some("root"));
        assert_eq!(pick_user(&[]), None);
    }

    #[test]
    fn root_identity() {
        let ids = vec![("unix-user".to_string(), HashMap::from([("uid".to_string(), OwnedValue::from(0u32))]))];
        assert_eq!(users_of(&ids), vec!["root".to_string()]);
    }
}
