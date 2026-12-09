pub mod headless;
#[cfg(feature = "udev")]
pub mod udev;
pub mod winit;

use std::time::Duration;

use smithay::{
    backend::{
        egl::EGLDevice,
        renderer::{gles::GlesRenderer, ImportDma},
    },
    desktop::layer_map_for_output,
    output::Output,
    reexports::wayland_server::DisplayHandle,
    wayland::dmabuf::DmabufFeedbackBuilder,
};

use crate::state::Lumen;

/// Advertises linux-dmabuf with the renderer's formats, pointing clients at its render node.
pub fn init_dmabuf(state: &mut Lumen, dh: &DisplayHandle, renderer: &GlesRenderer) {
    state.render_ctx = Some(smithay::backend::renderer::Renderer::context_id(renderer));
    let formats = renderer.dmabuf_formats();
    let node = EGLDevice::device_for_display(renderer.egl_context().display())
        .ok()
        .and_then(|d| d.try_get_render_node().ok().flatten());
    tracing::info!(
        "linux-dmabuf: {} formats, main device {}",
        formats.iter().count(),
        node.as_ref().map(|n| n.dev_path().map(|p| p.display().to_string()).unwrap_or_else(|| "?".into())).unwrap_or_else(|| "none (no feedback)".into())
    );
    let global = match node.and_then(|n| DmabufFeedbackBuilder::new(n.dev_id(), formats.clone()).build().ok()) {
        Some(feedback) => state
            .dmabuf_state
            .create_global_with_default_feedback::<Lumen>(dh, &feedback),
        None => state.dmabuf_state.create_global::<Lumen>(dh, formats),
    };
    state.dmabuf_global = Some(global);
}

/// The wp_presentation feedback of everything drawn on `output` this frame, to be told when
/// it reaches the screen (or that it never will).
pub fn take_feedback(state: &Lumen, output: &Output) -> smithay::desktop::utils::OutputPresentationFeedback {
    use smithay::desktop::utils::{take_presentation_feedback_surface_tree, OutputPresentationFeedback};
    use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
    let mut fb = OutputPresentationFeedback::new(output);
    let on = |_: &_, _: &_| Some(output.clone());
    let flags = |_: &_, _: &_| Kind::empty();
    if let Some(lock) = state.lock.surface_for(output) {
        take_presentation_feedback_surface_tree(lock.wl_surface(), &mut fb, on, flags);
        return fb;
    }
    for w in state.space.elements_for_output(output) {
        w.take_presentation_feedback(&mut fb, on, flags);
    }
    for layer in smithay::desktop::layer_map_for_output(output).layers() {
        layer.take_presentation_feedback(&mut fb, on, flags);
    }
    fb
}

/// For backends without vblank timestamps: presented now.
pub fn present_now(state: &Lumen, output: &Output) {
    use smithay::reexports::wayland_protocols::wp::presentation_time::server::wp_presentation_feedback::Kind;
    let mut fb = take_feedback(state, output);
    let now = smithay::utils::Clock::<smithay::utils::Monotonic>::new().now();
    let refresh = output
        .current_mode()
        .filter(|m| m.refresh > 0)
        .map(|m| smithay::wayland::presentation::Refresh::fixed(Duration::from_nanos(1_000_000_000_000 / m.refresh as u64)))
        .unwrap_or(smithay::wayland::presentation::Refresh::Unknown);
    fb.presented(now, refresh, 0, Kind::empty());
}

/// Frame callbacks to everything on `output`: "draw your next frame now".
///
/// Sent as soon as a frame is queued for scan-out as well as at its vblank: a client told at
/// the vblank (when we also draw again) commits a few ms later, after the next vblank on a
/// 240 Hz panel (4.2 ms), so each of its frames waited a whole extra refresh and it ran at half
/// the rate. Told at submit time, it has until the flip completes plus one refresh.
pub fn send_frames(state: &Lumen, output: &Output) {
    let now = state.start_time.elapsed();
    state.space.elements().for_each(|window| {
        window.send_frame(output, now, Some(Duration::ZERO), |_, _| Some(output.clone()))
    });
    for layer in layer_map_for_output(output).layers() {
        layer.send_frame(output, now, Some(Duration::ZERO), |_, _| Some(output.clone()));
    }
    if let Some(lock) = state.lock.surface_for(output) {
        smithay::desktop::utils::send_frames_surface_tree(lock.wl_surface(), output, now, Some(Duration::ZERO), |_, _| Some(output.clone()));
    }
}

/// After a frame: frame callbacks to everything on `output`, then housekeeping.
pub fn post_frame(state: &mut Lumen, output: &Output) {
    send_frames(state, output);
    if state.overview.as_ref().is_some_and(|o| o.done_closing()) {
        state.overview = None;
        // Hand the pointer back to whatever is under it.
        let pointer = state.seat.get_pointer().unwrap();
        let loc = pointer.current_location();
        let under = state.surface_under(loc);
        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
        pointer.motion(state, under, &smithay::input::pointer::MotionEvent { location: loc, serial, time: 0 });
        pointer.frame(state);
    }
    // The frame that just went out showed nothing of the session.
    state.confirm_lock();
    state.space.refresh();
    state.popups.cleanup();
    let _ = state.display_handle.flush_clients();
}

/// Reads back what was just rendered into `fb` (w x h physical px).
pub fn capture(
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
    fb: &smithay::backend::renderer::gles::GlesTarget<'_>,
    w: i32,
    h: i32,
) -> Result<image::RgbaImage, Box<dyn std::error::Error>> {
    use smithay::backend::{allocator::Fourcc, renderer::{ExportMem, TextureMapping}};
    let mapping = renderer.copy_framebuffer(fb, smithay::utils::Rectangle::from_size((w, h).into()), Fourcc::Abgr8888)?;
    let flipped = mapping.flipped();
    let bytes = renderer.map_texture(&mapping)?.to_vec();
    let mut img = image::RgbaImage::from_raw(w as u32, h as u32, bytes).ok_or("short read")?;
    // glReadPixels rows start at the bottom; smithay reports `flipped` when it already compensated.
    if !flipped {
        image::imageops::flip_vertical_in_place(&mut img);
    }
    // Scanout buffers carry no alpha.
    for p in img.pixels_mut() {
        p.0[3] = 255;
    }
    Ok(img)
}

/// Saves a screenshot the way macOS names them, in ~/Pictures/Screenshots, and tells the user.
pub fn save_screenshot(img: image::RgbaImage) {
    std::thread::spawn(move || {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        let pictures = std::process::Command::new("xdg-user-dir")
            .arg("PICTURES")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| std::path::PathBuf::from(s.trim()))
            .filter(|p| p.is_absolute() && *p != home)
            .unwrap_or_else(|| home.join("Pictures"));
        let dir = pictures.join("Screenshots");
        let name = chrono_name();
        let path = dir.join(format!("Screenshot {name}.png"));
        let result = std::fs::create_dir_all(&dir).map_err(|e| e.to_string()).and_then(|_| img.save(&path).map_err(|e| e.to_string()));
        match result {
            Ok(()) => {
                tracing::info!("screenshot: {}", path.display());
                // Waits for the banner's answer (-A): Share opens the AirDrop sheet, Show the picture.
                let out = std::process::Command::new("notify-send")
                    .args(["-a", "Screenshot", "-i", &path.to_string_lossy(), "-A", "share=Share", "-A", "default=Show"])
                    .args(["Screenshot saved", &path.file_name().unwrap_or_default().to_string_lossy()])
                    .output();
                let answer = out.ok().and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
                match answer.trim() {
                    "share" => {
                        let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default();
                        let _ = std::process::Command::new(dir.join("lumen-share")).arg(&path).spawn();
                    }
                    "default" => {
                        let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
                    }
                    _ => {}
                }
            }
            Err(e) => tracing::warn!("screenshot {}: {e}", path.display()),
        }
    });
}

/// "2026-12-06 at 12.31.07", from `date` so no time crate is needed.
fn chrono_name() -> String {
    std::process::Command::new("date")
        .arg("+%Y-%m-%d at %H.%M.%S")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|| "now".into())
}

/// Crops a fresh capture to the chosen region, if any, and saves it.
pub fn deliver_capture(state: &mut Lumen, img: image::RgbaImage, scale: f64) {
    let img = match state.capture_crop.take() {
        Some(r) => {
            let x = ((r.loc.x * scale).round().max(0.0) as u32).min(img.width().saturating_sub(1));
            let y = ((r.loc.y * scale).round().max(0.0) as u32).min(img.height().saturating_sub(1));
            let w = ((r.size.w * scale).round() as u32).clamp(1, img.width() - x);
            let h = ((r.size.h * scale).round() as u32).clamp(1, img.height() - y);
            image::imageops::crop_imm(&img, x, y, w, h).to_image()
        }
        None => img,
    };
    save_screenshot(img);
}

/// After a frame was rendered into `fb`: screenshots and screencopy clients read it back.
/// `flip180`: the frame is stored upside down (winit).
pub fn after_render(
    state: &mut Lumen,
    renderer: &mut smithay::backend::renderer::gles::GlesRenderer,
    fb: &smithay::backend::renderer::gles::GlesTarget<'_>,
    output: &Output,
    flip180: bool,
) {
    let wants_copy = state.screencopy.wants(output).0;
    let record = state.recorder.as_ref().is_some_and(|r| r.output == output.name() && r.due());
    if !state.capture_pending && !wants_copy && !record {
        return;
    }
    let size = output.current_mode().map(|m| m.size).unwrap_or_default();
    let mut img = match capture(renderer, fb, size.w, size.h) {
        Ok(img) => img,
        Err(e) => {
            tracing::warn!("capture: {e}");
            state.capture_pending = false;
            return;
        }
    };
    if flip180 {
        image::imageops::rotate180_in_place(&mut img);
    }
    if wants_copy {
        state.screencopy.serve(output, &img);
    }
    if record {
        if let Some(r) = state.recorder.as_mut() {
            r.frame(if state.capture_pending { img.clone() } else { std::mem::take(&mut img) });
        }
    }
    if state.capture_pending {
        state.capture_pending = false;
        deliver_capture(state, img, output.current_scale().fractional_scale());
    }
}
