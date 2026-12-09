//! Real session backend: a logind seat via libseat, input via libinput, outputs via KMS on the
//! primary GPU. Each output gets a GBM swapchain the frame pipeline renders into; frames are drawn
//! only when something changed (`Lumen::queue_redraw`) and paced by vblank.
//!
//! Single GPU for now: outputs wired to another GPU (e.g. an NVIDIA HDMI port on a hybrid laptop)
//! are not driven yet.
//!
//! Safety: Ctrl+Alt+Backspace quits, Ctrl+Alt+F1..F12 switch VTs, and `--exit-after SECS` quits
//! on a timer, for first runs.

use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

use smithay::{
    backend::{
        allocator::{
            gbm::{GbmAllocator, GbmBufferFlags, GbmDevice},
            Fourcc,
        },
        drm::{DrmDevice, DrmDeviceFd, DrmEvent, GbmBufferedSurface},
        egl::{EGLContext, EGLDisplay},
        input::InputEvent,
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::{gles::GlesRenderer, Bind},
        session::{libseat::LibSeatSession, Event as SessionEvent, Session},
        udev::{all_gpus, primary_gpu},
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::{
        calloop::{
            ping::make_ping,
            timer::{TimeoutAction, Timer},
            EventLoop,
        },
        drm::control::{connector, crtc, Device as ControlDevice, ModeTypeFlags},
        input::Libinput,
        rustix::fs::OFlags,
    },
    utils::{DeviceFd, Transform},
};

use crate::{render::Pipeline, CalloopData, Lumen};

/// One more stream of a tiled display (the LG UltraFine 5K is two 2560x2880 halves): its own
/// CRTC and swapchain, showing its part of the head's picture.
struct Tile {
    crtc: crtc::Handle,
    conn: connector::Handle,
    surface: GbmBufferedSurface<GbmAllocator<DrmDeviceFd>, Option<smithay::desktop::utils::OutputPresentationFeedback>>,
    pending: bool,
    /// Where its part starts in the head's picture, px.
    at: (i32, i32),
}

/// A connector's TILE property (kernel format `group:flags:h_tiles:v_tiles:h_loc:v_loc:w:h`).
#[derive(Clone, Copy, Debug, PartialEq)]
struct TileInfo {
    group: u32,
    tiles: (u32, u32),
    loc: (u32, u32),
    size: (u32, u32),
}

fn conn_blob(drm: &DrmDevice, conn: connector::Handle, name: &str) -> Option<Vec<u8>> {
    let props = drm.get_properties(conn).ok()?;
    for (h, v) in props.iter() {
        let Ok(info) = drm.get_property(*h) else { continue };
        if info.name().to_str() == Ok(name) {
            return if *v == 0 { None } else { drm.get_property_blob(*v).ok() };
        }
    }
    None
}

/// The tiled-topology block of a DisplayID extension in an EDID (what the kernel reads for
/// TILE), with the topology id hashed into a group.
fn edid_tile(e: &[u8]) -> Option<TileInfo> {
    for b in (128..e.len()).step_by(128) {
        let blk = &e[b..(b + 128).min(e.len())];
        if blk.len() < 8 || blk[0] != 0x70 {
            continue;
        }
        let end = (5 + blk[2] as usize).min(blk.len());
        let mut i = 5;
        while i + 3 <= end {
            let (tag, len) = (blk[i], blk[i + 2] as usize);
            let p = &blk[i + 3..(i + 3 + len).min(blk.len())];
            if (tag == 0x12 || tag == 0x28) && p.len() >= 21 {
                let t = &p[1..4];
                let v = (t[0] & 0xf) as u32 | (t[2] & 0x30) as u32;
                let h = (t[0] >> 4) as u32 | ((t[2] >> 2) & 0x30) as u32;
                let vl = (t[1] & 0xf) as u32 | (((t[2] & 0x3) as u32) << 4);
                let hl = (t[1] >> 4) as u32 | ((((t[2] >> 2) & 0x3) as u32) << 4);
                let w = u16::from_le_bytes([p[4], p[5]]) as u32 + 1;
                let ht = u16::from_le_bytes([p[6], p[7]]) as u32 + 1;
                let group = p[13..21].iter().fold(2166136261u32, |a, &x| (a ^ x as u32).wrapping_mul(16777619));
                // Counts are stored minus one.
                if (h + 1) * (v + 1) > 1 {
                    return Some(TileInfo { group, tiles: (h + 1, v + 1), loc: (hl, vl), size: (w, ht) });
                }
            }
            i += 3 + len;
        }
    }
    None
}

fn tile_info(drm: &DrmDevice, conn: connector::Handle) -> Option<TileInfo> {
    tile_prop(drm, conn).or_else(|| edid_tile(&conn_blob(drm, conn, "EDID")?))
}

fn tile_prop(drm: &DrmDevice, conn: connector::Handle) -> Option<TileInfo> {
    let blob = conn_blob(drm, conn, "TILE")?;
    let s = String::from_utf8_lossy(&blob);
    let n: Vec<u32> = s.trim_end_matches('\0').split(':').filter_map(|p| p.trim().parse().ok()).collect();
    (n.len() >= 8 && n[2] * n[3] > 1).then(|| TileInfo { group: n[0], tiles: (n[2], n[3]), loc: (n[4], n[5]), size: (n[6], n[7]) })
}

/// The monitor name in a connector's EDID ("LG UltraFine"), if it says one.
fn edid_name(drm: &DrmDevice, conn: connector::Handle) -> Option<String> {
    let e = conn_blob(drm, conn, "EDID")?;
    (54..126).step_by(18).filter(|&i| e.len() >= i + 18 && e[i..i + 4] == [0, 0, 0, 0xfc]).find_map(|i| {
        let t = String::from_utf8_lossy(&e[i + 5..i + 18]).split('\n').next().unwrap_or("").trim().to_string();
        (!t.is_empty()).then_some(t)
    })
}

fn conn_name(info: &connector::Info) -> String {
    format!("{}-{}", info.interface().as_str(), info.interface_id())
}

struct Head {
    crtc: crtc::Handle,
    conn: connector::Handle,
    /// The wl_output global, removed when the display is unplugged.
    global: smithay::reexports::wayland_server::backend::GlobalId,
    output: Output,
    surface: GbmBufferedSurface<GbmAllocator<DrmDeviceFd>, Option<smithay::desktop::utils::OutputPresentationFeedback>>,
    pipeline: Pipeline,
    /// A frame is queued and its vblank has not come yet.
    pending: bool,
    /// Its scale when settings.conf says nothing.
    auto_scale: f64,
    /// Every mode the display offers (the first one preferred).
    modes: Vec<smithay::reexports::drm::control::Mode>,
    /// A tiled display: the other streams; the picture is drawn once into `canvas` and each
    /// stream (this head's own first, at `at`) gets its part.
    extra: Vec<Tile>,
    at: (i32, i32),
    tile_size: (i32, i32),
    canvas: Option<smithay::backend::renderer::gles::GlesTexture>,
}

impl Head {
    fn crtcs(&self) -> impl Iterator<Item = crtc::Handle> + '_ {
        std::iter::once(self.crtc).chain(self.extra.iter().map(|t| t.crtc))
    }
    fn busy(&self) -> bool {
        self.pending || self.extra.iter().any(|t| t.pending)
    }
    fn clear(&mut self) {
        if let Err(e) = self.surface.surface().clear() {
            tracing::warn!("display off {}: {e}", self.output.name());
        }
        for t in &mut self.extra {
            let _ = t.surface.surface().clear();
        }
    }
}

struct Udev {
    session: LibSeatSession,
    drm: DrmDevice,
    renderer: GlesRenderer,
    heads: Vec<Head>,
    libinput: Libinput,
    active: bool,
    /// The displays are off (DPMS) because of idle.
    blanked: bool,
    /// LUMEN_PROFILE: frames drawn and time spent since the last report.
    stats: Option<(std::time::Instant, u32, f64)>,
    /// The white point the gamma ramps are set to (None: not set since the session started).
    gamma_kelvin: Option<u32>,
    /// The `display.*` settings the arrangement was last made from.
    arranged: Option<Vec<crate::displays::Display>>,
    allocator: GbmAllocator<DrmDeviceFd>,
    render_formats: smithay::backend::allocator::format::FormatSet,
    /// The scale given on the command line (the built-in panel's).
    scale: f64,
    display_handle: smithay::reexports::wayland_server::DisplayHandle,
}

impl Drop for Udev {
    /// Leaves the displays neutral for whoever comes next (the console, another session).
    fn drop(&mut self) {
        if self.active && self.gamma_kelvin.is_some_and(|k| k != 6500) {
            for c in self.heads.iter().flat_map(|h| h.crtcs()) {
                if let Ok(info) = self.drm.get_crtc(c) {
                    let len = info.gamma_length() as usize;
                    if len >= 2 {
                        let ramp: Vec<u16> = (0..len).map(|i| ((i as f64 / (len - 1) as f64) * 65535.0).round() as u16).collect();
                        let _ = self.drm.set_gamma(c, &ramp, &ramp, &ramp);
                    }
                }
            }
        }
    }
}

impl Udev {
    fn render(&mut self, state: &mut Lumen, i: usize) {
        if !self.active || !self.drm.is_active() {
            return;
        }
        let head = &mut self.heads[i];
        if head.busy() {
            return;
        }
        if !head.extra.is_empty() {
            self.render_tiled(state, i);
            return;
        }
        let (mut dmabuf, _age) = match head.surface.next_buffer() {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("next_buffer on {}: {e}", head.output.name());
                return;
            }
        };
        {
            let mut fb = match self.renderer.bind(&mut dmabuf) {
                Ok(fb) => fb,
                Err(e) => {
                    tracing::warn!("bind: {e}");
                    return;
                }
            };
            let cursor_only = !state.needs_redraw && !state.animating.get();
            if let Err(e) = head.pipeline.render_output(&mut self.renderer, &mut fb, state, &head.output, cursor_only) {
                tracing::error!("render {}: {e}", head.output.name());
                return;
            }
            super::after_render(state, &mut self.renderer, &fb, &head.output, false);
        }
        let feedback = super::take_feedback(state, &head.output);
        match head.surface.queue_buffer(None, None, Some(feedback)) {
            Ok(()) => {
                head.pending = true;
                super::send_frames(state, &head.output);
                let _ = state.display_handle.flush_clients();
            }
            // Switching to another VT revokes DRM access a moment before the pause event
            // arrives: that refusal is expected, not a fault.
            Err(e) if e.to_string().contains("Permission denied") => {
                tracing::info!("page flip refused on {} (VT switch in progress)", head.output.name())
            }
            Err(e) => tracing::warn!("queue_buffer on {}: {e}", head.output.name()),
        }
    }

    /// A tiled display: the whole picture into the canvas, then each stream its part.
    fn render_tiled(&mut self, state: &mut Lumen, i: usize) {
        use smithay::backend::renderer::{Blit, Offscreen, Texture, TextureFilter};
        use smithay::utils::{Physical, Rectangle};
        let head = &mut self.heads[i];
        let Some(mode) = head.output.current_mode() else { return };
        let full = (mode.size.w, mode.size.h);
        if head.canvas.as_ref().is_none_or(|c| (c.size().w, c.size().h) != full) {
            head.canvas = Offscreen::<smithay::backend::renderer::gles::GlesTexture>::create_buffer(&mut self.renderer, Fourcc::Abgr8888, full.into()).ok();
        }
        let Some(mut canvas) = head.canvas.clone() else { return };
        let mut cfb = match self.renderer.bind(&mut canvas) {
            Ok(fb) => fb,
            Err(e) => {
                tracing::warn!("bind canvas: {e}");
                return;
            }
        };
        let cursor_only = !state.needs_redraw && !state.animating.get();
        if let Err(e) = head.pipeline.render_output(&mut self.renderer, &mut cfb, state, &head.output, cursor_only) {
            tracing::error!("render {}: {e}", head.output.name());
            return;
        }
        super::after_render(state, &mut self.renderer, &cfb, &head.output, false);
        let size = head.tile_size;
        let mut feedback = Some(super::take_feedback(state, &head.output));
        let name = head.output.name();
        let mut parts: Vec<(&mut GbmBufferedSurface<GbmAllocator<DrmDeviceFd>, Option<smithay::desktop::utils::OutputPresentationFeedback>>, (i32, i32), &mut bool)> =
            vec![(&mut head.surface, head.at, &mut head.pending)];
        for t in &mut head.extra {
            parts.push((&mut t.surface, t.at, &mut t.pending));
        }
        for (surface, at, pending) in parts {
            let (mut dmabuf, _age) = match surface.next_buffer() {
                Ok(b) => b,
                Err(e) => {
                    tracing::warn!("next_buffer on {name}: {e}");
                    continue;
                }
            };
            {
                let Ok(mut dfb) = self.renderer.bind(&mut dmabuf) else { continue };
                let src = Rectangle::<i32, Physical>::new(at.into(), size.into());
                let dst = Rectangle::<i32, Physical>::from_size(size.into());
                if let Err(e) = self.renderer.blit(&cfb, &mut dfb, src, dst, TextureFilter::Nearest) {
                    tracing::warn!("tile copy on {name}: {e}");
                }
            }
            match surface.queue_buffer(None, None, feedback.take()) {
                Ok(()) => *pending = true,
                Err(e) => tracing::warn!("queue_buffer on {name}: {e}"),
            }
        }
    }

    /// Renders every output that is not waiting for a vblank, if anything changed.
    fn render_idle(&mut self, state: &mut Lumen) {
        if let Some(vt) = state.vt_request.take() {
            if let Err(e) = self.session.change_vt(vt) {
                tracing::warn!("change_vt {vt}: {e}");
            }
            return;
        }
        if state.screen_off != self.blanked && self.active {
            self.blanked = state.screen_off;
            for head in &mut self.heads {
                if self.blanked {
                    head.clear();
                } else {
                    // The next queued frame turns the display back on.
                    head.surface.reset_buffers();
                    for t in &mut head.extra {
                        t.surface.reset_buffers();
                    }
                }
                head.pending = false;
                for t in &mut head.extra {
                    t.pending = false;
                }
            }
            state.needs_redraw = !self.blanked;
        }
        if self.blanked || !(state.needs_redraw || state.animating.get() || state.cursor_moved) || !self.active {
            return;
        }
        self.render_all(state);
    }

    /// One frame on every output; a frame where only the pointer moved is cheap.
    /// Drives every connected display that has no head yet, and drops heads whose display
    /// went away; then lays the outputs out left to right (the built-in panel first).
    fn rescan(&mut self, state: &mut Lumen) {
        let Ok(res) = self.drm.resource_handles() else { return };
        let connected: Vec<(connector::Handle, connector::Info)> = res
            .connectors()
            .iter()
            .filter_map(|&c| self.drm.get_connector(c, true).ok().map(|i| (c, i)))
            .filter(|(_, i)| i.state() == connector::State::Connected)
            .collect();
        // Turned off in settings; never every display (the built-in one stays then).
        let mut off: Vec<String> = state.settings.current.displays.iter().filter(|d| d.off).map(|d| d.name.clone()).collect();
        if connected.iter().all(|(_, i)| off.contains(&conn_name(i))) {
            off.retain(|n| !n.starts_with("eDP"));
            if connected.iter().all(|(_, i)| off.contains(&conn_name(i))) {
                off.clear();
            }
        }
        // Unplugged (any of its streams) or turned off: forget the head (its swapchains and CRTCs
        // go with it).
        let mut removed = false;
        let is_on = |c: connector::Handle| connected.iter().any(|(h, _)| *h == c);
        let mut gone = Vec::new();
        for (i, h) in self.heads.iter().enumerate() {
            let plugged = is_on(h.conn) && h.extra.iter().all(|t| is_on(t.conn));
            if !plugged || off.contains(&h.output.name()) {
                gone.push(i);
            }
        }
        for i in gone.into_iter().rev() {
            let mut h = self.heads.remove(i);
            tracing::info!("{}: {}", h.output.name(), if off.contains(&h.output.name()) { "turned off" } else { "unplugged" });
            h.clear();
            state.space.unmap_output(&h.output);
            self.display_handle.remove_global::<Lumen>(h.global.clone());
            removed = true;
        }
        let mut added = false;
        let mut was_off = std::mem::take(&mut state.displays_off);
        for (conn, info) in &connected {
            if self.heads.iter().any(|h| h.conn == *conn || h.extra.iter().any(|t| t.conn == *conn)) {
                continue;
            }
            let name = conn_name(info);
            // The other streams of a tiled display are part of its first one's head.
            let tile = tile_info(&self.drm, *conn);
            let group: Vec<(connector::Handle, connector::Info, TileInfo)> = match tile {
                Some(t) => connected
                    .iter()
                    .filter_map(|(c, i)| tile_info(&self.drm, *c).filter(|o| o.group == t.group).map(|o| (*c, i.clone(), o)))
                    .collect(),
                None => Vec::new(),
            };
            let complete = tile.is_some_and(|t| group.len() as u32 == t.tiles.0 * t.tiles.1);
            if complete && tile.is_some_and(|t| t.loc != (0, 0)) {
                continue;
            }
            if off.contains(&name) {
                let label = edid_name(&self.drm, *conn).unwrap_or_else(|| name.clone());
                state.displays_off.push((name, label));
                continue;
            }
            added |= if complete { self.add_tiled(&res, &group) } else { self.add_connector(&res, *conn, info) };
        }
        was_off.sort();
        let mut now_off = state.displays_off.clone();
        now_off.sort();
        if added || removed || was_off != now_off {
            self.layout(state);
            state.needs_redraw = true;
            state.queue_redraw();
        }
    }

    /// Outputs side by side, the built-in panel (eDP) first; windows left outside every output
    /// move onto the first.
    fn layout(&mut self, state: &mut Lumen) {
        self.heads.sort_by_key(|h| !h.output.name().starts_with("eDP"));
        self.apply_modes(state);
        let outputs: Vec<_> = self.heads.iter().map(|h| (h.output.clone(), h.auto_scale)).collect();
        crate::displays::arrange(state, &outputs);
        self.arranged = Some(state.settings.current.displays.clone());
    }

    /// Each display in the resolution and refresh settings.conf asks for (else its preferred one).
    fn apply_modes(&mut self, state: &mut Lumen) {
        let conf = state.settings.current.displays.clone();
        for h in &mut self.heads {
            if !h.extra.is_empty() {
                if let Some(m) = h.output.current_mode() {
                    state.display_modes.insert(h.output.name(), vec![(m.size.w, m.size.h, (m.refresh as f64 / 1000.0).round() as i32)]);
                }
                continue;
            }
            let hz = |m: &smithay::reexports::drm::control::Mode| m.vrefresh() as i32;
            let list: Vec<crate::displays::ModeHz> = {
                let mut v: Vec<_> = h.modes.iter().map(|m| (m.size().0 as i32, m.size().1 as i32, hz(m))).collect();
                v.dedup();
                v
            };
            state.display_modes.insert(h.output.name(), list);
            let want = conf.iter().find(|d| d.name == h.output.name()).and_then(|d| d.mode);
            let pick = match want {
                Some((w, ht, r)) => h
                    .modes
                    .iter()
                    .filter(|m| m.size() == (w as u16, ht as u16))
                    .min_by_key(|m| (hz(m) - r).abs())
                    .or_else(|| h.modes.first()),
                None => h.modes.first(),
            };
            let Some(&mode) = pick else { continue };
            let cur = h.surface.pending_mode();
            if cur.size() == mode.size() && cur.vrefresh() == mode.vrefresh() {
                continue;
            }
            match h.surface.use_mode(mode) {
                Ok(()) => {
                    let (w, ht) = mode.size();
                    let m = Mode { size: (w as i32, ht as i32).into(), refresh: mode.vrefresh() as i32 * 1000 };
                    h.output.change_current_state(Some(m), None, None, None);
                    h.pipeline = Pipeline::default();
                    tracing::info!("{}: now {w}x{ht}@{}Hz", h.output.name(), mode.vrefresh());
                }
                Err(e) => tracing::warn!("{}: can't switch to {:?}: {e}", h.output.name(), mode.size()),
            }
        }
    }

    /// A head for one connected display: preferred mode, a free CRTC, a swapchain.
    fn add_connector(&mut self, res: &smithay::reexports::drm::control::ResourceHandles, conn: connector::Handle, info: &connector::Info) -> bool {
        let used: Vec<crtc::Handle> = self.heads.iter().flat_map(|h| h.crtcs()).collect();
        let name = conn_name(info);
        let crtc = info
            .encoders()
            .iter()
            .filter_map(|e| self.drm.get_encoder(*e).ok())
            .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
            .find(|c| !used.contains(c));
        let Some(crtc) = crtc else {
            tracing::warn!("{name}: no free CRTC");
            return false;
        };
        let Some(&mode) = info.modes().iter().find(|m| m.mode_type().contains(ModeTypeFlags::PREFERRED)).or_else(|| info.modes().first()) else {
            return false;
        };
        // The preferred mode first, then the rest by size and refresh, largest first.
        let mut modes: Vec<_> = info.modes().to_vec();
        modes.sort_by_key(|m| (m != &mode, std::cmp::Reverse((m.size().0 as u32 * m.size().1 as u32, m.vrefresh()))));
        let drm_surface = match self.drm.create_surface(crtc, mode, &[conn]) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("{name}: {e}");
                return false;
            }
        };
        let surface = match GbmBufferedSurface::new(drm_surface, self.allocator.clone(), &[Fourcc::Xrgb8888, Fourcc::Argb8888], self.render_formats.iter().copied()) {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!("{name}: swapchain: {e}");
                return false;
            }
        };
        let (w, h) = mode.size();
        let (mm_w, mm_h) = info.size().unwrap_or((0, 0));
        // The built-in panel uses the given scale; external displays by their pixel density
        // (about 110 px per inch looks right at 1).
        let scale = if name.starts_with("eDP") {
            self.scale
        } else if mm_w > 0 {
            let ppi = w as f64 / (mm_w as f64 / 25.4);
            ((ppi / 110.0) * 4.0).round().clamp(4.0, 12.0) / 4.0
        } else {
            1.0
        };
        let model = edid_name(&self.drm, conn).unwrap_or_else(|| name.clone());
        let output = Output::new(name.clone(), PhysicalProperties { size: (mm_w as i32, mm_h as i32).into(), subpixel: Subpixel::Unknown, make: "Lumen".into(), model });
        let out_mode = Mode { size: (w as i32, h as i32).into(), refresh: mode.vrefresh() as i32 * 1000 };
        let global = output.create_global::<Lumen>(&self.display_handle);
        output.change_current_state(Some(out_mode), Some(Transform::Normal), Some(Scale::Fractional(scale)), Some((0, 0).into()));
        output.set_preferred(out_mode);
        tracing::info!("{name}: {w}x{h}@{}Hz, scale {scale}", mode.vrefresh());
        self.heads.push(Head { crtc, conn, global, output, surface, pipeline: Pipeline::default(), pending: false, auto_scale: scale, modes, extra: Vec::new(), at: (0, 0), tile_size: (w as i32, h as i32), canvas: None });
        true
    }

    /// One head for a tiled display: a CRTC and swapchain per stream, each in its tile's mode;
    /// one output the size of the whole panel.
    fn add_tiled(&mut self, res: &smithay::reexports::drm::control::ResourceHandles, group: &[(connector::Handle, connector::Info, TileInfo)]) -> bool {
        let mut used: Vec<crtc::Handle> = self.heads.iter().flat_map(|h| h.crtcs()).collect();
        let mut tiles: Vec<Tile> = Vec::new();
        let mut first = group.to_vec();
        first.sort_by_key(|(_, _, t)| (t.loc.1, t.loc.0));
        let t0 = first[0].2;
        let mut refresh = 60;
        for (conn, info, t) in &first {
            let name = conn_name(info);
            let crtc = info
                .encoders()
                .iter()
                .filter_map(|e| self.drm.get_encoder(*e).ok())
                .flat_map(|enc| res.filter_crtcs(enc.possible_crtcs()))
                .find(|c| !used.contains(c));
            let Some(crtc) = crtc else {
                tracing::warn!("{name}: no free CRTC for its tile");
                return false;
            };
            used.push(crtc);
            let Some(&mode) = info
                .modes()
                .iter()
                .filter(|m| m.size() == (t.size.0 as u16, t.size.1 as u16))
                .max_by_key(|m| (m.mode_type().contains(ModeTypeFlags::PREFERRED), m.vrefresh()))
            else {
                tracing::warn!("{name}: no {}x{} mode for its tile", t.size.0, t.size.1);
                return false;
            };
            refresh = mode.vrefresh();
            let drm_surface = match self.drm.create_surface(crtc, mode, &[*conn]) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("{name}: {e}");
                    return false;
                }
            };
            let surface = match GbmBufferedSurface::new(drm_surface, self.allocator.clone(), &[Fourcc::Xrgb8888, Fourcc::Argb8888], self.render_formats.iter().copied()) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!("{name}: swapchain: {e}");
                    return false;
                }
            };
            tiles.push(Tile { crtc, conn: *conn, surface, pending: false, at: ((t.loc.0 * t.size.0) as i32, (t.loc.1 * t.size.1) as i32) });
        }
        let (conn, info, _) = &first[0];
        let name = conn_name(info);
        let (w, h) = ((t0.tiles.0 * t0.size.0) as i32, (t0.tiles.1 * t0.size.1) as i32);
        let (mm_w, mm_h) = info.size().unwrap_or((0, 0));
        let scale = if mm_w > 0 {
            let ppi = w as f64 / (mm_w as f64 / 25.4);
            ((ppi / 110.0) * 4.0).round().clamp(4.0, 12.0) / 4.0
        } else {
            2.0
        };
        let model = edid_name(&self.drm, *conn).unwrap_or_else(|| name.clone());
        let output = Output::new(name.clone(), PhysicalProperties { size: (mm_w as i32, mm_h as i32).into(), subpixel: Subpixel::Unknown, make: "Lumen".into(), model });
        let out_mode = Mode { size: (w, h).into(), refresh: refresh as i32 * 1000 };
        let global = output.create_global::<Lumen>(&self.display_handle);
        output.change_current_state(Some(out_mode), Some(Transform::Normal), Some(Scale::Fractional(scale)), Some((0, 0).into()));
        output.set_preferred(out_mode);
        tracing::info!("{name}: tiled {}x{} from {} streams ({}x{} each) @{refresh}Hz, scale {scale}", w, h, tiles.len(), t0.size.0, t0.size.1);
        let main = tiles.remove(0);
        self.heads.push(Head {
            crtc: main.crtc,
            conn: main.conn,
            global,
            output,
            surface: main.surface,
            pipeline: Pipeline::default(),
            pending: false,
            auto_scale: scale,
            modes: Vec::new(),
            at: main.at,
            extra: tiles,
            tile_size: (t0.size.0 as i32, t0.size.1 as i32),
            canvas: None,
        });
        true
    }

    /// Night Shift: sets every head's gamma ramps to the wanted white point when it changed.
    fn apply_gamma(&mut self, state: &Lumen) {
        let want = state.settings.current.white_kelvin();
        if !self.active || self.gamma_kelvin == Some(want) {
            return;
        }
        self.gamma_kelvin = Some(want);
        let [r, g, b] = crate::settings::kelvin_rgb(want);
        for (c, h) in self.heads.iter().flat_map(|h| h.crtcs().map(move |c| (c, h))) {
            let len = match self.drm.get_crtc(c) {
                Ok(info) => info.gamma_length() as usize,
                Err(e) => {
                    tracing::warn!("gamma: {e}");
                    continue;
                }
            };
            if len < 2 {
                continue;
            }
            let ramp = |k: f64| -> Vec<u16> { (0..len).map(|i| ((i as f64 / (len - 1) as f64) * k * 65535.0).round() as u16).collect() };
            match self.drm.set_gamma(c, &ramp(r), &ramp(g), &ramp(b)) {
                Ok(()) => tracing::info!("night shift: {} at {want} K", h.output.name()),
                Err(e) => tracing::warn!("gamma on {}: {e}", h.output.name()),
            }
        }
    }

    fn render_all(&mut self, state: &mut Lumen) {
        self.apply_gamma(state);
        if self.arranged.as_ref() != Some(&state.settings.current.displays) {
            // A display turned on or off, then the arrangement.
            self.rescan(state);
            self.layout(state);
        }
        // A head still waiting for its last flip draws at that vblank: keep the request.
        if self.heads.iter().any(|h| h.busy()) {
            return;
        }
        let cheap = !state.needs_redraw && !state.animating.get();
        if state.animating.get() {
            state.anim_frames += 1;
        }
        if cheap {
            state.cursor_frames += 1;
        }
        let t0 = std::time::Instant::now();
        for i in 0..self.heads.len() {
            self.render(state, i);
        }
        // Cleared after all heads: render() reads them to choose the cheap path.
        state.needs_redraw = false;
        state.cursor_moved = false;
        self.count(state, t0);
    }

    /// LUMEN_PROFILE: how often we draw and what it costs on the CPU side, every 5 s (a still
    /// desktop should be near 1 frame/s: the clock).
    fn count(&mut self, state: &mut Lumen, t0: std::time::Instant) {
        if let Some((since, frames, ms)) = &mut self.stats {
            *frames += 1;
            *ms += t0.elapsed().as_secs_f64() * 1000.0;
            if since.elapsed().as_secs_f64() >= 5.0 {
                let secs = since.elapsed().as_secs_f64();
                // Who made us draw: animations, and the clients committing most.
                let mut top: Vec<(String, u32)> = state.commit_stats.as_mut().map(|m| m.drain().collect()).unwrap_or_default();
                top.sort_by(|a, b| b.1.cmp(&a.1));
                let who: Vec<String> = top.iter().take(4).map(|(n, c)| format!("{n} {:.0}/s", *c as f64 / secs)).collect();
                tracing::info!(
                    "profile: {:.1} frames/s ({:.1} animating, {:.1} pointer only), {:.2} ms CPU per frame; commits: {}",
                    *frames as f64 / secs,
                    state.anim_frames as f64 / secs,
                    state.cursor_frames as f64 / secs,
                    *ms / (*frames).max(1) as f64,
                    if who.is_empty() { "none".to_string() } else { who.join(", ") }
                );
                state.anim_frames = 0;
                state.cursor_frames = 0;
                *since = std::time::Instant::now();
                *frames = 0;
                *ms = 0.0;
            }
        }
    }

    fn vblank(&mut self, state: &mut Lumen, crtc: crtc::Handle, meta: Option<smithay::backend::drm::DrmEventMetadata>) {
        // Another stream of a tiled display: it is free again; draw once all its streams are.
        if let Some(t) = self.heads.iter_mut().flat_map(|h| h.extra.iter_mut()).find(|t| t.crtc == crtc) {
            if let Err(e) = t.surface.frame_submitted() {
                tracing::warn!("frame_submitted: {e}");
            }
            t.pending = false;
            if !self.blanked && (state.needs_redraw || state.animating.get() || state.cursor_moved) {
                self.render_all(state);
            }
            return;
        }
        let Some(i) = self.heads.iter().position(|h| h.crtc == crtc) else {
            return;
        };
        let head = &mut self.heads[i];
        match head.surface.frame_submitted() {
            Ok(Some(Some(mut feedback))) => {
                use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
                use smithay::wayland::presentation::Refresh;
                let refresh = head
                    .output
                    .current_mode()
                    .filter(|m| m.refresh > 0)
                    .map(|m| Refresh::fixed(std::time::Duration::from_nanos(1_000_000_000_000 / m.refresh as u64)))
                    .unwrap_or(Refresh::Unknown);
                let (time, seq, hw) = match meta {
                    Some(smithay::backend::drm::DrmEventMetadata { time: smithay::backend::drm::DrmEventTime::Monotonic(t), sequence }) => {
                        (t, sequence as u64, Kind::HwClock | Kind::HwCompletion)
                    }
                    _ => (smithay::utils::Clock::<smithay::utils::Monotonic>::new().now().into(), 0, Kind::empty()),
                };
                feedback.presented::<_, smithay::utils::Monotonic>(time, refresh, seq, Kind::Vsync | hw);
            }
            Ok(_) => {}
            Err(e) => tracing::warn!("frame_submitted: {e}"),
        }
        head.pending = false;
        let output = head.output.clone();
        super::post_frame(state, &output);
        if !self.blanked && (state.needs_redraw || state.animating.get() || state.cursor_moved) {
            self.render_all(state);
        }
    }
}

/// Turns off a display's cursor and overlay planes: Lumen draws everything, the pointer
/// included, on the primary plane, so anything there is left over from another session.
fn clear_other_planes(surface: &smithay::backend::drm::DrmSurface) {
    let planes = surface.planes();
    for p in planes.cursor.iter().chain(planes.overlay.iter()) {
        if let Err(e) = surface.clear_plane(p.handle) {
            tracing::debug!("clear plane {:?}: {e}", p.handle);
        }
    }
}

pub fn init(
    event_loop: &mut EventLoop<CalloopData>,
    data: &mut CalloopData,
    scale: f64,
    exit_after: Option<f64>,
) -> Result<(), Box<dyn std::error::Error>> {
    let display_handle = data.display_handle.clone();
    let state = &mut data.state;

    let (mut session, notifier) = LibSeatSession::new()?;
    let seat = session.seat();
    let gpu: PathBuf = primary_gpu(&seat)?
        .or_else(|| all_gpus(&seat).ok().and_then(|g| g.into_iter().next()))
        .ok_or("no GPU found")?;
    tracing::info!("seat {seat}, GPU {}", gpu.display());

    let fd = session.open(&gpu, OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK)?;
    let fd = DrmDeviceFd::new(DeviceFd::from(fd));
    let (drm, drm_notifier) = DrmDevice::new(fd.clone(), true)?;
    let gbm = GbmDevice::new(fd)?;
    let egl = unsafe { EGLDisplay::new(gbm.clone())? };
    let context = EGLContext::new(&egl)?;
    let renderer = unsafe { GlesRenderer::new(context)? };
    super::init_dmabuf(state, &display_handle, &renderer);
    let allocator = GbmAllocator::new(gbm, GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT);
    let render_formats = renderer.egl_context().dmabuf_render_formats().clone();

    let heads: Vec<Head> = Vec::new();

    // Input.
    let mut libinput = Libinput::new_with_udev::<LibinputSessionInterface<LibSeatSession>>(session.clone().into());
    libinput.udev_assign_seat(&seat).map_err(|_| "libinput: could not assign seat")?;
    let input_backend = LibinputInputBackend::new(libinput.clone());

    let udev = Rc::new(RefCell::new(Udev { session, drm, renderer, heads, libinput, active: true, blanked: false, gamma_kelvin: None, arranged: None, allocator, render_formats, scale, display_handle: display_handle.clone(), stats: std::env::var_os("LUMEN_PROFILE").map(|_| (std::time::Instant::now(), 0, 0.0)) }));
    udev.borrow_mut().rescan(state);
    if udev.borrow().heads.is_empty() {
        return Err("no connected output on the primary GPU".into());
    }
    // Start the pointer in the middle of the first output.
    if let Some(g) = state.space.output_geometry(&udev.borrow().heads[0].output) {
        let pointer = state.seat.get_pointer().unwrap();
        let centre = (g.loc + g.size.downscale(2).to_point()).to_f64();
        pointer.set_location(centre);
    }
    state.draw_cursor = true;
    // Displays plugged in or out (USB-C/DP on this GPU): look again.
    {
        let udev = udev.clone();
        let backend = smithay::backend::udev::UdevBackend::new(&seat)?;
        event_loop.handle().insert_source(backend, move |event, _, data: &mut CalloopData| {
            if let smithay::backend::udev::UdevEvent::Changed { .. } = event {
                udev.borrow_mut().rescan(&mut data.state);
            }
        })?;
    }
    let handle = event_loop.handle();

    handle.insert_source(input_backend, |event, _, data: &mut CalloopData| {
        match event {
            InputEvent::DeviceAdded { mut device } => {
                data.state.configure_device(&mut device);
                data.state.input_devices.push(device);
                return;
            }
            InputEvent::DeviceRemoved { device } => {
                data.state.input_devices.retain(|d| *d != device);
                return;
            }
            _ => {}
        }
        data.state.process_input_event(event);
    })?;

    {
        let udev = udev.clone();
        handle.insert_source(drm_notifier, move |event, meta, data: &mut CalloopData| match event {
            DrmEvent::VBlank(crtc) => udev.borrow_mut().vblank(&mut data.state, crtc, meta.take()),
            DrmEvent::Error(e) => tracing::error!("drm: {e}"),
        })?;
    }

    {
        let udev = udev.clone();
        handle.insert_source(notifier, move |event, _, data: &mut CalloopData| {
            let mut u = udev.borrow_mut();
            match event {
                SessionEvent::PauseSession => {
                    tracing::info!("session paused");
                    u.active = false;
                    u.libinput.suspend();
                    u.drm.pause();
                }
                SessionEvent::ActivateSession => {
                    tracing::info!("session resumed");
                    if u.libinput.resume().is_err() {
                        tracing::error!("libinput resume failed");
                    }
                    if let Err(e) = u.drm.activate(false) {
                        tracing::error!("drm activate: {e}");
                    }
                    u.active = true;
                    // Another session may have changed the ramps.
                    u.gamma_kelvin = None;
                    for h in &mut u.heads {
                        // activate(false) keeps the planes the other session left: GNOME's
                        // hardware cursor stayed on screen as a frozen second pointer.
                        clear_other_planes(h.surface.surface());
                        for t in &h.extra {
                            clear_other_planes(t.surface.surface());
                        }
                        h.surface.reset_buffers();
                        h.pending = false;
                    }
                    data.state.needs_redraw = true;
                    u.render_idle(&mut data.state);
                }
            }
        })?;
    }

    let (ping, ping_source) = make_ping()?;
    {
        let udev = udev.clone();
        handle.insert_source(ping_source, move |_, _, data: &mut CalloopData| {
            udev.borrow_mut().render_idle(&mut data.state);
        })?;
    }
    state.redraw_ping = Some(ping);

    if let Some(secs) = exit_after {
        tracing::info!("will quit after {secs} s (--exit-after)");
        handle.insert_source(Timer::from_duration(Duration::from_secs_f64(secs)), |_, _, data: &mut CalloopData| {
            tracing::info!("--exit-after reached, quitting");
            data.state.loop_signal.stop();
            TimeoutAction::Drop
        })?;
    }

    // First frame.
    state.needs_redraw = true;
    udev.borrow_mut().render_idle(state);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_displayid_tiles() {
        // EDID base block, then a DisplayID extension with a tiled topology block: 2x1 tiles,
        // this one at (1, 0), 2560x2880.
        let mut e = vec![0u8; 256];
        let x = &mut e[128..];
        x[0] = 0x70;
        x[1] = 0x12;
        x[2] = 3 + 22;
        let blk = [0x12u8, 0, 22, 0x00, 0x10, 0x10, 0x00, 0xff, 0x09, 0x3f, 0x0b, 0, 0, 0, 0, 0, 0x1e, 0x6d, 0, 0x5b, 0x5b, 1, 2, 3, 4];
        x[5..5 + blk.len()].copy_from_slice(&blk);
        let t = edid_tile(&e).unwrap();
        assert_eq!((t.tiles, t.loc, t.size), ((2, 1), (1, 0), (2560, 2880)));
    }
}
