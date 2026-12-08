//! Window glass for apps that never ask for it (Firefox, Electron, terminals without blur):
//! `$XDG_CONFIG_HOME/lumen/glass-apps.conf`, one app id (or X11 class) per line, `#` comments.
//! A listed app gets Lumen's window glass behind its whole frame; wherever it draws translucent
//! pixels (a see-through tab strip, a terminal background) the glass shows. Apps that ask for
//! glass themselves (GTK, KDE blur, lumen_glass_v1) keep what they asked for.
//! Matching ignores case; `name*` matches by prefix. The file is read again when it changes.

use std::{path::PathBuf, sync::Mutex, time::{Instant, SystemTime}};

struct Cache {
    checked: Option<Instant>,
    mtime: Option<SystemTime>,
    patterns: Vec<String>,
}

static CACHE: Mutex<Cache> = Mutex::new(Cache { checked: None, mtime: None, patterns: Vec::new() });

fn path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("lumen/glass-apps.conf")
}

fn parse(text: &str) -> Vec<String> {
    text.lines()
        .map(|l| l.split('#').next().unwrap_or("").trim().to_ascii_lowercase())
        .filter(|l| !l.is_empty())
        .collect()
}

fn matches(patterns: &[String], app: &str) -> bool {
    let app = app.to_ascii_lowercase();
    patterns.iter().any(|p| match p.strip_suffix('*') {
        Some(prefix) => app.starts_with(prefix),
        None => app == *p,
    })
}

/// Whether `app` (app id or X11 class) is listed for window glass.
pub fn wants(app: &str) -> bool {
    let mut c = CACHE.lock().unwrap();
    if c.checked.is_none_or(|t| t.elapsed().as_secs() >= 1) {
        c.checked = Some(Instant::now());
        let p = path();
        let mtime = std::fs::metadata(&p).and_then(|m| m.modified()).ok();
        if mtime != c.mtime {
            c.mtime = mtime;
            c.patterns = std::fs::read_to_string(&p).map(|t| parse(&t)).unwrap_or_default();
        }
    }
    matches(&c.patterns, app)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_matches() {
        let p = parse("# browsers\nfirefox\n  org.mozilla.*  # flatpak ids\n\nAlacritty\n");
        assert_eq!(p, vec!["firefox", "org.mozilla.*", "alacritty"]);
        assert!(matches(&p, "firefox"));
        assert!(matches(&p, "Firefox"));
        assert!(matches(&p, "org.mozilla.firefox"));
        assert!(!matches(&p, "firefox-esr"));
        assert!(matches(&p, "alacritty"));
    }
}
