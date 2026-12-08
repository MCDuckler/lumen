//! The system's music players (MPRIS): what plays now, and its transport. Used by Control
//! Center's Now Playing and by the compositor's media keys. Blocking D-Bus calls: call from a
//! worker thread, not a frame.
use std::collections::HashMap;

use zbus::blocking::Connection;
use zbus::zvariant::OwnedValue;

const PATH: &str = "/org/mpris/MediaPlayer2";
const PLAYER: &str = "org.mpris.MediaPlayer2.Player";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct NowPlaying {
    /// The player's bus name.
    pub bus: String,
    pub identity: String,
    /// Its .desktop id (no suffix), to find its app (the dock's badge).
    pub desktop_entry: String,
    pub title: String,
    pub artist: String,
    /// A local file for the cover, when the player gives one.
    pub art: Option<String>,
    pub playing: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub can_pause: bool,
}

fn prop(conn: &Connection, bus: &str, iface: &str, name: &str) -> Option<OwnedValue> {
    let reply = conn.call_method(Some(bus), PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(iface, name)).ok()?;
    let v: zbus::zvariant::OwnedValue = reply.body().deserialize().ok()?;
    // Get returns a variant: unwrap it
    match &*v {
        zbus::zvariant::Value::Value(inner) => OwnedValue::try_from(&**inner).ok(),
        _ => Some(v),
    }
}

fn string(v: Option<OwnedValue>) -> String {
    v.and_then(|v| String::try_from(v).ok()).unwrap_or_default()
}

fn boolean(v: Option<OwnedValue>) -> bool {
    v.and_then(|v| bool::try_from(v).ok()).unwrap_or(false)
}

/// Every player on the session bus.
pub fn players(conn: &Connection) -> Vec<String> {
    let Ok(reply) = conn.call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "ListNames", &()) else {
        return Vec::new();
    };
    let names: Vec<String> = reply.body().deserialize().unwrap_or_default();
    names.into_iter().filter(|n| n.starts_with("org.mpris.MediaPlayer2.")).collect()
}

fn read(conn: &Connection, bus: &str) -> Option<NowPlaying> {
    let status = string(prop(conn, bus, PLAYER, "PlaybackStatus"));
    let meta: HashMap<String, OwnedValue> = prop(conn, bus, PLAYER, "Metadata").and_then(|v| HashMap::try_from(v).ok()).unwrap_or_default();
    let get = |k: &str| meta.get(k).and_then(|v| v.try_clone().ok());
    let title = string(get("xesam:title"));
    let artist = get("xesam:artist")
        .and_then(|v| Vec::<String>::try_from(v).ok())
        .map(|a| a.join(", "))
        .unwrap_or_else(|| string(get("xesam:artist")));
    let art = local_art(&string(get("mpris:artUrl")));
    if title.is_empty() && status != "Playing" {
        return None;
    }
    Some(NowPlaying {
        bus: bus.to_string(),
        identity: string(prop(conn, bus, "org.mpris.MediaPlayer2", "Identity")),
        desktop_entry: string(prop(conn, bus, "org.mpris.MediaPlayer2", "DesktopEntry")),
        title,
        artist,
        art,
        playing: status == "Playing",
        can_next: boolean(prop(conn, bus, PLAYER, "CanGoNext")),
        can_prev: boolean(prop(conn, bus, PLAYER, "CanGoPrevious")),
        can_pause: boolean(prop(conn, bus, PLAYER, "CanPause")),
    })
}

/// The player to show: one that plays, else the first paused one with a track.
pub fn current(conn: &Connection) -> Option<NowPlaying> {
    let all: Vec<NowPlaying> = players(conn).iter().filter_map(|b| read(conn, b)).collect();
    all.iter().find(|p| p.playing).cloned().or_else(|| all.into_iter().next())
}

/// Every player that has a track or plays.
pub fn all(conn: &Connection) -> Vec<NowPlaying> {
    players(conn).iter().filter_map(|b| read(conn, b)).collect()
}

/// Whether player `p` belongs to the app with desktop id `app_id` / name `name`.
pub fn is_app(p: &NowPlaying, app_id: &str, name: &str) -> bool {
    let id = app_id.trim_end_matches(".desktop").to_lowercase();
    let de = p.desktop_entry.trim_end_matches(".desktop").to_lowercase();
    (!de.is_empty() && (de == id || id.ends_with(&format!(".{de}")) || de.ends_with(&format!(".{id}"))))
        || (!p.identity.is_empty() && p.identity.eq_ignore_ascii_case(name))
}

/// A transport command (Play, Pause, PlayPause, Next, Previous, Stop, Raise) to `bus`.
pub fn command(conn: &Connection, bus: &str, method: &str) {
    let iface = if method == "Raise" { "org.mpris.MediaPlayer2" } else { PLAYER };
    let _ = conn.call_method(Some(bus), PATH, Some(iface), method, &());
}

/// A media key: the command to the player that is showing (None: no player).
pub fn key(method: &str) -> Option<NowPlaying> {
    let conn = Connection::session().ok()?;
    let p = current(&conn)?;
    // Pause where a player refuses pausing (the Desk in the booth) is left alone.
    if method == "PlayPause" && p.playing && !p.can_pause {
        return Some(p);
    }
    command(&conn, &p.bus, method);
    Some(p)
}

/// A cover as a local path: `file://` as is; `http(s)://` (Spotify's, browsers') from a
/// cache under ~/.cache/lumen/art, fetched in the background the first time it is asked for
/// (None until it is there: the next poll has it).
fn local_art(url: &str) -> Option<String> {
    if let Some(p) = url.strip_prefix("file://") {
        return Some(p.to_string());
    }
    if !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    let dir = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))?
        .join("lumen/art");
    let base = dir.join(format!("{:016x}", h.finish()));
    // named by what it is (the loaders go by extension)
    for ext in ["jpg", "png", "webp", "gif"] {
        let p = base.with_extension(ext);
        if std::fs::metadata(&p).is_ok_and(|m| m.len() > 0) {
            return p.to_str().map(str::to_string);
        }
    }
    static ASKED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    let mut asked = ASKED.lock().unwrap_or_else(|e| e.into_inner());
    if asked.iter().any(|a| a == url) {
        return None;
    }
    if asked.len() > 64 {
        asked.clear();
    }
    asked.push(url.to_string());
    let url = url.to_string();
    let _ = std::thread::Builder::new().name("mpris-art".into()).spawn(move || {
        let _ = std::fs::create_dir_all(&dir);
        let tmp = base.with_extension("part");
        let ok = std::process::Command::new("curl")
            .args(["-sfL", "--max-time", "15", "--max-filesize", "8000000", "--proto", "=https,http", "-o"])
            .arg(&tmp)
            .arg(&url)
            .status()
            .is_ok_and(|s| s.success());
        let head = std::fs::read(&tmp).ok().map(|b| b[..b.len().min(12)].to_vec()).unwrap_or_default();
        let ext = match head.as_slice() {
            [0xff, 0xd8, ..] => Some("jpg"),
            [0x89, b'P', b'N', b'G', ..] => Some("png"),
            [b'R', b'I', b'F', b'F', _, _, _, _, b'W', b'E', b'B', b'P', ..] => Some("webp"),
            [b'G', b'I', b'F', ..] => Some("gif"),
            _ => None,
        };
        if let (true, Some(ext)) = (ok, ext) {
            let _ = std::fs::rename(&tmp, base.with_extension(ext));
        } else {
            let _ = std::fs::remove_file(&tmp);
        }
        // a small cache: the oldest covers go past 200
        if let Ok(rd) = std::fs::read_dir(&dir) {
            let mut files: Vec<_> = rd.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path()))).collect();
            if files.len() > 200 {
                files.sort();
                for (_, p) in &files[..files.len() - 200] {
                    let _ = std::fs::remove_file(p);
                }
            }
        }
    });
    None
}
