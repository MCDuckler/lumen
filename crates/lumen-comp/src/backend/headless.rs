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
    let mode = Mode { size: (w, h).into(), refresh: 60_000 };
    let output = Output::new(
        "headless".to_string(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "Lumen".into(), model: "Headless".into() },
    );
    let _global = output.create_global::<Lumen>(&display_handle);
    output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(opts.scale)), Some((0, 0).into()));
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let mut target: GlesRenderbuffer = renderer.create_buffer(Fourcc::Abgr8888, (w, h).into())?;
    let mut pipeline = Pipeline::default();
    let mut shots = opts.shots;
    shots.sort_by(|a, b| a.0.total_cmp(&b.0));
    let exit_after = opts.exit_after;
    let profile = std::env::var_os("LUMEN_PROFILE").is_some();
    let mut frame_times: Vec<f64> = Vec::new();

    event_loop
        .handle()
        .insert_source(Timer::from_duration(Duration::from_millis(16)), move |_, _, data| {
            let state = &mut data.state;
            let t = state.start_time.elapsed().as_secs_f64();
            let t0 = std::time::Instant::now();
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
            super::present_now(state, &output);
                super::post_frame(state, &output);
            if exit_after.is_some_and(|e| t >= e) || (exit_after.is_none() && shots.is_empty()) {
                state.loop_signal.stop();
            }
            TimeoutAction::ToDuration(Duration::from_millis(16))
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
