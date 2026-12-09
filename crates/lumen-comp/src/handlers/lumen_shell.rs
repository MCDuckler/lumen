//! lumen-shell-v1: glass regions on client surfaces, and shell state for the menu bar and dock.

use std::sync::Mutex;

use lumen_protocols::server::{
    lumen_glass_manager_v1::{self, LumenGlassManagerV1},
    lumen_glass_v1::{self, LumenGlassV1, Material as WireMaterial},
    lumen_shell_v1::{self, LumenShellV1},
};
use smithay::{
    desktop::Window,
    reexports::wayland_server::{
        backend::ClientId, protocol::wl_surface::WlSurface, Client, DataInit, Dispatch, DisplayHandle,
        GlobalDispatch, New, Resource,
    },

    wayland::{compositor::with_states, shell::xdg::XdgToplevelSurfaceData},
};

use crate::{glass::Material, Lumen};

/// One glass region as the client declared it: surface-local logical px.
#[derive(Debug, Clone, Copy)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub radius: u32,
    pub material: Material,
    /// 0..1 (v3 set_region_alpha).
    pub alpha: f32,
    /// v7 set_region_state: hover 0..1, press 0..1, light point (logical px from the
    /// region's top-left corner).
    pub interact: [f32; 4],
    /// v8 set_region_group: regions with the same non-zero group melt together.
    pub group: u32,
    /// v8 set_region_shimmer: release band progress 0..1 (0 = none).
    pub shimmer: f32,
}

#[derive(Debug, Default)]
pub struct GlassState {
    attached: bool,
    /// The client's object, to tell it how bright the backdrop is (v2).
    resource: Option<LumenGlassV1>,
    /// Last brightness sent.
    luma: Option<u8>,
    dirty: bool,
    pending: Vec<Region>,
    pub current: Vec<Region>,
}

fn glass_state<T>(surface: &WlSurface, f: impl FnOnce(&mut GlassState) -> T) -> T {
    with_states(surface, |states| {
        states.data_map.insert_if_missing_threadsafe(|| Mutex::new(GlassState::default()));
        let mut state = states.data_map.get::<Mutex<GlassState>>().unwrap().lock().unwrap();
        f(&mut state)
    })
}

/// Tells `surface`'s client how bright its backdrop is, when that changed noticeably.
pub fn send_backdrop(surface: &WlSurface, luma: u8) {
    glass_state(surface, |g| {
        if g.luma.is_some_and(|l| (l as i32 - luma as i32).abs() < 10) {
            return;
        }
        if let Some(r) = g.resource.as_ref().filter(|r| r.version() >= 2) {
            r.backdrop(luma as u32);
            g.luma = Some(luma);
        }
    });
}

/// The glass regions in effect on `surface`.
pub fn current_regions(surface: &WlSurface) -> Vec<Region> {
    with_states(surface, |states| {
        states
            .data_map
            .get::<Mutex<GlassState>>()
            .map(|s| s.lock().unwrap().current.clone())
            .unwrap_or_default()
    })
}

/// The glass regions in effect, read from a surface's states (inside with_states/tree walks).
pub fn regions_in(states: &smithay::wayland::compositor::SurfaceData) -> Vec<Region> {
    states.data_map.get::<Mutex<GlassState>>().map(|s| s.lock().unwrap().current.clone()).unwrap_or_default()
}

/// Called from wl_surface.commit: pending regions take effect.
pub fn commit(surface: &WlSurface) {
    let has = with_states(surface, |states| states.data_map.get::<Mutex<GlassState>>().is_some());
    if has {
        glass_state(surface, |g| {
            if g.dirty {
                g.current = g.pending.clone();
                g.dirty = false;
            }
        });
    }
}

pub fn init_globals(dh: &DisplayHandle) {
    dh.create_global::<Lumen, LumenGlassManagerV1, ()>(8, ());
    dh.create_global::<Lumen, LumenShellV1, ()>(3, ());
}

impl GlobalDispatch<LumenGlassManagerV1, ()> for Lumen {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<LumenGlassManagerV1>, _: &(), init: &mut DataInit<'_, Self>) {
        init.init(resource, ());
    }
}

impl Dispatch<LumenGlassManagerV1, ()> for Lumen {
    fn request(
        _: &mut Self,
        _: &Client,
        resource: &LumenGlassManagerV1,
        request: lumen_glass_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        match request {
            lumen_glass_manager_v1::Request::GetGlass { id, surface } => {
                let had = glass_state(&surface, |g| std::mem::replace(&mut g.attached, true));
                if had {
                    resource.post_error(lumen_glass_manager_v1::Error::AlreadyHasGlass, "surface already has a lumen_glass_v1");
                    return;
                }
                let glass = init.init(id, surface.clone());
                glass_state(&surface, |g| g.resource = Some(glass));
            }
            lumen_glass_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

fn material_of(m: smithay::reexports::wayland_server::WEnum<WireMaterial>) -> Material {
    match m.into_result() {
        Ok(WireMaterial::Bar) => Material::BAR,
        Ok(WireMaterial::Clear) => Material::CLEAR,
        Ok(WireMaterial::Button) => Material::BUTTON,
        Ok(WireMaterial::Panel) => Material::PANEL,
        Ok(WireMaterial::Sidebar) => Material::SIDEBAR,
        Ok(WireMaterial::Window) => Material::WINDOW,
        Ok(WireMaterial::Flat) => Material::FLAT,
        Ok(WireMaterial::Control) => Material::CONTROL,
        _ => Material::SLAB,
    }
}

impl Dispatch<LumenGlassV1, WlSurface> for Lumen {
    fn request(
        _: &mut Self,
        _: &Client,
        _: &LumenGlassV1,
        request: lumen_glass_v1::Request,
        surface: &WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            lumen_glass_v1::Request::Clear => glass_state(surface, |g| {
                g.pending.clear();
                g.dirty = true;
            }),
            lumen_glass_v1::Request::AddMaterialRegion { region, material } => {
                let material = material_of(material);
                let rects: Vec<_> = smithay::wayland::compositor::get_region_attributes(&region)
                    .rects
                    .into_iter()
                    .filter(|(k, _)| matches!(k, smithay::wayland::compositor::RectangleKind::Add))
                    .map(|(_, r)| r)
                    .collect();
                let pieces = crate::handlers::background_effect::pieces(&rects);
                glass_state(surface, |g| {
                    for (r, radius) in pieces {
                        g.pending.push(Region { x: r.loc.x, y: r.loc.y, w: r.size.w, h: r.size.h, radius: radius.max(0) as u32, material, alpha: 1.0, interact: [0.0; 4], group: 0, shimmer: 0.0 });
                    }
                    g.dirty = true;
                });
            }
            lumen_glass_v1::Request::AddRegion { x, y, width, height, radius, material } => {
                let material = material_of(material);
                glass_state(surface, |g| {
                    g.pending.push(Region { x, y, w: width.max(0), h: height.max(0), radius, material, alpha: 1.0, interact: [0.0; 4], group: 0, shimmer: 0.0 });
                    g.dirty = true;
                });
            }
            lumen_glass_v1::Request::SetRegionAlpha { alpha } => glass_state(surface, |g| {
                if let Some(r) = g.pending.last_mut() {
                    r.alpha = (alpha.min(1000) as f32) / 1000.0;
                    g.dirty = true;
                }
            }),
            lumen_glass_v1::Request::SetRegionState { hover, press, light_x, light_y } => glass_state(surface, |g| {
                if let Some(r) = g.pending.last_mut() {
                    r.interact = [(hover.min(1000) as f32) / 1000.0, (press.min(1000) as f32) / 1000.0, light_x as f32, light_y as f32];
                    g.dirty = true;
                }
            }),
            lumen_glass_v1::Request::SetRegionGroup { group } => glass_state(surface, |g| {
                if let Some(r) = g.pending.last_mut() {
                    r.group = group;
                    g.dirty = true;
                }
            }),
            lumen_glass_v1::Request::SetRegionShimmer { progress } => glass_state(surface, |g| {
                if let Some(r) = g.pending.last_mut() {
                    r.shimmer = (progress.min(1000) as f32) / 1000.0;
                    g.dirty = true;
                }
            }),
            lumen_glass_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(_: &mut Self, _: ClientId, _: &LumenGlassV1, surface: &WlSurface) {
        if surface.is_alive() {
            glass_state(surface, |g| *g = GlassState::default());
        }
    }
}

//
// Shell state.
//

#[derive(Debug, Clone)]
pub struct Toplevel {
    pub id: u32,
    pub surface: WlSurface,
    pub app_id: String,
    pub title: String,
    /// Its dock icon: the dock's surface and the rect in that surface.
    pub icon: Option<(WlSurface, smithay::utils::Rectangle<i32, smithay::utils::Logical>)>,
}

#[derive(Debug, Default)]
pub struct ShellState {
    pub clients: Vec<LumenShellV1>,
    pub toplevels: Vec<Toplevel>,
    pub active: u32,
    next_id: u32,
}

fn app_id_and_title(surface: &WlSurface) -> (String, String) {
    with_states(surface, |states| {
        states
            .data_map
            .get::<XdgToplevelSurfaceData>()
            .map(|d| {
                let d = d.lock().unwrap();
                (d.app_id.clone().unwrap_or_default(), d.title.clone().unwrap_or_default())
            })
            .unwrap_or_default()
    })
}

impl Lumen {
    /// After a toplevel commit: announce it, or its new app id/title.
    pub fn shell_toplevel_commit(&mut self, surface: &WlSurface) {
        let (app_id, title) = app_id_and_title(surface);
        self.shell_toplevel_added(surface, app_id, title);
    }

    /// Registers a window (or updates its app id and title); a new one gets focus.
    pub fn shell_toplevel_added(&mut self, surface: &WlSurface, app_id: String, title: String) {
        let shell = &mut self.shell;
        if let Some(t) = shell.toplevels.iter_mut().find(|t| &t.surface == surface) {
            if t.app_id != app_id || t.title != title {
                t.app_id = app_id;
                t.title = title;
                for c in &shell.clients {
                    c.toplevel_changed(t.id, t.app_id.clone(), t.title.clone());
                }
            }
            return;
        }
        shell.next_id += 1;
        let t = Toplevel { id: shell.next_id, surface: surface.clone(), app_id, title, icon: None };
        for c in &shell.clients {
            c.toplevel_added(t.id, t.app_id.clone(), t.title.clone());
        }
        let id = t.id;
        shell.toplevels.push(t);
        // A new window comes to the front with focus, as on macOS.
        self.shell_activate(id);
    }

    /// Forgets windows whose surface died without an unmap we saw.
    pub fn shell_prune_dead(&mut self) {
        use smithay::utils::IsAlive;
        let dead: Vec<WlSurface> = self.shell.toplevels.iter().filter(|t| !t.surface.alive()).map(|t| t.surface.clone()).collect();
        for s in dead {
            self.shell_toplevel_destroyed(&s);
        }
    }

    pub fn shell_toplevel_destroyed(&mut self, surface: &WlSurface) {
        let shell = &mut self.shell;
        if let Some(i) = shell.toplevels.iter().position(|t| &t.surface == surface) {
            let t = shell.toplevels.remove(i);
            for c in &shell.clients {
                c.toplevel_removed(t.id);
            }
            if shell.active == t.id {
                self.shell_set_active(None);
            }
        }
    }

    pub fn shell_set_active(&mut self, focused: Option<&WlSurface>) {
        let shell = &mut self.shell;
        // Focus on a shell surface (a menu, the search field) keeps the app in the menu bar,
        // as on macOS; only a window, or nothing at all, changes it.
        let id = match focused {
            Some(s) => match shell.toplevels.iter().find(|t| &t.surface == s) {
                Some(t) => t.id,
                None if shell.toplevels.iter().any(|t| t.id == shell.active) => return,
                None => 0,
            },
            None => 0,
        };
        if id != shell.active {
            shell.active = id;
            for c in &shell.clients {
                c.active(id);
            }
        }
    }

    /// A menu-bar command for window `id`.
    pub fn window_action(&mut self, id: u32, action: lumen_shell_v1::Action) {
        use lumen_shell_v1::Action as A;
        let Some(t) = self.shell.toplevels.iter().find(|t| t.id == id) else {
            return;
        };
        let surface = t.surface.clone();
        let app = t.app_id.clone();
        let same: Vec<(u32, WlSurface)> = self.shell.toplevels.iter().filter(|t| t.app_id == app).map(|t| (t.id, t.surface.clone())).collect();
        let window = self.window_for(&surface);
        // Edit commands: the shortcut every toolkit knows (evdev codes).
        let keys: Option<&[u32]> = match action {
            A::Undo => Some(&[29, 44]),
            A::Redo => Some(&[29, 42, 44]),
            A::Cut => Some(&[29, 45]),
            A::Copy => Some(&[29, 46]),
            A::Paste => Some(&[29, 47]),
            A::SelectAll => Some(&[29, 30]),
            A::Find => Some(&[29, 33]),
            A::NewTab => Some(&[29, 20]),
            _ => None,
        };
        // Terminals take Ctrl+C as "interrupt": their copy and paste carry Shift.
        let terminal = ["alacritty", "terminal", "kitty", "foot", "konsole", "ptyxis", "console", "wezterm", "ghostty", "xterm"]
            .iter()
            .any(|t| app.to_lowercase().contains(t));
        let shifted: Vec<u32>;
        let keys = match (keys, terminal, action) {
            (Some(k), true, A::Copy | A::Paste | A::Cut | A::SelectAll | A::Find | A::NewTab) => {
                shifted = [&[29, 42][..], &k[1..]].concat();
                Some(&shifted[..])
            }
            (k, _, _) => k,
        };
        if let Some(keys) = keys {
            self.shell_activate(id);
            if let Some(w) = &window {
                self.focus_window(w);
            }
            self.send_keys(keys);
            return;
        }
        match action {
            A::Close => {
                if let Some(w) = &window {
                    if let Some(t) = w.toplevel() {
                        t.send_close();
                    } else if let Some(x) = w.x11_surface() {
                        let _ = x.close();
                    }
                }
            }
            A::Minimize => self.minimize(&surface),
            A::Zoom | A::Fullscreen => {
                use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
                if let Some(w) = &window {
                    if let Some(x) = w.x11_surface().cloned() {
                        let (tile, on) = if action == A::Zoom {
                            (crate::xwayland::Tile::Maximized, !x.is_maximized())
                        } else {
                            (crate::xwayland::Tile::Fullscreen, !x.is_fullscreen())
                        };
                        self.x11_set_tiled(&x, tile, on);
                    } else if let Some(t) = w.toplevel() {
                        let st = t.current_state().states;
                        if action == A::Zoom {
                            self.set_maximized(&surface, !st.contains(State::Maximized));
                        } else {
                            self.set_fullscreen(&surface, !st.contains(State::Fullscreen));
                        }
                    }
                }
            }
            A::HideApp => {
                for (_, s) in &same {
                    self.minimize(s);
                }
            }
            A::QuitApp => {
                for (_, s) in &same {
                    if let Some(w) = self.window_for(s) {
                        if let Some(t) = w.toplevel() {
                            t.send_close();
                        } else if let Some(x) = w.x11_surface() {
                            let _ = x.close();
                        }
                    }
                }
            }
            A::Front => {
                for (other, _) in same.iter().filter(|(i, _)| *i != id) {
                    self.shell_activate(*other);
                }
                self.shell_activate(id);
            }
            _ => {}
        }
        self.queue_redraw();
    }

    /// Presses and releases `keys` (evdev codes, in order) on the focused client.
    pub fn send_keys(&mut self, keys: &[u32]) {
        use smithay::backend::input::KeyState;
        let Some(kb) = self.seat.get_keyboard() else {
            return;
        };
        let time = (self.start_time.elapsed().as_millis() & 0xffff_ffff) as u32;
        // A held Super (Super+C as Cmd+C) is let go around the shortcut, so the app sees plain
        // Ctrl+C, then pressed again to match the real key.
        let held: Vec<u32> = kb.pressed_keys().iter().map(|k| k.raw() - 8).filter(|k| *k == 125 || *k == 126).collect();
        let mut seq: Vec<(u32, KeyState)> = held.iter().map(|k| (*k, KeyState::Released)).collect();
        seq.extend(keys.iter().map(|k| (*k, KeyState::Pressed)));
        seq.extend(keys.iter().rev().map(|k| (*k, KeyState::Released)));
        seq.extend(held.iter().map(|k| (*k, KeyState::Pressed)));
        for (k, state) in seq {
            let serial = smithay::utils::SERIAL_COUNTER.next_serial();
            kb.input::<(), _>(self, (k + 8).into(), state, serial, time, |_, _, _| smithay::input::keyboard::FilterResult::Forward);
        }
    }

    pub fn shell_activate(&mut self, id: u32) {
        let Some(surface) = self.shell.toplevels.iter().find(|t| t.id == id).map(|t| t.surface.clone()) else {
            return;
        };
        self.unminimize(&surface);
        let window: Option<Window> = self.window_for(&surface);
        if let Some(window) = window {
            self.focus_window(&window);
        } else {
            let app = self.shell.toplevels.iter().find(|t| t.id == id).map(|t| t.app_id.clone());
            tracing::warn!("activate toplevel {id} {app:?}: listed but no window in the space");
        }
    }
}

impl GlobalDispatch<LumenShellV1, ()> for Lumen {
    fn bind(state: &mut Self, _: &DisplayHandle, _: &Client, resource: New<LumenShellV1>, _: &(), init: &mut DataInit<'_, Self>) {
        let shell = init.init(resource, ());
        for t in &state.shell.toplevels {
            shell.toplevel_added(t.id, t.app_id.clone(), t.title.clone());
        }
        shell.active(state.shell.active);
        state.shell.clients.push(shell);
    }
}

impl Dispatch<LumenShellV1, ()> for Lumen {
    fn request(
        state: &mut Self,
        _: &Client,
        _: &LumenShellV1,
        request: lumen_shell_v1::Request,
        _: &(),
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            lumen_shell_v1::Request::Activate { id } => state.shell_activate(id),
            lumen_shell_v1::Request::WindowAction { id, action } => {
                if let wayland_server::WEnum::Value(a) = action {
                    state.window_action(id, a);
                }
            }
            lumen_shell_v1::Request::SetIconRect { surface, id, x, y, width, height } => {
                if let Some(t) = state.shell.toplevels.iter_mut().find(|t| t.id == id) {
                    t.icon = (width > 0 && height > 0).then(|| (surface, smithay::utils::Rectangle::new((x, y).into(), (width, height).into())));
                }
            }
            lumen_shell_v1::Request::Destroy => {}
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, resource: &LumenShellV1, _: &()) {
        state.shell.clients.retain(|c| c != resource);
    }
}
