//! lumen-portal: xdg-desktop-portal's Settings backend for Lumen sessions
//! (org.freedesktop.impl.portal.desktop.lumen). Apps read their look through the portal; listed
//! before the GTK backend in lumen-portals.conf, these values win there, and GNOME sessions
//! (another XDG_CURRENT_DESKTOP) never see them:
//! - window buttons on the left, as macOS's traffic lights (GTK and libadwaita header bars);
//! - Lumen's blue accent (libadwaita 1.6+, Qt via the portal).
//! Everything else (dark mode, fonts) comes from the GTK backend.

use std::collections::HashMap;

use zbus::zvariant::{OwnedValue, Value};

const NAME: &str = "org.freedesktop.impl.portal.desktop.lumen";
const PATH: &str = "/org/freedesktop/portal/desktop";

/// Lumen's accent (the menus' and switches' blue), as the portal's RGB in 0..1.
const ACCENT: (f64, f64, f64) = (0.04, 0.52, 1.0);

fn values() -> Vec<(&'static str, &'static str, OwnedValue)> {
    let s = |v: &str| OwnedValue::try_from(Value::from(v.to_string())).unwrap();
    vec![
        ("org.gnome.desktop.wm.preferences", "button-layout", s("close,minimize,maximize:")),
        ("org.freedesktop.appearance", "accent-color", OwnedValue::try_from(Value::from(ACCENT)).unwrap()),
        ("org.gnome.desktop.interface", "accent-color", s("blue")),
    ]
}

/// A namespace pattern from ReadAll: exact, or ending in `*` for a prefix.
fn matches(pattern: &str, ns: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => ns.starts_with(prefix),
        None => pattern.is_empty() || pattern == ns,
    }
}

struct Settings;

#[zbus::interface(name = "org.freedesktop.impl.portal.Settings")]
impl Settings {
    fn read_all(&self, namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedValue>> {
        let mut out: HashMap<String, HashMap<String, OwnedValue>> = HashMap::new();
        for (ns, key, v) in values() {
            if namespaces.is_empty() || namespaces.iter().any(|p| matches(p, ns)) {
                out.entry(ns.to_string()).or_default().insert(key.to_string(), v);
            }
        }
        out
    }

    fn read(&self, namespace: String, key: String) -> zbus::fdo::Result<OwnedValue> {
        values()
            .into_iter()
            .find(|(ns, k, _)| *ns == namespace && *k == key)
            .map(|(_, _, v)| v)
            .ok_or_else(|| zbus::fdo::Error::Failed(format!("{namespace} {key}: not set by Lumen")))
    }

    #[zbus(property)]
    fn version(&self) -> u32 {
        2
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = zbus::blocking::connection::Builder::session()?.serve_at(PATH, Settings)?.build()?;
    // Another Lumen on this bus has it already: a clean exit (not restarted).
    match conn.request_name_with_flags(NAME, zbus::fdo::RequestNameFlags::DoNotQueue.into()) {
        Ok(zbus::fdo::RequestNameReply::PrimaryOwner) | Ok(zbus::fdo::RequestNameReply::AlreadyOwner) => {}
        _ => return Ok(()),
    }
    loop {
        std::thread::park();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespace_patterns() {
        assert!(matches("org.gnome.desktop.*", "org.gnome.desktop.wm.preferences"));
        assert!(matches("org.freedesktop.appearance", "org.freedesktop.appearance"));
        assert!(!matches("org.freedesktop.appearance", "org.gnome.desktop.interface"));
        assert!(matches("", "anything"));
    }
}
