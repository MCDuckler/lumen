//! Close animation: when a window goes away, its last picture is kept for a moment and fades
//! out while shrinking a little, as on macOS.
//!
//! The client's buffers die with its surface, so the textures it last showed are taken from
//! the renderer's surface state (they live on as long as we hold them) when the window closes.

use smithay::{
    backend::renderer::{
        element::Id,
        gles::GlesTexture,
        utils::RendererSurfaceStateUserData,
        ContextId,
    },
    desktop::Window,
    utils::{Logical, Point, Rectangle, Size, Transform},
    wayland::{
        compositor::{with_surface_tree_downward, SubsurfaceCachedState, TraversalAction},
        seat::WaylandFocus,
    },
};

use crate::Lumen;

/// How long the close animation takes.
pub const CLOSE_SECS: f64 = 0.2;

pub struct Snap {
    pub id: Id,
    pub texture: GlesTexture,
    /// From the window's location (its root surface origin), logical.
    pub offset: Point<i32, Logical>,
    pub size: Size<i32, Logical>,
    pub scale: i32,
    pub transform: Transform,
}

pub struct Closing {
    pub snaps: Vec<Snap>,
    /// Where the window was in the space, and its xdg geometry.
    pub loc: Point<i32, Logical>,
    pub geo: Rectangle<i32, Logical>,
    pub decorate: bool,
    pub focused: bool,
    /// Our title bar's title, when the window had one.
    pub bar: Option<String>,
    pub since: std::time::Instant,
    pub ctx: ContextId<GlesTexture>,
    /// The textures are our own copies (the client's buffers get reused once it is gone).
    pub owned: bool,
}

impl Closing {
    /// 0 → 1 over the animation, or None when done.
    pub fn progress(&self) -> Option<f64> {
        let t = self.since.elapsed().as_secs_f64() / crate::wm::anim_slow() / CLOSE_SECS;
        (t < 1.0).then_some(t)
    }
}

impl Lumen {
    /// Keeps `window`'s last picture for the close animation. Call before unmapping it.
    pub fn snapshot_closing(&mut self, window: &Window) {
        let Some(ctx) = self.render_ctx.clone() else {
            return;
        };
        let Some(loc) = self.space.element_location(window) else {
            return;
        };
        let Some(surface) = window.wl_surface() else {
            return;
        };
        let mut snaps = Vec::new();
        with_surface_tree_downward(
            &surface,
            Point::<i32, Logical>::from((0, 0)),
            |_, states, at| {
                let mut at = *at;
                if states.role == Some("subsurface") {
                    at += states.cached_state.get::<SubsurfaceCachedState>().current().location;
                }
                TraversalAction::DoChildren(at)
            },
            |_, states, at| {
                let mut at = *at;
                if states.role == Some("subsurface") {
                    at += states.cached_state.get::<SubsurfaceCachedState>().current().location;
                }
                let Some(data) = states.data_map.get::<RendererSurfaceStateUserData>() else {
                    return;
                };
                let data = data.lock().unwrap();
                let (Some(tex), Some(view)) = (data.texture::<GlesTexture>(ctx.clone()), data.view()) else {
                    return;
                };
                snaps.push(Snap {
                    id: Id::new(),
                    texture: tex.clone(),
                    offset: at + view.offset,
                    size: view.dst,
                    scale: data.buffer_scale(),
                    transform: data.buffer_transform(),
                });
            },
            |_, _, _| true,
        );
        tracing::debug!(
            "close snapshot: {:?}",
            snaps.iter().map(|s| (s.offset, s.size, smithay::backend::renderer::Texture::size(&s.texture))).collect::<Vec<_>>()
        );
        if snaps.is_empty() {
            return;
        }
        let geo = window.geometry();
        let tiled = window.toplevel().is_some_and(|t| {
            use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State;
            let st = t.current_state().states;
            st.contains(State::Maximized) || st.contains(State::Fullscreen)
        });
        let own_shadow = geo.loc.x > 0 || geo.loc.y > 0;
        let focused = self.focused_surface().as_ref() == Some(&*surface);
        self.closing.borrow_mut().push(Closing {
            snaps,
            loc,
            geo,
            decorate: (!tiled && !own_shadow && window.toplevel().is_some()) || crate::titlebar::has_bar(window),
            focused,
            bar: crate::titlebar::has_bar(window).then(|| crate::titlebar::title(window)),
            since: std::time::Instant::now(),
            ctx,
            owned: false,
        });
        self.queue_redraw();
    }
}
