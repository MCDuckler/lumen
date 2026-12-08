//! XWayland: X11 apps (JetBrains IDEs, Steam, older toolkits) as ordinary windows.
//!
//! The X11 window manager runs on the event loop's data (`CalloopData`), so its handler lives
//! there and forwards to `Lumen`. X11 windows join the dock and menu bar once their wl_surface is
//! associated (`surface_associated`).

use std::os::unix::io::OwnedFd;

use smithay::{
    desktop::Window,
    reexports::{calloop::LoopHandle, wayland_server::protocol::wl_surface::WlSurface},
    utils::{Logical, Rectangle},
    wayland::{
        selection::{
            data_device::{
                clear_data_device_selection, current_data_device_selection_userdata,
                request_data_device_client_selection, set_data_device_selection,
            },
            primary_selection::{
                clear_primary_selection, current_primary_selection_userdata, request_primary_client_selection,
                set_primary_selection,
            },
            SelectionTarget,
        },
        xwayland_shell::{XWaylandShellHandler, XWaylandShellState},
    },
    xwayland::{
        xwm::{Reorder, ResizeEdge as X11ResizeEdge, XwmId},
        X11Surface, X11Wm, XWayland, XWaylandEvent, XwmHandler,
    },
};

use crate::{wm::win_state, CalloopData, Lumen};

pub struct XState {
    pub shell: XWaylandShellState,
    pub wm: Option<X11Wm>,
    pub display: Option<u32>,
}

impl XWaylandShellHandler for Lumen {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.x.shell
    }

    fn surface_associated(&mut self, _xwm: XwmId, surface: WlSurface, window: X11Surface) {
        if window.is_override_redirect() {
            return;
        }
        let (app_id, title) = x11_names(&window);
        self.shell_toplevel_added(&surface, app_id, title);
    }
}
smithay::delegate_xwayland_shell!(Lumen);

impl XWaylandShellHandler for CalloopData {
    fn xwayland_shell_state(&mut self) -> &mut XWaylandShellState {
        &mut self.state.x.shell
    }

    fn surface_associated(&mut self, xwm: XwmId, surface: WlSurface, window: X11Surface) {
        self.state.surface_associated(xwm, surface, window);
    }
}

/// App id for the dock and menu bar: WM_CLASS class, else instance, else the title.
fn x11_names(window: &X11Surface) -> (String, String) {
    let title = window.title();
    let app = [window.class(), window.instance(), title.clone()].into_iter().find(|s| !s.is_empty()).unwrap_or_default();
    (app, title)
}

fn find(state: &Lumen, window: &X11Surface) -> Option<Window> {
    state
        .space
        .elements()
        .chain(state.minimized.iter().map(|(w, _)| w))
        .find(|w| w.x11_surface() == Some(window))
        .cloned()
}

impl XwmHandler for Lumen {
    fn property_notify(&mut self, _xwm: XwmId, window: X11Surface, _property: smithay::xwayland::xwm::WmWindowProperty) {
        if window.is_override_redirect() {
            return;
        }
        if let Some(surface) = window.wl_surface() {
            if self.shell.toplevels.iter().any(|t| t.surface == surface) {
                let (app_id, title) = x11_names(&window);
                self.shell_toplevel_added(&surface, app_id, title);
            }
        }
    }

    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm {
        self.x.wm.as_mut().unwrap()
    }

    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {}
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {}

    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        let state = self;
        if window.set_mapped(true).is_err() {
            return;
        }
        tracing::info!("x11 map {:#x} {:?} {:?}", window.window_id(), window.class(), window.geometry());
        let elem = Window::new_x11_window(window.clone());
        let asked = window.geometry();
        let size = asked.size;
        // The display it asked to be on (games put themselves at a display's corner), else the first.
        let output = state
            .space
            .outputs()
            .find(|o| state.space.output_geometry(o).is_some_and(|g| g.contains(asked.loc)))
            .or_else(|| state.space.outputs().next())
            .cloned();
        // Full screen from the start: _NET_WM_STATE_FULLSCREEN set before mapping (SDL, Unity),
        // or as big as the display (games that size themselves to it without asking).
        let display = output.as_ref().and_then(|o| state.space.output_geometry(o));
        let full = window.is_fullscreen() || display.is_some_and(|g| size.w >= g.size.w && size.h >= g.size.h);
        let area = output.map(|o| state.usable_area(&o)).unwrap_or_default();
        let size = (size.w.min(area.size.w).max(1), size.h.min(area.size.h).max(1));
        let step = (state.mapped_count as i32) % 6;
        state.mapped_count += 1;
        let x = area.loc.x + (area.size.w - size.0).max(0) / 2 + step * 26;
        // Our title bar (if it gets one) sits above the window: keep it on screen.
        let tb = if !window.is_decorated() { crate::titlebar::HEIGHT as i32 } else { 0 };
        let size = (size.0, size.1.min(area.size.h - tb).max(1));
        let y = tb + area.loc.y + ((area.size.h - tb - size.1).max(0) as f64 * 0.38) as i32 + step * 26;
        let rect = Rectangle::<i32, Logical>::new((x, y).into(), size.into());
        let _ = window.configure(Some(rect));
        win_state(&elem, |s| {
            s.placed = true;
            s.opened = Some(std::time::Instant::now());
        });
        state.space.map_element(elem, rect.loc, true);
        if full {
            state.x11_set_tiled(&window, Tile::Fullscreen, true);
        }
        state.queue_redraw();
    }

    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let loc = window.geometry().loc;
        let elem = Window::new_x11_window(window);
        win_state(&elem, |s| s.placed = true);
        self.space.map_element(elem, loc, true);
        self.queue_redraw();
    }

    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        let state = self;
        if !window.is_override_redirect() {
            tracing::info!("x11 unmap {:#x} {:?}", window.window_id(), window.class());
        }
        let surface = window.wl_surface();
        let focused = surface.as_ref().is_some_and(|s| state.focused_surface().as_ref() == Some(s));
        if let Some(elem) = find(state, &window) {
            if !window.is_override_redirect() {
                state.snapshot_closing(&elem);
            }
            state.space.unmap_elem(&elem);
            state.minimized.retain(|(w, _)| w != &elem);
        }
        if !window.is_override_redirect() {
            let _ = window.set_mapped(false);
            if let Some(s) = &surface {
                state.shell_toplevel_destroyed(s);
            }
        }
        state.shell_prune_dead();
        if focused {
            state.focus_top_window();
        }
        state.queue_redraw();
    }

    fn destroyed_window(&mut self, _xwm: XwmId, _window: X11Surface) {
        self.shell_prune_dead();
    }

    fn configure_request(
        &mut self,
        _xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        _reorder: Option<Reorder>,
    ) {
        let mut geo = window.geometry();
        if let Some(w) = w {
            geo.size.w = w as i32;
        }
        if let Some(h) = h {
            geo.size.h = h as i32;
        }
        // Unmapped windows may place themselves; mapped ones keep where we put them.
        if find(self, &window).is_none() {
            if let Some(x) = x {
                geo.loc.x = x;
            }
            if let Some(y) = y {
                geo.loc.y = y;
            }
        }
        let _ = window.configure(geo);
    }

    fn configure_notify(&mut self, _xwm: XwmId, window: X11Surface, geometry: Rectangle<i32, Logical>, _above: Option<u32>) {
        if let Some(elem) = find(self, &window) {
            if self.space.element_location(&elem).is_some() {
                self.space.map_element(elem, geometry.loc, false);
                self.queue_redraw();
            }
        }
    }

    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_set_tiled(&window, Tile::Maximized, true);
    }

    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_set_tiled(&window, Tile::Maximized, false);
    }

    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_set_tiled(&window, Tile::Fullscreen, true);
    }

    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        self.x11_set_tiled(&window, Tile::Fullscreen, false);
    }

    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(s) = window.wl_surface() {
            self.minimize(&s);
        }
    }

    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        if let Some(s) = window.wl_surface() {
            self.unminimize(&s);
        }
    }

    /// `_NET_ACTIVE_WINDOW` from the app itself (a running PhotoCraft handed a file by a terminal
    /// link) or a pager: bring it back from the dock if minimised, raise it and focus it.
    fn active_window_request(&mut self, _xwm: XwmId, window: X11Surface, source: u32) {
        tracing::info!(
            "x11 activate {:#x} {:?} source {source}, known {}",
            window.window_id(),
            window.class(),
            find(self, &window).is_some()
        );
        if let Some(s) = window.wl_surface() {
            self.unminimize(&s);
        }
        if let Some(elem) = find(self, &window) {
            self.focus_window(&elem);
        }
    }

    fn resize_request(&mut self, _xwm: XwmId, window: X11Surface, _button: u32, edges: X11ResizeEdge) {
        let state = self;
        let pointer = state.seat.get_pointer().unwrap();
        let Some(start_data) = pointer.grab_start_data() else {
            return;
        };
        let Some(elem) = find(state, &window) else {
            return;
        };
        let Some(loc) = state.space.element_location(&elem) else {
            return;
        };
        let initial = smithay::utils::Rectangle::new(loc, window.geometry().size);
        let grab = crate::grabs::X11ResizeGrab { start_data, window: elem, x11: window, edges, initial };
        pointer.set_grab(state, grab, smithay::utils::SERIAL_COUNTER.next_serial(), smithay::input::pointer::Focus::Clear);
    }

    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, button: u32) {
        let state = self;
        let pointer = state.seat.get_pointer().unwrap();
        let Some(start_data) = pointer.grab_start_data() else {
            return;
        };
        let Some(elem) = find(state, &window) else {
            return;
        };
        let Some(loc) = state.space.element_location(&elem) else {
            return;
        };
        let _ = button;
        let grab = crate::grabs::MoveSurfaceGrab::new(start_data, elem, loc);
        pointer.set_grab(state, grab, smithay::utils::SERIAL_COUNTER.next_serial(), smithay::input::pointer::Focus::Clear);
    }

    fn allow_selection_access(&mut self, xwm: XwmId, _selection: SelectionTarget) -> bool {
        // Only the focused X11 client may read the clipboard.
        let keyboard = self.seat.get_keyboard().unwrap();
        matches!(keyboard.current_focus(), Some(crate::focus::KbFocus::X11(x)) if x.xwm_id() == Some(xwm))
    }

    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        let seat = &self.seat;
        let r = match selection {
            SelectionTarget::Clipboard => request_data_device_client_selection(seat, mime_type, fd).map_err(|e| e.to_string()),
            SelectionTarget::Primary => request_primary_client_selection(seat, mime_type, fd).map_err(|e| e.to_string()),
        };
        if let Err(e) = r {
            tracing::warn!("X11 selection request: {e}");
        }
    }

    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        let dh = &self.display_handle;
        match selection {
            SelectionTarget::Clipboard => set_data_device_selection(dh, &self.seat, mime_types, ()),
            SelectionTarget::Primary => set_primary_selection(dh, &self.seat, mime_types, ()),
        }
    }

    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        let dh = &self.display_handle;
        let seat = &self.seat;
        match selection {
            SelectionTarget::Clipboard => {
                if current_data_device_selection_userdata(seat).is_some() {
                    clear_data_device_selection(dh, seat)
                }
            }
            SelectionTarget::Primary => {
                if current_primary_selection_userdata(seat).is_some() {
                    clear_primary_selection(dh, seat)
                }
            }
        }
    }
}

impl XwmHandler for CalloopData {
    fn property_notify(&mut self, xwm: XwmId, window: X11Surface, property: smithay::xwayland::xwm::WmWindowProperty) {
        XwmHandler::property_notify(&mut self.state, xwm, window, property)
    }

    fn configure_request(
        &mut self,
        xwm: XwmId,
        window: X11Surface,
        x: Option<i32>,
        y: Option<i32>,
        w: Option<u32>,
        h: Option<u32>,
        reorder: Option<Reorder>,
    ) {
        XwmHandler::configure_request(&mut self.state, xwm, window, x, y, w, h, reorder)
    }

    fn xwm_state(&mut self, _xwm: XwmId) -> &mut X11Wm  {
        XwmHandler::xwm_state(&mut self.state, _xwm)
    }
    fn new_window(&mut self, _xwm: XwmId, _window: X11Surface) {
        XwmHandler::new_window(&mut self.state, _xwm, _window)
    }
    fn new_override_redirect_window(&mut self, _xwm: XwmId, _window: X11Surface) {
        XwmHandler::new_override_redirect_window(&mut self.state, _xwm, _window)
    }
    fn map_window_request(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::map_window_request(&mut self.state, _xwm, window)
    }
    fn mapped_override_redirect_window(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::mapped_override_redirect_window(&mut self.state, _xwm, window)
    }
    fn unmapped_window(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::unmapped_window(&mut self.state, _xwm, window)
    }
    fn destroyed_window(&mut self, _xwm: XwmId, _window: X11Surface) {
        XwmHandler::destroyed_window(&mut self.state, _xwm, _window)
    }
    fn configure_notify(&mut self, _xwm: XwmId, window: X11Surface, geometry: Rectangle<i32, Logical>, _above: Option<u32>) {
        XwmHandler::configure_notify(&mut self.state, _xwm, window, geometry, _above)
    }
    fn maximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::maximize_request(&mut self.state, _xwm, window)
    }
    fn unmaximize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::unmaximize_request(&mut self.state, _xwm, window)
    }
    fn fullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::fullscreen_request(&mut self.state, _xwm, window)
    }
    fn unfullscreen_request(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::unfullscreen_request(&mut self.state, _xwm, window)
    }
    fn minimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::minimize_request(&mut self.state, _xwm, window)
    }
    fn unminimize_request(&mut self, _xwm: XwmId, window: X11Surface) {
        XwmHandler::unminimize_request(&mut self.state, _xwm, window)
    }
    fn active_window_request(&mut self, _xwm: XwmId, window: X11Surface, source: u32) {
        XwmHandler::active_window_request(&mut self.state, _xwm, window, source)
    }
    fn resize_request(&mut self, _xwm: XwmId, _window: X11Surface, _button: u32, _edges: X11ResizeEdge) {
        XwmHandler::resize_request(&mut self.state, _xwm, _window, _button, _edges)
    }
    fn move_request(&mut self, _xwm: XwmId, window: X11Surface, button: u32) {
        XwmHandler::move_request(&mut self.state, _xwm, window, button)
    }
    fn allow_selection_access(&mut self, xwm: XwmId, _selection: SelectionTarget) -> bool  {
        XwmHandler::allow_selection_access(&mut self.state, xwm, _selection)
    }
    fn send_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_type: String, fd: OwnedFd) {
        XwmHandler::send_selection(&mut self.state, _xwm, selection, mime_type, fd)
    }
    fn new_selection(&mut self, _xwm: XwmId, selection: SelectionTarget, mime_types: Vec<String>) {
        XwmHandler::new_selection(&mut self.state, _xwm, selection, mime_types)
    }
    fn cleared_selection(&mut self, _xwm: XwmId, selection: SelectionTarget) {
        XwmHandler::cleared_selection(&mut self.state, _xwm, selection)
    }
}

#[derive(Clone, Copy, PartialEq)]
pub enum Tile {
    Maximized,
    Fullscreen,
}

impl Lumen {
    pub fn x11_set_tiled(&mut self, window: &X11Surface, tile: Tile, on: bool) {
        let Some(elem) = find(self, window) else {
            return;
        };
        // the display the window is on (a game full screen on the second monitor)
        let Some(output) = self.output_for(&elem) else {
            return;
        };
        let current = Rectangle::new(self.space.element_location(&elem).unwrap_or_default(), window.geometry().size);
        if on {
            let target = match tile {
                Tile::Fullscreen => self.space.output_geometry(&output).unwrap_or_default(),
                Tile::Maximized => {
                    // Leave room for the title bar we draw.
                    let mut a = self.zoom_area(&output);
                    if !window.is_decorated() {
                        let tb = crate::titlebar::HEIGHT as i32;
                        a.loc.y += tb;
                        a.size.h -= tb;
                    }
                    a
                }
            };
            win_state(&elem, |s| {
                if s.restore.is_none() {
                    s.restore = Some(current);
                }
            });
            let _ = match tile {
                Tile::Fullscreen => window.set_fullscreen(true),
                Tile::Maximized => window.set_maximized(true),
            };
            let _ = window.configure(target);
            self.space.map_element(elem, target.loc, true);
        } else {
            let _ = match tile {
                Tile::Fullscreen => window.set_fullscreen(false),
                Tile::Maximized => window.set_maximized(false),
            };
            if let Some(r) = win_state(&elem, |s| s.restore.take()) {
                let _ = window.configure(r);
                self.space.map_element(elem, r.loc, true);
            }
        }
        self.queue_redraw();
    }
}

/// Starts Xwayland; once it is up, `then` runs (spawning clients, so they get `DISPLAY`).
pub fn start(handle: &LoopHandle<'static, CalloopData>, data: &mut CalloopData, then: impl FnOnce(&mut CalloopData, Option<u32>) + 'static) {
    let spawned = XWayland::spawn(
        &data.display_handle,
        None,
        std::iter::empty::<(String, String)>(),
        true,
        std::process::Stdio::null(),
        std::process::Stdio::null(),
        |_| (),
    );
    let (xwayland, client) = match spawned {
        Ok(x) => x,
        Err(e) => {
            tracing::warn!("Xwayland did not start: {e}");
            then(data, None);
            return;
        }
    };
    let loop_handle = handle.clone();
    let mut then = Some(then);
    let r = handle.insert_source(xwayland, move |event, _, data: &mut CalloopData| match event {
        XWaylandEvent::Ready { x11_socket, display_number } => {
            match X11Wm::start_wm(loop_handle.clone(), x11_socket, client.clone()) {
                Ok(wm) => {
                    tracing::info!("Xwayland ready on DISPLAY=:{display_number}");
                    data.state.x.wm = Some(wm);
                    data.state.x.display = Some(display_number);
                }
                Err(e) => tracing::warn!("X11 window manager: {e}"),
            }
            if let Some(f) = then.take() {
                f(data, Some(display_number));
            }
        }
        XWaylandEvent::Error => {
            tracing::warn!("Xwayland failed to start");
            if let Some(f) = then.take() {
                f(data, None);
            }
        }
    });
    if let Err(e) = r {
        tracing::warn!("Xwayland source: {e}");
    }
}
