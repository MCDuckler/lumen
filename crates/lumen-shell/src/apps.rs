//! Desktop entries: names, icons, launching, and matching windows to apps.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Command,
};

#[derive(Debug, Clone)]
pub struct App {
    /// Desktop file id without ".desktop", e.g. "org.gnome.TextEditor".
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    pub exec: Option<String>,
    pub wm_class: Option<String>,
    /// Its desktop actions (`Actions=` / `[Desktop Action x]`), in the file's order: the
    /// name and the command, as "Listen" → `wetowl-desk --page listen`.
    pub actions: Vec<(String, String)>,
}

fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    let mut dirs = vec![std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or(home.join(".local/share"))];
    let sys = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    dirs.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    dirs.push(home.join(".local/share/flatpak/exports/share"));
    dirs.push("/var/lib/flatpak/exports/share".into());
    dirs
}

fn parse(path: &Path, id: &str) -> Option<App> {
    let text = std::fs::read_to_string(path).ok()?;
    // the section a line is in: None outside, "" the entry, else the action's id
    let mut section: Option<&str> = None;
    let mut kv: HashMap<&str, &str> = HashMap::new();
    let mut acts: HashMap<&str, HashMap<&str, &str>> = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            section = if line == "[Desktop Entry]" {
                Some("")
            } else {
                line.strip_prefix("[Desktop Action ").and_then(|r| r.strip_suffix(']'))
            };
            continue;
        }
        let Some(sec) = section else { continue };
        if let Some((k, v)) = line.split_once('=') {
            let map = if sec.is_empty() { &mut kv } else { acts.entry(sec).or_default() };
            map.entry(k.trim()).or_insert(v.trim());
        }
    }
    let actions = kv
        .get("Actions")
        .map(|list| {
            list.split(';')
                .filter(|a| !a.is_empty())
                .filter_map(|a| {
                    let m = acts.get(a)?;
                    Some((m.get("Name")?.to_string(), m.get("Exec")?.to_string()))
                })
                .collect()
        })
        .unwrap_or_default();
    Some(App {
        id: id.to_string(),
        name: kv.get("Name").unwrap_or(&id).to_string(),
        icon: kv.get("Icon").map(|s| s.to_string()),
        exec: kv.get("Exec").map(|s| s.to_string()),
        wm_class: kv.get("StartupWMClass").map(|s| s.to_string()),
        actions,
    })
}

/// All desktop entries, first match per id wins (user dirs first).
pub fn all() -> Vec<App> {
    let mut seen = HashMap::new();
    for dir in data_dirs() {
        let Ok(entries) = std::fs::read_dir(dir.join("applications")) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            let Some(name) = p.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let Some(id) = name.strip_suffix(".desktop") else {
                continue;
            };
            if seen.contains_key(id) {
                continue;
            }
            if let Some(app) = parse(&p, id) {
                seen.insert(id.to_string(), app);
            }
        }
    }
    seen.into_values().collect()
}

/// The app a window belongs to, by its xdg app_id.
pub fn for_app_id<'a>(apps: &'a [App], app_id: &str) -> Option<&'a App> {
    if app_id.is_empty() {
        return None;
    }
    let lower = app_id.to_ascii_lowercase();
    apps.iter()
        .find(|a| a.id == app_id)
        .or_else(|| apps.iter().find(|a| a.wm_class.as_deref().is_some_and(|c| c.eq_ignore_ascii_case(app_id))))
        .or_else(|| apps.iter().find(|a| a.id.to_ascii_lowercase() == lower))
        .or_else(|| apps.iter().find(|a| a.id.rsplit('.').next().is_some_and(|l| l.eq_ignore_ascii_case(app_id))))
}

/// The pinned apps: GNOME's favourites if set.
/// Lumen's own list of apps kept in the dock (one desktop id per line), once the user changed it;
/// until then GNOME's favourites.
pub fn dock_conf() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config")
    });
    base.join("lumen").join("dock.conf")
}

/// Keep `id` in the dock (or not), at the end; writes Lumen's list (GNOME's stays as it is).
pub fn set_pinned(apps: &[App], id: &str, keep: bool) {
    let mut ids: Vec<String> = pinned(apps).into_iter().map(|a| a.id).collect();
    ids.retain(|i| i != id);
    if keep {
        ids.push(id.to_string());
    }
    let p = dock_conf();
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, ids.join("\n") + "\n").is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

pub fn pinned(apps: &[App]) -> Vec<App> {
    if let Ok(list) = std::fs::read_to_string(dock_conf()) {
        return list
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with('#'))
            .filter_map(|id| apps.iter().find(|a| a.id == id.trim_end_matches(".desktop")).cloned())
            .collect();
    }
    let out = Command::new("gsettings").args(["get", "org.gnome.shell", "favorite-apps"]).output();
    let list = out.ok().and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
    list.split('\'')
        .filter(|s| s.ends_with(".desktop"))
        .filter_map(|s| apps.iter().find(|a| a.id == s.trim_end_matches(".desktop")).cloned())
        .collect()
}

/// A readable name for an app id with no desktop entry: last part, capitalised.
pub fn pretty(app_id: &str) -> String {
    let last = app_id.rsplit('.').next().unwrap_or(app_id);
    let mut c = last.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub fn icon_path(app: &App, size: u16) -> Option<PathBuf> {
    let icon = app.icon.as_deref()?;
    if icon.starts_with('/') {
        return Some(PathBuf::from(icon));
    }
    let theme = Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().trim_matches('\'').to_string())
        .unwrap_or_else(|| "hicolor".into());
    freedesktop_icons::lookup(icon)
        .with_size(size)
        .with_theme(&theme)
        .with_cache()
        .find()
        .or_else(|| freedesktop_icons::lookup(icon).with_size(size).find())
}

/// Starts the app, dropping the field codes from Exec.
/// Opens `uris` (file:// or plain paths) with `app`, by its Exec line's %f/%F/%u/%U, or
/// after the command when it names none.
pub fn launch_with(app: &App, uris: &[String]) {
    let Some(exec) = &app.exec else {
        return;
    };
    let paths: Vec<String> = uris
        .iter()
        .map(|u| match u.strip_prefix("file://") {
            Some(p) => percent_decode(p),
            None => u.clone(),
        })
        .collect();
    let quote = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
    let mut args: Vec<String> = Vec::new();
    let mut used = false;
    for part in exec.split_whitespace() {
        match part {
            "%F" => {
                args.extend(paths.iter().map(|p| quote(p)));
                used = true;
            }
            "%U" => {
                args.extend(uris.iter().map(|u| quote(u)));
                used = true;
            }
            "%f" => {
                args.extend(paths.first().map(|p| quote(p)));
                used = true;
            }
            "%u" => {
                args.extend(uris.first().map(|u| quote(u)));
                used = true;
            }
            p if p.starts_with('%') => {}
            p => args.push(p.to_string()),
        }
    }
    if !used {
        args.extend(paths.iter().map(|p| quote(p)));
    }
    if let Err(e) = Command::new("sh").arg("-c").arg(args.join(" ")).spawn() {
        eprintln!("launch {}: {e}", app.id);
    }
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() + 0 && i + 2 <= b.len() - 1 {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub fn launch(app: &App) {
    let Some(exec) = &app.exec else {
        return;
    };
    run_exec(&app.id, exec);
}

/// One of the app's desktop actions (its index in `App::actions`).
pub fn launch_action(app: &App, i: usize) {
    if let Some((_, exec)) = app.actions.get(i) {
        run_exec(&app.id, exec);
    }
}

fn run_exec(id: &str, exec: &str) {
    let cmd: Vec<&str> = exec.split_whitespace().filter(|a| !a.starts_with('%')).collect();
    if cmd.is_empty() {
        return;
    }
    if let Err(e) = Command::new("sh").arg("-c").arg(cmd.join(" ")).spawn() {
        eprintln!("launch {id}: {e}");
    }
}
