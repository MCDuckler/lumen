//! lumen-grab [FILE.png]: saves the first output via wlr-screencopy (like `grim`).
//! Mainly a test client for Lumen's screencopy.

use std::os::fd::AsFd;

use smithay_client_toolkit::{
    delegate_registry,
    output::{OutputHandler, OutputState},
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    shm::{raw::RawPool, Shm, ShmHandler},
};
use wayland_client::{
    globals::registry_queue_init,
    protocol::{wl_buffer, wl_output, wl_shm},
    Connection, Dispatch, Proxy, QueueHandle,
};
use wayland_protocols_wlr::screencopy::v1::client::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::ZwlrScreencopyManagerV1,
};

#[derive(Default)]
struct Frame {
    format: Option<(wl_shm::Format, u32, u32, u32)>,
    buffer_done: bool,
    ready: bool,
    failed: bool,
}

struct Grab {
    registry_state: RegistryState,
    output_state: OutputState,
    shm: Shm,
    frame: Frame,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = std::env::args().nth(1).unwrap_or_else(|| "grab.png".into());
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<Grab>(&conn)?;
    let qh = queue.handle();
    let manager: ZwlrScreencopyManagerV1 = globals.bind(&qh, 1..=3, ())?;
    let mut grab = Grab {
        registry_state: RegistryState::new(&globals),
        output_state: OutputState::new(&globals, &qh),
        shm: Shm::bind(&globals, &qh)?,
        frame: Frame::default(),
    };
    queue.roundtrip(&mut grab)?;
    let output = grab.output_state.outputs().next().ok_or("no output")?;
    let frame = manager.capture_output(0, &output, &qh, ());
    while grab.frame.format.is_none() || (frame.version() >= 3 && !grab.frame.buffer_done) {
        if grab.frame.failed {
            return Err("capture failed".into());
        }
        queue.blocking_dispatch(&mut grab)?;
    }
    let (format, w, h, stride) = grab.frame.format.unwrap();
    let mut pool = RawPool::new((stride * h) as usize, &grab.shm)?;
    let buffer = pool.create_buffer(0, w as i32, h as i32, stride as i32, format, (), &qh);
    frame.copy(&buffer);
    while !grab.frame.ready {
        if grab.frame.failed {
            return Err("copy failed".into());
        }
        queue.blocking_dispatch(&mut grab)?;
    }
    let bytes = pool.mmap();
    let mut img = image::RgbaImage::new(w, h);
    for y in 0..h {
        for x in 0..w {
            let o = (y * stride + x * 4) as usize;
            let (b, g, r) = (bytes[o], bytes[o + 1], bytes[o + 2]);
            img.put_pixel(x, y, image::Rgba([r, g, b, 255]));
        }
    }
    img.save(&path)?;
    let _ = pool.as_fd();
    println!("{path}: {w}x{h}");
    Ok(())
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for Grab {
    fn event(_: &mut Self, _: &ZwlrScreencopyManagerV1, _: <ZwlrScreencopyManagerV1 as wayland_client::Proxy>::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl Dispatch<ZwlrScreencopyFrameV1, ()> for Grab {
    fn event(g: &mut Self, _: &ZwlrScreencopyFrameV1, event: zwlr_screencopy_frame_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        match event {
            zwlr_screencopy_frame_v1::Event::Buffer { format, width, height, stride } => {
                if let wayland_client::WEnum::Value(f) = format {
                    g.frame.format = Some((f, width, height, stride));
                }
            }
            zwlr_screencopy_frame_v1::Event::BufferDone => g.frame.buffer_done = true,
            zwlr_screencopy_frame_v1::Event::Ready { .. } => g.frame.ready = true,
            zwlr_screencopy_frame_v1::Event::Failed => g.frame.failed = true,
            _ => {}
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Grab {
    fn event(_: &mut Self, _: &wl_buffer::WlBuffer, _: wl_buffer::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {}
}

impl OutputHandler for Grab {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.output_state
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl ShmHandler for Grab {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Grab {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry_state
    }
    registry_handlers![OutputState];
}

delegate_registry!(Grab);
smithay_client_toolkit::delegate_dispatch2!(Grab);
