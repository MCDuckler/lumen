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
    let art = Some(string(get("mpris:artUrl"))).filter(|a| a.starts_with("file://")).map(|a| a.trim_start_matches("file://").to_string());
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
