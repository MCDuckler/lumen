//! LocalSend protocol v2 pieces shared by `lumen-drop` (receiving, discovery) and `lumen-share`
//! (sending): this computer's identity, the peers seen on the network, and sending files.

use std::io::{Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

pub const PORT: u16 = 53317;
pub const GROUP: Ipv4Addr = Ipv4Addr::new(224, 0, 0, 167);
pub const API: &str = "/api/localsend/v2";
/// Peers not heard from for this long are gone.
const PEER_TTL: u64 = 300;

pub fn home() -> PathBuf {
    PathBuf::from(std::env::var_os("HOME").unwrap_or_default())
}

pub fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".config")).join("lumen")
}

pub fn setting(key: &str) -> Option<String> {
    let s = std::fs::read_to_string(config_dir().join("settings.conf")).ok()?;
    s.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().to_string())
    })
}

/// Sets one key in settings.conf, keeping every other line as it is.
pub fn set_setting(key: &str, value: &str) {
    let p = config_dir().join("settings.conf");
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let mut lines: Vec<String> = text.lines().filter(|l| l.split_once('=').map(|(k, _)| k.trim()) != Some(key)).map(String::from).collect();
    lines.push(format!("{key} = {value}"));
    let _ = std::fs::create_dir_all(config_dir());
    let tmp = p.with_extension("conf.tmp");
    if std::fs::write(&tmp, lines.join("\n") + "\n").is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

/// Who can send to us: settings `airdrop = off | on | until:<unix secs>` (macOS's
/// "Everyone for 10 Minutes").
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Visibility {
    Off,
    Everyone,
    /// Everyone, for this many more seconds.
    For(u64),
}

pub fn visibility() -> Visibility {
    match setting("airdrop").as_deref() {
        Some("off") => Visibility::Off,
        Some(v) if v.starts_with("until:") => {
            let end: u64 = v[6..].parse().unwrap_or(0);
            let now = now();
            if end > now { Visibility::For(end - now) } else { Visibility::Off }
        }
        _ => Visibility::Everyone,
    }
}

pub fn set_visibility(v: Visibility) {
    let val = match v {
        Visibility::Off => "off".to_string(),
        Visibility::Everyone => "on".to_string(),
        Visibility::For(secs) => format!("until:{}", now() + secs),
    };
    set_setting("airdrop", &val);
}

/// AirDrop receiving is on (the default).
pub fn enabled() -> bool {
    visibility() != Visibility::Off
}

fn random_hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        let _ = f.read_exact(&mut b);
    }
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn random_token() -> String {
    random_hex(12)
}

/// A stable id for this computer (LocalSend's fingerprint; random, kept).
pub fn fingerprint() -> String {
    let p = config_dir().join("drop-id");
    if let Ok(s) = std::fs::read_to_string(&p) {
        if s.trim().len() >= 16 {
            return s.trim().to_string();
        }
    }
    let id = random_hex(16);
    let _ = std::fs::create_dir_all(config_dir());
    let _ = std::fs::write(&p, &id);
    id
}

/// Our certificate's SHA-256 becomes the fingerprint (LocalSend over HTTPS), and turns
/// `protocol` to https in what we announce.
pub fn set_fingerprint(fp: &str) {
    let _ = std::fs::create_dir_all(config_dir());
    if fingerprint() != fp {
        let _ = std::fs::write(config_dir().join("drop-id"), fp);
    }
}

/// Whether we serve HTTPS (the receiver made its certificate).
pub fn https() -> bool {
    config_dir().join("drop-cert.pem").exists()
}

pub fn alias() -> String {
    setting("airdrop_name").filter(|s| !s.is_empty()).unwrap_or_else(|| {
        let host = std::fs::read_to_string("/etc/hostname").unwrap_or_default().trim().to_string();
        if host.is_empty() { "Lumen".into() } else { host }
    })
}

pub fn info(announce: bool) -> Value {
    json!({
        "alias": alias(),
        "version": "2.1",
        "deviceModel": "Lumen",
        "deviceType": "desktop",
        "fingerprint": fingerprint(),
        "port": PORT,
        "protocol": if https() { "https" } else { "http" },
        "download": false,
        "announce": announce,
        "announcement": announce,
    })
}

/// Sends our announcement to the group; peers answer (to lumen-drop) with their own info.
pub fn announce_from(sock: &UdpSocket, announce: bool) {
    let _ = sock.send_to(info(announce).to_string().as_bytes(), SocketAddr::new(IpAddr::V4(GROUP), PORT));
}

/// Asks the network who's there, from any socket (used by the share sheet).
pub fn ask_around() {
    if let Ok(s) = UdpSocket::bind(("0.0.0.0", 0)) {
        let _ = s.set_multicast_ttl_v4(1);
        announce_from(&s, true);
    }
}

/// Whether lumen-drop (or LocalSend itself) answers on this computer.
pub fn receiver_running() -> bool {
    std::net::TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], PORT)), Duration::from_millis(300)).is_ok()
}

// ---------- peers ----------

#[derive(Debug, Clone, PartialEq)]
pub struct Peer {
    pub fingerprint: String,
    pub alias: String,
    pub device_type: String,
    pub device_model: String,
    pub ip: IpAddr,
    pub port: u16,
    pub https: bool,
    pub seen: u64,
}

impl Peer {
    pub fn from_info(v: &Value, ip: IpAddr) -> Option<Peer> {
        Some(Peer {
            fingerprint: v["fingerprint"].as_str()?.to_string(),
            alias: v["alias"].as_str().unwrap_or("Unknown").to_string(),
            device_type: v["deviceType"].as_str().unwrap_or("desktop").to_string(),
            device_model: v["deviceModel"].as_str().unwrap_or("").to_string(),
            ip,
            port: v["port"].as_u64().and_then(|p| u16::try_from(p).ok()).unwrap_or(PORT),
            https: v["protocol"].as_str() != Some("http"),
            seen: now(),
        })
    }

    pub fn url(&self, path: &str) -> String {
        let host = match self.ip {
            IpAddr::V6(a) => format!("[{a}]"),
            IpAddr::V4(a) => a.to_string(),
        };
        format!("{}://{host}:{}{API}/{path}", if self.https { "https" } else { "http" }, self.port)
    }

    /// A phone, a computer…: what the avatar shows.
    pub fn is_phone(&self) -> bool {
        matches!(self.device_type.as_str(), "mobile" | "tablet")
    }
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn peers_file() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join("lumen-drop-peers.json")
}

/// Peers seen lately, newest first.
pub fn peers() -> Vec<Peer> {
    let Ok(text) = std::fs::read_to_string(peers_file()) else { return Vec::new() };
    let Ok(Value::Array(list)) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    let t = now();
    let mut out: Vec<Peer> = list
        .iter()
        .filter_map(|v| {
            let mut p = Peer::from_info(v, v["ip"].as_str()?.parse().ok()?)?;
            p.https = v["https"].as_bool().unwrap_or(true);
            p.seen = v["seen"].as_u64().unwrap_or(0);
            (t.saturating_sub(p.seen) < PEER_TTL).then_some(p)
        })
        .collect();
    out.sort_by(|a, b| b.seen.cmp(&a.seen));
    out
}

/// Records a peer (lumen-drop: from announcements and /register).
pub fn remember(peer: Peer) {
    let mut peer = peer;
    let mut list = peers();
    // A peer that spoke HTTPS before is not taken back to plain HTTP by an announcement.
    if list.iter().any(|p| p.fingerprint == peer.fingerprint && p.https) {
        peer.https = true;
    }
    list.retain(|p| p.fingerprint != peer.fingerprint);
    list.push(peer);
    let v: Vec<Value> = list
        .iter()
        .map(|p| {
            json!({"fingerprint": p.fingerprint, "alias": p.alias, "deviceType": p.device_type, "deviceModel": p.device_model,
                   "ip": p.ip.to_string(), "port": p.port, "https": p.https, "seen": p.seen})
        })
        .collect();
    let path = peers_file();
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, Value::Array(v).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

// ---------- sending ----------

pub fn mime_for(path: &Path) -> &'static str {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "heic" => "image/heic",
        "arw" => "image/x-sony-arw",
        "dng" => "image/x-adobe-dng",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "txt" | "md" => "text/plain",
        _ => "application/octet-stream",
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum SendState {
    /// Asked; the other side decides.
    Waiting,
    Sending,
    Sent,
    Declined,
    Busy,
    Failed(String),
}

/// One transfer to one peer; the share sheet watches `state` and `sent` (bytes).
pub struct Transfer {
    pub state: Mutex<SendState>,
    pub sent: AtomicU64,
    pub total: u64,
}

/// curl does the HTTP(S): LocalSend peers use self-signed certificates (`-k`), and this keeps
/// a TLS stack out of the shell. Returns (status, body).
fn curl(url: &str, body: Option<&[u8]>, upload: Option<(&Path, Arc<Transfer>)>, max_secs: u64) -> Result<(u16, String), String> {
    let mut cmd = Command::new("curl");
    cmd.args(["-sS", "-k", "-X", "POST", "--max-time", &max_secs.to_string(), "-w", "\n%{http_code}", "--data-binary", "@-"]);
    cmd.args(["-H", if upload.is_some() { "Content-Type: application/octet-stream" } else { "Content-Type: application/json" }]);
    if let Some((path, _)) = &upload {
        let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
        cmd.args(["-H", &format!("Content-Length: {len}")]);
    }
    cmd.arg(url).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("curl: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("curl stdin")?;
    let writer = {
        let body = body.map(|b| b.to_vec());
        let upload = upload.map(|(p, t)| (p.to_path_buf(), t));
        std::thread::spawn(move || -> std::io::Result<()> {
            if let Some(b) = body {
                stdin.write_all(&b)?;
            }
            if let Some((p, t)) = upload {
                let mut f = std::fs::File::open(p)?;
                let mut buf = vec![0u8; 256 * 1024];
                loop {
                    let n = f.read(&mut buf)?;
                    if n == 0 {
                        break;
                    }
                    stdin.write_all(&buf[..n])?;
                    t.sent.fetch_add(n as u64, Ordering::Relaxed);
                }
            }
            Ok(())
        })
    };
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = writer.join();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let (body, code) = text.rsplit_once('\n').unwrap_or(("", text.as_str()));
    let code: u16 = code.trim().parse().unwrap_or(0);
    if code == 0 {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok((code, body.to_string()))
}

/// Sends `files` to `peer`, updating `t` as it goes (run on its own thread).
pub fn send(peer: &Peer, files: &[PathBuf], t: &Arc<Transfer>) {
    let set = |s: SendState| *t.state.lock().unwrap() = s;
    let mut meta = serde_json::Map::new();
    let mut ids = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let id = format!("f{i}");
        let size = std::fs::metadata(f).map(|m| m.len()).unwrap_or(0);
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| id.clone());
        meta.insert(id.clone(), json!({"id": id, "fileName": name, "size": size, "fileType": mime_for(f), "sha256": null, "preview": null}));
        ids.push((id, f.clone()));
    }
    let mut me = info(false);
    me.as_object_mut().map(|o| {
        o.remove("announce");
        o.remove("announcement");
    });
    let req = json!({"info": me, "files": meta}).to_string();
    set(SendState::Waiting);
    // The other side has a minute or so to answer.
    let (code, body) = match curl(&peer.url("prepare-upload"), Some(req.as_bytes()), None, 90) {
        Ok(r) => r,
        Err(e) => return set(SendState::Failed(e)),
    };
    match code {
        200 => {}
        204 => return set(SendState::Sent),
        403 => return set(SendState::Declined),
        409 => return set(SendState::Busy),
        c => return set(SendState::Failed(format!("HTTP {c}"))),
    }
    let Ok(v) = serde_json::from_str::<Value>(&body) else { return set(SendState::Failed("bad answer".into())) };
    let sid = v["sessionId"].as_str().unwrap_or("").to_string();
    set(SendState::Sending);
    for (id, path) in ids {
        let Some(token) = v["files"][&id].as_str() else { continue }; // already there
        let url = format!("{}?sessionId={sid}&fileId={id}&token={token}", peer.url("upload"));
        match curl(&url, None, Some((&path, t.clone())), 24 * 3600) {
            Ok((200, _)) => {}
            Ok((c, _)) => return set(SendState::Failed(format!("HTTP {c}"))),
            Err(e) => return set(SendState::Failed(e)),
        }
    }
    set(SendState::Sent);
}
