//! lumen-drop: AirDrop for Lumen, speaking LocalSend's protocol (v2) so phones and computers
//! with the LocalSend app can send here: they see this laptop on the network, a banner asks
//! Accept / Decline, files land in ~/Downloads and a banner offers to open them.
//!
//! Discovery: JSON announcements on UDP multicast 224.0.0.167:53317 (answered the same way).
//! Transfers: plain HTTP on :53317 (LocalSend's "encryption off"; senders use the protocol we
//! announce). Settings: `airdrop = on|off` and `airdrop_name` in ~/.config/lumen/settings.conf.
//! See plans/airdrop.md.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_shell::localsend::{self as ls, alias, fingerprint, home, info, random_token, Peer, API, GROUP, PORT};
use serde_json::{json, Value};

/// How long a request waits for Accept before it counts as declined.
const ASK_SECS: u64 = 60;

fn downloads() -> PathBuf {
    // xdg-user-dirs, else ~/Downloads
    let dirs = std::fs::read_to_string(home().join(".config/user-dirs.dirs")).unwrap_or_default();
    let from_xdg = dirs.lines().find_map(|l| {
        let v = l.strip_prefix("XDG_DOWNLOAD_DIR=")?.trim_matches('"');
        Some(PathBuf::from(v.replace("$HOME", &home().to_string_lossy())))
    });
    let d = from_xdg.unwrap_or_else(|| home().join("Downloads"));
    let _ = std::fs::create_dir_all(&d);
    d
}

/// A name safe to put in the downloads folder, not taken yet.
fn target_for(dir: &Path, name: &str) -> PathBuf {
    let base = Path::new(name).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let base = base.trim_start_matches('.').replace(['/', '\\', '\0'], "_");
    let base = if base.is_empty() { "file".to_string() } else { base };
    let mut p = dir.join(&base);
    let (stem, ext) = match base.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (base.clone(), String::new()),
    };
    let mut n = 2;
    while p.exists() {
        p = dir.join(format!("{stem} ({n}){ext}"));
        n += 1;
    }
    p
}

// ---------- notifications ----------

struct Notifier {
    conn: zbus::blocking::Connection,
}

impl Notifier {
    fn notify(&self, summary: &str, body: &str, actions: &[&str], timeout_ms: i32) -> u32 {
        let hints: HashMap<&str, zbus::zvariant::Value<'_>> = HashMap::new();
        self.conn
            .call_method(
                Some("org.freedesktop.Notifications"),
                "/org/freedesktop/Notifications",
                Some("org.freedesktop.Notifications"),
                "Notify",
                &("AirDrop", 0u32, "folder-download", summary, body, actions.to_vec(), hints, timeout_ms),
            )
            .map_err(|e| eprintln!("lumen-drop: notify: {e}"))
            .ok()
            .and_then(|r| r.body().deserialize::<u32>().map_err(|e| eprintln!("lumen-drop: notify reply: {e}")).ok())
            .unwrap_or(0)
    }
}

/// Answers from banners: notification id → action key ("" = closed without one).
type Answers = Arc<Mutex<HashMap<u32, String>>>;

fn listen_answers(answers: Answers) {
    std::thread::spawn(move || {
        let Ok(conn) = zbus::blocking::Connection::session() else { return };
        let rule = zbus::MatchRule::builder().msg_type(zbus::message::Type::Signal).interface("org.freedesktop.Notifications").ok().map(|b| b.build());
        let Some(rule) = rule else { return };
        let Ok(it) = zbus::blocking::MessageIterator::for_match_rule(rule, &conn, Some(64)) else { return };
        for msg in it.flatten() {
            let h = msg.header();
            let member = h.member().map(|m| m.to_string()).unwrap_or_default();
            match member.as_str() {
                "ActionInvoked" => {
                    if let Ok((id, key)) = msg.body().deserialize::<(u32, String)>() {
                        answers.lock().unwrap().insert(id, key);
                    }
                }
                "NotificationClosed" => {
                    if let Ok((id, _)) = msg.body().deserialize::<(u32, u32)>() {
                        answers.lock().unwrap().entry(id).or_default();
                    }
                }
                _ => {}
            }
        }
        // The session bus went away (logout, a test session ending): so do we.
        std::process::exit(0);
    });
}

fn wait_answer(answers: &Answers, id: u32, timeout: Duration) -> Option<String> {
    let t0 = Instant::now();
    while t0.elapsed() < timeout {
        if let Some(a) = answers.lock().unwrap().remove(&id) {
            return Some(a);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    None
}

// ---------- transfers ----------

#[derive(Clone)]
struct FileIn {
    name: String,
    size: u64,
    token: String,
    dest: Option<PathBuf>,
    done: bool,
}

struct Session {
    id: String,
    from: String,
    files: HashMap<String, FileIn>,
    started: Instant,
}

struct Drop_ {
    session: Mutex<Option<Session>>,
    notifier: Notifier,
    answers: Answers,
    dir: PathBuf,
    /// Who the last accepted Apple request came from (owly prints paths without a sender).
    apple_from: Mutex<String>,
}


fn human(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{:.0} KB", bytes as f64 / 1e3),
        1_000_000..1_000_000_000 => format!("{:.1} MB", bytes as f64 / 1e6),
        _ => format!("{:.2} GB", bytes as f64 / 1e9),
    }
}

/// What the request says it is: "3 photos", "a PDF", "2 files".
fn describe(files: &[(String, String)]) -> String {
    let n = files.len();
    let all = |p: &str| files.iter().all(|(_, t)| t.starts_with(p));
    let kind = if all("image/") { ("photo", "photos") } else if all("video/") { ("video", "videos") } else { ("file", "files") };
    if n == 1 {
        format!("“{}”", files[0].0)
    } else {
        format!("{n} {}", kind.1)
    }
}

impl Drop_ {
    fn prepare(&self, body: &Value) -> (u16, Value) {
        let from = body["info"]["alias"].as_str().unwrap_or("Someone").to_string();
        let files = body["files"].as_object().cloned().unwrap_or_default();
        if files.is_empty() {
            return (400, json!({"message": "no files"}));
        }
        {
            let s = self.session.lock().unwrap();
            if s.as_ref().is_some_and(|s| s.started.elapsed() < Duration::from_secs(3600) && s.files.values().any(|f| !f.done)) {
                return (409, json!({"message": "busy"}));
            }
        }
        // A text message (LocalSend's "message"): shown, nothing to transfer.
        if files.len() == 1 {
            let f = files.values().next().unwrap();
            if f["fileType"].as_str().is_some_and(|t| t.starts_with("text/")) {
                if let Some(text) = f["preview"].as_str() {
                    let id = self.notifier.notify(&format!("{from} sent a message"), text, &["copy", "Copy"], 0);
                    let answers = self.answers.clone();
                    let text = text.to_string();
                    std::thread::spawn(move || {
                        if wait_answer(&answers, id, Duration::from_secs(600)).as_deref() == Some("copy") {
                            if let Ok(mut c) = std::process::Command::new("wl-copy").stdin(std::process::Stdio::piped()).spawn() {
                                if let Some(mut i) = c.stdin.take() {
                                    let _ = i.write_all(text.as_bytes());
                                }
                                let _ = c.wait();
                            }
                        }
                    });
                    return (204, Value::Null);
                }
            }
        }
        let list: Vec<(String, String)> = files.values().map(|f| (f["fileName"].as_str().unwrap_or("file").to_string(), f["fileType"].as_str().unwrap_or("").to_string())).collect();
        let total: u64 = files.values().map(|f| f["size"].as_u64().unwrap_or(0)).sum();
        let id = self.notifier.notify(
            &from,
            &format!("would like to share {} ({})", describe(&list), human(total)),
            &["accept", "Accept", "decline", "Decline"],
            (ASK_SECS * 1000) as i32,
        );
        let answer = wait_answer(&self.answers, id, Duration::from_secs(ASK_SECS + 2));
        if answer.as_deref() != Some("accept") {
            return (403, json!({"message": "declined"}));
        }
        let sid = random_token();
        let mut ins = HashMap::new();
        let mut tokens = serde_json::Map::new();
        for (fid, f) in &files {
            let token = random_token();
            tokens.insert(fid.clone(), Value::String(token.clone()));
            ins.insert(fid.clone(), FileIn { name: f["fileName"].as_str().unwrap_or("file").to_string(), size: f["size"].as_u64().unwrap_or(0), token, dest: None, done: false });
        }
        *self.session.lock().unwrap() = Some(Session { id: sid.clone(), from, files: ins, started: Instant::now() });
        (200, json!({"sessionId": sid, "files": tokens}))
    }

    /// Streams one file's body to disk.
    fn upload(&self, q: &HashMap<String, String>, len: u64, body: &mut impl Read) -> (u16, Value) {
        let (sid, fid, token) = (q.get("sessionId"), q.get("fileId"), q.get("token"));
        let name = {
            let s = self.session.lock().unwrap();
            let Some(s) = s.as_ref().filter(|s| Some(&s.id) == sid) else {
                return (403, json!({"message": "no such session"}));
            };
            let Some(f) = fid.and_then(|f| s.files.get(f)).filter(|f| Some(&f.token) == token) else {
                return (403, json!({"message": "bad token"}));
            };
            if f.size > 0 && f.size != len {
                return (400, json!({"message": "size differs from the request"}));
            }
            f.name.clone()
        };
        let dest = target_for(&self.dir, &name);
        let part = dest.with_file_name(format!(".{}.part", dest.file_name().unwrap_or_default().to_string_lossy()));
        let ok = (|| -> std::io::Result<u64> {
            let mut out = std::fs::File::create(&part)?;
            let n = std::io::copy(&mut body.take(len), &mut out)?;
            out.sync_all()?;
            Ok(n)
        })();
        match ok {
            Ok(n) if n == len => {
                let _ = std::fs::rename(&part, &dest);
            }
            _ => {
                let _ = std::fs::remove_file(&part);
                return (500, json!({"message": "write failed"}));
            }
        }
        let finished = {
            let mut s = self.session.lock().unwrap();
            let Some(sess) = s.as_mut() else { return (200, Value::Null) };
            if let Some(f) = fid.and_then(|f| sess.files.get_mut(f)) {
                f.done = true;
                f.dest = Some(dest.clone());
            }
            sess.files.values().all(|f| f.done).then(|| (sess.from.clone(), sess.files.values().filter_map(|f| f.dest.clone()).collect::<Vec<_>>()))
        };
        if let Some((from, paths)) = finished {
            self.received(&from, paths);
        }
        (200, Value::Null)
    }

    fn received(&self, from: &str, paths: Vec<PathBuf>) {
        let n = paths.len();
        let summary = if n == 1 {
            format!("Received “{}”", paths[0].file_name().unwrap_or_default().to_string_lossy())
        } else {
            format!("Received {n} files")
        };
        let photos = paths.iter().any(|p| p.extension().is_some_and(|e| ["arw", "jpg", "jpeg", "heic", "png", "dng"].contains(&e.to_string_lossy().to_lowercase().as_str())));
        let mut actions = vec!["open", if n == 1 { "Open" } else { "Show" }];
        if photos {
            actions.extend(["p3k", "Photoshopper"]);
        }
        let id = self.notifier.notify(&summary, &format!("From {from} · in Downloads"), &actions, 0);
        let answers = self.answers.clone();
        let dir = self.dir.clone();
        std::thread::spawn(move || match wait_answer(&answers, id, Duration::from_secs(3600)).as_deref() {
            Some("open") => {
                let target = if n == 1 { paths[0].clone() } else { dir };
                let _ = std::process::Command::new("xdg-open").arg(target).spawn();
            }
            Some("p3k") => {
                // Photoshopper's import (plans/photoshopper.md P3): its own helper takes the files.
                let _ = std::process::Command::new("photoshopper").arg("--import").args(&paths).spawn();
            }
            _ => {}
        });
    }
}

// ---------- HTTP ----------

fn respond(stream: &mut impl Write, code: u16, body: &Value) {
    let text = if body.is_null() { String::new() } else { body.to_string() };
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        409 => "Conflict",
        _ => "Error",
    };
    let _ = write!(stream, "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}", text.len());
}

fn query(path: &str) -> (String, HashMap<String, String>) {
    let (p, q) = path.split_once('?').unwrap_or((path, ""));
    let map = q
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.replace("%2D", "-").replace("%5F", "_")))
        .collect();
    (p.to_string(), map)
}

/// One connection: HTTPS when its first byte starts a TLS handshake (LocalSend's default),
/// plain HTTP otherwise (older peers, `protocol: http`).
fn accept(drop: &Drop_, tls: Option<&openssl::ssl::SslAcceptor>, stream: TcpStream) -> std::io::Result<()> {
    let peer_ip = stream.peer_addr().map(|a| a.ip()).unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST));
    stream.set_read_timeout(Some(Duration::from_secs(120)))?;
    let mut first = [0u8; 1];
    let is_tls = stream.peek(&mut first)? == 1 && first[0] == 0x16;
    match (is_tls, tls) {
        (true, Some(acceptor)) => match acceptor.accept(stream) {
            Ok(s) => handle(drop, s, peer_ip),
            Err(e) => {
                eprintln!("lumen-drop: TLS handshake with {peer_ip} failed: {e}");
                Ok(())
            }
        },
        (true, None) => Ok(()),
        (false, _) => handle(drop, stream, peer_ip),
    }
}

fn handle<S: Read + Write>(drop: &Drop_, stream: S, peer_ip: IpAddr) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let mut parts = line.split_whitespace();
    let (method, path) = (parts.next().unwrap_or("").to_string(), parts.next().unwrap_or("").to_string());
    let mut len: u64 = 0;
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h)? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            if k.trim().eq_ignore_ascii_case("content-length") {
                len = v.trim().parse().unwrap_or(0);
            }
        }
    }
    let (route, q) = query(&path);
    let json_body = |reader: &mut BufReader<S>| -> Value {
        let mut b = vec![0u8; len.min(8 << 20) as usize];
        let _ = reader.read_exact(&mut b);
        serde_json::from_slice(&b).unwrap_or(Value::Null)
    };
    let r = route.trim_end_matches('/');
    // Receiving off (Control Center): peers are still noted (for sending), nobody sees us.
    if !ls::enabled() {
        if r == format!("{API}/register") {
            let v = json_body(&mut reader);
            if let Some(p) = Peer::from_info(&v, peer_ip) {
                ls::remember(p);
            }
        }
        respond(reader.get_mut(), 404, &json!({"message": "receiving is off"}));
        let _ = reader.get_mut().flush();
        return Ok(());
    }
    match (method.as_str(), r) {
        ("GET", x) if x == format!("{API}/info") => respond(reader.get_mut(), 200, &info(false)),
        ("POST", x) if x == format!("{API}/register") => {
            // A peer answering our announcement.
            let v = json_body(&mut reader);
            if v["fingerprint"].as_str() != Some(fingerprint().as_str()) {
                if let Some(p) = Peer::from_info(&v, peer_ip) {
                    ls::remember(p);
                }
            }
            respond(reader.get_mut(), 200, &info(false));
        }
        ("POST", x) if x == format!("{API}/prepare-upload") => {
            let body = json_body(&mut reader);
            let (code, v) = drop.prepare(&body);
            respond(reader.get_mut(), code, &v);
        }
        ("POST", x) if x == format!("{API}/upload") => {
            let (code, v) = drop.upload(&q, len, &mut reader);
            respond(reader.get_mut(), code, &v);
        }
        ("POST", x) if x == format!("{API}/cancel") => {
            *drop.session.lock().unwrap() = None;
            respond(reader.get_mut(), 200, &Value::Null);
        }
        _ => respond(reader.get_mut(), 404, &json!({"message": "not found"})),
    }
    reader.get_mut().flush()
}

// ---------- firewall ----------

/// ufw drops what isn't allowed (CachyOS's default) and has no rule for our port: phones
/// can't reach us. Returns the command that would open it, for the user to run.
fn firewall_blocks() -> Option<String> {
    let active = std::fs::read_to_string("/etc/ufw/ufw.conf").is_ok_and(|t| t.lines().any(|l| l.trim() == "ENABLED=yes"));
    if !active {
        return None;
    }
    let drops = std::fs::read_to_string("/etc/default/ufw").map(|t| t.lines().any(|l| l.trim() == "DEFAULT_INPUT_POLICY=\"DROP\"" || l.trim() == "DEFAULT_INPUT_POLICY=\"REJECT\"")).unwrap_or(false);
    let rules = std::fs::read_to_string("/etc/ufw/user.rules").unwrap_or_default();
    if !drops || rules.contains(&PORT.to_string()) {
        return None;
    }
    Some(format!("sudo ufw allow from 192.168.0.0/16 to any port {PORT} && sudo ufw allow from 10.0.0.0/8 to any port {PORT}"))
}

// ---------- TLS ----------

/// A self-signed certificate made once (openssl CLI) in the config dir; LocalSend peers
/// accept any certificate and know us by its SHA-256, which becomes our fingerprint.
fn tls_acceptor() -> Result<openssl::ssl::SslAcceptor, Box<dyn std::error::Error>> {
    use openssl::ssl::{SslAcceptor, SslFiletype, SslMethod};
    let dir = ls::config_dir();
    let (cert, key) = (dir.join("drop-cert.pem"), dir.join("drop-key.pem"));
    if !cert.exists() || !key.exists() {
        std::fs::create_dir_all(&dir)?;
        let ok = std::process::Command::new("openssl")
            .args(["req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-days", "3650", "-subj", "/CN=LocalSend User", "-keyout"])
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()?
            .success();
        if !ok {
            return Err("openssl req failed".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600))?;
        }
    }
    let x509 = openssl::x509::X509::from_pem(&std::fs::read(&cert)?)?;
    let fp: String = x509.digest(openssl::hash::MessageDigest::sha256())?.iter().map(|b| format!("{b:02x}")).collect();
    ls::set_fingerprint(&fp);
    let mut b = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server())?;
    b.set_private_key_file(&key, SslFiletype::PEM)?;
    b.set_certificate_file(&cert, SslFiletype::PEM)?;
    b.check_private_key()?;
    Ok(b.build())
}

// ---------- discovery ----------

fn multicast_socket() -> std::io::Result<UdpSocket> {
    // SO_REUSEADDR so the LocalSend app itself (if installed) can share the port.
    let fd = unsafe { libc::socket(libc::AF_INET, libc::SOCK_DGRAM, 0) };
    if fd < 0 {
        return Err(std::io::Error::last_os_error());
    }
    let one: libc::c_int = 1;
    unsafe {
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEADDR, &one as *const _ as *const libc::c_void, std::mem::size_of_val(&one) as u32);
        libc::setsockopt(fd, libc::SOL_SOCKET, libc::SO_REUSEPORT, &one as *const _ as *const libc::c_void, std::mem::size_of_val(&one) as u32);
    }
    let addr = libc::sockaddr_in { sin_family: libc::AF_INET as u16, sin_port: PORT.to_be(), sin_addr: libc::in_addr { s_addr: 0 }, sin_zero: [0; 8] };
    if unsafe { libc::bind(fd, &addr as *const _ as *const libc::sockaddr, std::mem::size_of_val(&addr) as u32) } < 0 {
        let e = std::io::Error::last_os_error();
        unsafe { libc::close(fd) };
        return Err(e);
    }
    use std::os::fd::FromRawFd;
    let s = unsafe { UdpSocket::from_raw_fd(fd) };
    s.join_multicast_v4(&GROUP, &Ipv4Addr::UNSPECIFIED)?;
    s.set_multicast_loop_v4(false)?;
    Ok(s)
}

fn announce(sock: &UdpSocket, announce: bool) {
    ls::announce_from(sock, announce);
}

fn discovery(sock: UdpSocket, me: String) {
    let mut buf = vec![0u8; 8192];
    let mut last_answer: HashMap<String, Instant> = HashMap::new();
    loop {
        let Ok((n, from)) = sock.recv_from(&mut buf) else { continue };
        let Ok(v) = serde_json::from_slice::<Value>(&buf[..n]) else { continue };
        if v["fingerprint"].as_str() == Some(me.as_str()) {
            continue;
        }
        if let Some(p) = Peer::from_info(&v, from.ip()) {
            ls::remember(p);
        }
        let asks = v["announce"].as_bool().or(v["announcement"].as_bool()).unwrap_or(false);
        if asks && ls::enabled() {
            // answer by multicast (no TLS client needed for https peers), once a few seconds
            let fp = v["fingerprint"].as_str().unwrap_or("").to_string();
            if last_answer.get(&fp).is_none_or(|t| t.elapsed() > Duration::from_secs(3)) {
                last_answer.insert(fp, Instant::now());
                announce(&sock, false);
            }
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::blocking::Connection::session()?;
    let answers: Answers = Default::default();
    listen_answers(answers.clone());
    let drop = Arc::new(Drop_ { session: Mutex::new(None), notifier: Notifier { conn }, answers, dir: downloads(), apple_from: Mutex::new(String::new()) });
    let listener = TcpListener::bind(("0.0.0.0", PORT))?;
    let tls = match tls_acceptor() {
        Ok(a) => Some(Arc::new(a)),
        Err(e) => {
            eprintln!("lumen-drop: no TLS ({e}); plain HTTP only");
            None
        }
    };
    let me = fingerprint();
    match multicast_socket() {
        Ok(sock) => {
            let a = sock.try_clone()?;
            std::thread::spawn(move || discovery(sock, me));
            // announce now and now and then (phones that open LocalSend later still find us)
            std::thread::spawn(move || {
                for i in 0.. {
                    if ls::enabled() {
                        announce(&a, true);
                    }
                    std::thread::sleep(Duration::from_secs(if i < 3 { 2 } else { 30 }));
                }
            });
        }
        Err(e) => eprintln!("lumen-drop: no multicast ({e}); reachable by address only"),
    }
    eprintln!("lumen-drop: “{}” on :{PORT}, saving to {}", alias(), drop.dir.display());
    if lumen_shell::apple::available() {
        let d = drop.clone();
        std::thread::spawn(move || apple_loop(d));
    }
    // Once per login: say so when the firewall keeps phones out.
    if let Some(cmd) = firewall_blocks() {
        eprintln!("lumen-drop: the firewall blocks port {PORT}; to receive run: {cmd}");
        let seen = std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into())).join("lumen-drop-firewall-hint");
        if !seen.exists() && ls::enabled() {
            let _ = std::fs::write(&seen, "");
            let d = drop.clone();
            std::thread::spawn(move || {
                let id = d.notifier.notify("AirDrop can't receive yet", &format!("The firewall blocks port {PORT}. In a terminal: {cmd}"), &["copy", "Copy Command"], 0);
                if wait_answer(&d.answers, id, Duration::from_secs(600)).as_deref() == Some("copy") {
                    let _ = std::process::Command::new("wl-copy").arg(&cmd).status();
                }
            });
        }
    }
    for stream in listener.incoming().flatten() {
        let d = drop.clone();
        let tls = tls.clone();
        std::thread::spawn(move || {
            let _ = accept(&d, tls.as_deref(), stream);
        });
    }
    Ok(())
}

// ---------- Apple AirDrop (owly) ----------

/// Apple devices can send while AirDrop is "Everyone for 10 Minutes": the Wi-Fi card switches
/// to Apple's link for that time (Wi-Fi pauses) and back when it ends or is turned off.
/// LocalSend keeps working the whole time on whatever network there is.
fn apple_loop(drop: Arc<Drop_>) {
    use lumen_shell::apple::{Event, Radio, Receiver};
    // Receiver before Radio: dropped in this order (stop receiving, then give Wi-Fi back).
    let mut on: Option<(Receiver, Radio, std::sync::mpsc::Receiver<Event>)> = None;
    let mut retry_at = Instant::now();
    let mut said_failed = false;
    loop {
        let want = matches!(ls::visibility(), ls::Visibility::For(_)) || std::env::var_os("LUMEN_APPLE_ALWAYS").is_some();
        if !want {
            said_failed = false;
            if on.take().is_some() {
                eprintln!("lumen-drop: Apple AirDrop off, Wi-Fi back");
            }
        } else if on.is_none() && Instant::now() >= retry_at {
            match Radio::up() {
                Ok(radio) => {
                    let (tx, rx) = std::sync::mpsc::channel();
                    match Receiver::start(&drop.dir, &alias(), tx) {
                        Ok(rcv) => {
                            eprintln!("lumen-drop: Apple AirDrop on (Wi-Fi paused)");
                            drop.notifier.notify("AirDrop is on for everyone", "iPhones and Macs nearby can send to you. Wi-Fi is paused until AirDrop turns off.", &[], 6000);
                            on = Some((rcv, radio, rx));
                        }
                        Err(e) => {
                            eprintln!("lumen-drop: owly receive: {e}");
                            retry_at = Instant::now() + Duration::from_secs(60);
                        }
                    }
                }
                Err(e) => {
                    eprintln!("lumen-drop: Apple AirDrop: {e}");
                    if !said_failed {
                        drop.notifier.notify("iPhones can't see this computer", &format!("The Wi-Fi card couldn't switch to AirDrop: {e}"), &[], 0);
                        said_failed = true;
                    }
                    retry_at = Instant::now() + Duration::from_secs(60);
                }
            }
        }
        let mut lost = false;
        if let Some((rcv, radio, rx)) = on.as_mut() {
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    Event::Request { from, files, urls, .. } => {
                        let (summary, body) = if files.is_empty() {
                            (from.clone(), format!("would like to share {}", if urls.len() == 1 { format!("a link: {}", urls[0]) } else { format!("{} links", urls.len()) }))
                        } else {
                            let list: Vec<(String, String)> = files.iter().map(|f| (f.name.clone(), if f.kind.contains("image") || f.kind.contains("png") || f.kind.contains("jpeg") || f.kind.contains("heic") { "image/".into() } else if f.kind.contains("movie") || f.kind.contains("video") { "video/".into() } else { String::new() })).collect();
                            let total: u64 = files.iter().map(|f| f.size).sum();
                            (from.clone(), format!("would like to share {} ({})", describe(&list), human(total)))
                        };
                        let auto = std::env::var_os("LUMEN_APPLE_AUTO_ACCEPT").is_some();
                        // owly declines by itself after 15 s.
                        let id = if auto { 0 } else { drop.notifier.notify(&summary, &body, &["accept", "Accept", "decline", "Decline"], 14_000) };
                        let yes = auto || wait_answer(&drop.answers, id, Duration::from_secs(14)).as_deref() == Some("accept");
                        rcv.answer(yes);
                        if yes {
                            *drop.apple_from.lock().unwrap() = from;
                        }
                    }
                    Event::Received(paths) => {
                        let from = drop.apple_from.lock().unwrap().clone();
                        drop.received(if from.is_empty() { "an Apple device" } else { &from }, paths);
                    }
                    Event::Url(url) => {
                        let id = drop.notifier.notify("Link from AirDrop", &url, &["open", "Open", "copy", "Copy"], 0);
                        let answers = drop.answers.clone();
                        std::thread::spawn(move || match wait_answer(&answers, id, Duration::from_secs(3600)).as_deref() {
                            Some("open") if url.starts_with("http://") || url.starts_with("https://") => {
                                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
                            }
                            Some("copy") => {
                                let _ = std::process::Command::new("wl-copy").arg(&url).status();
                            }
                            _ => {}
                        });
                    }
                    Event::Failed(why) => {
                        drop.notifier.notify("AirDrop transfer failed", &why, &[], 0);
                    }
                    Event::Withdrawn => {}
                }
            }
            lost = !radio.alive() || !rcv.alive();
        }
        if lost {
            eprintln!("lumen-drop: Apple AirDrop stopped by itself; trying again in 30 s");
            on = None;
            retry_at = Instant::now() + Duration::from_secs(30);
        }
        std::thread::sleep(Duration::from_millis(if on.is_some() { 200 } else { 1000 }));
    }
}
