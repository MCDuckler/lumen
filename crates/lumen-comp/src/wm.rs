//! Window management, macOS-style: placement, maximise/fullscreen/minimise, focus fallback,
//! keyboard shortcuts.

use std::cell::RefCell;

use smithay::{
    desktop::{layer_map_for_output, Window},
    output::Output,
    reexports::{
        wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState,
        wayland_server::protocol::wl_surface::WlSurface,
    },
    utils::{Logical, Point, Rectangle, SERIAL_COUNTER},
};

use smithay::wayland::seat::WaylandFocus;

use crate::Lumen;

/// Per-window bookkeeping, kept in the window's user data.
#[derive(Debug, Default)]
pub struct WinState {
    /// Placed once its first buffer arrived.
    pub placed: bool,
    /// Where it was before maximise/fullscreen.
    pub restore: Option<Rectangle<i32, Logical>>,
    /// When it first showed, for the open animation.
    pub opened: Option<std::time::Instant>,
    /// Minimise / restore animation: when it started, and true while going to the dock.
    pub genie: Option<(std::time::Instant, bool)>,
    /// The tile it is in (drag or keys), None when free.
    pub tile: Option<crate::snap::Snap>,
}

/// Minimise and restore take this long.
pub const GENIE_SECS: f64 = 0.38;

/// How far towards the dock a window is (0 = in place, 1 = at the dock), or None when it is
/// not minimising or restoring.
pub fn genie_progress(window: &Window) -> Option<f64> {
    let (since, down) = win_state(window, |s| s.genie)?;
    let t = (since.elapsed().as_secs_f64() / anim_slow() / GENIE_SECS).min(1.0);
    // Ease in going down (it gets sucked in), ease out coming back.
    let p = if down { t * t * (3.0 - 2.0 * t) * 0.3 + t * t * 0.7 } else { 1.0 - (1.0 - (1.0 - t).powi(3)) };
    if t >= 1.0 && !down {
        win_state(window, |s| s.genie = None);
        return None;
    }
    Some(p)
}

/// Open animation at `t` seconds: (scale, alpha). A damped spring from 0.9 to 1 with a slight
/// overshoot, and a quick fade in. Done after `OPEN_SECS`.
pub const OPEN_SECS: f64 = 0.5;

/// Animation clock divisor from `LUMEN_ANIM_SLOW` (tests and tuning: 10 = ten times slower).
pub fn anim_slow() -> f64 {
    static SLOW: std::sync::OnceLock<f64> = std::sync::OnceLock::new();
    *SLOW.get_or_init(|| std::env::var("LUMEN_ANIM_SLOW").ok().and_then(|v| v.parse().ok()).filter(|v: &f64| *v > 0.0).unwrap_or(1.0))
}
pub fn open_anim(t: f64) -> (f64, f32) {
    if t >= OPEN_SECS {
        return (1.0, 1.0);
    }
    let omega = 2.0 * std::f64::consts::PI / 0.42;
    let zeta: f64 = 0.72;
    let wd = omega * (1.0 - zeta * zeta).sqrt();
    let x = 1.0 - (-zeta * omega * t).exp() * ((wd * t).cos() + zeta / (1.0 - zeta * zeta).sqrt() * (wd * t).sin());
    (0.9 + 0.1 * x, (t / 0.14).min(1.0) as f32)
}

pub fn win_state<T>(window: &Window, f: impl FnOnce(&mut WinState) -> T) -> T {
    let cell = window.user_data().get_or_insert(|| RefCell::new(WinState::default()));
    let mut s = cell.borrow_mut();
    f(&mut s)
}

/// Full screen: xdg fullscreen, or an X11 window in _NET_WM_STATE_FULLSCREEN (Wine/Proton,
/// Unity and SDL games ask for it that way).
pub fn is_fullscreen(window: &Window) -> bool {
    if let Some(t) = window.toplevel() {
        return t.current_state().states.contains(XdgState::Fullscreen);
    }
    window.x11_surface().is_some_and(|x| x.is_fullscreen())
}

/// Zoomed (xdg maximized, or an X11 window maximized).
pub fn is_maximized(window: &Window) -> bool {
    if let Some(t) = window.toplevel() {
        return t.current_state().states.contains(XdgState::Maximized);
    }
    window.x11_surface().is_some_and(|x| x.is_maximized())
}

impl Lumen {
    pub fn window_for(&self, surface: &WlSurface) -> Option<Window> {
        self.space
            .elements()
            .chain(self.minimized.iter().map(|(w, _)| w))
            .find(|w| w.wl_surface().as_deref() == Some(surface))
            .cloned()
    }

    /// Raise `window` and give it keyboard focus (X11 windows through the window manager).
    pub fn focus_window(&mut self, window: &Window) {
        if self.lock.is_locked() {
            return;
        }
        self.space.raise_element(window, true);
        let target = if let Some(x) = window.x11_surface() {
            if let Some(wm) = self.x.wm.as_mut() {
                let _ = wm.raise_window(x);
            }
            crate::focus::KbFocus::X11(x.clone())
        } else if let Some(t) = window.toplevel() {
            crate::focus::KbFocus::Wl(t.wl_surface().clone())
        } else {
            return;
        };
        let keyboard = self.seat.get_keyboard().unwrap();
        keyboard.set_focus(self, Some(target), SERIAL_COUNTER.next_serial());
        for w in self.space.elements() {
            if let Some(t) = w.toplevel() {
                t.send_pending_configure();
            }
        }
        self.queue_redraw();
    }

    pub(crate) fn output_for(&self, window: &Window) -> Option<Output> {
        self.space
            .outputs_for_element(window)
            .into_iter()
            .next()
            .or_else(|| self.space.outputs().next().cloned())
    }

    /// The part of `output` not taken by the menu bar and dock, in global logical coordinates.
    pub fn usable_area(&self, output: &Output) -> Rectangle<i32, Logical> {
        let geo = self.space.output_geometry(output).unwrap_or_default();
        let mut zone = layer_map_for_output(output).non_exclusive_zone();
        zone.loc += geo.loc;
        zone
    }

    /// Where a zoomed window goes: the usable area down to the bottom edge, since the dock
    /// hides while a window is zoomed.
    pub fn zoom_area(&self, output: &Output) -> Rectangle<i32, Logical> {
        let geo = self.space.output_geometry(output).unwrap_or_default();
        let mut a = self.usable_area(output);
        a.size.h = geo.loc.y + geo.size.h - a.loc.y;
        a
    }

    /// First buffer of a window: centre it in the usable area, slightly cascaded.
    pub fn place_if_new(&mut self, surface: &WlSurface) {
        let Some(window) = self.space.elements().find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface)).cloned() else {
            return;
        };
        let size = window.geometry().size;
        if size.w <= 0 || size.h <= 0 || win_state(&window, |s| s.placed) {
            return;
        }
        win_state(&window, |s| {
            s.placed = true;
            s.opened = Some(std::time::Instant::now());
        });
        if is_fullscreen(&window) || window.toplevel().is_some_and(|t| t.current_state().states.contains(XdgState::Maximized)) {
            return;
        }
        let Some(output) = self.output_for(&window) else {
            return;
        };
        let area = self.usable_area(&output);
        let step = (self.mapped_count.max(1) - 1) % 6;
        // Our title bar sits above the window's own area.
        let bar = if crate::titlebar::has_bar(&window) { crate::titlebar::HEIGHT as i32 } else { 0 };
        if let Some(at) = self.remembered_place(&window, area) {
            self.space.map_element(window, at, true);
            return;
        }
        let x = area.loc.x + (area.size.w - size.w).max(0) / 2 + step * 26;
        let y = area.loc.y + bar + ((area.size.h - bar - size.h).max(0) as f64 * 0.38) as i32 + step * 26;
        self.space.map_element(window, (x, y.max(area.loc.y + bar)), true);
    }

    pub fn set_maximized(&mut self, surface: &WlSurface, on: bool) {
        self.set_state(surface, XdgState::Maximized, on);
    }

    pub fn set_fullscreen(&mut self, surface: &WlSurface, on: bool) {
        self.set_state(surface, XdgState::Fullscreen, on);
    }

    fn set_state(&mut self, surface: &WlSurface, state: XdgState, on: bool) {
        let Some(window) = self.window_for(surface) else {
            return;
        };
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        let Some(output) = self.output_for(&window) else {
            return;
        };
        let loc = self.space.element_location(&window).unwrap_or_default();
        if on {
            let target = if state == XdgState::Fullscreen {
                self.space.output_geometry(&output).unwrap_or_default()
            } else {
                let mut a = self.zoom_area(&output);
                if crate::titlebar::has_bar(&window) {
                    let bar = crate::titlebar::HEIGHT as i32;
                    a.loc.y += bar;
                    a.size.h -= bar;
                }
                a
            };
            win_state(&window, |s| {
                if s.restore.is_none() {
                    s.restore = Some(Rectangle::new(loc, window.geometry().size));
                }
            });
            toplevel.with_pending_state(|s| {
                s.states.set(state);
                s.size = Some(target.size);
            });
            self.space.map_element(window.clone(), target.loc, true);
        } else {
            let restore = win_state(&window, |s| s.restore.take());
            toplevel.with_pending_state(|s| {
                s.states.unset(state);
                s.size = restore.map(|r| r.size);
            });
            if let Some(r) = restore {
                self.space.map_element(window.clone(), r.loc, true);
            }
        }
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
        self.queue_redraw();
    }

    pub fn minimize(&mut self, surface: &WlSurface) {
        let Some(window) = self.space.elements().find(|w| w.wl_surface().as_deref() == Some(surface)).cloned() else {
            return;
        };
        let loc = self.space.element_location(&window).unwrap_or_default();
        self.space.unmap_elem(&window);
        // Gone from the space at once (no input, no focus); its picture still shrinks into
        // the dock for a moment.
        win_state(&window, |s| s.genie = Some((std::time::Instant::now(), true)));
        self.minimized.push((window, loc));
        self.focus_top_window();
        self.queue_redraw();
    }

    /// Puts a minimised window back where it was. Returns whether it was minimised.
    pub fn unminimize(&mut self, surface: &WlSurface) -> bool {
        let Some(i) = self.minimized.iter().position(|(w, _)| w.wl_surface().as_deref() == Some(surface)) else {
            return false;
        };
        let (window, loc) = self.minimized.remove(i);
        win_state(&window, |s| s.genie = Some((std::time::Instant::now(), false)));
        self.space.map_element(window, loc, true);
        self.queue_redraw();
        true
    }

    /// A layer surface asking for the keyboard exclusively (launcher, popovers) gets it.
    pub fn focus_exclusive_layer(&mut self, surface: &WlSurface) {
        if self.lock.is_locked() {
            return;
        }
        use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;
        let exclusive = self.space.outputs().any(|o| {
            layer_map_for_output(o)
                .layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                .is_some_and(|l| l.cached_state().keyboard_interactivity == KeyboardInteractivity::Exclusive)
        });
        if exclusive && self.focused_surface().as_ref() != Some(surface) {
            let keyboard = self.seat.get_keyboard().unwrap();
            keyboard.set_focus(self, Some(crate::focus::KbFocus::Wl(surface.clone())), SERIAL_COUNTER.next_serial());
        }
    }

    /// Starts one of our own clients (`lumen-*` next to this binary) or a command, on our display.
    pub fn spawn_client(&self, cmd: &str) {
        let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default();
        let cmd = if cmd.starts_with("lumen-") { dir.join(cmd).to_string_lossy().into_owned() } else { cmd.to_string() };
        let mut c = std::process::Command::new("sh");
        c.arg("-c")
            .arg(&cmd)
            .env("WAYLAND_DISPLAY", &self.socket_name)
            .env_remove("DISPLAY")
            .env("GDK_BACKEND", "wayland")
            .env("QT_QPA_PLATFORM", "wayland;xcb");
        if let Some(d) = self.x.display {
            c.env("DISPLAY", format!(":{d}"));
        }
        match c.spawn() {
            // Reaped on a thread of its own, or every launch would stay behind as a zombie.
            Ok(mut child) => {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
            Err(e) => tracing::warn!("spawn {cmd}: {e}"),
        }
    }

    pub fn focused_surface(&self) -> Option<WlSurface> {
        self.seat.get_keyboard().and_then(|k| k.current_focus()).and_then(|f| f.wl_surface().map(|s| s.into_owned()))
    }

    /// Focus the top-most normal window, or nothing.
    pub fn focus_top_window(&mut self) {
        if self.lock.is_locked() {
            return;
        }
        let top = self
            .space
            .elements()
            .rev()
            .find(|w| !w.x11_surface().is_some_and(|x| x.is_override_redirect()))
            .cloned();
        match top {
            Some(w) => self.focus_window(&w),
            None => {
                let keyboard = self.seat.get_keyboard().unwrap();
                keyboard.set_focus(self, None, SERIAL_COUNTER.next_serial());
            }
        }
    }

    pub fn close_focused(&mut self) {
        if let Some(surface) = self.focused_surface() {
            if let Some(w) = self.window_for(&surface) {
                if let Some(t) = w.toplevel() {
                    t.send_close();
                } else if let Some(x) = w.x11_surface() {
                    let _ = x.close();
                }
            }
        }
    }

    pub fn minimize_focused(&mut self) {
        if let Some(surface) = self.focused_surface() {
            self.minimize(&surface);
        }
    }

    /// Super+D (GNOME's Show Desktop): every window out of the way; pressed again (with nothing
    /// opened since) they come back as they were.
    pub fn toggle_desktop(&mut self) {
        let mapped: Vec<WlSurface> = self.space.elements().filter_map(|w| w.wl_surface().map(|s| s.into_owned())).collect();
        let restore = !self.desktop_shown.is_empty()
            && mapped.is_empty()
            && self.desktop_shown.iter().any(|s| self.minimized.iter().any(|(w, _)| w.wl_surface().as_deref() == Some(s)));
        if restore {
            for s in std::mem::take(&mut self.desktop_shown) {
                self.unminimize(&s);
            }
            self.focus_top_window();
        } else {
            for s in &mapped {
                self.minimize(s);
            }
            self.desktop_shown = mapped;
        }
    }

    /// Super+H: minimise every window of the focused app.
    pub fn hide_focused_app(&mut self) {
        let Some(surface) = self.focused_surface() else {
            return;
        };
        let Some(app) = self.shell.toplevels.iter().find(|t| t.surface == surface).map(|t| t.app_id.clone()) else {
            return;
        };
        let same: Vec<WlSurface> = self.shell.toplevels.iter().filter(|t| t.app_id == app).map(|t| t.surface.clone()).collect();
        for s in same {
            self.minimize(&s);
        }
    }

    /// Super+Tab: bring the bottom-most window up (cycles through all windows).
    pub fn cycle_windows(&mut self) {
        let Some(id) = self
            .space
            .elements()
            .next()
            .and_then(|w| w.toplevel())
            .and_then(|t| self.shell.toplevels.iter().find(|x| &x.surface == t.wl_surface()))
            .map(|t| t.id)
        else {
            return;
        };
        self.shell_activate(id);
    }

    pub fn next_layout(&mut self) {
        let keyboard = self.seat.get_keyboard().unwrap();
        let idx = keyboard.with_xkb_state(self, |mut ctx| {
            ctx.cycle_next_layout();
            ctx.xkb().lock().unwrap().active_layout().0
        });
        let layouts = crate::state::gnome_layouts();
        publish_layout(&self.socket_name, &layouts, idx as usize);
    }

    /// Super+drag: move the window under the pointer.
    pub fn start_super_move(&mut self, button: u32, location: Point<f64, Logical>) -> bool {
        let Some((window, loc)) = self.space.element_under(location).map(|(w, l)| (w.clone(), l)) else {
            return false;
        };
        let pointer = self.seat.get_pointer().unwrap();
        let start_data = smithay::input::pointer::GrabStartData { focus: None, button, location };
        let grab = crate::grabs::MoveSurfaceGrab::new(start_data, window, loc);
        pointer.set_grab(self, grab, SERIAL_COUNTER.next_serial(), smithay::input::pointer::Focus::Clear);
        true
    }
}

/// Mission Control close button: radius, and how far its centre sits inside the tile's
/// top-left corner (logical px).
pub const CLOSE_BUTTON_R: f64 = 14.0;
pub const CLOSE_BUTTON_INSET: f64 = 6.0;

pub fn close_button_centre(tile: Rectangle<f64, Logical>) -> Point<f64, Logical> {
    (tile.loc.x + CLOSE_BUTTON_INSET, tile.loc.y + CLOSE_BUTTON_INSET).into()
}

/// Mission Control / Activities: every window tiled at once. Animated as GNOME's overview: 250 ms
/// ease-out-quad each way; turning around half-way starts the new ease from where it is.
pub struct Overview {
    /// Going away (true) or coming in.
    pub closing: bool,
    /// Where the current ease started, and when.
    from: f64,
    start: std::time::Instant,
}

/// GNOME's Overview.ANIMATION_TIME.
const OVERVIEW_SECS: f64 = 0.25;

impl Overview {
    pub fn opening() -> Self {
        Overview { closing: false, from: 0.0, start: std::time::Instant::now() }
    }

    fn target(&self) -> f64 {
        if self.closing {
            0.0
        } else {
            1.0
        }
    }

    fn t(&self) -> f64 {
        (self.start.elapsed().as_secs_f64() / (OVERVIEW_SECS * anim_slow())).clamp(0.0, 1.0)
    }

    /// 0 = normal desktop, 1 = fully spread out.
    pub fn progress(&self) -> f64 {
        let t = self.t();
        let e = 1.0 - (1.0 - t) * (1.0 - t);
        self.from + (self.target() - self.from) * e
    }

    pub fn moving(&self) -> bool {
        self.t() < 1.0
    }

    pub fn done_closing(&self) -> bool {
        self.closing && !self.moving()
    }

    /// Turn around from where it is now.
    fn reverse(&mut self) {
        self.from = self.progress();
        self.start = std::time::Instant::now();
        self.closing = !self.closing;
    }
}

/// The search field shown on top of the overview.
pub const SEARCH_NS: &str = "lumen-launcher";
/// Room the search field takes at the top of the overview, logical px.
pub const SEARCH_ROOM: f64 = 64.0;

impl Lumen {
    pub fn overview_open(&self) -> bool {
        self.overview.as_ref().is_some_and(|o| !o.closing)
    }

    /// Activities: the window overview with the search field on top (Super, the top-left
    /// corner, Super+Space).
    pub fn toggle_activities(&mut self) {
        if self.lock.is_locked() {
            return;
        }
        let opening = !self.overview_open();
        self.toggle_overview();
        if opening {
            self.spawn_client("lumen-launcher --overview");
        }
    }

    pub fn search_layer_open(&self) -> bool {
        self.space.outputs().any(|o| smithay::desktop::layer_map_for_output(o).layers().any(|l| l.namespace() == SEARCH_NS))
    }

    /// The search field gave up the keyboard: it is animating out (Escape, an app launched),
    /// so Activities closes now rather than when the field is gone.
    pub fn search_commit(&mut self, surface: &WlSurface) {
        use smithay::wayland::shell::wlr_layer::KeyboardInteractivity;
        let leaving = self.space.outputs().any(|o| {
            let map = smithay::desktop::layer_map_for_output(o);
            map.layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                .is_some_and(|l| l.namespace() == SEARCH_NS && l.cached_state().keyboard_interactivity == KeyboardInteractivity::None)
        });
        if !leaving {
            return;
        }
        if self.overview_open() {
            self.toggle_overview();
        }
        if self.focused_surface().as_ref() == Some(surface) {
            self.focus_top_window();
        }
    }

    fn close_search_layer(&self) {
        for o in self.space.outputs() {
            let map = smithay::desktop::layer_map_for_output(o);
            for l in map.layers().filter(|l| l.namespace() == SEARCH_NS) {
                l.layer_surface().send_close();
            }
        }
    }

    /// The hot corner: the pointer pushed into the top-left corner of the first output.
    pub fn hot_corner(&mut self, pos: Point<f64, Logical>) {
        let Some(og) = self.space.outputs().next().and_then(|o| self.space.output_geometry(o)) else {
            return;
        };
        let (dx, dy) = (pos.x - og.loc.x as f64, pos.y - og.loc.y as f64);
        if dx < 1.0 && dy < 1.0 {
            let busy = self.region.is_some() || self.space.outputs().any(|o| self.fullscreen_on(o)) || self.seat.get_pointer().is_some_and(|p| p.is_grabbed());
            if self.corner_armed && !busy {
                self.corner_armed = false;
                self.toggle_activities();
            }
        } else if dx > 8.0 || dy > 8.0 {
            self.corner_armed = true;
        }
    }

    pub fn toggle_overview(&mut self) {
        if self.overview_open() {
            self.close_search_layer();
        }
        self.overview = match self.overview.take() {
            Some(mut o) => {
                o.reverse();
                Some(o)
            }
            None => Some(Overview::opening()),
        };
        self.queue_redraw();
    }

    /// The windows Mission Control shows on `output`, with where each goes (logical,
    /// output-relative), in stacking order.
    pub fn overview_slots(&self, output: &Output) -> Vec<(Window, Rectangle<f64, Logical>)> {
        let og = self.space.output_geometry(output).unwrap_or_default();
        // Minimised windows too (where they were), under the others.
        let mut windows: Vec<Window> = self
            .minimized
            .iter()
            .filter(|(w, l)| og.contains(*l + w.geometry().size.downscale(2).to_point()) || self.space.outputs().count() == 1)
            .map(|(w, _)| w.clone())
            .collect();
        windows.extend(
            self.space
                .elements()
                .filter(|w| !w.x11_surface().is_some_and(|x| x.is_override_redirect()))
                .filter(|w| self.space.element_location(w).is_some_and(|l| og.contains(l + w.geometry().size.downscale(2).to_point())))
                .cloned(),
        );
        let n = windows.len();
        if n == 0 {
            return Vec::new();
        }
        let mut area = self.usable_area(output).to_f64();
        area.loc -= og.loc.to_f64();
        // The search field sits above the windows.
        area.loc.y += SEARCH_ROOM;
        area.size.h -= SEARCH_ROOM;
        let pad = 32.0;
        let area = Rectangle::<f64, Logical>::new((area.loc.x + pad, area.loc.y + pad).into(), (area.size.w - 2.0 * pad, area.size.h - 2.0 * pad).into());
        let boxes: Vec<(Window, Rectangle<f64, Logical>)> = windows
            .iter()
            .map(|w| {
                let loc = self
                    .space
                    .element_location(w)
                    .or_else(|| self.minimized.iter().find(|(m, _)| m == w).map(|(_, l)| *l))
                    .unwrap_or_default();
                (w.clone(), Rectangle::new((loc - og.loc).to_f64(), w.geometry().size.to_f64()))
            })
            .collect();
        let out = gnome_layout(&boxes, area, (og.size.h as f64).max(1.0));
        // Back to stacking order for drawing.
        windows.iter().filter_map(|w| out.iter().find(|(x, _)| x == w).cloned()).collect()
    }

    /// The window whose Mission Control close button is under `pos` (global logical): each tile
    /// has one on its top-left corner, shown while the pointer is on the tile or the button.
    pub fn overview_close_hit(&self, pos: Point<f64, Logical>) -> Option<Window> {
        let output = self.space.outputs().find(|o| self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(pos)))?;
        let og = self.space.output_geometry(output)?.loc.to_f64();
        let p = pos - og;
        let slots = self.overview_slots(output);
        // A button sits over its own tile and maybe a neighbour's: the hovered tile's wins.
        let tile = slots.iter().rev().find(|(_, r)| r.contains(p)).map(|(w, _)| w.clone());
        let on = |r: &Rectangle<f64, Logical>| {
            let c = close_button_centre(*r);
            (p.x - c.x).hypot(p.y - c.y) <= CLOSE_BUTTON_R
        };
        if let Some(t) = &tile {
            return slots.iter().find(|(w, r)| w == t && on(r)).map(|(w, _)| w.clone());
        }
        slots.iter().rev().find(|(_, r)| on(r)).map(|(w, _)| w.clone())
    }

    /// A press in Mission Control (not on the search field): a tile's close button closes its
    /// window and stays; a tile picks its window; anywhere else just leaves.
    pub fn overview_click(&mut self, pos: Point<f64, Logical>) {
        if !self.overview.as_ref().is_some_and(|o| !o.closing) {
            return;
        }
        if let Some(w) = self.overview_close_hit(pos) {
            self.close_window(&w);
            self.queue_redraw();
            return;
        }
        if let Some(w) = self.overview_hit(pos) {
            if let Some(s) = smithay::wayland::seat::WaylandFocus::wl_surface(&w) {
                // From its tile straight back, without the dock animation.
                if self.unminimize(&s) {
                    win_state(&w, |st| st.genie = None);
                }
            }
            self.focus_window(&w);
        }
        self.toggle_activities();
    }

    /// Closes a window as its close button would (Mission Control).
    pub fn close_window(&mut self, w: &Window) {
        if let Some(t) = w.toplevel() {
            t.send_close();
        } else if let Some(x) = w.x11_surface() {
            let _ = x.close();
        }
    }

    /// The window whose Mission Control tile is under `pos` (global logical).
    pub fn overview_hit(&self, pos: Point<f64, Logical>) -> Option<Window> {
        let output = self.space.outputs().find(|o| self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(pos)))?;
        let og = self.space.output_geometry(output)?.loc.to_f64();
        self.overview_slots(output).into_iter().rev().find(|(_, r)| r.contains(pos - og)).map(|(w, _)| w)
    }

    /// A name for whoever owns `root` (profiling): the window's app_id, the layer's namespace.
    pub fn profile_name(&self, root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) -> String {
        use smithay::wayland::seat::WaylandFocus;
        if let Some(t) = self.shell.toplevels.iter().find(|t| &t.surface == root) {
            return if t.app_id.is_empty() { "window".into() } else { t.app_id.clone() };
        }
        if self.space.elements().any(|w| w.wl_surface().as_deref() == Some(root)) {
            return "x11 window".into();
        }
        for o in self.space.outputs() {
            let map = smithay::desktop::layer_map_for_output(o);
            if let Some(l) = map.layer_for_surface(root, smithay::desktop::WindowSurfaceType::TOPLEVEL) {
                return l.namespace().to_string();
            }
        }
        "other".into()
    }
}

/// Tells the menu bar the keyboard layouts and the active one:
/// `$XDG_RUNTIME_DIR/lumen-layout-<socket>` holds e.g. "DE de,us" (active code, then all).
pub fn publish_layout(socket: &std::ffi::OsStr, layouts: &str, active: usize) {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") else { return };
    let code = layouts.split(',').nth(active).unwrap_or("us").to_uppercase();
    let p = std::path::PathBuf::from(dir).join(format!("lumen-layout-{}", socket.to_string_lossy()));
    let _ = std::fs::write(p, format!("{code} {layouts}\n"));
}

/// GNOME Shell's overview layout (workspace.js, UnalignedLayoutStrategy): windows go into rows by
/// where they are on screen (top to bottom, then left to right), each scaled up to 1.5x the
/// smaller it is; as many rows as keep improving scale and coverage; rows bottom-aligned and
/// centred; never above 95 % of real size. Returns each window's slot.
fn gnome_layout(windows: &[(Window, Rectangle<f64, Logical>)], area: Rectangle<f64, Logical>, screen_h: f64) -> Vec<(Window, Rectangle<f64, Logical>)> {
    const SPACING: f64 = 32.0;
    const MAX_SCALE: f64 = 0.95;
    let n = windows.len();
    if n == 0 {
        return Vec::new();
    }
    // A window's own weight: smaller windows relatively bigger.
    let wscale = |r: &Rectangle<f64, Logical>| {
        let ratio = (r.size.h / screen_h).clamp(0.0, 1.0);
        1.5 + (1.0 - 1.5) * ratio
    };
    let mut sorted: Vec<usize> = (0..n).collect();
    sorted.sort_by(|&a, &b| {
        let (ra, rb) = (&windows[a].1, &windows[b].1);
        (ra.loc.y + ra.size.h / 2.0).total_cmp(&(rb.loc.y + rb.size.h / 2.0))
    });
    struct Row {
        idx: Vec<usize>,
        full_w: f64,
        full_h: f64,
    }
    let layout = |num_rows: usize| -> (Vec<Row>, f64, f64, usize) {
        let total_w: f64 = windows.iter().map(|(_, r)| r.size.w * wscale(r)).sum();
        let ideal = total_w / num_rows as f64;
        let mut rows: Vec<Row> = Vec::new();
        let mut wi = 0;
        for i in 0..num_rows {
            let mut row = Row { idx: Vec::new(), full_w: 0.0, full_h: 0.0 };
            while wi < n {
                let r = &windows[sorted[wi]].1;
                let s = wscale(r);
                let (w, h) = (r.size.w * s, r.size.h * s);
                let keep = row.full_w + w <= ideal || ((1.0 - (row.full_w + w) / ideal).abs() < (1.0 - row.full_w / ideal).abs());
                if keep || i == num_rows - 1 || row.idx.is_empty() {
                    row.full_h = row.full_h.max(h);
                    row.idx.push(sorted[wi]);
                    row.full_w += w;
                    wi += 1;
                } else {
                    break;
                }
            }
            rows.push(row);
        }
        rows.retain(|r| !r.idx.is_empty());
        for row in &mut rows {
            row.idx.sort_by(|&a, &b| {
                let (ra, rb) = (&windows[a].1, &windows[b].1);
                (ra.loc.x + ra.size.w / 2.0).total_cmp(&(rb.loc.x + rb.size.w / 2.0))
            });
        }
        let grid_w = rows.iter().map(|r| r.full_w).fold(0.0, f64::max);
        let grid_h: f64 = rows.iter().map(|r| r.full_h).sum();
        let max_cols = rows.iter().map(|r| r.idx.len()).max().unwrap_or(1);
        (rows, grid_w, grid_h, max_cols)
    };
    let scale_space = |grid_w: f64, grid_h: f64, max_cols: usize, num_rows: usize| {
        let hs = (max_cols as f64 - 1.0) * SPACING;
        let vs = (num_rows as f64 - 1.0) * SPACING;
        let scale = ((area.size.w - hs) / grid_w).min((area.size.h - vs) / grid_h).min(MAX_SCALE);
        let space = ((grid_w * scale + hs) * (grid_h * scale + vs)) / (area.size.w * area.size.h);
        (scale, space)
    };
    // More rows while the result gets better (GNOME's _isBetterScaleAndSpace).
    let mut best = layout(1);
    let (mut best_scale, mut best_space) = scale_space(best.1, best.2, best.3, best.0.len());
    for num_rows in 2..=n {
        let l = layout(num_rows);
        let (scale, space) = scale_space(l.1, l.2, l.3, l.0.len());
        let better = if scale > best_scale && space > best_space {
            true
        } else if scale < best_scale && space < best_space {
            false
        } else {
            (scale - best_scale) * 1.0 + (space - best_space) * 0.1 > 0.0
        };
        if !better {
            break;
        }
        best = l;
        best_scale = scale;
        best_space = space;
    }
    let (rows, _, _, _) = best;
    let scale = best_scale;
    // Slots (GNOME's computeWindowSlots).
    let heights: Vec<f64> = rows.iter().map(|r| r.full_h * scale).collect();
    let widths: Vec<f64> = rows.iter().map(|r| r.full_w * scale + (r.idx.len() as f64 - 1.0) * SPACING).collect();
    let h_no_spacing: f64 = heights.iter().sum();
    let v_spacing = (rows.len() as f64 - 1.0) * SPACING;
    let add_v = ((area.size.h - v_spacing) / h_no_spacing).min(1.0);
    // A row too wide for the area shrinks a little more (the block is centred below, which
    // stands in for GNOME's compensation).
    let extra: Vec<f64> = rows
        .iter()
        .enumerate()
        .map(|(i, row)| {
            let hsp = (row.idx.len() as f64 - 1.0) * SPACING;
            (((area.size.w - hsp) / (widths[i] - hsp)).min(1.0)).min(add_v)
        })
        .collect();
    let total_h: f64 = heights.iter().zip(&extra).map(|(h, e)| h * e).sum::<f64>() + v_spacing;
    let mut y = area.loc.y + ((area.size.h - total_h).max(0.0)) / 2.0;
    let mut out = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let hsp = (row.idx.len() as f64 - 1.0) * SPACING;
        let w_no = widths[i] - hsp;
        let mut x = area.loc.x + ((area.size.w - (w_no * extra[i] + hsp)).max(0.0)) / 2.0;
        let row_h = heights[i] * extra[i];
        for &wi in &row.idx {
            let (w, r) = &windows[wi];
            let s = scale * wscale(r) * extra[i];
            let (cell_w, cell_h) = (r.size.w * s, r.size.h * s);
            let s2 = s.min(MAX_SCALE);
            let (cw, ch) = (r.size.w * s2, r.size.h * s2);
            let cx = x + (cell_w - cw) / 2.0;
            // Bottom-aligned in its row (and the smaller-than-cell clone centred in its cell).
            let cy = y + row_h - cell_h + (cell_h - ch) / 2.0;
            out.push((w.clone(), Rectangle::new((cx.round(), cy.round()).into(), (cw.round(), ch.round()).into())));
            x += cell_w + SPACING;
        }
        y += row_h + SPACING;
    }
    out
}
