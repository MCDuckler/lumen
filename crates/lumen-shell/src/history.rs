//! Notification history for the Notification Center: notifyd appends every notification, the
//! calendar panel lists them. One file per session in $XDG_RUNTIME_DIR (gone at logout), one
//! line per notification: unix time, app, summary, body, tab-separated.

use std::{io::Write, path::PathBuf};

const KEEP: usize = 50;

#[derive(Debug, Clone)]
pub struct Entry {
    pub when: u64,
    pub app: String,
    pub summary: String,
    pub body: String,
}

fn path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default().replace('/', "_");
    dir.join(format!("lumen-notifications-{display}"))
}

fn clean(s: &str) -> String {
    s.replace(['\t', '\n', '\r'], " ").trim().to_string()
}

pub fn append(app: &str, summary: &str, body: &str) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let mut all = load();
    all.insert(0, Entry { when: now, app: clean(app), summary: clean(summary), body: clean(body) });
    all.truncate(KEEP);
    save(&all);
}

/// Newest first.
pub fn load() -> Vec<Entry> {
    std::fs::read_to_string(path())
        .unwrap_or_default()
        .lines()
        .filter_map(|l| {
            let mut p = l.splitn(4, '\t');
            Some(Entry { when: p.next()?.parse().ok()?, app: p.next()?.into(), summary: p.next()?.into(), body: p.next().unwrap_or("").into() })
        })
        .collect()
}

fn save(all: &[Entry]) {
    let p = path();
    let tmp = p.with_extension("tmp");
    if let Ok(mut f) = std::fs::File::create(&tmp) {
        for e in all {
            let _ = writeln!(f, "{}\t{}\t{}\t{}", e.when, e.app, e.summary, e.body);
        }
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn clear() {
    let _ = std::fs::remove_file(path());
}

/// "now", "5m", "2h", "3d".
pub fn ago(when: u64) -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let s = now.saturating_sub(when);
    match s {
        0..60 => "now".into(),
        60..3600 => format!("{}m", s / 60),
        3600..86400 => format!("{}h", s / 3600),
        _ => format!("{}d", s / 86400),
    }
}
