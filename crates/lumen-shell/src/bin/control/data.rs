//! What the detail panels list, read from the system on a thread: Wi-Fi networks
//! (NetworkManager), Bluetooth devices (BlueZ), audio devices (PipeWire), the battery (UPower),
//! airplane mode (rfkill), the keyboard light. LUMEN_CC_FAKE gives fixed data (tests).

use std::sync::{Arc, Mutex};

use super::sh;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Net {
    pub ssid: String,
    pub signal: u8,
    pub secure: bool,
    pub active: bool,
    /// A saved connection exists (connects without a password).
    pub known: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct BtDev {
    pub mac: String,
    pub name: String,
    pub icon: String,
    pub connected: bool,
    pub battery: Option<u8>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioDev {
    pub id: u32,
    pub name: String,
    pub default: bool,
    pub volume: f32,
    pub muted: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Battery {
    pub percent: u8,
    /// charging, discharging, fully-charged, …
    pub state: String,
    /// "3.2 hours", as UPower words it.
    pub time: String,
}

#[derive(Clone, Debug, Default)]
pub struct Lists {
    pub nets: Vec<Net>,
    pub wired: Option<String>,
    pub bt: Vec<BtDev>,
    pub sinks: Vec<AudioDev>,
    pub sources: Vec<AudioDev>,
    pub battery: Option<Battery>,
    pub airplane: bool,
    /// (current, max, device) of the keyboard light.
    pub kbd: Option<(u32, u32, String)>,
    /// Apps with a tray icon or a media player (whether they have a window is decided where
    /// the windows are known).
    pub background: Vec<BgApp>,
    /// Bumped on every read, to redraw.
    pub version: u64,
}

/// An app that may run without a window: its name and D-Bus name.
#[derive(Clone, Debug, PartialEq)]
pub struct BgApp {
    pub name: String,
    pub bus: String,
    /// An MPRIS player (quits through MPRIS); else a tray item (quits by SIGTERM).
    pub mpris: bool,
}

fn read_background() -> Vec<BgApp> {
    let Ok(conn) = zbus::blocking::Connection::session() else { return Vec::new() };
    let prop = |bus: &str, path: &str, iface: &str, name: &str| -> Option<zbus::zvariant::OwnedValue> {
        let p = zbus::blocking::fdo::PropertiesProxy::builder(&conn).destination(bus.to_string()).ok()?.path(path.to_string()).ok()?.build().ok()?;
        p.get(zbus::names::InterfaceName::try_from(iface.to_string()).ok()?, name).ok()
    };
    let mut out = Vec::new();
    let items: Vec<String> = prop("org.kde.StatusNotifierWatcher", "/StatusNotifierWatcher", "org.kde.StatusNotifierWatcher", "RegisteredStatusNotifierItems")
        .and_then(|v| Vec::<String>::try_from(v).ok())
        .unwrap_or_default();
    for it in items {
        let (bus, path) = match it.find('/') {
            Some(i) => (it[..i].to_string(), it[i..].to_string()),
            None => (it.clone(), "/StatusNotifierItem".to_string()),
        };
        let get = |k: &str| prop(&bus, &path, "org.kde.StatusNotifierItem", k).and_then(|v| String::try_from(v).ok()).filter(|s| !s.is_empty());
        let name = get("Title").or_else(|| get("Id")).unwrap_or_else(|| bus.clone());
        out.push(BgApp { name, bus, mpris: false });
    }
    for bus in lumen_shell::mpris::players(&conn) {
        let name = prop(&bus, "/org/mpris/MediaPlayer2", "org.mpris.MediaPlayer2", "Identity").and_then(|v| String::try_from(v).ok()).unwrap_or_else(|| bus.trim_start_matches("org.mpris.MediaPlayer2.").to_string());
        if !out.iter().any(|o: &BgApp| o.name.eq_ignore_ascii_case(&name)) {
            out.push(BgApp { name, bus, mpris: true });
        }
    }
    out
}

/// Quits a background app: MPRIS Quit, else SIGTERM to the process owning its bus name.
pub fn quit_background(app: &BgApp) {
    if std::env::var_os("LUMEN_CC_DRY").is_some() {
        eprintln!("[dry] quit {} ({})", app.name, app.bus);
        return;
    }
    let Ok(conn) = zbus::blocking::Connection::session() else { return };
    if app.mpris {
        let _ = conn.call_method(Some(app.bus.as_str()), "/org/mpris/MediaPlayer2", Some("org.mpris.MediaPlayer2"), "Quit", &());
        return;
    }
    let pid = conn
        .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetConnectionUnixProcessID", &(app.bus.as_str(),))
        .ok()
        .and_then(|r| r.body().deserialize::<u32>().ok());
    // Never ourselves or something of the session's own.
    if let Some(pid) = pid.filter(|p| *p > 1 && *p != std::process::id()) {
        unsafe {
            libc::kill(pid as i32, libc::SIGTERM);
        }
    }
}

/// What a panel needs now; the reader skips the rest (scanning Wi-Fi costs).
#[derive(Clone, Copy, Default, PartialEq)]
pub struct Want {
    pub wifi: bool,
    pub bt: bool,
    pub audio: bool,
    pub background: bool,
}

pub struct Reader {
    pub lists: Arc<Mutex<Lists>>,
    pub want: Arc<Mutex<Want>>,
    /// Read again now (after a command).
    pub poke: std::sync::mpsc::Sender<()>,
}

fn fake() -> bool {
    std::env::var_os("LUMEN_CC_FAKE").is_some()
}

/// nmcli -t fields, with its `\:` escapes.
fn fields(line: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut esc = false;
    for ch in line.chars() {
        match (esc, ch) {
            (true, c) => {
                out.last_mut().unwrap().push(c);
                esc = false;
            }
            (false, '\\') => esc = true,
            (false, ':') => out.push(String::new()),
            (false, c) => out.last_mut().unwrap().push(c),
        }
    }
    out
}

pub fn read_nets() -> (Vec<Net>, Option<String>) {
    if fake() {
        let n = |s: &str, sig, sec, act, known| Net { ssid: s.into(), signal: sig, secure: sec, active: act, known };
        return (vec![n("WG59", 82, true, true, true), n("Vodafone-4FB7", 54, true, false, false), n("Café Libre", 40, false, false, false), n("WLAN-M7U7ZN", 30, true, false, true)], None);
    }
    let known: Vec<String> = sh("nmcli -t -f NAME,TYPE con show")
        .lines()
        .map(fields)
        .filter(|f| f.get(1).is_some_and(|t| t.contains("wireless")))
        .map(|f| f[0].clone())
        .collect();
    let mut nets: Vec<Net> = Vec::new();
    for f in sh("nmcli -t -f IN-USE,SSID,SIGNAL,SECURITY dev wifi list --rescan auto 2>/dev/null").lines().map(fields) {
        if f.len() < 4 || f[1].is_empty() {
            continue;
        }
        let net = Net {
            active: f[0] == "*",
            ssid: f[1].clone(),
            signal: f[2].parse().unwrap_or(0),
            secure: !f[3].is_empty() && f[3] != "--",
            known: known.contains(&f[1]),
        };
        match nets.iter_mut().find(|n| n.ssid == net.ssid) {
            Some(n) => {
                n.active |= net.active;
                n.signal = n.signal.max(net.signal);
            }
            None => nets.push(net),
        }
    }
    nets.sort_by(|a, b| b.active.cmp(&a.active).then(b.known.cmp(&a.known)).then(b.signal.cmp(&a.signal)));
    let wired = sh("nmcli -t -f TYPE,STATE,CONNECTION dev")
        .lines()
        .map(fields)
        .find(|f| f.len() >= 3 && f[0] == "ethernet" && f[1] == "connected")
        .map(|f| f[2].clone());
    (nets, wired)
}

pub fn read_bt() -> Vec<BtDev> {
    if fake() {
        let d = |n: &str, icon: &str, c, b| BtDev { mac: format!("00:00:00:00:00:{:02}", n.len()), name: n.into(), icon: icon.into(), connected: c, battery: b };
        return vec![d("AirPods Pro", "audio-headphones", true, Some(85)), d("Logi M650", "input-mouse", true, Some(60)), d("JBL Go 3", "audio-card", false, None), d("Pro Controller", "input-gaming", false, None)];
    }
    let mut v: Vec<BtDev> = sh("bluetoothctl devices Paired 2>/dev/null")
        .lines()
        .filter_map(|l| {
            let rest = l.strip_prefix("Device ")?;
            let (mac, name) = rest.split_once(' ')?;
            Some((mac.to_string(), name.to_string()))
        })
        .map(|(mac, name)| {
            let info = sh(&format!("bluetoothctl info {mac} 2>/dev/null"));
            let field = |k: &str| info.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string()));
            let battery = field("Battery Percentage:").and_then(|v| v.split('(').nth(1).and_then(|x| x.trim_end_matches(')').parse().ok()));
            BtDev { connected: field("Connected:").as_deref() == Some("yes"), icon: field("Icon:").unwrap_or_default(), battery, mac, name }
        })
        .collect();
    v.sort_by(|a, b| b.connected.cmp(&a.connected).then(a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    v
}

/// The Sinks and Sources of `wpctl status`'s Audio section.
pub fn read_audio() -> (Vec<AudioDev>, Vec<AudioDev>) {
    if fake() {
        let a = |id, n: &str, d, v| AudioDev { id, name: n.into(), default: d, volume: v, muted: false };
        return (vec![a(61, "MacBook-style Speakers", true, 0.5), a(90, "AirPods Pro", false, 0.7)], vec![a(62, "Built-in Microphone", true, 0.8)]);
    }
    let text = sh("wpctl status 2>/dev/null");
    let mut sinks = Vec::new();
    let mut sources = Vec::new();
    let mut section = "";
    let mut in_audio = false;
    for line in text.lines() {
        if line.starts_with("Audio") {
            in_audio = true;
            continue;
        }
        if line.starts_with("Video") || line.starts_with("Settings") {
            in_audio = false;
        }
        if !in_audio {
            continue;
        }
        let t = line.trim_start_matches([' ', '│', '├', '└', '─']).trim_end();
        if t.ends_with(':') {
            section = if t.starts_with("Sinks") {
                "sinks"
            } else if t.starts_with("Sources") {
                "sources"
            } else {
                ""
            };
            continue;
        }
        if section.is_empty() || t.is_empty() {
            continue;
        }
        let default = t.starts_with('*');
        let t = t.trim_start_matches('*').trim();
        let Some((id, rest)) = t.split_once(". ") else { continue };
        let Ok(id) = id.trim().parse::<u32>() else { continue };
        let (name, vol) = match rest.rsplit_once("[vol:") {
            Some((n, v)) => (n.trim().to_string(), v.trim_end_matches(']').trim().to_string()),
            None => (rest.trim().to_string(), String::new()),
        };
        let dev = AudioDev { id, name, default, volume: vol.split_whitespace().next().and_then(|v| v.parse().ok()).unwrap_or(0.0), muted: vol.contains("MUTED") };
        if section == "sinks" {
            sinks.push(dev);
        } else {
            sources.push(dev);
        }
    }
    (sinks, sources)
}

pub fn read_battery() -> Option<Battery> {
    if fake() {
        return Some(Battery { percent: 74, state: "discharging".into(), time: "4.1 hours".into() });
    }
    let path = sh("upower -e 2>/dev/null | grep -m1 -i BAT");
    if path.is_empty() {
        return None;
    }
    let info = sh(&format!("upower -i {path}"));
    let field = |k: &str| info.lines().find_map(|l| l.trim().strip_prefix(k).map(|v| v.trim().to_string()));
    Some(Battery {
        percent: field("percentage:").and_then(|p| p.trim_end_matches('%').split(['.', ',']).next()?.parse().ok()).unwrap_or(0),
        state: field("state:").unwrap_or_default(),
        time: field("time to empty:").or_else(|| field("time to full:")).unwrap_or_default(),
    })
}

/// Airplane mode: every radio soft-blocked.
pub fn read_airplane() -> bool {
    let out = sh("rfkill -n -o SOFT 2>/dev/null");
    !out.is_empty() && out.lines().all(|l| l.trim() == "blocked")
}

pub fn read_kbd() -> Option<(u32, u32, String)> {
    let dir = std::fs::read_dir("/sys/class/leds").ok()?.flatten().find(|e| e.file_name().to_string_lossy().contains("kbd_backlight"))?;
    let p = dir.path();
    let cur = std::fs::read_to_string(p.join("brightness")).ok()?.trim().parse().ok()?;
    let max = std::fs::read_to_string(p.join("max_brightness")).ok()?.trim().parse().ok()?;
    Some((cur, max, dir.file_name().to_string_lossy().into_owned()))
}

/// Starts the reader: cheap things every 2 s, the lists a panel wants every 2 s (Wi-Fi every
/// 8 s, a scan), and at once after a poke.
pub fn start() -> Reader {
    let lists = Arc::new(Mutex::new(Lists::default()));
    let want = Arc::new(Mutex::new(Want::default()));
    let (poke, rx) = std::sync::mpsc::channel::<()>();
    let (l, w) = (lists.clone(), want.clone());
    std::thread::spawn(move || {
        let mut last_wifi: Option<std::time::Instant> = None;
        loop {
            let want = *w.lock().unwrap();
            let mut next = l.lock().unwrap().clone();
            next.battery = read_battery();
            next.airplane = read_airplane();
            next.kbd = read_kbd();
            if want.wifi && last_wifi.is_none_or(|t| t.elapsed().as_secs() >= 8) {
                let (nets, wired) = read_nets();
                next.nets = nets;
                next.wired = wired;
                last_wifi = Some(std::time::Instant::now());
            }
            if want.bt {
                next.bt = read_bt();
            }
            if want.background {
                next.background = read_background();
            }
            if want.audio {
                let (s, i) = read_audio();
                next.sinks = s;
                next.sources = i;
            }
            next.version += 1;
            *l.lock().unwrap() = next;
            match rx.recv_timeout(std::time::Duration::from_secs(2)) {
                Ok(()) => {
                    // A command just ran: Wi-Fi state too.
                    last_wifi = None;
                    std::thread::sleep(std::time::Duration::from_millis(400));
                    while rx.try_recv().is_ok() {}
                }
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                Err(_) => return,
            }
        }
    });
    Reader { lists, want, poke }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nmcli_escapes() {
        assert_eq!(fields(r"*:My\:Net:54:WPA2"), vec!["*", "My:Net", "54", "WPA2"]);
    }
}
