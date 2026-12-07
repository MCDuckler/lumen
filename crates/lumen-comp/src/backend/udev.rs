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
            for h in &self.heads {
                if let Ok(info) = self.drm.get_crtc(h.crtc) {
                    let len = info.gamma_length() as usize;
                    if len >= 2 {
                        let ramp: Vec<u16> = (0..len).map(|i| ((i as f64 / (len - 1) as f64) * 65535.0).round() as u16).collect();
                        let _ = self.drm.set_gamma(h.crtc, &ramp, &ramp, &ramp);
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
        if head.pending {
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
            Ok(()) => head.pending = true,
            // Switching to another VT revokes DRM access a moment before the pause event
            // arrives: that refusal is expected, not a fault.
            Err(e) if e.to_string().contains("Permission denied") => {
                tracing::info!("page flip refused on {} (VT switch in progress)", head.output.name())
            }
            Err(e) => tracing::warn!("queue_buffer on {}: {e}", head.output.name()),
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
                    if let Err(e) = head.surface.surface().clear() {
                        tracing::warn!("display off {}: {e}", head.output.name());
                    }
                } else {
                    // The next queued frame turns the display back on.
                    head.surface.reset_buffers();
                }
                head.pending = false;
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
        // Unplugged: forget the head (its swapchain and CRTC go with it).
        let mut removed = false;
        self.heads.retain(|h| {
            let connected = self.drm.get_connector(h.conn, true).is_ok_and(|i| i.state() == connector::State::Connected);
            if !connected {
                tracing::info!("{}: unplugged", h.output.name());
                state.space.unmap_output(&h.output);
                self.display_handle.remove_global::<Lumen>(h.global.clone());
                removed = true;
            }
            connected
        });
        let mut added = false;
        for &conn in res.connectors() {
            if self.heads.iter().any(|h| h.conn == conn) {
                continue;
            }
            let Ok(info) = self.drm.get_connector(conn, true) else { continue };
            if info.state() != connector::State::Connected {
                continue;
            }
            added |= self.add_connector(&res, conn, &info);
        }
        if added || removed {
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
        let used: Vec<crtc::Handle> = self.heads.iter().map(|h| h.crtc).collect();
        let name = format!("{}-{}", info.interface().as_str(), info.interface_id());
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
        let output = Output::new(name.clone(), PhysicalProperties { size: (mm_w as i32, mm_h as i32).into(), subpixel: Subpixel::Unknown, make: "Lumen".into(), model: name.clone() });
        let out_mode = Mode { size: (w as i32, h as i32).into(), refresh: mode.vrefresh() as i32 * 1000 };
        let global = output.create_global::<Lumen>(&self.display_handle);
        output.change_current_state(Some(out_mode), Some(Transform::Normal), Some(Scale::Fractional(scale)), Some((0, 0).into()));
        output.set_preferred(out_mode);
        tracing::info!("{name}: {w}x{h}@{}Hz, scale {scale}", mode.vrefresh());
        self.heads.push(Head { crtc, conn, global, output, surface, pipeline: Pipeline::default(), pending: false, auto_scale: scale, modes });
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
        for h in &self.heads {
            let len = match self.drm.get_crtc(h.crtc) {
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
            match self.drm.set_gamma(h.crtc, &ramp(r), &ramp(g), &ramp(b)) {
                Ok(()) => tracing::info!("night shift: {} at {want} K", h.output.name()),
                Err(e) => tracing::warn!("gamma on {}: {e}", h.output.name()),
            }
        }
    }

    fn render_all(&mut self, state: &mut Lumen) {
        self.apply_gamma(state);
        if self.arranged.as_ref() != Some(&state.settings.current.displays) {
            self.layout(state);
        }
        // A head still waiting for its last flip draws at that vblank: keep the request.
        if self.heads.iter().any(|h| h.pending) {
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
