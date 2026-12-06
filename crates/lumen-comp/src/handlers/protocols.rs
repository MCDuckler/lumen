//! The smaller protocols apps expect: viewporter, fractional scale, decorations, activation,
//! selections, single-pixel buffers, cursor shapes, pointer constraints/relative/gestures,
//! keyboard-shortcut inhibitors.

use smithay::{
    delegate_cursor_shape, delegate_data_control, delegate_fractional_scale, delegate_keyboard_shortcuts_inhibit,
    delegate_pointer_constraints, delegate_pointer_gestures, delegate_primary_selection, delegate_relative_pointer,
    delegate_single_pixel_buffer, delegate_viewporter, delegate_xdg_activation, delegate_xdg_decoration,
    input::{pointer::PointerHandle, Seat},
    reexports::{
        wayland_protocols::xdg::decoration::zv1::server::zxdg_toplevel_decoration_v1::Mode as DecorationMode,
        wayland_server::{protocol::wl_surface::WlSurface, DisplayHandle},
    },
    utils::{Logical, Point},
    wayland::{
        compositor::with_states,
        fractional_scale::{with_fractional_scale, FractionalScaleHandler, FractionalScaleManagerState},
        keyboard_shortcuts_inhibit::{
            KeyboardShortcutsInhibitHandler, KeyboardShortcutsInhibitState, KeyboardShortcutsInhibitor,
        },
        pointer_constraints::{with_pointer_constraint, PointerConstraintsHandler, PointerConstraintsState},
        pointer_gestures::PointerGesturesState,
        relative_pointer::RelativePointerManagerState,
        selection::{
            primary_selection::{PrimarySelectionHandler, PrimarySelectionState},
            wlr_data_control::{DataControlHandler, DataControlState},
        },
        shell::xdg::{decoration::XdgDecorationHandler, decoration::XdgDecorationState, ToplevelSurface},
        single_pixel_buffer::SinglePixelBufferState,
        tablet_manager::TabletSeatHandler,
        viewporter::ViewporterState,
        xdg_activation::{
            XdgActivationHandler, XdgActivationState, XdgActivationToken, XdgActivationTokenData,
        },
        cursor_shape::CursorShapeManagerState,
    },
};

use crate::Lumen;

/// Globals that need no state of their own after creation are kept here so they live as long as
/// the compositor.
pub struct Protocols {
    pub viewporter: ViewporterState,
    pub fractional_scale: FractionalScaleManagerState,
    pub xdg_decoration: XdgDecorationState,
    pub xdg_activation: XdgActivationState,
    pub primary_selection: PrimarySelectionState,
    pub data_control: DataControlState,
    pub single_pixel_buffer: SinglePixelBufferState,
    pub cursor_shape: CursorShapeManagerState,
    pub shortcuts_inhibit: KeyboardShortcutsInhibitState,
    pub pointer_constraints: PointerConstraintsState,
    pub relative_pointer: RelativePointerManagerState,
    pub pointer_gestures: PointerGesturesState,
    pub session_lock: smithay::wayland::session_lock::SessionLockManagerState,
    pub idle_inhibit: smithay::wayland::idle_inhibit::IdleInhibitManagerState,
    pub presentation: smithay::wayland::presentation::PresentationState,
}

impl Protocols {
    pub fn new(dh: &DisplayHandle) -> Self {
        let primary_selection = PrimarySelectionState::new::<Lumen>(dh);
        let data_control = DataControlState::new::<Lumen, _>(dh, Some(&primary_selection), |_| true);
        Self {
            viewporter: ViewporterState::new::<Lumen>(dh),
            fractional_scale: FractionalScaleManagerState::new::<Lumen>(dh),
            xdg_decoration: XdgDecorationState::new::<Lumen>(dh),
            xdg_activation: XdgActivationState::new::<Lumen>(dh),
            primary_selection,
            data_control,
            single_pixel_buffer: SinglePixelBufferState::new::<Lumen>(dh),
            cursor_shape: CursorShapeManagerState::new::<Lumen>(dh),
            shortcuts_inhibit: KeyboardShortcutsInhibitState::new::<Lumen>(dh),
            pointer_constraints: PointerConstraintsState::new::<Lumen>(dh),
            relative_pointer: RelativePointerManagerState::new::<Lumen>(dh),
            pointer_gestures: PointerGesturesState::new::<Lumen>(dh),
            session_lock: smithay::wayland::session_lock::SessionLockManagerState::new::<Lumen, _>(dh, |_| true),
            idle_inhibit: smithay::wayland::idle_inhibit::IdleInhibitManagerState::new::<Lumen>(dh),
            presentation: smithay::wayland::presentation::PresentationState::new::<Lumen>(dh, libc::CLOCK_MONOTONIC as u32),
        }
    }
}

delegate_viewporter!(Lumen);
delegate_single_pixel_buffer!(Lumen);
delegate_relative_pointer!(Lumen);
delegate_pointer_gestures!(Lumen);

impl TabletSeatHandler for Lumen {}
delegate_cursor_shape!(Lumen);

impl FractionalScaleHandler for Lumen {
    fn new_fractional_scale(&mut self, surface: WlSurface) {
        // The output a surface is on decides; until we track that per surface, the first output.
        let scale = self.space.outputs().next().map(|o| o.current_scale().fractional_scale()).unwrap_or(1.0);
        with_states(&surface, |states| {
            with_fractional_scale(states, |fs| fs.set_preferred_scale(scale));
        });
    }
}
delegate_fractional_scale!(Lumen);

impl XdgDecorationHandler for Lumen {
    // Apps that ask about decorations get ours (a macOS title bar) unless they insist on their
    // own; apps that never ask (GTK, libadwaita) draw their own header bars anyway.
    fn new_decoration(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ServerSide));
    }

    fn request_mode(&mut self, toplevel: ToplevelSurface, mode: DecorationMode) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(mode));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }

    fn unset_mode(&mut self, toplevel: ToplevelSurface) {
        toplevel.with_pending_state(|s| s.decoration_mode = Some(DecorationMode::ServerSide));
        if toplevel.is_initial_configure_sent() {
            toplevel.send_pending_configure();
        }
    }
}
delegate_xdg_decoration!(Lumen);

impl XdgActivationHandler for Lumen {
    fn activation_state(&mut self) -> &mut XdgActivationState {
        &mut self.protocols.xdg_activation
    }

    fn token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool {
        // Tokens from our own shell (no serial) are fine too: the dock and launcher use them.
        match data.serial {
            Some((serial, seat)) => {
                let keyboard = self.seat.get_keyboard().unwrap();
                Seat::from_resource(&seat) == Some(self.seat.clone())
                    && keyboard.last_enter().map(|e| serial.is_no_older_than(&e)).unwrap_or(false)
            }
            None => true,
        }
    }

    fn request_activation(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData, surface: WlSurface) {
        if data.timestamp.elapsed().as_secs() < 10 {
            if let Some(id) = self.shell.toplevels.iter().find(|t| t.surface == surface).map(|t| t.id) {
                self.shell_activate(id);
            }
        }
    }
}
delegate_xdg_activation!(Lumen);

impl PrimarySelectionHandler for Lumen {
    fn primary_selection_state(&self) -> &PrimarySelectionState {
        &self.protocols.primary_selection
    }
}
delegate_primary_selection!(Lumen);

impl DataControlHandler for Lumen {
    fn data_control_state(&self) -> &DataControlState {
        &self.protocols.data_control
    }
}
delegate_data_control!(Lumen);

impl KeyboardShortcutsInhibitHandler for Lumen {
    fn keyboard_shortcuts_inhibit_state(&mut self) -> &mut KeyboardShortcutsInhibitState {
        &mut self.protocols.shortcuts_inhibit
    }

    fn new_inhibitor(&mut self, inhibitor: KeyboardShortcutsInhibitor) {
        inhibitor.activate();
    }
}
delegate_keyboard_shortcuts_inhibit!(Lumen);

impl PointerConstraintsHandler for Lumen {
    fn new_constraint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>) {
        if pointer.current_focus().as_ref() == Some(surface) {
            with_pointer_constraint(surface, pointer, |c| {
                if let Some(c) = c {
                    c.activate();
                }
            });
        }
    }

    fn cursor_position_hint(&mut self, surface: &WlSurface, pointer: &PointerHandle<Self>, location: Point<f64, Logical>) {
        let active = with_pointer_constraint(surface, pointer, |c| c.is_some_and(|c| c.is_active()));
        if !active {
            return;
        }
        let origin = self
            .space
            .elements()
            .find(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface))
            .and_then(|w| self.space.element_location(w))
            .unwrap_or_default()
            .to_f64();
        pointer.set_location(origin + location);
    }
}
delegate_pointer_constraints!(Lumen);

impl smithay::wayland::idle_inhibit::IdleInhibitHandler for Lumen {
    fn inhibit(&mut self, surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) {
        self.idle_inhibitors.push(surface);
    }

    fn uninhibit(&mut self, surface: smithay::reexports::wayland_server::protocol::wl_surface::WlSurface) {
        self.idle_inhibitors.retain(|s| *s != surface);
    }
}

smithay::delegate_idle_inhibit!(Lumen);
smithay::delegate_presentation!(Lumen);

impl Lumen {
    /// Called every few seconds: lock once the idle time is up, unless something keeps the
    /// screen awake.
    pub fn check_idle(&mut self) {
        use smithay::reexports::wayland_server::Resource;
        self.idle_inhibitors.retain(|s| s.is_alive());
        let secs = self.config.idle_lock_secs;
        if secs == 0 || !self.idle_inhibitors.is_empty() {
            return;
        }
        let idle = self.last_activity.elapsed().as_secs();
        if !self.lock.is_locked() && idle >= secs {
            tracing::info!("idle for {secs} s: locking");
            self.lock_spawned = Some(std::time::Instant::now());
            self.spawn_client("lumen-lock");
        }
        // Displays off once locked and still nobody there (20 s), or a minute after the lock
        // time in any case.
        let off = (self.lock.is_locked() && idle >= secs + 20) || idle >= secs + 60;
        if off && !self.screen_off {
            tracing::info!("idle: displays off");
            self.screen_off = true;
            self.queue_redraw();
        }
    }
}
