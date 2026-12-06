use crate::{grabs::resize_grab, state::ClientState, Lumen};
use smithay::{
    backend::renderer::utils::on_commit_buffer_handler,
    delegate_compositor, delegate_shm,
    reexports::wayland_server::{
        protocol::{wl_buffer, wl_surface::WlSurface},
        Client,
    },
    wayland::{
        buffer::BufferHandler,
        compositor::{
            get_parent, is_sync_subsurface, CompositorClientState, CompositorHandler, CompositorState,
        },
        shm::{ShmHandler, ShmState},
    },
};

use super::{layer_shell, xdg_shell};

impl CompositorHandler for Lumen {
    fn compositor_state(&mut self) -> &mut CompositorState {
        &mut self.compositor_state
    }

    fn client_compositor_state<'a>(&self, client: &'a Client) -> &'a CompositorClientState {
        if let Some(x) = client.get_data::<smithay::xwayland::XWaylandClientData>() {
            return &x.compositor_state;
        }
        &client.get_data::<ClientState>().unwrap().compositor_state
    }

    fn commit(&mut self, surface: &WlSurface) {
        on_commit_buffer_handler::<Self>(surface);
        // A minimised window drawing (a video, a spinner) is not on screen: no frame for it.
        let mut top = surface.clone();
        while let Some(parent) = get_parent(&top) {
            top = parent;
        }
        let hidden = self.minimized.iter().any(|(w, _)| {
            use smithay::wayland::seat::WaylandFocus;
            w.wl_surface().as_deref() == Some(&top)
        });
        if !hidden {
            self.queue_redraw();
        }
        super::lumen_shell::commit(surface);
        if !is_sync_subsurface(surface) {
            let mut root = surface.clone();
            while let Some(parent) = get_parent(&root) {
                root = parent;
            }
            if self.commit_stats.is_some() {
                let name = self.profile_name(&root);
                if let Some(m) = self.commit_stats.as_mut() {
                    *m.entry(name).or_default() += 1;
                }
            }
            if let Some(window) = self
                .space
                .elements()
                .find(|w| smithay::wayland::seat::WaylandFocus::wl_surface(*w).as_deref() == Some(&root))
            {
                window.on_commit();
            }
        };

        if layer_shell::handle_commit(&self.space, surface) {
            self.focus_exclusive_layer(surface);
            self.search_commit(surface);
            return;
        }
        xdg_shell::handle_commit(&mut self.popups, &self.space, surface);
        if self.space.elements().any(|w| w.toplevel().is_some_and(|t| t.wl_surface() == surface)) {
            self.shell_toplevel_commit(surface);
            self.place_if_new(surface);
        }
        resize_grab::handle_commit(&mut self.space, surface);
    }
}

impl BufferHandler for Lumen {
    fn buffer_destroyed(&mut self, _buffer: &wl_buffer::WlBuffer) {}
}

impl ShmHandler for Lumen {
    fn shm_state(&self) -> &ShmState {
        &self.shm_state
    }
}

delegate_compositor!(Lumen);
delegate_shm!(Lumen);
