//! ext-session-lock-v1: while locked only the lock client's surfaces are drawn and get input.
//!
//! Lumen stays locked when the lock client dies: the screen goes black and the next key press
//! starts `lumen-lock` again (see `Lumen::lock_respawn`).

use smithay::{
    delegate_session_lock,
    output::Output,
    reexports::wayland_server::protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    utils::{Logical, Size},
    wayland::session_lock::{LockSurface, SessionLockHandler, SessionLockManagerState, SessionLocker},
};

use crate::Lumen;

#[derive(Default)]
pub enum LockPhase {
    #[default]
    Unlocked,
    /// Asked to lock; confirmed after the first frame that shows nothing of the session.
    Pending(SessionLocker),
    Locked,
}

#[derive(Default)]
pub struct LockState {
    pub phase: LockPhase,
    /// One lock surface per output, keyed by output name.
    pub surfaces: Vec<(String, LockSurface)>,
}

impl LockState {
    pub fn is_locked(&self) -> bool {
        !matches!(self.phase, LockPhase::Unlocked)
    }

    pub fn surface_for(&self, output: &Output) -> Option<&LockSurface> {
        let name = output.name();
        self.surfaces.iter().find(|(n, s)| *n == name && s.alive()).map(|(_, s)| s)
    }
}

impl SessionLockHandler for Lumen {
    fn lock_state(&mut self) -> &mut SessionLockManagerState {
        &mut self.protocols.session_lock
    }

    fn lock(&mut self, confirmation: SessionLocker) {
        if self.lock.is_locked() {
            // Already locked (a second locker): refuse, the first one keeps the screen.
            return;
        }
        tracing::info!("session lock requested");
        self.lock.phase = LockPhase::Pending(confirmation);
        // Nothing of the session may keep keyboard focus.
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, None, serial);
        }
        self.queue_redraw();
    }

    fn unlock(&mut self) {
        tracing::info!("session unlocked");
        self.lock = LockState::default();
        self.focus_top_window();
        self.queue_redraw();
    }

    fn new_surface(&mut self, surface: LockSurface, wl_output: WlOutput) {
        let Some(output) = Output::from_resource(&wl_output) else {
            return;
        };
        let size = output
            .current_mode()
            .map(|m| m.size.to_f64().to_logical(output.current_scale().fractional_scale()).to_i32_round::<i32>())
            .unwrap_or_default();
        surface.with_pending_state(|s| s.size = Some(Size::<u32, Logical>::from((size.w.max(1) as u32, size.h.max(1) as u32))));
        surface.send_configure();
        let focus: WlSurface = surface.wl_surface().clone();
        self.lock.surfaces.retain(|(n, s)| *n != output.name() && s.alive());
        self.lock.surfaces.push((output.name(), surface));
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        if let Some(kb) = self.seat.get_keyboard() {
            kb.set_focus(self, Some(crate::focus::KbFocus::Wl(focus)), serial);
        }
        self.queue_redraw();
    }
}

impl Lumen {
    /// Called once a frame without session content reached the screen.
    pub fn confirm_lock(&mut self) {
        if let LockPhase::Pending(_) = self.lock.phase {
            if let LockPhase::Pending(locker) = std::mem::replace(&mut self.lock.phase, LockPhase::Locked) {
                locker.lock();
                tracing::info!("session locked");
            }
        }
    }

    /// Locked but the lock client is gone: start it again.
    pub fn lock_respawn(&mut self) {
        if self.lock.is_locked() && self.lock.surfaces.iter().all(|(_, s)| !s.alive()) {
            let now = std::time::Instant::now();
            if self.lock_spawned.is_none_or(|t| now.duration_since(t).as_secs_f32() > 2.0) {
                self.lock_spawned = Some(now);
                self.spawn_client("lumen-lock");
            }
        }
    }
}

delegate_session_lock!(Lumen);
