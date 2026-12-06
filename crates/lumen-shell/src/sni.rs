//! Tray icons (StatusNotifierItem, the KDE/AppIndicator protocol most Linux apps use): the menu
//! bar hosts them as macOS-style menu-bar extras. The panel runs the StatusNotifierWatcher
//! (apps register with it), reads each item's icon and title, and clicks open the item's
//! DBusMenu in Lumen's own glass menu (`lumen-menu --sni`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use resvg::tiny_skia::Pixmap;
use zbus::blocking::Connection;
use zbus::zvariant::{OwnedValue, Value};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";
const WATCHER_PATH: &str = "/StatusNotifierWatcher";
const ITEM: &str = "org.kde.StatusNotifierItem";
const MENU: &str = "com.canonical.dbusmenu";

/// "bus|path" for each registered item.
type Registry = Arc<Mutex<Vec<String>>>;

struct Watcher {
    items: Registry,
}

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: &str, #[zbus(header)] hdr: zbus::message::Header<'_>) {
        let sender = hdr.sender().map(|s| s.to_string()).unwrap_or_default();
        // Either a bus name (path is the default) or a path on the caller's connection.
        let key = if service.starts_with('/') { format!("{sender}|{service}") } else { format!("{service}|/StatusNotifierItem") };
        let mut items = self.items.lock().unwrap();
        if !items.contains(&key) {
            items.push(key);
        }
    }

    fn register_status_notifier_host(&self, _service: &str) {}

    #[zbus(property)]
    fn registered_status_notifier_items(&self) -> Vec<String> {
        self.items.lock().unwrap().iter().map(|k| k.replace('|', "")).collect()
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn protocol_version(&self) -> i32 {
        0
    }
}

/// One tray icon as the menu bar shows it.
#[derive(Clone)]
pub struct Item {
    pub key: String,
    pub bus: String,
    pub path: String,
    pub title: String,
    /// The item's menu (DBusMenu object path), if it has one.
    pub menu: Option<String>,
    /// A click should open the menu rather than "activate" the app.
    pub item_is_menu: bool,
    pub icon: Option<Pixmap>,
    /// What the icon was made from, so it is only rebuilt when it changes.
    icon_src: String,
}

impl PartialEq for Item {
    fn eq(&self, o: &Item) -> bool {
        self.key == o.key && self.title == o.title && self.menu == o.menu && self.icon_src == o.icon_src
    }
}

/// The tray as the panel sees it: items kept fresh by a thread.
pub struct Tray {
    pub items: Arc<Mutex<Vec<Item>>>,
    /// Bumped on every change (the panel redraws).
    pub version: Arc<AtomicU64>,
    conn: Option<Connection>,
}

fn prop_str(props: &HashMap<String, OwnedValue>, k: &str) -> String {
    props.get(k).and_then(|v| String::try_from(v.try_clone().ok()?).ok()).unwrap_or_default()
}

/// The largest ARGB32 (network order) image of an IconPixmap, as a premultiplied pixmap.
fn pixmap_from(v: &OwnedValue) -> Option<(Pixmap, String)> {
    let list: Vec<(i32, i32, Vec<u8>)> = v.try_clone().ok()?.try_into().ok()?;
    let (w, h, data) = list.into_iter().filter(|(w, h, d)| *w > 0 && *h > 0 && d.len() >= (*w * *h * 4) as usize).max_by_key(|(w, _, _)| *w)?;
    let mut pm = Pixmap::new(w as u32, h as u32)?;
    for (dst, src) in pm.data_mut().chunks_exact_mut(4).zip(data.chunks_exact(4)) {
        let (a, r, g, b) = (src[0] as u32, src[1] as u32, src[2] as u32, src[3] as u32);
        dst.copy_from_slice(&[(r * a / 255) as u8, (g * a / 255) as u8, (b * a / 255) as u8, a as u8]);
    }
    let sum: u64 = data.iter().step_by(97).map(|b| *b as u64).sum();
    Some((pm, format!("pixmap {w}x{h} {sum}")))
}

fn icon_from_name(name: &str, theme_path: &str) -> Option<Pixmap> {
    if name.starts_with('/') {
        return crate::ui::load_icon(Path::new(name), 64);
    }
    if !theme_path.is_empty() {
        let base = PathBuf::from(theme_path);
        for ext in ["png", "svg"] {
            let p = base.join(format!("{name}.{ext}"));
            if p.exists() {
                return crate::ui::load_icon(&p, 64);
            }
        }
        // a hicolor-style tree under the theme path
        for sub in ["hicolor/scalable/apps", "hicolor/48x48/apps", "hicolor/32x32/apps", "hicolor/24x24/apps", "hicolor/22x22/apps"] {
            for ext in ["svg", "png"] {
                let p = base.join(sub).join(format!("{name}.{ext}"));
                if p.exists() {
                    return crate::ui::load_icon(&p, 64);
                }
            }
        }
    }
    let theme = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "icon-theme"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().trim_matches('\'').to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "Adwaita".into());
    let p = [theme.as_str(), "Adwaita", "hicolor"]
        .iter()
        .find_map(|t| freedesktop_icons::lookup(name).with_size(32).with_theme(t).with_cache().find())?;
    crate::ui::load_icon(&p, 64)
}

fn read(conn: &Connection, key: &str, old: Option<&Item>) -> Option<Item> {
    let (bus, path) = key.split_once('|')?;
    let reply = conn
        .call_method(Some(bus), path, Some("org.freedesktop.DBus.Properties"), "GetAll", &(ITEM,))
        .ok()?;
    let props: HashMap<String, OwnedValue> = reply.body().deserialize().ok()?;
    let status = prop_str(&props, "Status");
    if status == "Passive" {
        // Hidden until it has something to say.
        return Some(Item { key: key.into(), bus: bus.into(), path: path.into(), title: String::new(), menu: None, item_is_menu: false, icon: None, icon_src: "passive".into() });
    }
    let name = if status == "NeedsAttention" { prop_str(&props, "AttentionIconName") } else { String::new() };
    let name = if name.is_empty() { prop_str(&props, "IconName") } else { name };
    let theme = prop_str(&props, "IconThemePath");
    let pixmap = props.get("IconPixmap").and_then(pixmap_from);
    let src = if !name.is_empty() { format!("name {name} {theme}") } else { pixmap.as_ref().map(|p| p.1.clone()).unwrap_or_default() };
    let icon = match old {
        Some(o) if o.icon_src == src => o.icon.clone(),
        _ => (!name.is_empty()).then(|| icon_from_name(&name, &theme)).flatten().or(pixmap.map(|p| p.0)),
    };
    let menu = props
        .get("Menu")
        .and_then(|v| zbus::zvariant::OwnedObjectPath::try_from(v.try_clone().ok()?).ok())
        .map(|p| p.to_string())
        .filter(|p| p != "/");
    let item_is_menu = props.get("ItemIsMenu").and_then(|v| bool::try_from(v).ok()).unwrap_or(false);
    let mut title = prop_str(&props, "Title");
    if title.is_empty() {
        title = prop_str(&props, "Id");
    }
    Some(Item { key: key.into(), bus: bus.into(), path: path.into(), title, menu, item_is_menu, icon, icon_src: src })
}

impl Tray {
    /// Starts the watcher (or joins one already running) and the thread that keeps the items.
    pub fn start() -> Tray {
        let items: Arc<Mutex<Vec<Item>>> = Default::default();
        let version = Arc::new(AtomicU64::new(0));
        let registry: Registry = Default::default();
        let conn = zbus::blocking::connection::Builder::session()
            .and_then(|b| b.serve_at(WATCHER_PATH, Watcher { items: registry.clone() }))
            .and_then(|b| b.build())
            .ok();
        let Some(conn) = conn else { return Tray { items, version, conn: None } };
        let own = conn.request_name(WATCHER).is_ok();
        if !own {
            eprintln!("lumen-panel: another StatusNotifierWatcher runs; reading its items");
        }
        let (it, v, c) = (items.clone(), version.clone(), conn.clone());
        std::thread::spawn(move || loop {
            let keys: Vec<String> = if own {
                registry.lock().unwrap().clone()
            } else {
                c.call_method(Some(WATCHER), WATCHER_PATH, Some("org.freedesktop.DBus.Properties"), "Get", &(WATCHER, "RegisteredStatusNotifierItems"))
                    .ok()
                    .and_then(|r| r.body().deserialize::<OwnedValue>().ok())
                    .and_then(|v| Vec::<String>::try_from(v).ok())
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| match s.find('/') {
                        Some(i) => format!("{}|{}", &s[..i], &s[i..]),
                        None => format!("{s}|/StatusNotifierItem"),
                    })
                    .collect()
            };
            let old = it.lock().unwrap().clone();
            let mut next = Vec::new();
            let mut gone = Vec::new();
            for k in &keys {
                match read(&c, k, old.iter().find(|o| &o.key == k)) {
                    Some(item) => next.push(item),
                    None => gone.push(k.clone()),
                }
            }
            if own && !gone.is_empty() {
                registry.lock().unwrap().retain(|k| !gone.contains(k));
            }
            next.retain(|i| i.icon_src != "passive");
            if next != old {
                *it.lock().unwrap() = next;
                v.fetch_add(1, Ordering::Relaxed);
            }
            std::thread::sleep(Duration::from_millis(1500));
        });
        Tray { items, version, conn: Some(conn) }
    }

    /// A click on an item without a menu: the app's own "activate" (show its window).
    pub fn activate(&self, item: &Item, x: i32, y: i32) {
        if let Some(c) = self.conn.clone() {
            let (bus, path) = (item.bus.clone(), item.path.clone());
            std::thread::spawn(move || {
                let _ = c.call_method(Some(bus.as_str()), path.as_str(), Some(ITEM), "Activate", &(x, y));
            });
        }
    }
}

// ---------- DBusMenu (the item's menu) ----------

#[derive(Debug, Clone)]
pub struct MenuEntry {
    pub id: i32,
    pub label: String,
    pub enabled: bool,
    pub separator: bool,
    pub checked: Option<bool>,
    /// 0 for top level, 1 inside a submenu (shown inline, indented).
    pub depth: u8,
}

type Node = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

fn entries(node: &Node, depth: u8, out: &mut Vec<MenuEntry>) {
    let (id, props, children) = node;
    let get = |k: &str| props.get(k).map(|v| &**v);
    if matches!(get("visible"), Some(Value::Bool(false))) {
        return;
    }
    if *id != 0 {
        let label = match get("label") {
            Some(Value::Str(s)) => s.as_str().replace("__", "\u{0}").replace('_', "").replace('\u{0}', "_"),
            _ => String::new(),
        };
        let separator = matches!(get("type"), Some(Value::Str(t)) if t.as_str() == "separator");
        let enabled = !matches!(get("enabled"), Some(Value::Bool(false)));
        let checked = match get("toggle-type") {
            Some(Value::Str(t)) if !t.as_str().is_empty() => Some(matches!(get("toggle-state"), Some(Value::I32(1)))),
            _ => None,
        };
        out.push(MenuEntry { id: *id, label, enabled, separator, checked, depth: depth.saturating_sub(1).min(1) });
    }
    for c in children {
        // av: each child sits in a variant of its own.
        let v: Value<'_> = match &**c {
            Value::Value(inner) => (**inner).try_clone().unwrap_or(Value::Bool(false)),
            other => other.try_clone().unwrap_or(Value::Bool(false)),
        };
        if let Ok(child) = Node::try_from(v) {
            entries(&child, depth + 1, out);
        }
    }
}

/// The menu of `bus` at `path`, flattened (submenus inline).
pub fn menu(bus: &str, path: &str) -> Vec<MenuEntry> {
    let Ok(conn) = Connection::session() else { return Vec::new() };
    let _ = conn.call_method(Some(bus), path, Some(MENU), "AboutToShow", &(0i32,));
    let Ok(reply) = conn.call_method(Some(bus), path, Some(MENU), "GetLayout", &(0i32, -1i32, Vec::<String>::new())) else {
        return Vec::new();
    };
    let Ok((_rev, layout)): Result<(u32, Node), _> = reply.body().deserialize() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    entries(&layout, 0, &mut out);
    out
}

/// Tells the app a menu entry was picked.
pub fn menu_clicked(bus: &str, path: &str, id: i32) {
    if let Ok(conn) = Connection::session() {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() as u32).unwrap_or(0);
        let _ = conn.call_method(Some(bus), path, Some(MENU), "Event", &(id, "clicked", Value::from(""), t));
    }
}
