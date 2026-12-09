//! Frame pipeline.
//!
//! 1. Backdrop: wallpaper, background/bottom layers and windows, drawn into a texture.
//! 2. Blur: dual Kawase, down to 1/2^n and back up to 1/2.
//! 3. Output: the backdrop, then each glass region sampling the blurred texture, then the
//!    top/overlay layer surfaces (the content that sits on glass).

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            element::{surface::WaylandSurfaceRenderElement, AsRenderElements, Element, RenderElement},
            gles::{GlesError, GlesFrame, GlesRenderer, GlesTexProgram, GlesTexture, Uniform},
            Bind, Color32F, Frame, ImportMem, Offscreen, Renderer, Texture,
        },
    },
    desktop::{layer_map_for_output, LayerSurface},
    output::Output,
    utils::{Buffer as BufferCoord, Physical, Point, Rectangle, Scale, Size, Transform},
    wayland::shell::wlr_layer::{Anchor, Layer},
};

use smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState;
use smithay::backend::renderer::element::utils::RescaleRenderElement;
use crate::{
    glass::{Material, Programs},
    state::Lumen,
};

type Elem = WaylandSurfaceRenderElement<GlesRenderer>;

smithay::backend::renderer::element::render_elements! {
    /// A window's content: its live surfaces, or the picture it left when it closed.
    pub WinElem<=GlesRenderer>;
    Surface=WaylandSurfaceRenderElement<GlesRenderer>,
    Snap=smithay::backend::renderer::element::texture::TextureRenderElement<GlesTexture>,
}

enum Pointer {
    None,
    Elements(Vec<Elem>),
    Texture(GlesTexture, Point<i32, Physical>),
}

/// One glass shape on an output, in output physical px.
type BlurKey = (
    Vec<Rectangle<i32, Physical>>,
    Vec<(smithay::backend::renderer::element::Id, smithay::backend::renderer::utils::CommitCounter, Rectangle<i32, Physical>)>,
    usize,
);

#[derive(Debug, Clone, Copy)]
pub struct GlassRegion {
    pub rect: Rectangle<f64, Physical>,
    pub radius: f64,
    pub material: Material,
    /// Fading in or out.
    pub alpha: f32,
    /// Pointer interaction (v7): hover 0..1, press 0..1, light point in physical px from the
    /// rect's top-left corner.
    pub interact: [f32; 4],
    /// v8 group (0 = none); regions of one surface with the same group melt together.
    pub group: u32,
    /// Two merged shapes (rect, radius; output px): `rect` is then their bounds and the glass
    /// takes the smooth union of the two as its shape.
    pub shapes: Option<[(Rectangle<f64, Physical>, f64); 2]>,
    /// Release shimmer: how far the band has run round the rim (0 = none).
    pub shimmer: f32,
}

/// No pointer on it.
pub const IDLE: [f32; 4] = [0.0; 4];

/// How far (logical px) the smooth union of a group reaches: shapes closer than this fuse.
pub const MELT: f64 = 14.0;

/// Melts each group among `regions` (one surface's, from `from` on): the first two regions of a
/// group become one region over their bounds with both shapes, when they are close enough to
/// touch through the smooth union; otherwise both stay as they are.
pub fn melt_groups(regions: &mut Vec<GlassRegion>, from: usize, scale: f64) {
    let k = MELT * scale;
    let mut i = from;
    while i < regions.len() {
        let gid = regions[i].group;
        if gid == 0 || regions[i].shapes.is_some() {
            i += 1;
            continue;
        }
        if let Some(j) = (i + 1..regions.len()).find(|&j| regions[j].group == gid) {
            let (a, b) = (regions[i].rect, regions[j].rect);
            let gap_x = (b.loc.x - (a.loc.x + a.size.w)).max(a.loc.x - (b.loc.x + b.size.w)).max(0.0);
            let gap_y = (b.loc.y - (a.loc.y + a.size.h)).max(a.loc.y - (b.loc.y + b.size.h)).max(0.0);
            if gap_x.hypot(gap_y) < k {
                let (x0, y0) = (a.loc.x.min(b.loc.x), a.loc.y.min(b.loc.y));
                let (x1, y1) = ((a.loc.x + a.size.w).max(b.loc.x + b.size.w), (a.loc.y + a.size.h).max(b.loc.y + b.size.h));
                let other = regions.remove(j);
                let r = &mut regions[i];
                let bounds = Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into());
                // The light point stays where it was on the first shape.
                r.interact[2] += (a.loc.x - x0) as f32;
                r.interact[3] += (a.loc.y - y0) as f32;
                r.shapes = Some([(a, r.radius), (b, other.radius)]);
                r.rect = bounds;
                r.alpha = r.alpha.max(other.alpha);
            }
        }
        i += 1;
    }
}

#[derive(Default)]
pub struct Pipeline {
    programs: Option<Programs>,
    size: Size<i32, Physical>,
    backdrop: Option<GlesTexture>,
    down: Vec<GlesTexture>,
    up: Vec<GlesTexture>,
    /// Two Kawase steps down and one up (half size): MacShell's light ~7 px control blur.
    light: Option<GlesTexture>,
    wallpaper: Option<GlesTexture>,
    wallpaper_failed: bool,
    wallpaper_gen: u64,
    /// The live wallpaper (`wallpaper = sun`), drawn by a shader; and its frame the blur under
    /// glass was made with.
    sun: crate::wallpaper::Target,
    blur_sun: u64,
    blur_sun_at: Option<std::time::Instant>,
    /// What was under the glass when the blur was last made; equal means the blur is current.
    blur_key: Option<BlurKey>,
    bars: std::collections::HashMap<crate::titlebar::Look, GlesTexture>,
    /// Blur behind app windows: a copy of everything drawn under the window so far (other
    /// windows too), blurred just around it.
    wscene: Option<GlesTexture>,
    wdown: Vec<GlesTexture>,
    wup: Vec<GlesTexture>,
    /// The app switcher's content, made once per look.
    switcher_tex: Option<(crate::switcher::Look, GlesTexture)>,
    osd_tex: Option<(crate::osd::Look, GlesTexture)>,
    /// When backdrop brightness was last measured for glass clients.
    luma_at: Option<std::time::Instant>,
    /// The last frame without the pointer: when only the pointer moved, this is copied out and
    /// the pointer drawn on it (no scene, no glass).
    scene_cache: Option<GlesTexture>,
    scene_cache_ok: bool,
    /// Theme pointers by name: texture, hotspot (px), for scale.
    cursors: std::collections::HashMap<String, Option<(GlesTexture, (i32, i32), f64)>>,
}

/// Loads pointer `name` of the GNOME cursor theme at `px`.
fn load_cursor(name: &str, px: u32) -> Option<(Vec<u8>, u32, u32, (i32, i32))> {
    let gs = |key: &str| {
        std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", key])
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().trim_matches('\'').to_string())
    };
    let theme = std::env::var("XCURSOR_THEME").ok().or_else(|| gs("cursor-theme")).unwrap_or_else(|| "default".into());
    let path = xcursor::CursorTheme::load(&theme)
        .load_icon(name)
        .or_else(|| xcursor::CursorTheme::load(&theme).load_icon("default"))
        .or_else(|| xcursor::CursorTheme::load(&theme).load_icon("left_ptr"))
        .or_else(|| xcursor::CursorTheme::load("Adwaita").load_icon("default"))?;
    let images = xcursor::parser::parse_xcursor(&std::fs::read(path).ok()?)?;
    let best = images.iter().min_by_key(|i| (i.size as i64 - px as i64).abs())?;
    Some((best.pixels_rgba.clone(), best.width, best.height, (best.xhot as i32, best.yhot as i32)))
}

impl Pipeline {
    fn ensure_targets(&mut self, renderer: &mut GlesRenderer, size: Size<i32, Physical>, passes: usize) -> Result<(), GlesError> {
        if self.programs.is_none() {
            self.programs = Some(Programs::compile(renderer)?);
        }
        if self.size == size && self.backdrop.is_some() && self.down.len() == passes {
            return Ok(());
        }
        let make = |r: &mut GlesRenderer, w: i32, h: i32| -> Result<GlesTexture, GlesError> {
            Offscreen::<GlesTexture>::create_buffer(r, Fourcc::Abgr8888, Size::<i32, BufferCoord>::from((w.max(1), h.max(1))))
        };
        self.blur_key = None;
        self.scene_cache = None;
        self.scene_cache_ok = false;
        self.wscene = Some(make(renderer, size.w, size.h)?);
        self.wdown.clear();
        self.wup.clear();
        for i in 1..=passes {
            self.wdown.push(make(renderer, size.w >> i, size.h >> i)?);
        }
        for i in (1..passes).rev() {
            self.wup.push(make(renderer, size.w >> i, size.h >> i)?);
        }
        self.backdrop = Some(make(renderer, size.w, size.h)?);
        self.down.clear();
        self.up.clear();
        for i in 1..=passes {
            self.down.push(make(renderer, size.w >> i, size.h >> i)?);
        }
        // Up targets for levels passes-1 .. 1 (the last one, level 1, is the blurred result).
        for i in (1..passes).rev() {
            self.up.push(make(renderer, size.w >> i, size.h >> i)?);
        }
        self.light = Some(make(renderer, size.w >> 1, size.h >> 1)?);
        if self.size != size {
            self.wallpaper = None;
            self.blur_key = None;
        }
        self.size = size;
        Ok(())
    }

    /// The wallpaper and desktop layers, blurred (for blur behind app windows). Cached until
    /// they change.
    #[allow(clippy::too_many_arguments)]
    fn wallpaper(&mut self, renderer: &mut GlesRenderer, state: &Lumen) -> Option<GlesTexture> {
        if crate::wallpaper::variant(state.config.wallpaper.as_deref()).is_some() {
            // (None until the wallpaper's clock has ticked once, a moment after start)
            return self.sun.picture(renderer, self.size);
        }
        if self.wallpaper_gen != state.settings.wallpaper_gen {
            self.wallpaper_gen = state.settings.wallpaper_gen;
            self.wallpaper = None;
            self.wallpaper_failed = false;
            self.blur_key = None;
        }
        if self.wallpaper.is_none() && !self.wallpaper_failed {
            let path = match &state.config.wallpaper {
                Some(p) if p.as_os_str() == "test" => None,
                Some(p) if p.as_os_str() == "gnome" => gnome_wallpaper(),
                Some(p) => Some(p.clone()),
                None => None,
            };
            let img = match &path {
                Some(path) => match load_image(path) {
                    Ok(img) => img,
                    Err(e) => {
                        tracing::warn!("wallpaper {}: {e}", path.display());
                        demo_wallpaper()
                    }
                },
                None => demo_wallpaper(),
            };
            // Crop and scale to the output once: sampling a huge texture every frame costs real
            // GPU time at 240 Hz.
            let img = cover_resize(img, self.size.w.max(1) as u32, self.size.h.max(1) as u32);
            crate::glass::set_wallpaper_colour(&img);
            // The lock screen draws the same picture.
            if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(|d| std::path::PathBuf::from(d).join("lumen")) {
                let copy = img.clone();
                std::thread::spawn(move || {
                    let _ = std::fs::create_dir_all(&dir);
                    let tmp = dir.join("wallpaper.png.tmp");
                    if copy.save_with_format(&tmp, image::ImageFormat::Png).is_ok() {
                        let _ = std::fs::rename(&tmp, dir.join("wallpaper.png"));
                    }
                });
            }
            let size = Size::<i32, BufferCoord>::from((img.width() as i32, img.height() as i32));
            match renderer.import_memory(img.as_raw(), Fourcc::Abgr8888, size, false) {
                Ok(tex) => self.wallpaper = Some(tex),
                Err(e) => {
                    tracing::warn!("wallpaper upload failed: {e}");
                    self.wallpaper_failed = true;
                }
            }
        }
        self.wallpaper.clone()
    }

    /// Renders one frame of `output` into `target`.
    pub fn render_output<'b>(
        &mut self,
        renderer: &mut GlesRenderer,
        target: &mut <GlesRenderer as smithay::backend::renderer::RendererSuper>::Framebuffer<'b>,
        state: &Lumen,
        output: &Output,
        cursor_only: bool,
    ) -> Result<(), GlesError> {
        let Some(mode) = output.current_mode() else {
            return Ok(());
        };
        let size = mode.size;
        let transform = output.current_transform();
        let scale = output.current_scale().fractional_scale();
        let passes = state.config.blur_passes.clamp(1, 6);
        self.ensure_targets(renderer, size, passes)?;
        let full_px = Rectangle::<i32, Physical>::from_size(size);
        // Only the pointer moved: last frame's picture, the pointer on top.
        if cursor_only && self.scene_cache_ok && state.draw_cursor {
            if let Some(cache) = self.scene_cache.as_mut() {
                use smithay::backend::renderer::{Blit, TextureFilter};
                let cfb = renderer.bind(cache)?;
                renderer.blit(&cfb, target, full_px, full_px, TextureFilter::Nearest)?;
                drop(cfb);
                let pointer = self.pointer(renderer, state, output, scale);
                let mut frame = renderer.render(target, size, transform)?;
                draw_pointer(&mut frame, pointer, scale)?;
                let _ = frame.finish()?;
                return Ok(());
            }
        }
        self.scene_cache_ok = false;
        let wallpaper = self.wallpaper(renderer, state);

        // Windows that just closed: copy their last picture into textures of our own before
        // the client's buffers are reused.
        for c in state.closing.borrow_mut().iter_mut().filter(|c| !c.owned) {
            c.owned = true;
            for s in &mut c.snaps {
                let size = s.texture.size();
                let Ok(mut copy) = Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, size) else {
                    continue;
                };
                let ok = (|| -> Result<(), GlesError> {
                    let mut fb = renderer.bind(&mut copy)?;
                    let px = Size::<i32, Physical>::from((size.w, size.h));
                    let mut frame = renderer.render(&mut fb, px, Transform::Normal)?;
                    let full = Rectangle::<i32, Physical>::from_size(px);
                    frame.clear(Color32F::new(0.0, 0.0, 0.0, 0.0), &[full])?;
                    frame.render_texture_from_to(&s.texture, Rectangle::from_size(size.to_f64()), full, &[full], &[], Transform::Normal, 1.0, None, &[])?;
                    let _ = frame.finish()?;
                    Ok(())
                })();
                if ok.is_ok() {
                    s.texture = copy;
                }
            }
        }
        // Collect everything first: the frames borrow the renderer.
        let (below, mut windows) = scene_below(renderer, state, output, scale);
        // Title bar textures, made once per look; looks no longer on screen are dropped.
        let mut used = std::collections::HashSet::new();
        for w in &mut windows {
            if let Some((look, tex)) = &mut w.bar {
                if !self.bars.contains_key(look) {
                    let radius = (WINDOW_RADIUS * scale) as f32;
                    if let Some(pm) = crate::titlebar::render(look, radius) {
                        let size = Size::<i32, BufferCoord>::from((pm.width() as i32, pm.height() as i32));
                        if let Ok(t) = renderer.import_memory(pm.data(), Fourcc::Abgr8888, size, false) {
                            self.bars.insert(look.clone(), t);
                        }
                    }
                }
                *tex = self.bars.get(look).cloned();
                used.insert(look.clone());
            }
        }
        self.bars.retain(|k, _| used.contains(k));
        // A fullscreen window hides the menu bar and dock, as on macOS, until the pointer goes
        // to the top (menu bar) or bottom (dock) edge.
        let shown = state.top_layers_shown(output);
        let fullscreen = shown != (true, true);
        let mut above = layers_where(renderer, output, scale, Layer::Top, |l| crate::state::layer_shown(l, shown));
        above.extend(layers(renderer, output, scale, &[Layer::Overlay]));
        let mut regions = glass_regions(state, output, scale);
        {
            // Popovers springing open keep frames coming; ids of gone surfaces are dropped.
            use smithay::reexports::wayland_server::Resource;
            let map = layer_map_for_output(output);
            let alive: Vec<_> = map.layers().map(|l| l.wl_surface().id()).collect();
            if map.layers().any(|l| pop_anim(l).is_some()) {
                state.animating.set(true);
            }
            drop(map);
            pop_forget_dead(&alive);
        }
        if fullscreen {
            // Glass of hidden surfaces goes too: keep the half of the screen that is shown.
            let half = size.h as f64 / 2.0;
            regions.retain(|r| if r.rect.loc.y < half { shown.0 } else { shown.1 });
        }
        // The app switcher: glass in the middle of the screen, its content drawn on top later.
        let mut switcher: Option<(Rectangle<f64, Physical>, GlesTexture)> = None;
        if state.switcher.as_ref().is_some_and(|s| !s.visible()) {
            state.animating.set(true);
        }
        match state.switcher_look(scale) {
            Some(look) => {
                if self.switcher_tex.as_ref().is_none_or(|(l, _)| *l != look) {
                    self.switcher_tex = crate::switcher::render(&look).and_then(|pm| {
                        let sz = Size::<i32, BufferCoord>::from((pm.width() as i32, pm.height() as i32));
                        renderer.import_memory(pm.data(), Fourcc::Abgr8888, sz, false).ok().map(|t| (look.clone(), t))
                    });
                }
                if let (Some((_, tex)), Some(sw)) = (&self.switcher_tex, state.switcher.as_ref()) {
                    let (w, h) = sw.size();
                    let (w, h) = (w as f64 * scale, h as f64 * scale);
                    let rect = Rectangle::<f64, Physical>::new(((size.w as f64 - w) / 2.0, (size.h as f64 - h) / 2.0).into(), (w, h).into());
                    regions.push(GlassRegion { rect, radius: crate::switcher::RADIUS as f64 * scale, material: Material::SLAB, alpha: 1.0, interact: IDLE, group: 0, shapes: None, shimmer: 0.0 });
                    switcher = Some((rect, tex.clone()));
                }
            }
            None => self.switcher_tex = None,
        }
        // Tiling preview: a glass sheet where the dragged window will go, growing in.
        if let (Some((rect, since)), Some(geo)) = (state.snap_preview, state.space.output_geometry(output)) {
            let t = (since.elapsed().as_secs_f64() / 0.18).min(1.0);
            if t < 1.0 {
                state.animating.set(true);
            }
            let e = 1.0 - (1.0 - t).powi(3);
            let r = rect.to_f64();
            let k = 0.94 + 0.06 * e;
            let (w, h) = (r.size.w * k, r.size.h * k);
            let loc = Point::<f64, smithay::utils::Logical>::from((r.loc.x + (r.size.w - w) / 2.0 - geo.loc.x as f64, r.loc.y + (r.size.h - h) / 2.0 - geo.loc.y as f64));
            let phys = Rectangle::<f64, smithay::utils::Logical>::new(loc, (w, h).into()).to_physical(scale);
            regions.push(GlassRegion { rect: phys, radius: 14.0 * scale, material: Material::CLEAR, alpha: (0.85 * e) as f32, interact: IDLE, group: 0, shapes: None, shimmer: 0.0 });
        }
        // The volume / brightness HUD, top right under the menu bar.
        let mut osd: Option<(Rectangle<f64, Physical>, GlesTexture, f32)> = None;
        match state.osd_look(scale) {
            Some((look, alpha)) => {
                state.animating.set(true);
                if self.osd_tex.as_ref().is_none_or(|(l, _)| *l != look) {
                    self.osd_tex = crate::osd::render(&look).and_then(|pm| {
                        let sz = Size::<i32, BufferCoord>::from((pm.width() as i32, pm.height() as i32));
                        renderer.import_memory(pm.data(), Fourcc::Abgr8888, sz, false).ok().map(|t| (look.clone(), t))
                    });
                }
                if let Some((_, tex)) = &self.osd_tex {
                    let (w, h) = (crate::osd::W as f64 * scale, crate::osd::H as f64 * scale);
                    let x = size.w as f64 - w - crate::osd::RIGHT as f64 * scale;
                    // Slides up a little as it fades.
                    let y = (crate::osd::TOP as f64 - 6.0 * (1.0 - alpha as f64)) * scale;
                    let rect = Rectangle::<f64, Physical>::new((x, y).into(), (w, h).into());
                    regions.push(GlassRegion { rect, radius: h / 2.0, material: Material::SLAB, alpha, interact: IDLE, group: 0, shapes: None, shimmer: 0.0 });
                    osd = Some((rect, tex.clone(), alpha));
                }
            }
            None => self.osd_tex = None,
        }
        let pointer = self.pointer(renderer, state, output, scale);
        let full = Rectangle::<i32, Physical>::from_size(size);

        if state.lock.is_locked() {
            // Only the lock client's surface; black until it has one.
            let lock: Vec<Elem> = match state.lock.surface_for(output) {
                Some(s) => smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                    renderer,
                    s.wl_surface(),
                    (0, 0),
                    Scale::from(scale),
                    1.0,
                    smithay::backend::renderer::element::Kind::Unspecified,
                ),
                None => Vec::new(),
            };
            let mut frame = renderer.render(target, size, transform)?;
            frame.clear(Color32F::new(0.0, 0.0, 0.0, 1.0), &[full])?;
            draw_elements(&mut frame, &lock.into_iter().rev().collect::<Vec<_>>(), scale)?;
            if !lock_empty_pointer(&pointer) {
                draw_pointer(&mut frame, pointer, scale)?;
            }
            let _ = frame.finish()?;
            return Ok(());
        }

        let dim = state.overview.as_ref().map(|o| 0.3 * o.progress().clamp(0.0, 1.0) as f32).unwrap_or(0.0);
        // 1. The scene under the glass. With an untransformed output it goes straight into the
        // output buffer and only the parts glass needs are copied into the backdrop (one
        // full-screen pass less); otherwise into the backdrop, copied out in step 3.
        //
        // Windows that asked for blur behind them (GTK glass, Lumen's own windows) cut the scene
        // into parts: what is drawn before such a window, other windows included, is blurred
        // around it and drawn under it as window glass, then the window and those above follow.
        let direct = transform == Transform::Normal && std::env::var_os("LUMEN_NO_DIRECT").is_none();
        let mut backdrop = self.backdrop.clone().unwrap();
        {
            let programs = self.programs.as_ref().unwrap();
            let (wscene, wdown, wup) = (self.wscene.clone(), self.wdown.clone(), self.wup.clone());
            macro_rules! on_scene {
                (|$f:ident| $body:expr) => {{
                    if direct {
                        let mut $f = renderer.render(target, size, Transform::Normal)?;
                        $body;
                        let _ = $f.finish()?;
                    } else {
                        let mut fb = renderer.bind(&mut backdrop)?;
                        let mut $f = renderer.render(&mut fb, size, Transform::Normal)?;
                        $body;
                        let _ = $f.finish()?;
                    }
                }};
            }
            // Each window, then its popups; a step whose glass needs what is drawn so far
            // blurred starts a new part of the scene.
            let mut steps: Vec<(usize, bool, bool)> = Vec::new();
            for (i, w) in windows.iter().enumerate() {
                steps.push((i, false, !w.blur.is_empty()));
                // The popup step also draws the window's control glass, over the window.
                if !w.popups.is_empty() || !w.over.is_empty() {
                    steps.push((i, true, !w.popup_blur.is_empty() || !w.over.is_empty()));
                }
            }
            let reach = (2i32 << passes) * 2 + (24.0 * scale) as i32;
            let mut s = 0usize;
            let mut base = true;
            loop {
                if !base {
                    let (i, pop, _) = steps[s];
                    let rects: Vec<&GlassRegion> = if pop {
                        windows[i].popup_blur.iter().chain(windows[i].over.iter()).collect()
                    } else {
                        windows[i].blur.iter().collect()
                    };
                    let areas: Vec<Rectangle<i32, Physical>> = rects
                        .into_iter()
                        .filter_map(|g| {
                            let r = &g.rect;
                            let (x0, y0) = (r.loc.x.floor() as i32 - reach, r.loc.y.floor() as i32 - reach);
                            let (x1, y1) = ((r.loc.x + r.size.w).ceil() as i32 + reach, (r.loc.y + r.size.h).ceil() as i32 + reach);
                            Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()).intersection(full)
                        })
                        .collect();
                    if let (Some(mut scene), false) = (wscene.clone(), areas.is_empty()) {
                        use smithay::backend::renderer::{Blit, TextureFilter};
                        {
                            let mut sfb = renderer.bind(&mut scene)?;
                            if direct {
                                for a in &areas {
                                    renderer.blit(&*target, &mut sfb, *a, *a, TextureFilter::Nearest)?;
                                }
                            } else {
                                let bfb = renderer.bind(&mut backdrop)?;
                                for a in &areas {
                                    renderer.blit(&bfb, &mut sfb, *a, *a, TextureFilter::Nearest)?;
                                }
                            }
                        }
                        if pop && !windows[i].over.is_empty() {
                            windows[i].over_backdrop = Some(scene.clone());
                        }
                        let mut src = scene;
                        for (j, dst) in wdown.iter().chain(wup.iter()).enumerate() {
                            let program = if j < wdown.len() { &programs.down } else { &programs.up };
                            pass(renderer, &src, &mut dst.clone(), program, 1.0, &areas, size)?;
                            src = dst.clone();
                        }
                        if pop {
                            windows[i].popup_backdrop = Some(src);
                        } else {
                            windows[i].backdrop = Some(src);
                        }
                    }
                }
                let mut e = if base { s } else { s + 1 };
                while e < steps.len() && !steps[e].2 {
                    e += 1;
                }
                let part = &steps[s..e];
                let windows = &windows;
                on_scene!(|frame| {
                    if base {
                        draw_scene(&mut frame, programs, wallpaper.as_ref(), &below, &[], size, scale, dim, true)?;
                    }
                    for &(i, pop, _) in part {
                        if pop {
                            draw_popups(&mut frame, programs, &windows[i], size, scale)?;
                        } else {
                            draw_window(&mut frame, programs, &windows[i], size, scale)?;
                        }
                    }
                });
                base = false;
                s = e;
                if s >= steps.len() {
                    break;
                }
            }
        }

        // 2. Blur, only when something is glass.
        let programs = self.programs.as_ref().unwrap();
        let blurred = if regions.is_empty() {
            None
        } else {
            // Blur only around glass: each region plus what its bend and the blur reach.
            let reach = (2i32 << passes) * 2 + (40.0 * scale) as i32;
            let areas: Vec<Rectangle<i32, Physical>> = regions
                .iter()
                .map(|r| {
                    let x0 = r.rect.loc.x.floor() as i32 - reach;
                    let y0 = r.rect.loc.y.floor() as i32 - reach;
                    let x1 = (r.rect.loc.x + r.rect.size.w).ceil() as i32 + reach;
                    let y1 = (r.rect.loc.y + r.rect.size.h).ceil() as i32 + reach;
                    Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into())
                })
                .collect();
            // Same elements, same commits, same places under the glass: last frame's blur holds.
            let sc = Scale::from(scale);
            let touches = |g: &Rectangle<i32, Physical>| areas.iter().any(|a| a.overlaps(*g));
            let mut elems = Vec::new();
            for e in &below {
                let g = e.geometry(sc);
                if touches(&g) {
                    elems.push((e.id().clone(), e.current_commit(), g));
                }
            }
            for w in &windows {
                for e in w.elems() {
                    let g = e.geometry(sc);
                    if touches(&g) {
                        elems.push((e.id().clone(), e.current_commit(), g));
                    }
                }
            }
            let key: BlurKey = (areas.clone(), elems, passes);
            // A moving wallpaper re-makes the blur at most 30 times a second: under frost
            // the difference can't be seen, and the blur is most of a frame's cost.
            let sun_moved = self.blur_sun != self.sun.drawn;
            let held = sun_moved && self.blur_sun_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(33));
            let fresh = self.blur_key.as_ref() == Some(&key) && !state.animating.get() && (!sun_moved || held);
            if !fresh {
                self.blur_sun = self.sun.drawn;
                self.blur_sun_at = Some(std::time::Instant::now());
            }
            self.blur_key = Some(key);
            if direct && !fresh {
                use smithay::backend::renderer::{Blit, TextureFilter};
                let mut bfb = renderer.bind(&mut backdrop)?;
                for a in &areas {
                    if let Some(a) = a.intersection(full) {
                        renderer.blit(&*target, &mut bfb, a, a, TextureFilter::Nearest)?;
                    }
                }
            }
            let mut src = backdrop.clone();
            if fresh {
                src = if passes == 1 { self.down[0].clone() } else { self.up.last().cloned().unwrap_or_else(|| self.down[0].clone()) };
            }
            for dst in self.down.iter().filter(|_| !fresh) {
                pass(renderer, &src, &mut dst.clone(), &programs.down, 1.0, &areas, size)?;
                src = dst.clone();
            }
            for dst in self.up.iter().filter(|_| !fresh) {
                pass(renderer, &src, &mut dst.clone(), &programs.up, 1.0, &areas, size)?;
                src = dst.clone();
            }
            if passes == 1 {
                // A single down pass is already at 1/2.
                src = self.down[0].clone();
            }
            // The light blur (controls, menu bar): one more up step from the quarter-size level.
            if !fresh && self.down.len() >= 2 {
                if let Some(light) = self.light.as_mut() {
                    pass(renderer, &self.down[1], light, &programs.up, 3.0, &areas, size)?;
                }
            }
            Some(src)
        };

        // How bright the glass backdrops are, for content that adapts (the menu bar's text).
        if let Some(blurred) = &blurred {
            if self.luma_at.is_none_or(|t| t.elapsed() >= std::time::Duration::from_millis(250)) {
                self.luma_at = Some(std::time::Instant::now());
                measure_backdrops(renderer, blurred, output, size, scale);
            }
        }

        // 3. Output.
        let mut frame = renderer.render(target, size, transform)?;
        if !direct {
            frame.clear(Color32F::new(0.0, 0.0, 0.0, 1.0), &[full])?;
            let src = Rectangle::<f64, BufferCoord>::from_size(backdrop.size().to_f64());
            frame.render_texture_from_to(&backdrop, src, full, &[Rectangle::from_size(size)], &[], Transform::Normal, 1.0, None, &[])?;
        }
        if let Some(blurred) = &blurred {
            // Controls and the menu bar read a light (~7 px) blur, popovers the full frost.
            let light = if self.down.len() >= 2 { self.light.clone() } else { None }.or_else(|| self.down.first().cloned()).unwrap_or_else(|| blurred.clone());
            for region in &regions {
                let tex = if region.material.frost == crate::glass::Frost::Light { &light } else { blurred };
                draw_glass(&mut frame, tex, &programs.glass, region, size, scale)?;
            }
        }
        draw_elements(&mut frame, &above, scale)?;
        if let Some((rect, tex, alpha)) = &osd {
            let dst = Rectangle::<i32, Physical>::new(rect.loc.to_i32_round(), tex.size().to_logical(1, Transform::Normal).to_physical(1).into());
            let src = Rectangle::<f64, BufferCoord>::from_size(tex.size().to_f64());
            frame.render_texture_from_to(tex, src, dst, &[Rectangle::from_size(dst.size)], &[], Transform::Normal, *alpha, None, &[])?;
        }
        if let Some((rect, tex)) = &switcher {
            let dst = Rectangle::<i32, Physical>::new(rect.loc.to_i32_round(), tex.size().to_logical(1, Transform::Normal).to_physical(1).into());
            let src = Rectangle::<f64, BufferCoord>::from_size(tex.size().to_f64());
            frame.render_texture_from_to(tex, src, dst, &[Rectangle::from_size(dst.size)], &[], Transform::Normal, 1.0, None, &[])?;
        }
        // The screenshot region being dragged, as on macOS: a light fill and a thin outline.
        if let (Some(Some(a)), false) = (state.region, state.capture_pending) {
            if let Some(geo) = state.space.output_geometry(output) {
                let b = state.seat.get_pointer().unwrap().current_location();
                let o = geo.loc.to_f64();
                let p0 = Point::<f64, smithay::utils::Logical>::from((a.x.min(b.x) - o.x, a.y.min(b.y) - o.y)).to_physical(scale).to_i32_round::<i32>();
                let p1 = Point::<f64, smithay::utils::Logical>::from((a.x.max(b.x) - o.x, a.y.max(b.y) - o.y)).to_physical(scale).to_i32_round::<i32>();
                let rect = Rectangle::<i32, Physical>::new(p0, (p1.x - p0.x, p1.y - p0.y).into());
                if !rect.is_empty() {
                    frame.draw_solid(rect, &[Rectangle::from_size(rect.size)], Color32F::new(0.16, 0.16, 0.16, 0.16))?;
                    let t = 1;
                    for edge in [
                        Rectangle::new(p0, (rect.size.w, t).into()),
                        Rectangle::new((p0.x, p1.y - t).into(), (rect.size.w, t).into()),
                        Rectangle::new(p0, (t, rect.size.h).into()),
                        Rectangle::new((p1.x - t, p0.y).into(), (t, rect.size.h).into()),
                    ] {
                        frame.draw_solid(edge, &[Rectangle::from_size(edge.size)], Color32F::new(0.85, 0.85, 0.85, 0.85))?;
                    }
                }
            }
        }
        draw_screen_corners(&mut frame, self.programs.as_ref().unwrap(), size, transform, state.settings.current.screen_corners as f64 * scale)?;
        if !state.draw_cursor || state.capture_pending {
            draw_pointer(&mut frame, pointer, scale)?;
            let _ = frame.finish()?;
            return Ok(());
        }
        let _ = frame.finish()?;
        // Keep this frame without the pointer for frames where only the pointer moves.
        {
            use smithay::backend::renderer::{Blit, TextureFilter};
            if self.scene_cache.is_none() {
                self.scene_cache = Offscreen::<GlesTexture>::create_buffer(renderer, Fourcc::Abgr8888, Size::<i32, BufferCoord>::from((size.w, size.h))).ok();
            }
            if let Some(cache) = self.scene_cache.as_mut() {
                let mut cfb = renderer.bind(cache)?;
                self.scene_cache_ok = renderer.blit(&*target, &mut cfb, full_px, full_px, TextureFilter::Nearest).is_ok();
            }
        }
        let mut frame = renderer.render(target, size, transform)?;
        draw_pointer(&mut frame, pointer, scale)?;
        let _ = frame.finish()?;
        Ok(())
    }

    /// What to draw for the pointer on `output`, if we draw it at all.
    fn pointer(&mut self, renderer: &mut GlesRenderer, state: &Lumen, output: &Output, scale: f64) -> Pointer {
        use smithay::input::pointer::{CursorImageStatus, CursorImageSurfaceData};
        if !state.draw_cursor || state.capture_pending {
            return Pointer::None;
        }
        let Some(geo) = state.space.output_geometry(output) else {
            return Pointer::None;
        };
        let loc = state.seat.get_pointer().unwrap().current_location();
        if !geo.to_f64().contains(loc) {
            return Pointer::None;
        }
        let local = (loc - geo.loc.to_f64()).to_physical(scale);
        let crosshair = CursorImageStatus::Named(smithay::input::pointer::CursorIcon::Crosshair);
        let edge = state.cursor_override.map(CursorImageStatus::Named);
        let status = if state.region.is_some() { &crosshair } else if let Some(e) = edge.as_ref() { e } else { &state.cursor_status };
        match status {
            CursorImageStatus::Hidden => Pointer::None,
            CursorImageStatus::Surface(surface) => {
                let hotspot = smithay::wayland::compositor::with_states(surface, |s| {
                    s.data_map
                        .get::<CursorImageSurfaceData>()
                        .map(|d| d.lock().unwrap().hotspot)
                        .unwrap_or_default()
                });
                let at = (local - hotspot.to_f64().to_physical(scale)).to_i32_round();
                let elems: Vec<Elem> = smithay::backend::renderer::element::surface::render_elements_from_surface_tree(
                    renderer,
                    surface,
                    at,
                    Scale::from(scale),
                    1.0,
                    smithay::backend::renderer::element::Kind::Cursor,
                );
                Pointer::Elements(elems.into_iter().rev().collect())
            }
            CursorImageStatus::Named(icon) => {
                let name = icon.name();
                let stale = self.cursors.get(name).is_none_or(|c| c.as_ref().is_some_and(|c| c.2 != scale));
                if stale {
                    let loaded = load_cursor(name, (24.0 * scale).round() as u32).and_then(|(px, w, h, hot)| {
                        renderer
                            .import_memory(&px, Fourcc::Abgr8888, (w as i32, h as i32).into(), false)
                            .ok()
                            .map(|t| (t, hot, scale))
                    });
                    self.cursors.insert(name.to_string(), loaded);
                }
                match self.cursors.get(name).and_then(|c| c.as_ref()) {
                    Some((tex, hot, _)) => {
                        let at = Point::<i32, Physical>::from((local.x.round() as i32 - hot.0, local.y.round() as i32 - hot.1));
                        Pointer::Texture(tex.clone(), at)
                    }
                    None => Pointer::None,
                }
            }
        }
    }
}

/// Draws `src` into all of `dst` with a Kawase program.
fn pass(
    renderer: &mut GlesRenderer,
    src: &GlesTexture,
    dst: &mut GlesTexture,
    program: &GlesTexProgram,
    offset: f32,
    // Where glass needs the result, in full-size output px; only these parts are blurred.
    areas: &[Rectangle<i32, Physical>],
    full: Size<i32, Physical>,
) -> Result<(), GlesError> {
    let dst_size = dst.size();
    let out = Size::<i32, Physical>::from((dst_size.w, dst_size.h));
    let rect = Rectangle::<i32, Physical>::from_size(out);
    let (kx, ky) = (out.w as f64 / full.w.max(1) as f64, out.h as f64 / full.h.max(1) as f64);
    let damage: Vec<Rectangle<i32, Physical>> = areas
        .iter()
        .filter_map(|a| {
            let x0 = ((a.loc.x as f64 * kx).floor() as i32).max(0);
            let y0 = ((a.loc.y as f64 * ky).floor() as i32).max(0);
            let x1 = (((a.loc.x + a.size.w) as f64 * kx).ceil() as i32).min(out.w);
            let y1 = (((a.loc.y + a.size.h) as f64 * ky).ceil() as i32).min(out.h);
            (x1 > x0 && y1 > y0).then(|| Rectangle::new((x0, y0).into(), (x1 - x0, y1 - y0).into()))
        })
        .collect();
    if damage.is_empty() {
        return Ok(());
    }
    let halfpixel = [0.5 / dst_size.w as f32, 0.5 / dst_size.h as f32];
    let mut fb = renderer.bind(dst)?;
    let mut frame = renderer.render(&mut fb, out, Transform::Normal)?;
    frame.render_texture_from_to(
        src,
        Rectangle::from_size(src.size().to_f64()),
        rect,
        &damage,
        &[],
        Transform::Normal,
        1.0,
        Some(program),
        &[Uniform::new("halfpixel", halfpixel), Uniform::new("offset", offset)],
    )?;
    let _ = frame.finish()?;
    Ok(())
}

/// Average brightness of the blurred backdrop under each glass layer surface, sent to its
/// client (lumen_glass_v1.backdrop).
fn measure_backdrops(renderer: &mut GlesRenderer, blurred: &GlesTexture, output: &Output, size: Size<i32, Physical>, scale: f64) {
    use smithay::backend::renderer::ExportMem;
    let map = layer_map_for_output(output);
    let tex = blurred.size();
    let k = tex.w as f64 / size.w.max(1) as f64;
    for layer in [Layer::Top, Layer::Overlay] {
        for surface in map.layers_on(layer) {
            let Some(geo) = map.layer_geometry(surface) else {
                continue;
            };
            // The first region is what content sits on (the bar; a menu's title pill).
            let regions = crate::handlers::lumen_shell::current_regions(surface.wl_surface());
            let Some(bbox) = regions.first().map(|r| Rectangle::<i32, smithay::utils::Logical>::new((geo.loc.x + r.x, geo.loc.y + r.y).into(), (r.w, r.h).into())) else {
                continue;
            };
            let p = bbox.to_f64().to_physical(scale * k).to_i32_round::<i32>();
            let Some(p) = p.intersection(Rectangle::from_size((tex.w, tex.h).into())) else {
                continue;
            };
            let region = Rectangle::<i32, BufferCoord>::new((p.loc.x, p.loc.y).into(), (p.size.w, p.size.h).into());
            let Ok(mapping) = renderer.copy_texture(blurred, region, Fourcc::Abgr8888) else {
                continue;
            };
            let Ok(bytes) = renderer.map_texture(&mapping) else {
                continue;
            };
            let (mut sum, mut n) = (0u64, 0u64);
            // Every few pixels is plenty for an average of a blur.
            for px in bytes.chunks_exact(4).step_by(7) {
                sum += (px[0] as u64 * 299 + px[1] as u64 * 587 + px[2] as u64 * 114) / 1000;
                n += 1;
            }
            if n > 0 {
                crate::handlers::lumen_shell::send_backdrop(surface.wl_surface(), (sum / n) as u8);
            }
        }
    }
}

/// Merged shape `i` of a region as (x, y, w, h) in output px (zeros when not merged).
fn shape_uniform(region: &GlassRegion, i: usize) -> [f32; 4] {
    match region.shapes {
        Some(sh) => {
            let r = sh[i].0;
            [r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32]
        }
        None => [0.0; 4],
    }
}

fn draw_glass(
    frame: &mut GlesFrame<'_, '_>,
    blurred: &GlesTexture,
    program: &GlesTexProgram,
    region: &GlassRegion,
    size: Size<i32, Physical>,
    scale: f64,
) -> Result<(), GlesError> {
    draw_glass_alpha(frame, blurred, program, region, size, scale, region.alpha)
}

fn draw_glass_alpha(
    frame: &mut GlesFrame<'_, '_>,
    blurred: &GlesTexture,
    program: &GlesTexProgram,
    region: &GlassRegion,
    size: Size<i32, Physical>,
    scale: f64,
    alpha: f32,
) -> Result<(), GlesError> {
    draw_glass_clipped(frame, blurred, program, region, size, scale, alpha, None)
}

/// Glass of `region`, drawn only inside `clip` (output px) when given.
#[allow(clippy::too_many_arguments)]
fn draw_glass_clipped(
    frame: &mut GlesFrame<'_, '_>,
    blurred: &GlesTexture,
    program: &GlesTexProgram,
    region: &GlassRegion,
    size: Size<i32, Physical>,
    scale: f64,
    alpha: f32,
    clip: Option<Rectangle<f64, Physical>>,
) -> Result<(), GlesError> {
    let m = &region.material;
    let s = scale as f32;
    // MacShell's shadow reaches 3 + 9 px below and 9 px around.
    let pad = if m.shadow > 0.0 { (13.0 * s).ceil() as f64 + 2.0 } else { 2.0 };
    let r = region.rect;
    let x0 = (r.loc.x - pad).floor().max(0.0);
    let y0 = (r.loc.y - pad).floor().max(0.0);
    let x1 = (r.loc.x + r.size.w + pad).ceil().min(size.w as f64);
    let y1 = (r.loc.y + r.size.h + pad).ceil().min(size.h as f64);
    if x1 <= x0 || y1 <= y0 {
        return Ok(());
    }
    let dst = Rectangle::<i32, Physical>::new((x0 as i32, y0 as i32).into(), ((x1 - x0) as i32, (y1 - y0) as i32).into());
    // The part of dst to fill, relative to dst.
    let damage = match clip {
        None => Rectangle::from_size(dst.size),
        Some(c) => {
            let cx0 = (c.loc.x.floor() as i32 - dst.loc.x).max(0);
            let cy0 = (c.loc.y.floor() as i32 - dst.loc.y).max(0);
            let cx1 = ((c.loc.x + c.size.w).ceil() as i32 - dst.loc.x).min(dst.size.w);
            let cy1 = ((c.loc.y + c.size.h).ceil() as i32 - dst.loc.y).min(dst.size.h);
            if cx1 <= cx0 || cy1 <= cy0 {
                return Ok(());
            }
            Rectangle::new((cx0, cy0).into(), (cx1 - cx0, cy1 - cy0).into())
        }
    };
    let tex = blurred.size();
    let k = tex.w as f64 / size.w as f64; // texels per output px
    let src = Rectangle::<f64, BufferCoord>::new((x0 * k, y0 * k).into(), ((x1 - x0) * k, (y1 - y0) * k).into());
    frame.render_texture_from_to(
        blurred,
        src,
        dst,
        &[damage],
        &[],
        Transform::Normal,
        alpha,
        Some(program),
        &[
            Uniform::new("u_tex_size", [tex.w as f32, tex.h as f32]),
            Uniform::new("u_scale", k as f32),
            Uniform::new("u_rect", [r.loc.x as f32, r.loc.y as f32, r.size.w as f32, r.size.h as f32]),
            Uniform::new("u_radius", region.radius as f32),
            Uniform::new("u_px", s),
            Uniform::new("u_optics", [m.bezel, m.thickness, m.dispersion, m.magnify]),
            Uniform::new("u_tint", [m.tint, m.dark, m.saturation, m.grain]),
            Uniform::new("u_light", [m.rim, m.rim_tint, m.flat_inner, m.shadow]),
            Uniform::new("u_border", { let c = crate::glass::border_colour(); [c[0], c[1], c[2], m.border] }),
            Uniform::new("u_interact", region.interact),
            Uniform::new("u_fx", [region.shimmer, 0.0, 0.0, 0.0]),
            Uniform::new("u_shape_a", shape_uniform(region, 0)),
            Uniform::new("u_shape_b", shape_uniform(region, 1)),
            Uniform::new("u_shape_r", match region.shapes {
                Some([(_, ra), (_, rb)]) => [ra as f32, rb as f32, (MELT * scale) as f32, 1.0],
                None => [0.0; 4],
            }),
        ],
    )
}

/// Fills the output with `tex`, scaled to cover and centred.
/// Scales `img` to cover w x h and crops the centre.
fn cover_resize(img: image::RgbaImage, w: u32, h: u32) -> image::RgbaImage {
    if img.width() == w && img.height() == h {
        return img;
    }
    let k = (w as f64 / img.width() as f64).max(h as f64 / img.height() as f64);
    let (sw, sh) = (((img.width() as f64) * k).ceil() as u32, ((img.height() as f64) * k).ceil() as u32);
    let scaled = image::imageops::resize(&img, sw.max(w), sh.max(h), image::imageops::FilterType::Triangle);
    image::imageops::crop_imm(&scaled, (scaled.width() - w) / 2, (scaled.height() - h) / 2, w, h).to_image()
}

fn lock_empty_pointer(p: &Pointer) -> bool {
    matches!(p, Pointer::None)
}

fn draw_pointer(frame: &mut GlesFrame<'_, '_>, pointer: Pointer, scale: f64) -> Result<(), GlesError> {
    match pointer {
        Pointer::None => {}
        Pointer::Elements(elems) => draw_elements(frame, &elems, scale)?,
        Pointer::Texture(tex, at) => {
            let s = tex.size();
            let dst = Rectangle::<i32, Physical>::new(at, (s.w, s.h).into());
            frame.render_texture_from_to(&tex, Rectangle::from_size(s.to_f64()), dst, &[Rectangle::from_size(dst.size)], &[], Transform::Normal, 1.0, None, &[])?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_scene(
    frame: &mut GlesFrame<'_, '_>,
    programs: &Programs,
    wallpaper: Option<&GlesTexture>,
    below: &[Elem],
    windows: &[WindowDraw],
    size: Size<i32, Physical>,
    scale: f64,
    dim: f32,
    // Clear and draw the desktop first (the first part of the scene).
    base: bool,
) -> Result<(), GlesError> {
    if base {
        frame.clear(Color32F::new(0.05, 0.05, 0.06, 1.0), &[Rectangle::from_size(size)])?;
        if let Some(wp) = wallpaper {
            draw_cover(frame, wp, size)?;
        }
        draw_elements(frame, below, scale)?;
        if dim > 0.0 {
            frame.draw_solid(Rectangle::from_size(size), &[Rectangle::from_size(size)], Color32F::new(0.0, 0.0, 0.0, dim))?;
        }
    }
    for w in windows {
        draw_window(frame, programs, w, size, scale)?;
        draw_popups(frame, programs, w, size, scale)?;
    }
    Ok(())
}

fn draw_cover(frame: &mut GlesFrame<'_, '_>, tex: &GlesTexture, size: Size<i32, Physical>) -> Result<(), GlesError> {
    let t = tex.size().to_f64();
    let (ow, oh) = (size.w as f64, size.h as f64);
    let k = (t.w / ow).min(t.h / oh);
    let (sw, sh) = (ow * k, oh * k);
    let src = Rectangle::<f64, BufferCoord>::new(((t.w - sw) / 2.0, (t.h - sh) / 2.0).into(), (sw, sh).into());
    let dst = Rectangle::<i32, Physical>::from_size(size);
    frame.render_texture_from_to(tex, src, dst, &[dst], &[], Transform::Normal, 1.0, None, &[])
}

fn draw_elements(frame: &mut GlesFrame<'_, '_>, elements: &[Elem], scale: f64) -> Result<(), GlesError> {
    let scale = Scale::from(scale);
    for e in elements {
        let geo = e.geometry(scale);
        if geo.is_empty() {
            continue;
        }
        e.draw(frame, e.src(), geo, &[Rectangle::from_size(geo.size)], &[])?;
    }
    Ok(())
}

/// Layer surfaces of `which` layers, bottom first.
fn layers(renderer: &mut GlesRenderer, output: &Output, scale: f64, which: &[Layer]) -> Vec<Elem> {
    let map = layer_map_for_output(output);
    let mut out = Vec::new();
    for &layer in which {
        // layers_on() yields top-most first.
        let surfaces: Vec<LayerSurface> = map.layers_on(layer).rev().cloned().collect();
        for surface in surfaces {
            let Some(geo) = map.layer_geometry(&surface) else {
                continue;
            };
            let mut elems: Vec<Elem> = layer_elems(renderer, &surface, geo, scale);
            elems.reverse();
            out.extend(elems);
        }
    }
    out
}


/// Popovers that spring open (MacShell's Control Center): the surface grows out of its anchored
/// top-right corner from 94 % with a little overshoot (ease-out-back, 1.5) and fades in, 520 ms.
/// Done here on the GPU, so the client draws no extra frames for it.
const POP_NAMESPACES: &[&str] = &["lumen-calendar"];
const POP_SECS: f64 = 0.52;

thread_local! {
    static POP_START: std::cell::RefCell<std::collections::HashMap<smithay::reexports::wayland_server::backend::ObjectId, std::time::Instant>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

/// (scale, alpha) of a popping surface, None once it has settled (or for other surfaces).
fn pop_anim(surface: &LayerSurface) -> Option<(f64, f32)> {
    use smithay::reexports::wayland_server::Resource;
    if !POP_NAMESPACES.contains(&surface.namespace()) {
        return None;
    }
    let id = surface.wl_surface().id();
    let slow = std::env::var("LUMEN_ANIM_SLOW").ok().and_then(|v| v.parse::<f64>().ok()).unwrap_or(1.0).max(0.01);
    // The clock starts with the first buffer.
    let has_buffer = smithay::backend::renderer::utils::with_renderer_surface_state(surface.wl_surface(), |s| s.buffer().is_some()).unwrap_or(false);
    if !has_buffer {
        return Some((0.94, 0.0));
    }
    let t = POP_START.with(|m| {
        let mut m = m.borrow_mut();
        let start = *m.entry(id).or_insert_with(std::time::Instant::now);
        start.elapsed().as_secs_f64() / (POP_SECS * slow)
    });
    if t >= 1.0 {
        return None;
    }
    let s = 1.5;
    let u = t - 1.0;
    let e = 1.0 + (s + 1.0) * u * u * u + s * u * u;
    Some((0.94 + 0.06 * e, (e * 2.2).clamp(0.0, 1.0) as f32))
}

/// Forget surfaces that are gone (their ids may be reused).
fn pop_forget_dead(alive: &[smithay::reexports::wayland_server::backend::ObjectId]) {
    POP_START.with(|m| m.borrow_mut().retain(|k, _| alive.contains(k)));
}

/// Elements of one layer surface at `loc`, scaled about its top-right corner while it pops in.
fn layer_elems(renderer: &mut GlesRenderer, surface: &LayerSurface, geo: Rectangle<i32, smithay::utils::Logical>, scale: f64) -> Vec<Elem> {
    let loc: Point<i32, Physical> = geo.loc.to_physical_precise_round(scale);
    match pop_anim(surface) {
        Some((k, a)) => {
            let w = geo.size.w as f64 * scale;
            let loc2: Point<i32, Physical> = Point::from(((loc.x as f64 + w * (1.0 - k)).round() as i32, loc.y));
            surface.render_elements(renderer, loc2, Scale::from(scale * k), a)
        }
        None => surface.render_elements(renderer, loc, Scale::from(scale), 1.0),
    }
}

/// The surfaces of one layer that pass `keep`, bottom first.
fn layers_where(renderer: &mut GlesRenderer, output: &Output, scale: f64, layer: Layer, keep: impl Fn(&LayerSurface) -> bool) -> Vec<Elem> {
    let map = layer_map_for_output(output);
    let mut out = Vec::new();
    let surfaces: Vec<LayerSurface> = map.layers_on(layer).rev().filter(|l| keep(l)).cloned().collect();
    for surface in surfaces {
        let Some(geo) = map.layer_geometry(&surface) else {
            continue;
        };
        let mut elems: Vec<Elem> = layer_elems(renderer, &surface, geo, scale);
        elems.reverse();
        out.extend(elems);
    }
    out
}

/// Wallpaper-level layers and windows, bottom first.
/// One window's surfaces, bottom first, and how to frame them.
pub struct WindowDraw {
    elems: Vec<RescaleRenderElement<WinElem>>,
    /// The window frame (xdg geometry) on the output, physical px.
    frame: Rectangle<i32, Physical>,
    /// We round and shadow it: the client draws no shadow margin of its own and is not
    /// maximised/fullscreen.
    decorate: bool,
    /// Corner radius, logical px: Tahoe's 26, none while zoomed (the corners would show the
    /// wallpaper under the menu bar and at the screen's edges).
    radius: f64,
    focused: bool,
    alpha: f32,
    /// Scale applied (open animation, Mission Control): corners shrink with it.
    k: f64,
    /// Mission Control: the pointer is over this window's tile.
    highlight: bool,
    /// Mission Control: its close button shows, and how lit (pointer on the button).
    close: Option<f32>,
    /// Our title bar for X11 windows without one: its look and, once made, its texture.
    bar: Option<(crate::titlebar::Look, Option<GlesTexture>)>,
    /// Where the app asked for blur behind it (ext-background-effect), output px.
    blur: Vec<GlassRegion>,
    /// The blurred desktop to draw there.
    backdrop: Option<GlesTexture>,
    /// The window's popups (menus, popovers), back to front, drawn after it; their blur rects
    /// and the blur of everything under them, the window included.
    popups: Vec<RescaleRenderElement<WinElem>>,
    popup_blur: Vec<GlassRegion>,
    popup_backdrop: Option<GlesTexture>,
    /// Control glass the app asked for on top of itself (Frost::Sharp: toolbar buttons), and
    /// the scene with the window drawn, unblurred, that it refracts. Drawn in the popup step.
    over: Vec<GlassRegion>,
    over_backdrop: Option<GlesTexture>,
}

/// Window corner radius, logical px (macOS Tahoe: ~16 for plain windows).
/// Tahoe's window corner (logical px); GTK's stylesheet uses the same, sidebars sit 8 px in
/// with 18 px corners so the curves are concentric.
const WINDOW_RADIUS: f64 = 26.0;

impl WindowDraw {
    fn elems(&self) -> impl Iterator<Item = &RescaleRenderElement<WinElem>> {
        self.elems.iter().chain(self.popups.iter())
    }
}

/// The blurred desktop under the parts of `w` that asked for it.
fn draw_window_blur(frame: &mut GlesFrame<'_, '_>, programs: &crate::glass::Programs, w: &WindowDraw, size: Size<i32, Physical>, scale: f64) -> Result<(), GlesError> {
    let Some(tex) = &w.backdrop else {
        return Ok(());
    };
    for region in &w.blur {
        // With Lumen's frame, glass stays inside it. The window's own glass (WINDOW material:
        // GTK's region is the window minus its opaque content, plus its shadow margin) always
        // takes the frame's exact shape and is only clipped to the piece, so it draws no edge
        // of its own where it meets the content. Panes inside (sidebars) keep their shape.
        let mut region = region.clone();
        let mut clip = None;
        if w.decorate {
            let f = w.frame.to_f64();
            let Some(i) = region.rect.intersection(f) else {
                continue;
            };
            let window_glass = region.material.bezel == Material::WINDOW.bezel && region.material.border == Material::WINDOW.border;
            if window_glass {
                region.rect = f;
                region.radius = w.radius * scale * w.k;
                clip = Some(i);
            } else {
                region.rect = i;
            }
        }
        draw_glass_clipped(frame, tex, &programs.glass, &region, size, scale, w.alpha * region.alpha, clip)?;
    }
    Ok(())
}

/// Blur rects of `window`'s surfaces, in output px, after the window's own scaling about
/// `centre` by `k`.
fn window_blur_rects(window: &smithay::desktop::Window, render_loc: Point<i32, Physical>, centre: Point<i32, Physical>, k: f64, scale: f64) -> Vec<GlassRegion> {
    match smithay::wayland::seat::WaylandFocus::wl_surface(window) {
        Some(root) => surface_blur_rects(&root, render_loc, centre, k, scale),
        None => Vec::new(),
    }
}

/// Blur rects of the surface tree at `root` drawn at `render_loc`, in output px, after scaling
/// about `centre` by `k`.
fn surface_blur_rects(
    root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    render_loc: Point<i32, Physical>,
    centre: Point<i32, Physical>,
    k: f64,
    scale: f64,
) -> Vec<GlassRegion> {
    use smithay::wayland::compositor::{with_surface_tree_downward, SubsurfaceCachedState, TraversalAction};
    let mut out = Vec::new();
    let offset = |states: &smithay::wayland::compositor::SurfaceData, at: Point<i32, smithay::utils::Logical>| {
        if states.role == Some("subsurface") {
            at + states.cached_state.get::<SubsurfaceCachedState>().current().location
        } else {
            at
        }
    };
    with_surface_tree_downward(
        root,
        Point::<i32, smithay::utils::Logical>::from((0, 0)),
        |_, states, at| TraversalAction::DoChildren(offset(states, *at)),
        |_, states, at| {
            let at = offset(states, *at);
            let c0 = centre.to_f64();
            let o0 = render_loc.to_f64();
            let place = |r: Rectangle<i32, smithay::utils::Logical>| -> Rectangle<f64, Physical> {
                let r = Rectangle::<i32, smithay::utils::Logical>::new(r.loc + at, r.size).to_f64().to_physical(scale);
                let loc = Point::<f64, Physical>::from((c0.x + (o0.x + r.loc.x - c0.x) * k, c0.y + (o0.y + r.loc.y - c0.y) * k));
                Rectangle::new(loc, (r.size.w * k, r.size.h * k).into())
            };
            // Lumen's own apps (Settings) as windows: each region with the material it asked for.
            let start = out.len();
            for g in crate::handlers::lumen_shell::regions_in(states) {
                let rect = place(Rectangle::new((g.x, g.y).into(), (g.w, g.h).into()));
                let f = (scale * k) as f32;
                out.push(GlassRegion { rect, radius: g.radius as f64 * scale * k, material: g.material, alpha: g.alpha, interact: [g.interact[0], g.interact[1], g.interact[2] * f, g.interact[3] * f], group: g.group, shapes: None, shimmer: g.shimmer });
            }
            melt_groups(&mut out, start, scale * k);
            let rects = crate::handlers::background_effect::blur_rects(states);
            if rects.is_empty() {
                return;
            }
            let surface_size = states
                .data_map
                .get::<smithay::backend::renderer::utils::RendererSurfaceStateUserData>()
                .and_then(|d| d.lock().unwrap().surface_size())
                .unwrap_or_default();
            // KDE blur's "whole surface": the surface's own size, with our window corners.
            if rects.iter().any(|r| r.size.w >= crate::handlers::background_effect::WHOLE) {
                let rect = place(Rectangle::from_size(surface_size));
                out.push(GlassRegion { rect, radius: WINDOW_RADIUS * scale * k, material: Material::WINDOW, alpha: 1.0, interact: IDLE, group: 0, shapes: None, shimmer: 0.0 });
                return;
            }
            // GTK sends the union of every widget on glass (a rounded shape as a stack of rows).
            // Each separate piece is its own glass: a pane inside the window (a sidebar) gets a
            // real lens and rim, the whole window a shallow one.
            for (bbox, radius) in crate::handlers::background_effect::pieces(&rects) {
                let whole = bbox.size.w * 10 >= surface_size.w * 9 && bbox.size.h * 10 >= surface_size.h * 9;
                let material = if whole { Material::WINDOW } else { Material::SIDEBAR };
                out.push(GlassRegion { rect: place(bbox), radius: radius as f64 * scale * k, material, alpha: 1.0, interact: IDLE, group: 0, shapes: None, shimmer: 0.0 });
            }
        },
        |_, _, _| true,
    );
    out
}

/// A window's popups: their glass (the scene under them blurred, the window included), then them.
fn draw_popups(frame: &mut GlesFrame<'_, '_>, programs: &crate::glass::Programs, w: &WindowDraw, size: Size<i32, Physical>, scale: f64) -> Result<(), GlesError> {
    if let Some(tex) = &w.over_backdrop {
        for region in &w.over {
            let clip = w.decorate.then(|| w.frame.to_f64());
            draw_glass_clipped(frame, tex, &programs.glass, region, size, scale, w.alpha * region.alpha, clip)?;
        }
    }
    if let Some(tex) = &w.popup_backdrop {
        for region in &w.popup_blur {
            draw_glass_alpha(frame, tex, &programs.glass, region, size, scale, w.alpha * region.alpha)?;
        }
    }
    let sc = Scale::from(scale);
    for e in &w.popups {
        let geo = e.geometry(sc);
        if !geo.is_empty() {
            e.draw(frame, e.src(), geo, &[Rectangle::from_size(geo.size)], &[])?;
        }
    }
    Ok(())
}

/// The display's rounded black corners (`screen_corners` in settings, logical px; 0 = square).
fn draw_screen_corners(frame: &mut GlesFrame<'_, '_>, programs: &crate::glass::Programs, size: Size<i32, Physical>, transform: Transform, radius: f64) -> Result<(), GlesError> {
    let r = radius.round() as i32;
    if r <= 0 {
        return Ok(());
    }
    // The frame's own coordinates are the output's, before its transform.
    let size = transform.transform_size(size);
    let rf = r as f32;
    for (x, y, centre) in [
        (0, 0, [rf, rf]),
        (size.w - r, 0, [0.0, rf]),
        (0, size.h - r, [rf, 0.0]),
        (size.w - r, size.h - r, [0.0, 0.0]),
    ] {
        let dest = Rectangle::<i32, Physical>::new((x, y).into(), (r, r).into());
        frame.render_pixel_shader_to(
            &programs.screen_corner,
            Rectangle::from_size(dest.size.to_f64().to_logical(1.0).to_buffer(1.0, Transform::Normal)),
            dest,
            dest.size.to_logical(1).to_buffer(1, Transform::Normal),
            Some(&[Rectangle::from_size(dest.size)]),
            1.0,
            &[Uniform::new("u_centre", centre), Uniform::new("u_radius", rf)],
        )?;
    }
    Ok(())
}

fn draw_window(frame: &mut GlesFrame<'_, '_>, programs: &crate::glass::Programs, w: &WindowDraw, size: Size<i32, Physical>, scale: f64) -> Result<(), GlesError> {
    let sc = Scale::from(scale);
    if !w.decorate {
        draw_window_blur(frame, programs, w, size, scale)?;
        for e in &w.elems {
            let geo = e.geometry(sc);
            if !geo.is_empty() {
                e.draw(frame, e.src(), geo, &[Rectangle::from_size(geo.size)], &[])?;
            }
        }
        return draw_close_button(frame, programs, w, scale);
    }
    let radius = (w.radius * scale * w.k) as f32;
    // Shadow: focused windows lift higher, like macOS.
    let (layers, offset) = if w.focused {
        ([0.22f32, 3.0 * scale as f32, 0.45, 34.0 * scale as f32], 14.0 * scale as f32)
    } else {
        ([0.18f32, 2.0 * scale as f32, 0.22, 18.0 * scale as f32], 6.0 * scale as f32)
    };
    let pad = (layers[3] + offset).ceil() as i32 + 2;
    let dest = Rectangle::<i32, Physical>::new(
        (w.frame.loc.x - pad, w.frame.loc.y - pad).into(),
        (w.frame.size.w + 2 * pad, w.frame.size.h + 2 * pad).into(),
    );
    frame.render_pixel_shader_to(
        &programs.window_shadow,
        Rectangle::from_size(dest.size.to_f64().to_logical(1.0).to_buffer(1.0, Transform::Normal)),
        dest,
        dest.size.to_logical(1).to_buffer(1, Transform::Normal),
        Some(&[Rectangle::from_size(dest.size)]),
        w.alpha,
        &[
            Uniform::new("u_pad", pad as f32),
            Uniform::new("u_radius", radius),
            Uniform::new("u_layers", layers),
            Uniform::new("u_offset", offset),
        ],
    )?;
    draw_window_blur(frame, programs, w, size, scale)?;
    for e in &w.elems {
        let geo = e.geometry(sc);
        if geo.is_empty() {
            continue;
        }
        let rel = [
            (w.frame.loc.x - geo.loc.x) as f32,
            (w.frame.loc.y - geo.loc.y) as f32,
            w.frame.size.w as f32,
            w.frame.size.h as f32,
        ];
        frame.override_default_tex_program(
            programs.window_clip.clone(),
            vec![
                Uniform::new("u_rect", rel),
                Uniform::new("u_size", [geo.size.w as f32, geo.size.h as f32]),
                Uniform::new("u_radius", radius),
            ],
        );
        let r = e.draw(frame, e.src(), geo, &[Rectangle::from_size(geo.size)], &[]);
        frame.clear_tex_program_override();
        r?;
    }
    if let Some((_, Some(tex))) = &w.bar {
        let s = tex.size();
        let h = (s.h as f64 * w.k).round() as i32;
        let dst = Rectangle::<i32, Physical>::new(w.frame.loc, (w.frame.size.w, h).into());
        frame.render_texture_from_to(tex, Rectangle::from_size(s.to_f64()), dst, &[Rectangle::from_size(dst.size)], &[], Transform::Normal, w.alpha, None, &[])?;
    }
    if w.highlight {
        let f = w.frame;
        let t = (3.0 * scale).round() as i32;
        let g = t;
        let c = Color32F::new(0.9, 0.9, 0.95, 0.9);
        for edge in [
            Rectangle::new((f.loc.x - g - t, f.loc.y - g - t).into(), (f.size.w + 2 * (g + t), t).into()),
            Rectangle::new((f.loc.x - g - t, f.loc.y + f.size.h + g).into(), (f.size.w + 2 * (g + t), t).into()),
            Rectangle::new((f.loc.x - g - t, f.loc.y - g).into(), (t, f.size.h + 2 * g).into()),
            Rectangle::new((f.loc.x + f.size.w + g, f.loc.y - g).into(), (t, f.size.h + 2 * g).into()),
        ] {
            frame.draw_solid(edge, &[Rectangle::from_size(edge.size)], c)?;
        }
    }
    draw_close_button(frame, programs, w, scale)
}

/// Mission Control: the hovered tile's close button on its top-left corner.
fn draw_close_button(frame: &mut GlesFrame<'_, '_>, programs: &crate::glass::Programs, w: &WindowDraw, scale: f64) -> Result<(), GlesError> {
    let Some(hot) = w.close else { return Ok(()) };
    let f = w.frame.to_f64().to_logical(scale);
    let c = crate::wm::close_button_centre(f).to_physical(scale);
    let r = crate::wm::CLOSE_BUTTON_R * scale;
    let d = (2.0 * r).round() as i32;
    let dest = Rectangle::<i32, Physical>::new(((c.x - r).round() as i32, (c.y - r).round() as i32).into(), (d, d).into());
    frame.render_pixel_shader_to(
        &programs.close_button,
        Rectangle::from_size(dest.size.to_f64().to_logical(1.0).to_buffer(1.0, Transform::Normal)),
        dest,
        dest.size.to_logical(1).to_buffer(1, Transform::Normal),
        Some(&[Rectangle::from_size(dest.size)]),
        w.alpha,
        &[Uniform::new("u_hot", hot)],
    )
}

fn scene_below(renderer: &mut GlesRenderer, state: &Lumen, output: &Output, scale: f64) -> (Vec<Elem>, Vec<WindowDraw>) {
    let below = layers(renderer, output, scale, &[Layer::Background, Layer::Bottom]);
    let mut out = Vec::new();
    let focused = state.focused_surface();
    let mut animating = false;
    let output_loc = state.space.output_geometry(output).map(|g| g.loc).unwrap_or_default();
    // Windows in the space, then minimised ones still shrinking into the dock (on top).
    let mut windows: Vec<(smithay::desktop::Window, Point<i32, smithay::utils::Logical>)> =
        state.space.elements().filter_map(|w| Some((w.clone(), state.space.element_location(w)?))).collect();
    let p = state.overview.as_ref().map(|o| o.progress()).unwrap_or(0.0);
    for (w, loc) in &state.minimized {
        // Shrinking into the dock, or (Activities shows every window, as GNOME does) out of it.
        if crate::wm::genie_progress(w).is_some_and(|g| g < 1.0) || p > 0.0 {
            windows.push((w.clone(), *loc));
        }
    }
    // Where windows go when minimised: their dock icon, else the middle of the dock (or the
    // bottom of the screen).
    let icon_target = |window: &smithay::desktop::Window| -> Option<Point<f64, smithay::utils::Logical>> {
        let surface = smithay::wayland::seat::WaylandFocus::wl_surface(window)?;
        let (dock, rect) = state.shell.toplevels.iter().find(|t| t.surface == *surface)?.icon.clone()?;
        let map = smithay::desktop::layer_map_for_output(output);
        let layer = map.layer_for_surface(&dock, smithay::desktop::WindowSurfaceType::TOPLEVEL)?;
        let g = map.layer_geometry(layer)?;
        Some(Point::from(((g.loc.x + rect.loc.x) as f64 + rect.size.w as f64 / 2.0, (g.loc.y + rect.loc.y) as f64 + rect.size.h as f64 / 2.0)))
    };
    let dock_target = {
        let map = smithay::desktop::layer_map_for_output(output);
        let og = state.space.output_geometry(output).unwrap_or_default();
        let t = map.layers()
            .find(|l| l.namespace() == "lumen-dock")
            .and_then(|l| map.layer_geometry(l))
            .map(|g| Point::<f64, smithay::utils::Logical>::from((g.loc.x as f64 + g.size.w as f64 / 2.0, g.loc.y as f64 + g.size.h as f64 * 0.7)))
            .unwrap_or_else(|| Point::from((og.size.w as f64 / 2.0, og.size.h as f64 - 30.0)));
        t
    };
    animating |= state.overview.as_ref().is_some_and(|o| o.moving());
    let slots = if p > 0.0 { state.overview_slots(output) } else { Vec::new() };
    let pointer_at = state.seat.get_pointer().unwrap().current_location();
    let hovered = if p > 0.98 { state.overview_hit(pointer_at) } else { None };
    let close_hot = if p > 0.98 { state.overview_close_hit(pointer_at) } else { None };
    let bar_hover = state.titlebar_under(state.seat.get_pointer().unwrap().current_location());
    for (window, loc) in windows {
        let geo = window.geometry();
        let render_loc = (loc - geo.loc - output_loc).to_physical_precise_round(scale);
        let t = crate::wm::win_state(&window, |s| s.opened.map(|o| o.elapsed().as_secs_f64() / crate::wm::anim_slow())).unwrap_or(crate::wm::OPEN_SECS);
        let (k, alpha) = crate::wm::open_anim(t);
        animating |= t < crate::wm::OPEN_SECS;
        let mut frame: Rectangle<i32, Physical> = Rectangle::<i32, smithay::utils::Logical>::new(loc - output_loc, geo.size).to_physical_precise_round(scale);
        let x11_focused = window.x11_surface().is_some_and(|x| {
            matches!(state.seat.get_keyboard().and_then(|k| k.current_focus()), Some(crate::focus::KbFocus::X11(f)) if f == *x)
        });
        let bar = crate::titlebar::has_bar(&window).then(|| {
            let h = (crate::titlebar::HEIGHT * scale).round() as i32;
            frame.loc.y -= h;
            frame.size.h += h;
            let hover = bar_hover.as_ref().is_some_and(|(w, p)| *w == window && *p != crate::titlebar::Part::Bar);
            let look = crate::titlebar::Look {
                title: crate::titlebar::title(&window),
                width: frame.size.w.max(1) as u32,
                height: h.max(1) as u32,
                scale_milli: (scale * 1000.0).round() as u32,
                focused: x11_focused || window.toplevel().is_some_and(|t| Some(t.wl_surface()) == focused.as_ref()),
                hover,
            };
            (look, None)
        });
        let mut k = k;
        let mut alpha = alpha;
        let mut render_loc = render_loc;
        let mut highlight = false;
        let mut close = None;
        // Minimise / restore: shrink towards the dock and fade. A minimised window in Activities
        // comes out of the dock as Activities opens.
        let minimised = state.minimized.iter().any(|(m, _)| *m == window);
        let genie = match crate::wm::genie_progress(&window) {
            Some(g) if minimised && g >= 1.0 => (p > 0.0).then(|| 1.0 - p.clamp(0.0, 1.0)),
            g => g,
        };
        if let Some(g) = genie {
            animating = true;
            let f = frame.to_f64();
            let (cx, cy) = (f.loc.x + f.size.w / 2.0, f.loc.y + f.size.h / 2.0);
            let target = icon_target(&window).unwrap_or(dock_target).to_physical(scale);
            let shift = Point::<i32, Physical>::from((((target.x - cx) * g).round() as i32, ((target.y - cy) * g).round() as i32));
            render_loc += shift;
            frame.loc += shift;
            k *= 1.0 - 0.92 * g;
            alpha *= (1.0 - 0.85 * g) as f32;
        }
        // Mission Control: glide from where the window is to its tile.
        if let Some((_, slot)) = slots.iter().find(|(w, _)| *w == window) {
            let slot = slot.to_physical(scale);
            let f = frame.to_f64();
            let (cx, cy) = (f.loc.x + f.size.w / 2.0, f.loc.y + f.size.h / 2.0);
            let (tx, ty) = (slot.loc.x + slot.size.w / 2.0, slot.loc.y + slot.size.h / 2.0);
            let shift = Point::<i32, Physical>::from((((tx - cx) * p).round() as i32, ((ty - cy) * p).round() as i32));
            render_loc += shift;
            frame.loc += shift;
            let tk = (slot.size.w / f.size.w.max(1.0)).min(1.0);
            k *= 1.0 + (tk - 1.0) * p;
            highlight = p > 0.98 && hovered.as_ref() == Some(&window);
            if close_hot.as_ref() == Some(&window) {
                close = Some(1.0);
            } else if highlight && close_hot.is_none() {
                close = Some(0.0);
            }
        }
        // Scale about the frame's centre.
        let centre = frame.loc + frame.size.downscale(2).to_point();
        // A Wayland window's popups apart from it: they get glass of their own over the window.
        let mut popup_elems: Vec<Elem> = Vec::new();
        let mut popup_blur = Vec::new();
        let elems: Vec<Elem> = match window.toplevel() {
            Some(t) => {
                use smithay::backend::renderer::element::{surface::render_elements_from_surface_tree, Kind};
                let root = t.wl_surface().clone();
                for (popup, off) in smithay::desktop::PopupManager::popups_for_surface(&root) {
                    let at = render_loc + (window.geometry().loc + off - popup.geometry().loc).to_physical_precise_round(scale);
                    let mut pe: Vec<Elem> = render_elements_from_surface_tree(renderer, popup.wl_surface(), at, Scale::from(scale), alpha, Kind::Unspecified);
                    // popups_for_surface lists parents first: children go on top.
                    pe.reverse();
                    popup_elems.extend(pe);
                    popup_blur.extend(surface_blur_rects(popup.wl_surface(), at, centre, k, scale));
                }
                render_elements_from_surface_tree(renderer, &root, render_loc, Scale::from(scale), alpha, Kind::Unspecified)
            }
            None => window.render_elements(renderer, render_loc, Scale::from(scale), alpha),
        };
        let elems: Vec<RescaleRenderElement<WinElem>> =
            elems.into_iter().rev().map(|e| RescaleRenderElement::from_element(WinElem::Surface(e), centre, k)).collect();
        let popups: Vec<RescaleRenderElement<WinElem>> =
            popup_elems.into_iter().map(|e| RescaleRenderElement::from_element(WinElem::Surface(e), centre, k)).collect();
        if k != 1.0 {
            let w = (frame.size.w as f64 * k).round() as i32;
            let h = (frame.size.h as f64 * k).round() as i32;
            frame = Rectangle::new((centre.x - w / 2, centre.y - h / 2).into(), (w, h).into());
        }
        let toplevel = window.toplevel();
        let tiled = toplevel.is_some_and(|t| {
            let st = t.current_state().states;
            // Zoomed and tiled windows keep their corners, shadow and title bar, as on macOS;
            // only full screen goes bare.
            st.contains(XdgState::Fullscreen)
        });
        // Every window gets Lumen's frame, client-side decorated ones too (GTK/libadwaita draw
        // their own shadow in a margin around the frame): the frame clip cuts that shadow off,
        // so all apps share one macOS shadow, corner and radius.
        let is_focused = toplevel.is_some_and(|t| Some(t.wl_surface()) == focused.as_ref()) || x11_focused;
        let mut blur = window_blur_rects(&window, render_loc, centre, k, scale);
        // Apps listed in glass-apps.conf that ask for nothing get window glass behind them.
        if blur.is_empty() && crate::manage::app_id_of(&window).is_some_and(|a| crate::app_glass::wants(&a)) {
            blur.push(GlassRegion { rect: frame.to_f64(), radius: WINDOW_RADIUS * scale * k, material: Material::WINDOW, alpha: 1.0, interact: IDLE, group: 0, shapes: None, shimmer: 0.0 });
        }
        let (over, blur): (Vec<GlassRegion>, Vec<GlassRegion>) = blur.into_iter().partition(|g| g.material.frost == crate::glass::Frost::Sharp);
        let radius = if crate::wm::is_maximized(&window) { 0.0 } else { WINDOW_RADIUS };
        out.push(WindowDraw { elems, frame, decorate: !tiled, radius, focused: is_focused, alpha, k, highlight, close, bar, blur, backdrop: None, popups, popup_blur, popup_backdrop: None, over, over_backdrop: None });
    }
    // Windows that just closed: their last picture shrinks a little and fades.
    state.closing.borrow_mut().retain(|c| c.progress().is_some());
    for c in state.closing.borrow().iter() {
        let Some(t) = c.progress() else {
            continue;
        };
        animating = true;
        let e = 1.0 - (1.0 - t) * (1.0 - t);
        let k = 1.0 - 0.08 * e;
        let alpha = (1.0 - e) as f32;
        let mut frame: Rectangle<i32, Physical> = Rectangle::<i32, smithay::utils::Logical>::new(c.loc - output_loc, c.geo.size).to_physical_precise_round(scale);
        let bar = c.bar.as_ref().map(|title| {
            let h = (crate::titlebar::HEIGHT * scale).round() as i32;
            frame.loc.y -= h;
            frame.size.h += h;
            let look = crate::titlebar::Look {
                title: title.clone(),
                width: frame.size.w.max(1) as u32,
                height: h.max(1) as u32,
                scale_milli: (scale * 1000.0).round() as u32,
                focused: c.focused,
                hover: false,
            };
            (look, None)
        });
        let centre = frame.loc + frame.size.downscale(2).to_point();
        let origin = c.loc - c.geo.loc - output_loc;
        let elems: Vec<RescaleRenderElement<WinElem>> = c
            .snaps
            .iter()
            .map(|s| {
                let at = (origin + s.offset).to_f64().to_physical(scale);
                let el = smithay::backend::renderer::element::texture::TextureRenderElement::from_static_texture(
                    s.id.clone(),
                    c.ctx.clone(),
                    at,
                    s.texture.clone(),
                    s.scale,
                    s.transform,
                    Some(alpha),
                    None,
                    Some(s.size),
                    None,
                    smithay::backend::renderer::element::Kind::Unspecified,
                );
                RescaleRenderElement::from_element(WinElem::Snap(el), centre, k)
            })
            .collect();
        let w = (frame.size.w as f64 * k).round() as i32;
        let h = (frame.size.h as f64 * k).round() as i32;
        frame = Rectangle::new((centre.x - w / 2, centre.y - h / 2).into(), (w, h).into());
        out.push(WindowDraw { elems, frame, decorate: c.decorate, radius: WINDOW_RADIUS, focused: c.focused, alpha, k, highlight: false, close: None, bar, blur: Vec::new(), backdrop: None, popups: Vec::new(), popup_blur: Vec::new(), popup_backdrop: None, over: Vec::new(), over_backdrop: None });
    }
    state.animating.set(animating);
    (below, out)
}

/// Where glass goes on `output`: the regions top/overlay layer surfaces declared through
/// lumen_glass_v1, plus the built-in demo bar and dock when asked for and no client has one.
pub fn glass_regions(state: &Lumen, output: &Output, scale: f64) -> Vec<GlassRegion> {
    let map = layer_map_for_output(output);
    let mut out = Vec::new();
    let mut has_bar = false;
    let mut has_dock = false;
    for layer in [Layer::Top, Layer::Overlay] {
        for surface in map.layers_on(layer).rev() {
            let Some(geo) = map.layer_geometry(surface) else {
                continue;
            };
            let regions = crate::handlers::lumen_shell::current_regions(surface.wl_surface());
            if regions.is_empty() {
                continue;
            }
            let anchor = surface.cached_state().anchor;
            has_bar |= anchor.contains(Anchor::TOP | Anchor::LEFT | Anchor::RIGHT);
            has_dock |= anchor.contains(Anchor::BOTTOM) && !anchor.contains(Anchor::LEFT | Anchor::RIGHT);
            let pop = pop_anim(surface);
            let start = out.len();
            for r in regions {
                let mut rect = Rectangle::<f64, smithay::utils::Logical>::new(
                    ((geo.loc.x + r.x) as f64, (geo.loc.y + r.y) as f64).into(),
                    (r.w as f64, r.h as f64).into(),
                )
                .to_physical(scale);
                let mut r = r;
                if let Some((k, a)) = pop {
                    // About the surface's top-right corner, as its content.
                    let (ox, oy) = ((geo.loc.x + geo.size.w) as f64 * scale, geo.loc.y as f64 * scale);
                    rect = Rectangle::new(
                        (ox + (rect.loc.x - ox) * k, oy + (rect.loc.y - oy) * k).into(),
                        (rect.size.w * k, rect.size.h * k).into(),
                    );
                    r.radius = (r.radius as f64 * k).round() as u32;
                    r.alpha *= a;
                }
                if r.alpha > 0.0 {
                    let f = scale as f32;
                    out.push(GlassRegion { rect, radius: r.radius as f64 * scale, material: r.material, alpha: r.alpha, interact: [r.interact[0], r.interact[1], r.interact[2] * f, r.interact[3] * f], group: r.group, shapes: None, shimmer: r.shimmer });
                }
            }
            melt_groups(&mut out, start, scale);
        }
    }
    if state.config.demo {
        let size = output.current_mode().map(|m| m.size).unwrap_or_default();
        let s = scale;
        if !has_bar {
            out.insert(0, GlassRegion {
                rect: Rectangle::new((0.0, 0.0).into(), (size.w as f64, 30.0 * s).into()),
                radius: 0.0,
                material: Material::BAR,
                alpha: 1.0,
                interact: IDLE, group: 0, shapes: None, shimmer: 0.0,
            });
        }
        if !has_dock {
            // macOS dock proportions: 48 pt tiles, ~9.5 pt padding, concentric corners, 8 pt gap.
            let (icon, pad, count) = (48.0, 9.5, 12.0);
            let h = icon + 2.0 * pad;
            let w = count * (icon + 6.0) + 2.0 * pad;
            let radius = 0.2237 * icon + pad;
            out.push(GlassRegion {
                rect: Rectangle::new(
                    ((size.w as f64 - w * s) / 2.0, size.h as f64 - (h + 8.0) * s).into(),
                    (w * s, h * s).into(),
                ),
                radius: radius * s,
                material: Material::SLAB,
                alpha: 1.0,
                interact: IDLE, group: 0, shapes: None, shimmer: 0.0,
            });
        }
    }
    out
}

/// GNOME's wallpaper for the current colour scheme (picture-uri-dark when dark).
fn gnome_wallpaper() -> Option<std::path::PathBuf> {
    let get = |key: &str| -> Option<String> {
        let o = std::process::Command::new("gsettings").args(["get", "org.gnome.desktop.background", key]).output().ok()?;
        let v = String::from_utf8(o.stdout).ok()?;
        let v = v.trim().trim_matches('\'');
        (!v.is_empty()).then(|| v.to_string())
    };
    let dark = std::process::Command::new("gsettings")
        .args(["get", "org.gnome.desktop.interface", "color-scheme"])
        .output()
        .ok()
        .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("dark"));
    let uri = if dark { get("picture-uri-dark").or_else(|| get("picture-uri")) } else { get("picture-uri") }?;
    let path = uri.strip_prefix("file://").unwrap_or(&uri);
    let path = percent_decode(path);
    Some(path.into())
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Loads an image; formats the image crate lacks (JPEG XL, …) go through djxl or magick into a
/// PNG cached under ~/.cache/lumen.
fn load_image(path: &std::path::Path) -> Result<image::RgbaImage, String> {
    if let Ok(img) = image::open(path) {
        return Ok(img.to_rgba8());
    }
    let cache = std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::Path::new(&h).join(".cache")))
        .ok_or("no cache dir")?
        .join("lumen");
    std::fs::create_dir_all(&cache).map_err(|e| e.to_string())?;
    let stem = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let png = cache.join(format!("{stem}.png"));
    let fresh = |p: &std::path::Path| {
        let m = |p: &std::path::Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
        matches!((m(p), m(path)), (Some(a), Some(b)) if a >= b)
    };
    if !fresh(&png) {
        let ok = std::process::Command::new("djxl").arg(path).arg(&png).output().is_ok_and(|o| o.status.success())
            || std::process::Command::new("magick").arg(path).arg(&png).output().is_ok_and(|o| o.status.success());
        if !ok {
            return Err("could not decode (tried image, djxl, magick)".into());
        }
    }
    image::open(&png).map(|i| i.to_rgba8()).map_err(|e| e.to_string())
}

/// A colourful wallpaper with hard edges, so the bend and frost are easy to see.
fn demo_wallpaper() -> image::RgbaImage {
    let (w, h) = (1920u32, 1200u32);
    image::RgbaImage::from_fn(w, h, |x, y| {
        let (fx, fy) = (x as f32 / w as f32, y as f32 / h as f32);
        let blob = |cx: f32, cy: f32, r: f32| {
            let d = ((fx - cx).powi(2) + ((fy - cy) * 0.625).powi(2)).sqrt();
            (1.0 - (d / r).min(1.0)).powf(1.5)
        };
        let a = blob(0.25, 0.35, 0.45);
        let b = blob(0.75, 0.6, 0.5);
        let c = blob(0.55, 0.15, 0.3);
        let mut col = [
            0.08 + 0.9 * a + 0.2 * c,
            0.06 + 0.35 * b + 0.6 * c,
            0.20 + 0.25 * a + 0.85 * b,
        ];
        // A grid of thin lines and some bars: the bend shows as curved lines.
        let gx = (x % 96) < 2 || (y % 96) < 2;
        if gx {
            col = [col[0] * 0.5 + 0.5, col[1] * 0.5 + 0.5, col[2] * 0.5 + 0.5];
        }
        if (y / 24) % 9 == 4 && (x / 160) % 2 == 0 {
            col = [0.95, 0.95, 0.92];
        }
        let px = |v: f32| (v.clamp(0.0, 1.0) * 255.0) as u8;
        image::Rgba([px(col[0]), px(col[1]), px(col[2]), 255])
    })
}
