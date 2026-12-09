//! Headless backend: renders on a GPU render node into an offscreen buffer and saves frames as
//! PNG. For tests: no display, no input.

use std::{fs::OpenOptions, os::fd::OwnedFd, path::PathBuf, time::Duration};

use smithay::{
    backend::{
        allocator::{gbm::GbmDevice, Fourcc},
        drm::DrmDeviceFd,
        egl::{EGLContext, EGLDisplay},
        renderer::{
            gles::{GlesRenderbuffer, GlesRenderer},
            Bind, ExportMem, Offscreen, TextureMapping,
        },
    },
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::calloop::{
        timer::{TimeoutAction, Timer},
        EventLoop,
    },
    utils::{DeviceFd, Rectangle, Transform},
};

use crate::{render::Pipeline, CalloopData, Lumen};

pub struct Options {
    pub size: (i32, i32),
    pub scale: f64,
    /// (seconds after start, file)
    pub shots: Vec<(f64, PathBuf)>,
    pub exit_after: Option<f64>,
    pub render_node: PathBuf,
}

pub fn init(event_loop: &mut EventLoop<CalloopData>, data: &mut CalloopData, opts: Options) -> Result<(), Box<dyn std::error::Error>> {
    let display_handle = data.display_handle.clone();
    let state = &mut data.state;

    let file = OpenOptions::new().read(true).write(true).open(&opts.render_node)?;
    let gbm = GbmDevice::new(DrmDeviceFd::new(DeviceFd::from(OwnedFd::from(file))))?;
    let egl = unsafe { EGLDisplay::new(gbm)? };
    let context = EGLContext::new(&egl)?;
    let mut renderer = unsafe { GlesRenderer::new(context)? };
    super::init_dmabuf(state, &display_handle, &renderer);

    let (w, h) = opts.size;
    // LUMEN_HEADLESS_HZ: frames a second (default 60), to measure clients at the panel's 240.
    let hz: u64 = std::env::var("LUMEN_HEADLESS_HZ").ok().and_then(|v| v.parse().ok()).unwrap_or(60).clamp(1, 1000);
    let frame = Duration::from_micros(1_000_000 / hz);
    let mode = Mode { size: (w, h).into(), refresh: (hz * 1000) as i32 };
    let output = Output::new(
        "headless".to_string(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "Lumen".into(), model: "Headless".into() },
    );
    let _global = output.create_global::<Lumen>(&display_handle);
    output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(opts.scale)), Some((0, 0).into()));
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));
    // Tests: LUMEN_TEST_MODES="2560x1600@240,1920x1200@60" lists more modes for Settings.
    let mut modes = vec![(w, h, hz as i32)];
    modes.extend(std::env::var("LUMEN_TEST_MODES").unwrap_or_default().split(',').filter_map(crate::displays::parse_mode));
    state.display_modes.insert("headless".into(), modes);
    crate::displays::arrange(state, &[(output.clone(), opts.scale)]);

    let mut target: GlesRenderbuffer = renderer.create_buffer(Fourcc::Abgr8888, (w, h).into())?;
    let mut pipeline = Pipeline::default();
    let mut shots = opts.shots;
    shots.sort_by(|a, b| a.0.total_cmp(&b.0));
    let exit_after = opts.exit_after;
    let profile = std::env::var_os("LUMEN_PROFILE").is_some();
    let mut frame_times: Vec<f64> = Vec::new();
    // Tests: LUMEN_TEST_OUTPUT2=ADD:SHOT:REMOVE:PATH plugs a second display (same size, right of
    // the first) in at ADD s, saves it to PATH at SHOT s, unplugs it at REMOVE s.
    let out2: Option<(f64, f64, f64, PathBuf)> = std::env::var("LUMEN_TEST_OUTPUT2").ok().and_then(|v| {
        let mut p = v.splitn(4, ':');
        Some((p.next()?.parse().ok()?, p.next()?.parse().ok()?, p.next()?.parse().ok()?, PathBuf::from(p.next()?)))
    });
    let mut second: Option<(Output, GlesRenderbuffer, smithay::reexports::wayland_server::backend::GlobalId, Pipeline)> = None;
    let mut out2_state = 0u8;
    let mut arranged: Option<Vec<crate::displays::Display>> = None;
    // LUMEN_HEADLESS_VBLANK: frame timing as on a real display (udev): draw when something
    // changed and no flip is pending, the flip completes at the next vblank tick, frame
    // callbacks go out at submit and at the vblank. The loop then polls every 0.5 ms.
    let vblank_mode = std::env::var_os("LUMEN_HEADLESS_VBLANK").is_some();
    let mut pending = false;
    let mut next_vblank = std::time::Instant::now() + frame;

    event_loop
        .handle()
        .insert_source(Timer::from_duration(frame), move |deadline, _, data| {
            let state = &mut data.state;
            let t = state.start_time.elapsed().as_secs_f64();
            let t0 = std::time::Instant::now();
            if vblank_mode && t0 >= next_vblank {
                while next_vblank <= t0 {
                    next_vblank += frame;
                }
                if pending {
                    pending = false;
                    super::present_now(state, &output);
                    super::post_frame(state, &output);
                }
            }
            let want_render = !vblank_mode || (!pending && (state.needs_redraw || state.animating.get() || state.cursor_moved));
            if want_render {
            {
                let mut fb = renderer.bind(&mut target).unwrap();
                // Tests: LUMEN_TEST_CURSOR_CACHE draws the pointer and, after 2 s, only cheap
                // pointer frames (the scene as cached then).
                let cache_test = std::env::var_os("LUMEN_TEST_CURSOR_CACHE").is_some();
                if cache_test {
                    state.draw_cursor = true;
                }
                let cheap = cache_test && t > 2.0;
                if let Err(e) = pipeline.render_output(&mut renderer, &mut fb, state, &output, cheap) {
                    tracing::error!("render: {e}");
                }
            }
            {
                let fb = renderer.bind(&mut target).unwrap();
                super::after_render(state, &mut renderer, &fb, &output, false);
            }
            if profile {
                // Wait for the GPU so the time covers the whole frame.
                let _ = renderer.with_context(|gl| unsafe { gl.Finish() });
                frame_times.push(t0.elapsed().as_secs_f64() * 1000.0);
                if frame_times.len() == 120 {
                    let mut v = std::mem::take(&mut frame_times);
                    v.sort_by(|a, b| a.total_cmp(b));
                    tracing::info!("frame ms: median {:.2}, p95 {:.2}, max {:.2}", v[60], v[114], v[119]);
                }
            }
            if vblank_mode {
                pending = true;
                state.needs_redraw = false;
                state.cursor_moved = false;
                // LUMEN_TEST_VBLANK_ONLY: callbacks only at the vblank (Lumen before), to compare.
                if std::env::var_os("LUMEN_TEST_VBLANK_ONLY").is_none() {
                    super::send_frames(state, &output);
                }
            }
            }
            if let Some((add, shot, remove, path)) = &out2 {
                if out2_state == 0 && t >= *add {
                    out2_state = 1;
                    let o = Output::new(
                        "HEADLESS-2".to_string(),
                        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "Lumen".into(), model: "Headless 2".into() },
                    );
                    let g = o.create_global::<Lumen>(&data.display_handle);
                    let x = output.current_mode().map(|m| m.size.w).unwrap_or(w);
                    let x = (x as f64 / output.current_scale().fractional_scale()).round() as i32;
                    o.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(opts.scale)), Some((x, 0).into()));
                    o.set_preferred(mode);
                    state.space.map_output(&o, (x, 0));
                    tracing::info!("test: plugged HEADLESS-2 in at x={x}");
                    if let Ok(t2) = renderer.create_buffer(Fourcc::Abgr8888, (w, h).into()) {
                        second = Some((o, t2, g, Pipeline::default()));
                    }
                    arranged = None;
                }
                if let Some((o, ..)) = second.as_ref() {
                    if arranged.as_ref() != Some(&state.settings.current.displays) {
                        crate::displays::arrange(state, &[(output.clone(), opts.scale), (o.clone(), opts.scale)]);
                        arranged = Some(state.settings.current.displays.clone());
                    }
                }
                if let Some((o, t2, _, pipe2)) = second.as_mut() {
                    {
                        let mut fb = renderer.bind(t2).unwrap();
                        if let Err(e) = pipe2.render_output(&mut renderer, &mut fb, state, o, false) {
                            tracing::error!("render 2: {e}");
                        }
                    }
                    super::post_frame(state, o);
                    if out2_state == 1 && t >= *shot {
                        out2_state = 2;
                        match save(&mut renderer, t2, w, h, path) {
                            Ok(()) => tracing::info!("saved {}", path.display()),
                            Err(e) => tracing::error!("shot 2: {e}"),
                        }
                    }
                }
                if out2_state == 2 && t >= *remove {
                    out2_state = 3;
                    if let Some((o, _, g, _)) = second.take() {
                        state.space.unmap_output(&o);
                        data.display_handle.remove_global::<Lumen>(g);
                        tracing::info!("test: unplugged HEADLESS-2");
                        crate::displays::arrange(state, &[(output.clone(), opts.scale)]);
                    }
                }
            }
            let state = &mut data.state;
            while shots.first().is_some_and(|(at, _)| *at <= t) {
                let (_, path) = shots.remove(0);
                // `--shot SECS:screenshot` presses Super+Shift+3 (tests the real screenshot path).
                if path.as_os_str() == "screenshot" {
                    state.capture_pending = true;
                    continue;
                }
                // `--shot SECS:region:X0,Y0,X1,Y1` drags a screenshot region (pointer to X1,Y1);
                // `--shot SECS:release` lets go.
                let p = path.to_string_lossy().into_owned();
                if let Some(v) = p.strip_prefix("region:") {
                    let n: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    if n.len() == 4 {
                        state.region = Some(Some((n[0], n[1]).into()));
                        let pointer = state.seat.get_pointer().unwrap();
                        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                        pointer.motion(state, None, &smithay::input::pointer::MotionEvent { location: (n[2], n[3]).into(), serial, time: 0 });
                        pointer.frame(state);
                    }
                    continue;
                }
                // `--shot SECS:pointer:X,Y` moves the pointer there.
                if let Some(v) = p.strip_prefix("pointer:") {
                    let n: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    if n.len() == 2 {
                        let pointer = state.seat.get_pointer().unwrap();
                        let under = state.surface_under((n[0], n[1]).into());
                        let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                        pointer.motion(state, under, &smithay::input::pointer::MotionEvent { location: (n[0], n[1]).into(), serial, time: (t * 1000.0) as u32 });
                        pointer.frame(state);
                    }
                    continue;
                }
                // `wheel:X,Y,N` turns the mouse wheel N notches there (positive = down);
                // `finger:X,Y,DY` is one touchpad scroll event of DY px (several in a row =
                // a swipe; a pause = the fingers lifted).
                if let Some((v, finger)) = p.strip_prefix("wheel:").map(|v| (v, false)).or_else(|| p.strip_prefix("finger:").map(|v| (v, true))) {
                    let n: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    if n.len() == 3 {
                        test_scroll(state, (n[0], n[1]), n[2], finger, (t * 1000.0) as u32);
                    }
                    continue;
                }
                // `move:X,Y` moves the pointer; `down:X,Y` / `up:X,Y` move there and press or
                // release the left button (to look at a held control).
                if let Some((v, kind)) = p
                    .strip_prefix("move:")
                    .map(|v| (v, 0))
                    .or_else(|| p.strip_prefix("down:").map(|v| (v, 1)))
                    .or_else(|| p.strip_prefix("up:").map(|v| (v, 2)))
                {
                    let n: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    if n.len() == 2 {
                        test_pointer(state, (n[0], n[1]), kind, (t * 1000.0) as u32);
                    }
                    continue;
                }
                // `--shot SECS:drag:X1,Y1,X2,Y2` drags with the left button from one point to the
                // other.
                if let Some(v) = p.strip_prefix("drag:") {
                    let n: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    if n.len() == 4 {
                        test_drag(state, (n[0], n[1]), (n[2], n[3]), (t * 1000.0) as u32);
                    }
                    continue;
                }
                // `--shot SECS:click:X,Y` moves the pointer there and clicks (left button);
                // `rclick:X,Y` with the right one.
                if let Some((v, button)) = p.strip_prefix("click:").map(|v| (v, 0x110)).or_else(|| p.strip_prefix("rclick:").map(|v| (v, 0x111))) {
                    let n: Vec<f64> = v.split(',').filter_map(|x| x.parse().ok()).collect();
                    if n.len() == 2 {
                        test_click(state, (n[0], n[1]), button, (t * 1000.0) as u32);
                    }
                    continue;
                }
                // `--shot SECS:key:ctrl+shift+n` presses a key combination; `--shot SECS:type:text`
                // types text. Straight to the focused client (tests apps, not Lumen's shortcuts).
                if let Some(v) = p.strip_prefix("key:") {
                    test_keys(state, v, (t * 1000.0) as u32);
                    continue;
                }
                if let Some(v) = p.strip_prefix("type:") {
                    for c in v.chars() {
                        let combo = match c {
                            ' ' => "space".to_string(),
                            c if c.is_ascii_uppercase() => format!("shift+{}", c.to_ascii_lowercase()),
                            c => c.to_string(),
                        };
                        test_keys(state, &combo, (t * 1000.0) as u32);
                    }
                    continue;
                }
                if p == "overview" {
                    state.toggle_overview();
                    continue;
                }
                if p == "release" {
                    if let Some(Some(a)) = state.region {
                        let b = state.seat.get_pointer().unwrap().current_location();
                        state.finish_region(a, b);
                    }
                    continue;
                }
                match save(&mut renderer, &mut target, w, h, &path) {
                    Ok(()) => tracing::info!("saved {}", path.display()),
                    Err(e) => tracing::error!("shot {}: {e}", path.display()),
                }
            }
            if !vblank_mode {
                super::present_now(state, &output);
                super::post_frame(state, &output);
            }
            if exit_after.is_some_and(|e| t >= e) || (exit_after.is_none() && shots.is_empty()) {
                state.loop_signal.stop();
            }
            if vblank_mode {
                return TimeoutAction::ToInstant(std::time::Instant::now() + Duration::from_micros(500));
            }
            // Fixed deadlines (like vblanks), not `frame` after this frame's render.
            let mut next = deadline + frame;
            let now = std::time::Instant::now();
            while next < now {
                next += frame;
            }
            TimeoutAction::ToInstant(next)
        })?;
    Ok(())
}

fn save(renderer: &mut GlesRenderer, target: &mut GlesRenderbuffer, w: i32, h: i32, path: &PathBuf) -> Result<(), Box<dyn std::error::Error>> {
    let fb = renderer.bind(target)?;
    let mapping = renderer.copy_framebuffer(&fb, Rectangle::from_size((w, h).into()), Fourcc::Abgr8888)?;
    let flipped = mapping.flipped();
    let bytes = renderer.map_texture(&mapping)?.to_vec();
    let mut img = image::RgbaImage::from_raw(w as u32, h as u32, bytes).ok_or("short read")?;
    // glReadPixels rows start at the bottom; smithay reports `flipped` when it already
    // compensated.
    if !flipped {
        image::imageops::flip_vertical_in_place(&mut img);
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    img.save(path)?;
    Ok(())
}

/// Test input: a click at `at` (logical px), `button` an evdev code (0x110 left, 0x111 right).
fn test_click(state: &mut Lumen, at: (f64, f64), button: u32, time: u32) {
    use smithay::{backend::input::ButtonState, input::pointer::{ButtonEvent, MotionEvent}, utils::SERIAL_COUNTER};
    let pointer = state.seat.get_pointer().unwrap();
    // Twice: a finished popup grab ends on the first motion and drops it (a real pointer sends
    // many).
    for _ in 0..2 {
        let under = state.surface_under(at.into());
        pointer.motion(state, under, &MotionEvent { location: at.into(), serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(state);
    }
    // Mission Control takes clicks itself, as input.rs does (the search field aside).
    if state.overview.is_some() && state.search_under(at.into()).is_none() {
        state.overview_click(at.into());
        return;
    }
    for st in [ButtonState::Pressed, ButtonState::Released] {
        pointer.button(state, &ButtonEvent { button, state: st, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(state);
    }
}

/// Test input: a scroll at `at`: `amount` wheel notches, or (finger) one touchpad event of
/// `amount` px.
fn test_scroll(state: &mut Lumen, at: (f64, f64), amount: f64, finger: bool, time: u32) {
    use smithay::{backend::input::{Axis, AxisSource}, input::pointer::{AxisFrame, MotionEvent}, utils::SERIAL_COUNTER};
    let pointer = state.seat.get_pointer().unwrap();
    let under = state.surface_under(at.into());
    pointer.motion(state, under, &MotionEvent { location: at.into(), serial: SERIAL_COUNTER.next_serial(), time });
    pointer.frame(state);
    let frame = if finger {
        AxisFrame::new(time).source(AxisSource::Finger).value(Axis::Vertical, amount)
    } else {
        AxisFrame::new(time).source(AxisSource::Wheel).value(Axis::Vertical, amount * 15.0).v120(Axis::Vertical, (amount * 120.0) as i32)
    };
    pointer.axis(state, frame);
    pointer.frame(state);
}

/// Test input: pointer to `at`, then 1 = press / 2 = release the left button (0 = just move).
fn test_pointer(state: &mut Lumen, at: (f64, f64), kind: u8, time: u32) {
    use smithay::{backend::input::ButtonState, input::pointer::{ButtonEvent, MotionEvent}, utils::SERIAL_COUNTER};
    let pointer = state.seat.get_pointer().unwrap();
    for _ in 0..2 {
        let under = state.surface_under(at.into());
        pointer.motion(state, under, &MotionEvent { location: at.into(), serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(state);
    }
    if kind > 0 {
        let st = if kind == 1 { ButtonState::Pressed } else { ButtonState::Released };
        pointer.button(state, &ButtonEvent { button: 0x110, state: st, serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(state);
    }
}

/// Test input: a left-button drag from `a` to `b` (logical px), in twelve steps.
fn test_drag(state: &mut Lumen, a: (f64, f64), b: (f64, f64), time: u32) {
    use smithay::{backend::input::ButtonState, input::pointer::{ButtonEvent, MotionEvent}, utils::SERIAL_COUNTER};
    let pointer = state.seat.get_pointer().unwrap();
    let motion = |state: &mut Lumen, at: (f64, f64)| {
        let under = state.surface_under(at.into());
        pointer.motion(state, under, &MotionEvent { location: at.into(), serial: SERIAL_COUNTER.next_serial(), time });
        pointer.frame(state);
    };
    motion(state, a);
    motion(state, a);
    pointer.button(state, &ButtonEvent { button: 0x110, state: ButtonState::Pressed, serial: SERIAL_COUNTER.next_serial(), time });
    pointer.frame(state);
    for i in 1..=12 {
        let f = i as f64 / 12.0;
        motion(state, (a.0 + (b.0 - a.0) * f, a.1 + (b.1 - a.1) * f));
    }
    pointer.button(state, &ButtonEvent { button: 0x110, state: ButtonState::Released, serial: SERIAL_COUNTER.next_serial(), time });
    pointer.frame(state);
}

/// Test input: "ctrl+shift+n", "f2", "enter" … pressed and released on the focused client.
fn test_keys(state: &mut Lumen, combo: &str, time: u32) {
    use smithay::{backend::input::KeyState, input::keyboard::FilterResult, utils::SERIAL_COUNTER};
    let codes: Vec<u32> = combo.split('+').filter_map(evdev_code).collect();
    let keyboard = state.seat.get_keyboard().unwrap();
    for (st, list) in [(KeyState::Pressed, codes.clone()), (KeyState::Released, codes.iter().rev().copied().collect())] {
        for code in list {
            keyboard.input::<(), _>(state, (code + 8).into(), st, SERIAL_COUNTER.next_serial(), time, |_, _, _| FilterResult::Forward);
        }
    }
}

/// evdev key codes for test key names (US positions).
fn evdev_code(name: &str) -> Option<u32> {
    let letters = "qwertyuiop\0\0\0\0asdfghjkl\0\0\0\0\0zxcvbnm";
    if name.len() == 1 {
        let c = name.chars().next()?;
        if let Some(i) = letters.find(c).filter(|_| c.is_ascii_lowercase()) {
            // q=16 … p=25, a=30 … l=38, z=44 … m=50 (the \0 gaps keep the offsets)
            return Some(16 + i as u32);
        }
        return match c {
            '1'..='9' => Some(2 + (c as u32 - '1' as u32)),
            '0' => Some(11),
            '-' => Some(12),
            '.' => Some(52),
            '/' => Some(53),
            _ => None,
        };
    }
    Some(match name {
        "esc" | "escape" => 1,
        "backspace" => 14,
        "tab" => 15,
        "enter" => 28,
        "ctrl" => 29,
        "shift" => 42,
        "alt" => 56,
        "space" => 57,
        "f1" => 59,
        "f2" => 60,
        "f3" => 61,
        "f5" => 63,
        "home" => 102,
        "up" => 103,
        "left" => 105,
        "right" => 106,
        "end" => 107,
        "down" => 108,
        "delete" => 111,
        "super" => 125,
        _ => return None,
    })
}
