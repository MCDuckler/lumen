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
        if let Err(e) = c.spawn() {
            tracing::warn!("spawn {cmd}: {e}");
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

/// Mission Control / Activities: every window tiled at once. Driven by a spring, so it can be
/// reversed half-way without a jolt: position and speed carry over.
pub struct Overview {
    /// Going away (true) or coming in.
    pub closing: bool,
    x: std::cell::Cell<f64>,
    v: std::cell::Cell<f64>,
    last: std::cell::Cell<std::time::Instant>,
}

/// Spring of the overview: settles in about 0.4 s with a whisper of overshoot.
const OVERVIEW_OMEGA: f64 = 2.0 * std::f64::consts::PI / 0.5;
const OVERVIEW_ZETA: f64 = 0.8;

impl Overview {
    pub fn opening() -> Self {
        Overview { closing: false, x: 0.0.into(), v: 0.0.into(), last: std::time::Instant::now().into() }
    }

    fn target(&self) -> f64 {
        if self.closing {
            0.0
        } else {
            1.0
        }
    }

    /// Advances the spring to now (any number of calls per frame give the same answer).
    fn step(&self) {
        let now = std::time::Instant::now();
        let mut left = ((now - self.last.get()).as_secs_f64() / anim_slow()).min(0.1);
        self.last.set(now);
        let (mut x, mut v) = (self.x.get(), self.v.get());
        let (k, c) = (OVERVIEW_OMEGA * OVERVIEW_OMEGA, 2.0 * OVERVIEW_ZETA * OVERVIEW_OMEGA);
        let target = self.target();
        while left > 0.0 {
            let h = left.min(1.0 / 480.0);
            v += (k * (target - x) - c * v) * h;
            x += v * h;
            left -= h;
        }
        // Closing never overshoots past the desktop.
        if self.closing && x < 0.0 {
            x = 0.0;
            v = 0.0;
        }
        if (target - x).abs() < 0.0005 && v.abs() < 0.005 {
            x = target;
            v = 0.0;
        }
        self.x.set(x);
        self.v.set(v);
    }

    /// 0 = normal desktop, 1 = fully spread out.
    pub fn progress(&self) -> f64 {
        self.step();
        self.x.get()
    }

    pub fn moving(&self) -> bool {
        self.step();
        self.x.get() != self.target() || self.v.get() != 0.0
    }

    pub fn done_closing(&self) -> bool {
        self.closing && !self.moving()
    }

    /// Turn around, keeping position and speed.
    fn reverse(&mut self) {
        self.step();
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
        let pad = 40.0;
        let (aw, ah) = (area.size.w - 2.0 * pad, area.size.h - 2.0 * pad);
        // Columns that keep cells closest to the screen's shape.
        let cols = ((n as f64 * aw / ah).sqrt().round() as usize).clamp(1, n);
        let rows = n.div_ceil(cols);
        let gap = 28.0;
        let cw = (aw - gap * (cols as f64 - 1.0)) / cols as f64;
        let ch = (ah - gap * (rows as f64 - 1.0)) / rows as f64;
        let mut out = Vec::new();
        // Stable order: oldest window first (top-left), like macOS keeps positions.
        let mut sorted = windows.clone();
        sorted.sort_by_key(|w| win_state(w, |s| s.opened).map(|o| std::cmp::Reverse(o.elapsed())));
        for (i, w) in sorted.iter().enumerate() {
            let (r, c) = (i / cols, i % cols);
            // The last row is centred.
            let in_row = if r == rows - 1 { n - r * cols } else { cols };
            let row_w = in_row as f64 * cw + (in_row as f64 - 1.0) * gap;
            let x0 = area.loc.x + pad + (aw - row_w) / 2.0;
            let size = w.geometry().size.to_f64();
            let k = (cw / size.w).min(ch / size.h).min(1.0);
            let (sw, sh) = (size.w * k, size.h * k);
            let cx = x0 + c as f64 * (cw + gap) + cw / 2.0;
            let cy = area.loc.y + pad + r as f64 * (ch + gap) + ch / 2.0;
            out.push((w.clone(), Rectangle::new((cx - sw / 2.0, cy - sh / 2.0).into(), (sw, sh).into())));
        }
        // Back to stacking order for drawing.
        windows.iter().filter_map(|w| out.iter().find(|(x, _)| x == w).cloned()).collect()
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
