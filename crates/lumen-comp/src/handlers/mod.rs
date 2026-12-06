pub mod background_effect;
mod compositor;
pub mod layer_shell;
pub mod lumen_shell;
pub mod protocols;
pub mod screencopy;
pub mod session_lock;
mod xdg_shell;

use crate::Lumen;

//
// Wl Seat
//

use smithay::input::{Seat, SeatHandler, SeatState};
use smithay::reexports::wayland_server::protocol::wl_surface::WlSurface;
use smithay::reexports::wayland_server::Resource;
use smithay::wayland::output::OutputHandler;
use smithay::wayland::selection::data_device::{
    set_data_device_focus, ClientDndGrabHandler, DataDeviceHandler, DataDeviceState, ServerDndGrabHandler,
};
use smithay::wayland::selection::SelectionHandler;
use smithay::{delegate_data_device, delegate_output, delegate_seat};

impl SeatHandler for Lumen {
    type KeyboardFocus = crate::focus::KbFocus;
    type PointerFocus = WlSurface;
    type TouchFocus = WlSurface;

    fn seat_state(&mut self) -> &mut SeatState<Lumen> {
        &mut self.seat_state
    }

    fn cursor_image(&mut self, _seat: &Seat<Self>, image: smithay::input::pointer::CursorImageStatus) {
        self.cursor_status = image;
        self.queue_redraw();
    }

    fn focus_changed(&mut self, seat: &Seat<Self>, focused: Option<&crate::focus::KbFocus>) {
        use smithay::wayland::seat::WaylandFocus;
        let dh = &self.display_handle;
        let focused = focused.and_then(|f| f.wl_surface()).map(|s| s.into_owned());
        let focused = focused.as_ref();
        let client = focused.and_then(|s| dh.get_client(s.id()).ok());
        set_data_device_focus(dh, seat, client.clone());
        smithay::wayland::selection::primary_selection::set_primary_focus(dh, seat, client);
        let focused = focused.cloned();
        // Who has the keyboard: popovers close when they lose it, so this is the first thing
        // to look at when one closes by itself.
        let who = match &focused {
            None => "nothing".to_string(),
            Some(surface) => self
                .space
                .outputs()
                .find_map(|o| {
                    smithay::desktop::layer_map_for_output(o)
                        .layer_for_surface(surface, smithay::desktop::WindowSurfaceType::TOPLEVEL)
                        .map(|l| format!("layer {}", l.namespace()))
                })
                .unwrap_or_else(|| format!("window {:?}", surface.id())),
        };
        tracing::info!("keyboard focus -> {who}");
        self.shell_set_active(focused.as_ref());
    }
}

delegate_seat!(Lumen);

//
// Wl Data Device
//

impl SelectionHandler for Lumen {
    type SelectionUserData = ();
}

impl DataDeviceHandler for Lumen {
    fn data_device_state(&self) -> &DataDeviceState {
        &self.data_device_state
    }
}

impl ClientDndGrabHandler for Lumen {}
impl ServerDndGrabHandler for Lumen {}

delegate_data_device!(Lumen);

//
// Wl Output & Xdg Output
//

impl OutputHandler for Lumen {}
delegate_output!(Lumen);

//
// Linux dmabuf: GPU clients (alacritty, GTK) share buffers with us this way.
//

use smithay::backend::allocator::dmabuf::Dmabuf;
use smithay::delegate_dmabuf;
use smithay::wayland::dmabuf::{DmabufGlobal, DmabufHandler, DmabufState, ImportNotifier};

impl DmabufHandler for Lumen {
    fn dmabuf_state(&mut self) -> &mut DmabufState {
        &mut self.dmabuf_state
    }

    fn dmabuf_imported(&mut self, _global: &DmabufGlobal, _dmabuf: Dmabuf, notifier: ImportNotifier) {
        // The renderer imports it when the surface is drawn; a bad buffer just does not show.
        let _ = notifier.successful::<Lumen>();
    }
}

delegate_dmabuf!(Lumen);
