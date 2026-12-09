//! Keyboard focus target: a Wayland surface (windows, layer surfaces) or an X11 window. X11
//! windows need the window manager's side of focus too (SetInputFocus / WM_TAKE_FOCUS), which
//! smithay's `X11Surface` keyboard target does before forwarding to its wl_surface.

use std::borrow::Cow;

use smithay::{
    backend::input::KeyState,
    input::{
        keyboard::{KeyboardTarget, KeysymHandle, ModifiersState},
        Seat,
    },
    reexports::wayland_server::{protocol::wl_surface::WlSurface, Resource},
    utils::{IsAlive, Serial},
    wayland::seat::WaylandFocus,
    xwayland::X11Surface,
};

use crate::Lumen;

#[derive(Debug, Clone, PartialEq)]
pub enum KbFocus {
    Wl(WlSurface),
    X11(X11Surface),
}

impl From<WlSurface> for KbFocus {
    fn from(s: WlSurface) -> Self {
        KbFocus::Wl(s)
    }
}

/// Popup grabs (smithay's PopupManager) hand popups around as focus targets.
impl From<smithay::desktop::PopupKind> for KbFocus {
    fn from(p: smithay::desktop::PopupKind) -> Self {
        KbFocus::Wl(WlSurface::from(p))
    }
}

/// The popup pointer grab turns keyboard targets into pointer targets. Its targets are popups
/// and the xdg toplevel the grab started on (see `XdgShellHandler::grab`), never X11 windows.
impl From<KbFocus> for WlSurface {
    fn from(f: KbFocus) -> Self {
        match f {
            KbFocus::Wl(s) => s,
            KbFocus::X11(x) => x.wl_surface().expect("popup grabs only target Wayland surfaces"),
        }
    }
}

impl IsAlive for KbFocus {
    fn alive(&self) -> bool {
        match self {
            KbFocus::Wl(s) => s.alive(),
            KbFocus::X11(x) => x.alive(),
        }
    }
}

impl WaylandFocus for KbFocus {
    fn wl_surface(&self) -> Option<Cow<'_, WlSurface>> {
        match self {
            KbFocus::Wl(s) => Some(Cow::Borrowed(s)),
            KbFocus::X11(x) => x.wl_surface().map(Cow::Owned),
        }
    }

    fn same_client_as(&self, object_id: &smithay::reexports::wayland_server::backend::ObjectId) -> bool {
        match self {
            KbFocus::Wl(s) => s.id().same_client_as(object_id),
            KbFocus::X11(x) => x.wl_surface().is_some_and(|s| s.id().same_client_as(object_id)),
        }
    }
}

impl KeyboardTarget<Lumen> for KbFocus {
    fn enter(&self, seat: &Seat<Lumen>, data: &mut Lumen, keys: Vec<KeysymHandle<'_>>, serial: Serial) {
        match self {
            KbFocus::Wl(s) => KeyboardTarget::enter(s, seat, data, keys, serial),
            KbFocus::X11(x) => KeyboardTarget::enter(x, seat, data, keys, serial),
        }
    }

    fn leave(&self, seat: &Seat<Lumen>, data: &mut Lumen, serial: Serial) {
        match self {
            KbFocus::Wl(s) => KeyboardTarget::leave(s, seat, data, serial),
            KbFocus::X11(x) => KeyboardTarget::leave(x, seat, data, serial),
        }
    }

    fn key(&self, seat: &Seat<Lumen>, data: &mut Lumen, key: KeysymHandle<'_>, state: KeyState, serial: Serial, time: u32) {
        match self {
            KbFocus::Wl(s) => KeyboardTarget::key(s, seat, data, key, state, serial, time),
            KbFocus::X11(x) => KeyboardTarget::key(x, seat, data, key, state, serial, time),
        }
    }

    fn modifiers(&self, seat: &Seat<Lumen>, data: &mut Lumen, modifiers: ModifiersState, serial: Serial) {
        match self {
            KbFocus::Wl(s) => KeyboardTarget::modifiers(s, seat, data, modifiers, serial),
            KbFocus::X11(x) => KeyboardTarget::modifiers(x, seat, data, modifiers, serial),
        }
    }
}
