//! Everyday window handling: resizing windows with our title bar by their edges (with the
//! resize pointer), Super+right-drag to resize any window, double-clicking a title bar to
//! zoom, Super+` through an app's windows, hiding the other apps, and windows of an app
//! opening where its last one closed.

use std::collections::HashMap;

use smithay::{
    desktop::Window,
    input::pointer::{CursorIcon, Focus, GrabStartData},
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
};

use crate::{grabs::resize_grab::ResizeEdge, wm::win_state, Lumen};

/// How far outside a window's frame its edges can be grabbed.
const GRIP: i32 = 7;

impl Lumen {
    pub fn focused_window(&self) -> Option<Window> {
        let s = self.focused_surface()?;
        self.window_for(&s)
    }

    /// The frame of a window: its own area plus our title bar.
    fn frame_of(&self, window: &Window) -> Option<Rectangle<i32, Logical>> {
        let loc = self.space.element_location(window)?;
        let mut r = Rectangle::new(loc, window.geometry().size);
        if crate::titlebar::has_bar(window) {
            let bar = crate::titlebar::HEIGHT as i32;
            r.loc.y -= bar;
            r.size.h += bar;
        }
        Some(r)
    }

    /// An edge of a window with our title bar (its app draws no frame to grab) near `p`.
    pub fn resize_edge_under(&self, p: Point<f64, Logical>) -> Option<(Window, ResizeEdge)> {
        if self.overview.is_some() || self.region.is_some() || self.lock.is_locked() {
            return None;
        }
        // Topmost first; a window over the point (not its edge) ends the search.
        for window in self.space.elements().rev() {
            let Some(frame) = self.frame_of(window) else { continue };
            if frame.to_f64().contains(p) {
                return None;
            }
            if !crate::titlebar::has_bar(window) || crate::wm::is_fullscreen(window) || Self::is_tiled(window) {
                continue;
            }
            let outer = Rectangle::new((frame.loc.x - GRIP, frame.loc.y - GRIP).into(), (frame.size.w + 2 * GRIP, frame.size.h + 2 * GRIP).into());
            if !outer.to_f64().contains(p) {
                continue;
            }
            // Corners reach further along the edges, as macOS's do.
            let c = 14.0;
            let (x0, y0) = (frame.loc.x as f64, frame.loc.y as f64);
            let (x1, y1) = (x0 + frame.size.w as f64, y0 + frame.size.h as f64);
            let mut e = ResizeEdge::empty();
            if p.x < x0 + c && (p.x < x0 || p.y < y0 + c || p.y > y1 - c) {
                e |= ResizeEdge::LEFT;
            }
            if p.x > x1 - c && (p.x > x1 || p.y < y0 + c || p.y > y1 - c) {
                e |= ResizeEdge::RIGHT;
            }
            if p.y < y0 + c && (p.y < y0 || p.x < x0 + c || p.x > x1 - c) {
                e |= ResizeEdge::TOP;
            }
            if p.y > y1 - c && (p.y > y1 || p.x < x0 + c || p.x > x1 - c) {
                e |= ResizeEdge::BOTTOM;
            }
            if !e.is_empty() {
                return Some((window.clone(), e));
            }
        }
        None
    }

    /// The resize pointer over a grabbable edge (None: the client's own pointer).
    pub fn update_edge_cursor(&mut self, p: Point<f64, Logical>) {
        let icon = self.resize_edge_under(p).map(|(_, e)| edge_icon(e));
        if icon != self.cursor_override {
            self.cursor_override = icon;
            self.queue_redraw();
        }
    }

    /// Starts resizing `window` from `edges` (our own frame edges, or Super+right-drag).
    pub fn start_resize(&mut self, window: Window, edges: ResizeEdge, button: u32, at: Point<f64, Logical>) -> bool {
        let Some(loc) = self.space.element_location(&window) else {
            return false;
        };
        let pointer = self.seat.get_pointer().unwrap();
        let start_data = GrabStartData { focus: None, button, location: at };
        self.focus_window(&window);
        if let Some(t) = window.toplevel().cloned() {
            if Self::is_tiled(&window) {
                win_state(&window, |s| {
                    s.tile = None;
                    s.restore = None;
                });
            }
            t.with_pending_state(|s| {
                s.states.set(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Resizing);
            });
            t.send_pending_configure();
            let grab = crate::grabs::ResizeSurfaceGrab::start(start_data, window.clone(), edges, Rectangle::new(loc, window.geometry().size));
            pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
            return true;
        }
        if let Some(x) = window.x11_surface().cloned() {
            use smithay::xwayland::xwm::ResizeEdge as X;
            let xe = match edges {
                e if e == ResizeEdge::TOP_LEFT => X::TopLeft,
                e if e == ResizeEdge::TOP_RIGHT => X::TopRight,
                e if e == ResizeEdge::BOTTOM_LEFT => X::BottomLeft,
                e if e == ResizeEdge::BOTTOM_RIGHT => X::BottomRight,
                e if e == ResizeEdge::TOP => X::Top,
                e if e == ResizeEdge::BOTTOM => X::Bottom,
                e if e == ResizeEdge::LEFT => X::Left,
                _ => X::Right,
            };
            let initial = Rectangle::new(loc, x.geometry().size);
            let grab = crate::grabs::X11ResizeGrab { start_data, window: window.clone(), x11: x, edges: xe, initial };
            pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), Focus::Clear);
            return true;
        }
        false
    }

    /// Super+right-drag: resize the window under the pointer from its nearest corner.
    pub fn start_super_resize(&mut self, button: u32, at: Point<f64, Logical>) -> bool {
        let Some((window, loc)) = self.space.element_under(at).map(|(w, l)| (w.clone(), l)) else {
            return false;
        };
        if crate::wm::is_fullscreen(&window) {
            return false;
        }
        let size = window.geometry().size;
        let (fx, fy) = ((at.x - loc.x as f64) / size.w.max(1) as f64, (at.y - loc.y as f64) / size.h.max(1) as f64);
        let mut e = if fx < 0.5 { ResizeEdge::LEFT } else { ResizeEdge::RIGHT };
        e |= if fy < 0.5 { ResizeEdge::TOP } else { ResizeEdge::BOTTOM };
        self.cursor_override = Some(edge_icon(e));
        self.start_resize(window, e, button, at)
    }

    /// A press on a title bar: true when it was the second of a double click (zoom).
    pub fn bar_double_click(&mut self, window: &Window) -> bool {
        let now = std::time::Instant::now();
        let second = self.last_bar_click.as_ref().is_some_and(|(w, t)| w == window && now.duration_since(*t).as_millis() < 400);
        self.last_bar_click = if second { None } else { Some((window.clone(), now)) };
        second
    }

    /// Super+`: the next (or previous) window of the focused app, as macOS's Cmd+`.
    pub fn cycle_app_windows(&mut self, dir: i32) {
        let Some(active) = self.shell.toplevels.iter().find(|t| t.id == self.shell.active).cloned() else {
            return;
        };
        let mut same: Vec<u32> = self.shell.toplevels.iter().filter(|t| t.app_id == active.app_id).map(|t| t.id).collect();
        same.sort();
        if same.len() < 2 {
            return;
        }
        let i = same.iter().position(|id| *id == active.id).unwrap_or(0) as i32;
        let next = same[(i + dir).rem_euclid(same.len() as i32) as usize];
        self.shell_activate(next);
    }

    /// Super+Alt+H: minimise every window but the focused app's.
    pub fn hide_others(&mut self) {
        let Some(app) = self.shell.toplevels.iter().find(|t| t.id == self.shell.active).map(|t| t.app_id.clone()) else {
            return;
        };
        let others: Vec<_> = self.shell.toplevels.iter().filter(|t| t.app_id != app).map(|t| t.surface.clone()).collect();
        for s in others {
            if self.window_for(&s).is_some_and(|w| self.space.element_location(&w).is_some()) {
                self.minimize(&s);
            }
        }
    }

    /// Super+Q: quit the focused app (all its windows).
    pub fn quit_focused_app(&mut self) {
        let id = self.shell.active;
        self.window_action(id, lumen_protocols::server::lumen_shell_v1::Action::QuitApp);
    }

    /// A window going away: where its app's next window should open.
    pub fn remember_place(&mut self, window: &Window) {
        let Some(app) = app_id_of(window) else { return };
        let Some(loc) = self.space.element_location(window) else { return };
        if crate::wm::is_fullscreen(window) || Self::is_tiled(window) {
            return;
        }
        self.window_memory.insert(app, Rectangle::new(loc, window.geometry().size));
        save_memory(&self.window_memory);
    }

    /// Where the app's last window was, when no other window of it is open and it fits.
    pub fn remembered_place(&mut self, window: &Window, area: Rectangle<i32, Logical>) -> Option<Point<i32, Logical>> {
        if self.window_memory.is_empty() {
            self.window_memory = load_memory();
        }
        let app = app_id_of(window)?;
        let open = self.space.elements().filter(|w| *w != window && app_id_of(w).as_deref() == Some(app.as_str())).count();
        if open > 0 {
            return None;
        }
        let r = self.window_memory.get(&app)?;
        let size = window.geometry().size;
        let fits = Rectangle::new(r.loc, size);
        area.contains_rect(fits).then_some(r.loc)
    }
}

pub(crate) fn app_id_of(window: &Window) -> Option<String> {
    if let Some(t) = window.toplevel() {
        return smithay::wayland::compositor::with_states(t.wl_surface(), |s| {
            s.data_map
                .get::<smithay::wayland::shell::xdg::XdgToplevelSurfaceData>()
                .and_then(|d| d.lock().unwrap().app_id.clone())
        })
        .filter(|a| !a.is_empty());
    }
    window.x11_surface().map(|x| x.class()).filter(|c| !c.is_empty())
}

pub fn edge_icon(e: ResizeEdge) -> CursorIcon {
    match e {
        e if e == ResizeEdge::TOP_LEFT => CursorIcon::NwResize,
        e if e == ResizeEdge::TOP_RIGHT => CursorIcon::NeResize,
        e if e == ResizeEdge::BOTTOM_LEFT => CursorIcon::SwResize,
        e if e == ResizeEdge::BOTTOM_RIGHT => CursorIcon::SeResize,
        e if e == ResizeEdge::TOP || e == ResizeEdge::BOTTOM => CursorIcon::NsResize,
        _ => CursorIcon::EwResize,
    }
}

fn memory_file() -> std::path::PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME").map(std::path::PathBuf::from).unwrap_or_else(|| std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache"));
    base.join("lumen").join("windows.conf")
}

fn load_memory() -> HashMap<String, Rectangle<i32, Logical>> {
    let text = std::fs::read_to_string(memory_file()).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let mut f = l.rsplitn(5, ' ');
            let h: i32 = f.next()?.parse().ok()?;
            let w: i32 = f.next()?.parse().ok()?;
            let y: i32 = f.next()?.parse().ok()?;
            let x: i32 = f.next()?.parse().ok()?;
            Some((f.next()?.to_string(), Rectangle::new((x, y).into(), (w, h).into())))
        })
        .collect()
}

fn save_memory(m: &HashMap<String, Rectangle<i32, Logical>>) {
    let p = memory_file();
    let _ = std::fs::create_dir_all(p.parent().unwrap());
    let text: String = m.iter().map(|(a, r)| format!("{a} {} {} {} {}\n", r.loc.x, r.loc.y, r.size.w, r.size.h)).collect();
    let _ = std::fs::write(p, text);
}

#[cfg(test)]
mod tests {
    #[test]
    fn memory_lines_parse() {
        let l = "org.gnome.Nautilus 10 -20 800 600";
        let mut f = l.rsplitn(5, ' ');
        assert_eq!(f.next(), Some("600"));
        assert_eq!(f.nth(3), Some("org.gnome.Nautilus"));
    }
}
