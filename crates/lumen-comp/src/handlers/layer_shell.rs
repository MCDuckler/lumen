use smithay::{
    delegate_layer_shell,
    desktop::{layer_map_for_output, LayerSurface, Space, Window, WindowSurfaceType},
    output::Output,
    reexports::wayland_server::protocol::{wl_output, wl_surface::WlSurface},
    wayland::{
        compositor::with_states,
        shell::wlr_layer::{
            Layer, LayerSurface as WlrLayerSurface, LayerSurfaceData, WlrLayerShellHandler, WlrLayerShellState,
        },
    },
};

use crate::Lumen;

impl WlrLayerShellHandler for Lumen {
    fn shell_state(&mut self) -> &mut WlrLayerShellState {
        &mut self.layer_shell_state
    }

    fn new_layer_surface(
        &mut self,
        surface: WlrLayerSurface,
        wl_output: Option<wl_output::WlOutput>,
        _layer: Layer,
        namespace: String,
    ) {
        let output = wl_output
            .as_ref()
            .and_then(Output::from_resource)
            .or_else(|| self.space.outputs().next().cloned());
        let Some(output) = output else {
            surface.send_close();
            return;
        };
        let mut map = layer_map_for_output(&output);
        if let Err(e) = map.map_layer(&LayerSurface::new(surface, namespace)) {
            tracing::warn!("could not map layer surface: {e:?}");
        }
    }

    fn layer_destroyed(&mut self, surface: WlrLayerSurface) {
        let was_focused = self.focused_surface().as_ref() == Some(surface.wl_surface());
        let mut search_gone = false;
        if let Some((mut map, layer)) = self.space.outputs().find_map(|o| {
            let map = layer_map_for_output(o);
            let layer = map.layers().find(|&layer| layer.layer_surface() == &surface).cloned();
            layer.map(|layer| (map, layer))
        }) {
            search_gone = layer.namespace() == crate::wm::SEARCH_NS;
            map.unmap_layer(&layer);
        }
        // The search field went away (Escape, an app launched): Activities closes with it.
        if search_gone && self.overview_open() {
            self.toggle_overview();
        }
        if was_focused {
            self.focus_top_window();
        }
        self.queue_redraw();
    }
}

delegate_layer_shell!(Lumen);

/// Arranges the layer map and sends the first configure. Returns whether `surface` is a layer
/// surface.
pub fn handle_commit(space: &Space<Window>, surface: &WlSurface) -> bool {
    let Some(output) = space
        .outputs()
        .find(|o| {
            layer_map_for_output(o)
                .layer_for_surface(surface, WindowSurfaceType::TOPLEVEL)
                .is_some()
        })
        .cloned()
    else {
        return false;
    };
    let initial_configure_sent = with_states(surface, |states| {
        states
            .data_map
            .get::<LayerSurfaceData>()
            .map(|d| d.lock().unwrap().initial_configure_sent)
            .unwrap_or(true)
    });
    let mut map = layer_map_for_output(&output);
    map.arrange();
    if !initial_configure_sent {
        if let Some(layer) = map.layer_for_surface(surface, WindowSurfaceType::TOPLEVEL) {
            layer.layer_surface().send_configure();
        }
    }
    true
}
