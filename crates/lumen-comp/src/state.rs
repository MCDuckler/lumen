use std::{ffi::OsString, path::PathBuf, sync::Arc};

use smithay::{
    desktop::{layer_map_for_output, PopupManager, Space, Window, WindowSurfaceType},
    input::{Seat, SeatState},
    reexports::{
        calloop::{generic::Generic, EventLoop, Interest, LoopSignal, Mode, PostAction},
        wayland_server::{
            backend::{ClientData, ClientId, DisconnectReason},
            protocol::wl_surface::WlSurface,
            Display, DisplayHandle,
        },
    },
    utils::{Logical, Point},
    wayland::{
        compositor::{CompositorClientState, CompositorState},
        dmabuf::{DmabufGlobal, DmabufState},
        output::OutputManagerState,
        selection::data_device::DataDeviceState,
        shell::{
            wlr_layer::{Layer, WlrLayerShellState},
            xdg::XdgShellState,
        },
        shm::ShmState,
        socket::ListeningSocketSource,
    },
};

use crate::CalloopData;

/// What the command line asked for.
use smithay::utils::Rectangle;

#[derive(Debug, Clone, Default)]
pub struct Config {
    pub wallpaper: Option<PathBuf>,
    /// Draw a built-in glass menu bar and dock slab where no client provides one (milestone 1).
    pub demo: bool,
    /// Blur passes; the frost is roughly 2^passes px.
    pub blur_passes: usize,
    /// Lock after this many seconds without input; 0 = never.
    pub idle_lock_secs: u64,
}

pub struct Lumen {
    pub start_time: std::time::Instant,
    pub socket_name: OsString,
    pub display_handle: DisplayHandle,
    pub config: Config,

    pub space: Space<Window>,
    pub loop_signal: LoopSignal,

    // Smithay State
    pub compositor_state: CompositorState,
    pub xdg_shell_state: XdgShellState,
    pub layer_shell_state: WlrLayerShellState,
    pub shm_state: ShmState,
    pub dmabuf_state: DmabufState,
    pub dmabuf_global: Option<DmabufGlobal>,
    pub output_manager_state: OutputManagerState,
    pub seat_state: SeatState<Lumen>,
    pub data_device_state: DataDeviceState,
    pub popups: PopupManager,

    pub seat: Seat<Self>,
    pub shell: crate::handlers::lumen_shell::ShellState,
    pub protocols: crate::handlers::protocols::Protocols,
    pub x: crate::xwayland::XState,
    /// Set by the renderer while an animation runs: keep drawing frames.
    pub animating: std::cell::Cell<bool>,
    /// LUMEN_PROFILE: commits per client ("app_id" or layer namespace) and frames drawn for an
    /// animation, since the last profile line.
    pub commit_stats: Option<std::collections::HashMap<String, u32>>,
    pub anim_frames: u32,
    pub cursor_frames: u32,
    /// The renderer's context, to take textures out of surface state (close animation).
    pub render_ctx: Option<smithay::backend::renderer::ContextId<smithay::backend::renderer::gles::GlesTexture>>,
    /// Windows that just closed, fading out.
    pub closing: std::cell::RefCell<Vec<crate::closing::Closing>>,
    /// Minimised windows and where they were.
    pub minimized: Vec<(Window, Point<i32, Logical>)>,
    /// Super+D: the windows it put away (bottom to top), to bring back on the next press.
    pub desktop_shown: Vec<smithay::reexports::wayland_server::protocol::wl_surface::WlSurface>,
    /// Windows mapped so far, for cascading new ones.
    pub mapped_count: i32,

    /// What the pointer should look like (set by clients).
    pub cursor_status: smithay::input::pointer::CursorImageStatus,
    /// Our own pointer over a window edge we let you resize (wins over the client's).
    pub cursor_override: Option<smithay::input::pointer::CursorIcon>,
    /// Over a full-screen window: the menu bar (top) and dock (bottom) shown while the pointer
    /// is at that edge, as on macOS.
    pub fs_reveal: (bool, bool),
    /// The last title-bar press, for double clicks.
    pub last_bar_click: Option<(smithay::desktop::Window, std::time::Instant)>,
    /// Where each app's last window closed (manage.rs).
    pub window_memory: std::collections::HashMap<String, smithay::utils::Rectangle<i32, smithay::utils::Logical>>,
    /// Draw the pointer ourselves (no host cursor: the udev backend).
    pub draw_cursor: bool,
    /// Set when something on screen changed; the udev backend renders only then.
    pub needs_redraw: bool,
    /// Only the pointer moved since the last frame (cheap frame: no scene, no glass).
    pub cursor_moved: bool,
    /// A screen recording running (Super+Shift+5).
    pub recorder: Option<crate::record::Recorder>,
    pub redraw_ping: Option<smithay::reexports::calloop::ping::Ping>,
    /// Ctrl+Alt+Fn asked for this VT; the udev backend switches.
    pub vt_request: Option<i32>,
    pub lock: crate::handlers::session_lock::LockState,
    /// When `lumen-lock` was last started by the compositor.
    pub lock_spawned: Option<std::time::Instant>,
    /// Last keyboard or pointer input.
    pub last_activity: std::time::Instant,
    /// Surfaces asking the screen to stay awake (video players, presentations).
    pub idle_inhibitors: Vec<WlSurface>,
    /// Idle long enough: the udev backend turns the displays off until the next input.
    pub screen_off: bool,
    /// Super+Shift+3: the backend saves the next frame (without the pointer).
    pub capture_pending: bool,
    /// Super+Shift+4: choosing a region (Some), and where the drag started.
    pub region: Option<Option<Point<f64, Logical>>>,
    /// The region to keep from the next capture (logical, output-relative).
    pub capture_crop: Option<Rectangle<f64, Logical>>,
    pub screencopy: crate::handlers::screencopy::Screencopy,
    pub settings: crate::settings::Watch,
    /// Each display's modes (from the backend), for Settings.
    pub display_modes: std::collections::HashMap<String, Vec<crate::displays::ModeHz>>,
    /// Connected displays turned off in settings: (name, label), for Settings to turn back on.
    pub displays_off: Vec<(String, String)>,
    /// Only a real session locks when idle.
    pub idle_lock_allowed: bool,
    /// libinput devices, configured from the settings.
    #[cfg(feature = "udev")]
    pub input_devices: Vec<smithay::reexports::input::Device>,
    /// Mission Control, while shown or animating.
    pub overview: Option<crate::wm::Overview>,
    /// Super went down and nothing else happened yet: its release opens Activities.
    pub super_alone: bool,
    /// Set by the key filter; acted on after the key is handled.
    pub activities_pending: bool,
    /// The top-left hot corner fires once, then again only after the pointer left it.
    pub corner_armed: bool,
    /// The app switcher while Super+Tab is held.
    pub switcher: Option<crate::switcher::Switcher>,
    /// The volume / brightness HUD and the worker that changes them.
    pub osd: Option<crate::osd::Osd>,
    /// Where a dragged window will tile, while the pointer is at an edge (global), and since when.
    pub snap_preview: Option<(smithay::utils::Rectangle<i32, smithay::utils::Logical>, std::time::Instant)>,
    pub osd_jobs: Option<std::sync::mpsc::Sender<crate::osd::Job>>,
    /// A 3-finger swipe we keep for ourselves: its vertical travel so far.
    pub swipe3: Option<f64>,
}

impl Lumen {
    pub fn new(event_loop: &mut EventLoop<CalloopData>, display: Display<Self>, config: Config) -> Self {
        let start_time = std::time::Instant::now();

        let dh = display.handle();
        let display_handle_x = dh.clone();

        let compositor_state = CompositorState::new::<Self>(&dh);
        let xdg_shell_state = XdgShellState::new::<Self>(&dh);
        let layer_shell_state = WlrLayerShellState::new::<Self>(&dh);
        let shm_state = ShmState::new::<Self>(&dh, vec![]);
        let output_manager_state = OutputManagerState::new_with_xdg_output::<Self>(&dh);
        let mut seat_state = SeatState::new();
        let data_device_state = DataDeviceState::new::<Self>(&dh);
        let popups = PopupManager::default();
        crate::handlers::lumen_shell::init_globals(&dh);
        let protocols = crate::handlers::protocols::Protocols::new(&dh);

        let mut seat: Seat<Self> = seat_state.new_wl_seat(&dh, "seat0");
        // Keyboard layouts as in GNOME (org.gnome.desktop.input-sources), e.g. "de,us".
        let layouts = gnome_layouts();
        let xkb = smithay::input::keyboard::XkbConfig { layout: &layouts, ..Default::default() };
        if seat.add_keyboard(xkb, 200, 25).is_err() {
            tracing::warn!("keymap {layouts:?} failed, using the default");
            seat.add_keyboard(Default::default(), 200, 25).unwrap();
        }
        seat.add_pointer();

        let space = Space::default();
        let socket_name = Self::init_wayland_listener(display, event_loop);
        let loop_signal = event_loop.get_signal();

        let s = Self {
            start_time,
            display_handle: dh,
            config,

            space,
            loop_signal,
            socket_name,

            compositor_state,
            xdg_shell_state,
            layer_shell_state,
            shm_state,
            dmabuf_state: DmabufState::new(),
            dmabuf_global: None,
            output_manager_state,
            seat_state,
            data_device_state,
            popups,
            seat,
            shell: Default::default(),
            protocols,
            x: crate::xwayland::XState {
                shell: smithay::wayland::xwayland_shell::XWaylandShellState::new::<Self>(&display_handle_x),
                wm: None,
                display: None,
            },
            animating: Default::default(),
            commit_stats: std::env::var_os("LUMEN_PROFILE").map(|_| Default::default()),
            anim_frames: 0,
            cursor_frames: 0,
            render_ctx: None,
            closing: Default::default(),
            mapped_count: 0,
            minimized: Vec::new(),
            desktop_shown: Vec::new(),
            cursor_status: smithay::input::pointer::CursorImageStatus::default_named(),
            cursor_override: None,
            fs_reveal: (false, false),
            last_bar_click: None,
            window_memory: std::collections::HashMap::new(),
            draw_cursor: false,
            needs_redraw: true,
            cursor_moved: false,
            recorder: None,
            redraw_ping: None,
            vt_request: None,
            lock: Default::default(),
            lock_spawned: None,
            last_activity: std::time::Instant::now(),
            idle_inhibitors: Vec::new(),
            screen_off: false,
            capture_pending: false,
            region: None,
            capture_crop: None,
            overview: None,
            super_alone: false,
            activities_pending: false,
            corner_armed: true,
            switcher: None,
            osd: None,
            snap_preview: None,
            osd_jobs: Some(crate::osd::start(event_loop)),
            swipe3: None,
            screencopy: {
                crate::handlers::background_effect::init(&display_handle_x);
                crate::handlers::background_effect::init_kde(&display_handle_x);
                crate::handlers::screencopy::Screencopy::new(&display_handle_x)
            },
            display_modes: Default::default(),
            displays_off: Vec::new(),
            settings: crate::settings::Watch { mtime: None, pinned: Default::default(), current: Default::default(), wallpaper_gen: 0 },
            idle_lock_allowed: false,
            #[cfg(feature = "udev")]
            input_devices: Vec::new(),
        };
        crate::wm::publish_layout(&s.socket_name, &layouts, 0);
        s
    }

    fn init_wayland_listener(display: Display<Lumen>, event_loop: &mut EventLoop<CalloopData>) -> OsString {
        let listening_socket = ListeningSocketSource::new_auto().unwrap();
        let socket_name = listening_socket.socket_name().to_os_string();
        let loop_handle = event_loop.handle();

        loop_handle
            .insert_source(listening_socket, move |client_stream, _, state| {
                state
                    .display_handle
                    .insert_client(client_stream, Arc::new(ClientState::default()))
                    .unwrap();
            })
            .expect("Failed to init the wayland event source.");

        loop_handle
            .insert_source(
                Generic::new(display, Interest::READ, Mode::Level),
                |_, display, state| {
                    // Safety: we don't drop the display
                    unsafe {
                        display.get_mut().dispatch_clients(&mut state.state).unwrap();
                    }
                    Ok(PostAction::Continue)
                },
            )
            .unwrap();

        socket_name
    }

    pub fn queue_redraw(&mut self) {
        self.needs_redraw = true;
        if let Some(p) = &self.redraw_ping {
            p.ping();
        }
    }

    /// Whether a top or overlay layer surface (menu bar, dock) is under `pos`.
    pub fn layer_under(&self, pos: Point<f64, Logical>) -> bool {
        self.space.outputs().any(|o| {
            let Some(g) = self.space.output_geometry(o) else {
                return false;
            };
            let map = layer_map_for_output(o);
            let local = pos - g.loc.to_f64();
            map.layer_under(Layer::Overlay, local).is_some() || map.layer_under(Layer::Top, local).is_some()
        })
    }

    /// A press outside an open menu (lumen-menu's popup-sized surface) closes it, as a popup
    /// grab would: the menu is told it is closed and the press goes nowhere. Returns whether a
    /// menu was closed.
    pub fn close_menus_outside(&mut self, pos: Point<f64, Logical>) -> bool {
        let mut closed = false;
        for o in self.space.outputs() {
            let Some(g) = self.space.output_geometry(o) else { continue };
            let map = layer_map_for_output(o);
            let local = pos - g.loc.to_f64();
            for l in map.layers().filter(|l| l.namespace() == "lumen-menu") {
                let inside = map.layer_geometry(l).is_some_and(|r| r.to_f64().contains(local));
                if !inside {
                    l.layer_surface().send_close();
                    closed = true;
                }
            }
        }
        closed
    }

    /// Which top-layer surfaces show on `output`: (top-edge ones, bottom-edge ones). All of
    /// them, unless a full-screen window covers it.
    pub fn top_layers_shown(&self, output: &smithay::output::Output) -> (bool, bool) {
        if self.fullscreen_on(output) {
            self.fs_reveal
        } else if self.maximized_on(output) {
            // A zoomed window takes the dock's place, as with GNOME's auto-hiding dock: the dock
            // comes up when the pointer reaches the bottom edge.
            (true, self.fs_reveal.1)
        } else {
            (true, true)
        }
    }

    /// A full-screen window covers `output`: one in the fullscreen state, or a borderless X11
    /// window as big as the display (games that size themselves to it without asking).
    pub fn fullscreen_on(&self, output: &smithay::output::Output) -> bool {
        let og = self.space.output_geometry(output);
        self.space.elements().any(|w| {
            if !self.space.outputs_for_element(w).contains(output) {
                return false;
            }
            if crate::wm::is_fullscreen(w) {
                return true;
            }
            w.x11_surface().is_some()
                && !crate::titlebar::has_bar(w)
                && og.is_some_and(|og| self.space.element_geometry(w).is_some_and(|g| g.contains_rect(og)))
        })
    }

    /// A zoomed (maximized) window is on `output`.
    pub fn maximized_on(&self, output: &smithay::output::Output) -> bool {
        self.space.elements().any(|w| crate::wm::is_maximized(w) && self.space.outputs_for_element(w).contains(output))
    }

    /// Full screen: the pointer at the top edge brings the menu bar down, at the bottom the
    /// dock up; leaving their area hides them again.
    pub fn update_fs_reveal(&mut self, pos: Point<f64, Logical>) {
        let Some(output) = self.space.output_under(pos).next().cloned() else { return };
        let Some(g) = self.space.output_geometry(&output) else { return };
        let full = self.fullscreen_on(&output);
        let fullscreen = full || self.maximized_on(&output);
        let before = self.fs_reveal;
        // A game holding the pointer in its window (confined or locked) keeps the bars away:
        // aiming at the top of the screen must not pull the menu bar down.
        let held = full
            && self.seat.get_pointer().and_then(|p| p.current_focus().map(|f| (p, f))).is_some_and(|(p, f)| {
                smithay::wayland::pointer_constraints::with_pointer_constraint(&f, &p, |c| c.is_some_and(|c| c.is_active()))
            });
        if !fullscreen || held {
            self.fs_reveal = (false, false);
        } else {
            let y = pos.y - g.loc.y as f64;
            let h = g.size.h as f64;
            let (mut top, mut bottom) = self.fs_reveal;
            if y <= 1.0 {
                top = true;
            } else if y > 48.0 {
                top = false;
            }
            if y >= h - 2.0 {
                bottom = true;
            } else if y < h - 110.0 {
                bottom = false;
            }
            self.fs_reveal = (top, bottom);
        }
        if before != self.fs_reveal {
            self.queue_redraw();
        }
    }

    /// The surface under the pointer: overlay and top layers, then windows, then bottom and
    /// background layers.
    /// In the overview: the search field's surface under `pos`, if any (everything else there
    /// belongs to the overview).
    pub fn search_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.outputs().find(|o| self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(pos)))?;
        let og = self.space.output_geometry(output)?;
        let map = layer_map_for_output(output);
        let layer = map.layer_under(Layer::Overlay, pos - og.loc.to_f64()).filter(|l| l.namespace() == crate::wm::SEARCH_NS)?;
        let geo = map.layer_geometry(layer)?;
        let local = pos - og.loc.to_f64() - geo.loc.to_f64();
        layer.surface_under(local, WindowSurfaceType::ALL).map(|(s, p)| (s, (p + geo.loc + og.loc).to_f64()))
    }

    pub fn surface_under(&self, pos: Point<f64, Logical>) -> Option<(WlSurface, Point<f64, Logical>)> {
        let output = self.space.outputs().find(|o| {
            self.space
                .output_geometry(o)
                .is_some_and(|g| g.to_f64().contains(pos))
        })?;
        let output_geo = self.space.output_geometry(output)?;
        if self.lock.is_locked() {
            // Locked: only the lock surface of this output, nothing else.
            let lock = self.lock.surface_for(output)?;
            return smithay::desktop::utils::under_from_surface_tree(
                lock.wl_surface(),
                pos - output_geo.loc.to_f64(),
                (0, 0),
                WindowSurfaceType::ALL,
            )
            .map(|(s, p)| (s, (p + output_geo.loc).to_f64()));
        }
        let map = layer_map_for_output(output);
        let in_layer = |layer: Layer| {
            map.layer_under(layer, pos - output_geo.loc.to_f64()).and_then(|surface| {
                let geo = map.layer_geometry(surface)?;
                let local = pos - output_geo.loc.to_f64() - geo.loc.to_f64();
                surface
                    .surface_under(local, WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + geo.loc + output_geo.loc).to_f64()))
            })
        };
        let shown = self.top_layers_shown(output);
        let in_top = || {
            map.layer_under(Layer::Top, pos - output_geo.loc.to_f64()).filter(|l| layer_shown(l, shown)).and_then(|surface| {
                let geo = map.layer_geometry(surface)?;
                let local = pos - output_geo.loc.to_f64() - geo.loc.to_f64();
                surface
                    .surface_under(local, WindowSurfaceType::ALL)
                    .map(|(s, p)| (s, (p + geo.loc + output_geo.loc).to_f64()))
            })
        };
        in_layer(Layer::Overlay)
            .or_else(in_top)
            .or_else(|| {
                // A title bar we draw is no client's surface.
                if self.titlebar_under(pos).is_some() {
                    return None;
                }
                self.space.element_under(pos).and_then(|(window, location)| {
                    window
                        .surface_under(pos - location.to_f64(), WindowSurfaceType::ALL)
                        .map(|(s, p)| (s, (p + location).to_f64()))
                })
            })
            .or_else(|| in_layer(Layer::Bottom))
            .or_else(|| in_layer(Layer::Background))
    }
}

/// The xkb layouts of GNOME's input sources, comma-separated; empty when unset.
pub fn gnome_layouts() -> String {
    let out = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.input-sources", "sources"])
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .unwrap_or_default();
    // [('xkb', 'de'), ('xkb', 'us')]
    out.split("('xkb', '")
        .skip(1)
        .filter_map(|p| p.split('\'').next())
        .map(|l| l.split('+').next().unwrap_or(l).to_string())
        .collect::<Vec<_>>()
        .join(",")
}

#[derive(Default)]
pub struct ClientState {
    pub compositor_state: CompositorClientState,
}

impl ClientData for ClientState {
    fn initialized(&self, _client_id: ClientId) {}
    fn disconnected(&self, _client_id: ClientId, _reason: DisconnectReason) {}
}

/// Whether a top-layer surface shows given `shown` = (top-edge, bottom-edge) from
/// [`Lumen::top_layers_shown`]: bottom-anchored ones (the dock) with the bottom edge, the rest
/// (menu bar, popovers) with the top.
pub fn layer_shown(l: &smithay::desktop::LayerSurface, shown: (bool, bool)) -> bool {
    use smithay::wayland::shell::wlr_layer::Anchor;
    let a = l.cached_state().anchor;
    if a.contains(Anchor::BOTTOM) && !a.contains(Anchor::TOP) {
        shown.1
    } else {
        shown.0
    }
}
