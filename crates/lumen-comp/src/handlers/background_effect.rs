//! ext-background-effect-v1: apps ask for blur behind parts of their windows (GTK 4.24 turns a
//! CSS `backdrop-filter: blur()` over a transparent window into this). The region is
//! double-buffered surface state; the renderer draws the blurred wallpaper behind it.

use smithay::{
    reexports::wayland_server::{Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource},
    utils::{Logical, Rectangle},
    wayland::compositor::{self, Cacheable, RectangleKind},
};
use wayland_protocols::ext::background_effect::v1::server::{
    ext_background_effect_manager_v1::{self, Capability, ExtBackgroundEffectManagerV1},
    ext_background_effect_surface_v1::{self, ExtBackgroundEffectSurfaceV1},
};
use wayland_server::protocol::wl_surface::WlSurface;

use crate::Lumen;

/// The blur region of a surface, surface-local. Empty = no blur.
#[derive(Debug, Default, Clone)]
pub struct BlurRegion {
    pub rects: Vec<(RectangleKind, Rectangle<i32, Logical>)>,
}

impl Cacheable for BlurRegion {
    fn commit(&mut self, _dh: &DisplayHandle) -> Self {
        self.clone()
    }
    fn merge_into(self, into: &mut Self, _dh: &DisplayHandle) {
        *into = self;
    }
}

/// Blur rectangles of a surface from its state (added ones only; cut-outs are rare and
/// ignored). Takes the state, not the surface: callers walk surface trees, which hold it.
pub fn blur_rects(s: &compositor::SurfaceData) -> Vec<Rectangle<i32, Logical>> {
    s.cached_state
        .get::<BlurRegion>()
        .current()
        .rects
        .iter()
        .filter(|(k, _)| matches!(k, RectangleKind::Add))
        .map(|(_, r)| *r)
        .collect()
}

/// The separate pieces of a region (rects that overlap or touch belong together), each as its
/// bounding box and a corner radius read off how far its top and bottom rows are inset.
pub fn pieces(rects: &[Rectangle<i32, Logical>]) -> Vec<(Rectangle<i32, Logical>, i32)> {
    let n = rects.len();
    let mut parent: Vec<usize> = (0..n).collect();
    fn find(p: &mut [usize], mut i: usize) -> usize {
        while p[i] != i {
            p[i] = p[p[i]];
            i = p[i];
        }
        i
    }
    let touch = |a: &Rectangle<i32, Logical>, b: &Rectangle<i32, Logical>| {
        a.loc.x <= b.loc.x + b.size.w && b.loc.x <= a.loc.x + a.size.w && a.loc.y <= b.loc.y + b.size.h && b.loc.y <= a.loc.y + a.size.h
    };
    for i in 0..n {
        for j in i + 1..n {
            if touch(&rects[i], &rects[j]) {
                let (a, b) = (find(&mut parent, i), find(&mut parent, j));
                if a != b {
                    parent[a] = b;
                }
            }
        }
    }
    let mut groups: Vec<(usize, Vec<Rectangle<i32, Logical>>)> = Vec::new();
    for i in 0..n {
        let root = find(&mut parent, i);
        match groups.iter_mut().find(|(r, _)| *r == root) {
            Some((_, g)) => g.push(rects[i]),
            None => groups.push((root, vec![rects[i]])),
        }
    }
    groups
        .into_iter()
        .filter_map(|(_, g)| {
            let bbox = g.iter().copied().reduce(|a, b| a.merge(b))?;
            // Only rows in the top or bottom corner band say anything about the radius.
            let band = (bbox.size.h / 2).min(64);
            let radius = g
                .iter()
                .filter(|r| r.loc.y < bbox.loc.y + band || r.loc.y + r.size.h > bbox.loc.y + bbox.size.h - band)
                .map(|r| (r.loc.x - bbox.loc.x).max(bbox.loc.x + bbox.size.w - r.loc.x - r.size.w))
                .max()
                .unwrap_or(0)
                .min(band);
            Some((bbox, radius))
        })
        .collect()
}

pub fn init(dh: &DisplayHandle) {
    dh.create_global::<Lumen, ExtBackgroundEffectManagerV1, _>(1, ());
}

impl GlobalDispatch<ExtBackgroundEffectManagerV1, ()> for Lumen {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<ExtBackgroundEffectManagerV1>, _: &(), init: &mut DataInit<'_, Self>) {
        let m = init.init(resource, ());
        m.capabilities(Capability::Blur);
    }
}

impl Dispatch<ExtBackgroundEffectManagerV1, ()> for Lumen {
    fn request(
        _: &mut Self,
        _: &Client,
        manager: &ExtBackgroundEffectManagerV1,
        request: ext_background_effect_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        if let ext_background_effect_manager_v1::Request::GetBackgroundEffect { id, surface } = request {
            let taken = compositor::with_states(&surface, |s| {
                s.data_map.insert_if_missing(|| std::cell::Cell::new(false));
                s.data_map.get::<std::cell::Cell<bool>>().unwrap().replace(true)
            });
            if taken {
                manager.post_error(ext_background_effect_manager_v1::Error::BackgroundEffectExists, "surface already has a background effect");
                return;
            }
            init.init(id, surface);
        }
    }
}

impl Dispatch<ExtBackgroundEffectSurfaceV1, WlSurface> for Lumen {
    fn request(
        _: &mut Self,
        _: &Client,
        effect: &ExtBackgroundEffectSurfaceV1,
        request: ext_background_effect_surface_v1::Request,
        surface: &WlSurface,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        match request {
            ext_background_effect_surface_v1::Request::SetBlurRegion { region } => {
                if !surface.is_alive() {
                    effect.post_error(ext_background_effect_surface_v1::Error::SurfaceDestroyed, "surface destroyed");
                    return;
                }
                let rects = region.map(|r| compositor::get_region_attributes(&r).rects).unwrap_or_default();
                compositor::with_states(surface, |s| {
                    s.cached_state.get::<BlurRegion>().pending().rects = rects;
                });
            }
            ext_background_effect_surface_v1::Request::Destroy => {
                if surface.is_alive() {
                    compositor::with_states(surface, |s| {
                        s.cached_state.get::<BlurRegion>().pending().rects.clear();
                        if let Some(c) = s.data_map.get::<std::cell::Cell<bool>>() {
                            c.set(false);
                        }
                    });
                }
            }
            _ => {}
        }
    }
}

// KDE's blur protocol (org_kde_kwin_blur): Alacritty (`window.blur`), kitty, Konsole and
// Kvantum-translucent Qt apps ask for blur through it. Same region state as above; a region of
// None means the whole surface.

use wayland_protocols_plasma::blur::server::{
    org_kde_kwin_blur::{self, OrgKdeKwinBlur},
    org_kde_kwin_blur_manager::{self, OrgKdeKwinBlurManager},
};

/// "The whole surface": clamped to the window when drawn.
pub const WHOLE: i32 = 1 << 24;

/// A blur object's pending region (applied by its commit, then the surface's).
pub struct KdeBlur {
    surface: WlSurface,
    region: std::sync::Mutex<Option<Vec<(RectangleKind, Rectangle<i32, Logical>)>>>,
}

pub fn init_kde(dh: &DisplayHandle) {
    dh.create_global::<Lumen, OrgKdeKwinBlurManager, _>(1, ());
}

impl GlobalDispatch<OrgKdeKwinBlurManager, ()> for Lumen {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<OrgKdeKwinBlurManager>, _: &(), init: &mut DataInit<'_, Self>) {
        init.init(resource, ());
    }
}

impl Dispatch<OrgKdeKwinBlurManager, ()> for Lumen {
    fn request(_: &mut Self, _: &Client, _: &OrgKdeKwinBlurManager, request: org_kde_kwin_blur_manager::Request, _: &(), _: &DisplayHandle, init: &mut DataInit<'_, Self>) {
        match request {
            org_kde_kwin_blur_manager::Request::Create { id, surface } => {
                init.init(id, KdeBlur { surface, region: std::sync::Mutex::new(None) });
            }
            org_kde_kwin_blur_manager::Request::Unset { surface } => {
                if surface.is_alive() {
                    compositor::with_states(&surface, |s| s.cached_state.get::<BlurRegion>().pending().rects.clear());
                }
            }
            _ => {}
        }
    }
}

impl Dispatch<OrgKdeKwinBlur, KdeBlur> for Lumen {
    fn request(_: &mut Self, _: &Client, _: &OrgKdeKwinBlur, request: org_kde_kwin_blur::Request, data: &KdeBlur, _: &DisplayHandle, _: &mut DataInit<'_, Self>) {
        match request {
            org_kde_kwin_blur::Request::SetRegion { region } => {
                *data.region.lock().unwrap() = region.map(|r| compositor::get_region_attributes(&r).rects);
            }
            org_kde_kwin_blur::Request::Commit => {
                if !data.surface.is_alive() {
                    return;
                }
                let rects = data
                    .region
                    .lock()
                    .unwrap()
                    .clone()
                    .unwrap_or_else(|| vec![(RectangleKind::Add, Rectangle::new((0, 0).into(), (WHOLE, WHOLE).into()))]);
                compositor::with_states(&data.surface, |s| s.cached_state.get::<BlurRegion>().pending().rects = rects);
            }
            _ => {}
        }
    }
}
