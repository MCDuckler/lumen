//! Nested backend: Lumen in a window of the running desktop, for development.

use smithay::{
    backend::winit::{self, WinitEvent},
    output::{Mode, Output, PhysicalProperties, Scale, Subpixel},
    reexports::calloop::EventLoop,
    utils::{Rectangle, Transform},
};

use crate::{render::Pipeline, CalloopData, Lumen};

pub fn init(event_loop: &mut EventLoop<CalloopData>, data: &mut CalloopData, scale: f64) -> Result<(), Box<dyn std::error::Error>> {
    let display_handle = data.display_handle.clone();
    let state = &mut data.state;

    let (mut backend, winit) = winit::init()?;
    super::init_dmabuf(state, &display_handle, backend.renderer());

    let mode = Mode { size: backend.window_size(), refresh: 60_000 };
    let output = Output::new(
        "winit".to_string(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: "Lumen".into(), model: "Winit".into() },
    );
    let _global = output.create_global::<Lumen>(&display_handle);
    output.change_current_state(Some(mode), Some(Transform::Flipped180), Some(Scale::Fractional(scale)), Some((0, 0).into()));
    output.set_preferred(mode);
    state.space.map_output(&output, (0, 0));

    let mut pipeline = Pipeline::default();

    // When the host session goes away winit may just stop sending events: watch the host's
    // socket and leave with it, so nested runs never outlive their host.
    let host = std::env::var_os("WAYLAND_DISPLAY").map(|d| {
        let p = std::path::PathBuf::from(&d);
        if p.is_absolute() {
            p
        } else {
            std::env::var_os("XDG_RUNTIME_DIR").map(std::path::PathBuf::from).unwrap_or_default().join(p)
        }
    });
    if let Some(host) = host {
        let every = std::time::Duration::from_secs(2);
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(every), move |_, _, data| {
            // A dead compositor can leave its socket file behind: try to connect.
            if std::os::unix::net::UnixStream::connect(&host).is_err() {
                tracing::warn!("host display {} is gone; exiting", host.display());
                data.state.loop_signal.stop();
                return smithay::reexports::calloop::timer::TimeoutAction::Drop;
            }
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(every)
        })?;
    }

    event_loop.handle().insert_source(winit, move |event, _, data| {
        let state = &mut data.state;
        match event {
            WinitEvent::Resized { size, .. } => {
                output.change_current_state(Some(Mode { size, refresh: 60_000 }), None, None, None);
                smithay::desktop::layer_map_for_output(&output).arrange();
            }
            WinitEvent::Input(event) => state.process_input_event(event),
            WinitEvent::Redraw => {
                let size = backend.window_size();
                {
                    let (renderer, mut framebuffer) = backend.bind().unwrap();
                    if let Err(e) = pipeline.render_output(renderer, &mut framebuffer, state, &output, false) {
                        tracing::error!("render: {e}");
                    }
                    super::after_render(state, renderer, &framebuffer, &output, true);
                }
                backend.submit(Some(&[Rectangle::from_size(size)])).unwrap();
                super::present_now(state, &output);
                super::post_frame(state, &output);
                backend.window().request_redraw();
            }
            WinitEvent::CloseRequested => state.loop_signal.stop(),
            _ => (),
        };
    })?;

    Ok(())
}
