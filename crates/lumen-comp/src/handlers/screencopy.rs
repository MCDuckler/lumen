//! wlr-screencopy-unstable-v1 (shm buffers): what `grim` and xdg-desktop-portal-wlr use for
//! screenshots and screen sharing.
//!
//! A `copy` is served by the next frame the backend renders (and asks for one); a
//! `copy_with_damage` waits for the next frame that happens anyway, so a screencast of a still
//! screen costs nothing.

use smithay::{
    output::Output,
    reexports::wayland_server::{
        protocol::{wl_buffer::WlBuffer, wl_shm},
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource,
    },
    utils::{Physical, Rectangle},
    wayland::shm::with_buffer_contents_mut,
};
use wayland_protocols_wlr::screencopy::v1::server::{
    zwlr_screencopy_frame_v1::{self, ZwlrScreencopyFrameV1},
    zwlr_screencopy_manager_v1::{self, ZwlrScreencopyManagerV1},
};

use crate::Lumen;

const VERSION: u32 = 3;

pub struct FrameData {
    output: Output,
    /// Physical px of the output.
    region: Rectangle<i32, Physical>,
    overlay_cursor: bool,
}

pub struct PendingCopy {
    frame: ZwlrScreencopyFrameV1,
    buffer: WlBuffer,
    with_damage: bool,
}

#[derive(Default)]
pub struct Screencopy {
    pub pending: Vec<PendingCopy>,
}

impl Screencopy {
    pub fn new(dh: &DisplayHandle) -> Self {
        dh.create_global::<Lumen, ZwlrScreencopyManagerV1, _>(VERSION, ());
        Self::default()
    }

    /// Whether `output` has copies waiting; `forced` = one of them wants a frame now.
    pub fn wants(&self, output: &Output) -> (bool, bool) {
        let mine = self.pending.iter().filter(|p| p.frame.data::<FrameData>().is_some_and(|d| d.output == *output));
        let mut any = false;
        let mut forced = false;
        for p in mine {
            any = true;
            forced |= !p.with_damage;
        }
        (any, forced)
    }

    /// Whether any copy on `output` wants the pointer drawn.
    pub fn wants_cursor(&self, output: &Output) -> bool {
        self.pending
            .iter()
            .any(|p| p.frame.data::<FrameData>().is_some_and(|d| d.output == *output && d.overlay_cursor))
    }

    /// Serves every copy of `output` from `img`, a capture of the whole output.
    pub fn serve(&mut self, output: &Output, img: &image::RgbaImage) {
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|p| p.frame.data::<FrameData>().is_some_and(|d| d.output == *output));
        self.pending = rest;
        let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
        for p in mine {
            if !p.frame.is_alive() {
                continue;
            }
            let d = p.frame.data::<FrameData>().unwrap();
            let r = d.region;
            let ok = with_buffer_contents_mut(&p.buffer, |ptr, len, info| {
                if info.width != r.size.w || info.height != r.size.h || info.stride < r.size.w * 4 {
                    return false;
                }
                let dst = unsafe { std::slice::from_raw_parts_mut(ptr.add(info.offset as usize), len - info.offset as usize) };
                let bgr = matches!(info.format, wl_shm::Format::Xrgb8888 | wl_shm::Format::Argb8888);
                for y in 0..r.size.h {
                    let sy = (r.loc.y + y).clamp(0, img.height() as i32 - 1) as u32;
                    let row = &mut dst[(y * info.stride) as usize..][..(r.size.w * 4) as usize];
                    for x in 0..r.size.w {
                        let sx = (r.loc.x + x).clamp(0, img.width() as i32 - 1) as u32;
                        let px = img.get_pixel(sx, sy).0;
                        let o = (x * 4) as usize;
                        if bgr {
                            row[o..o + 4].copy_from_slice(&[px[2], px[1], px[0], 255]);
                        } else {
                            row[o..o + 4].copy_from_slice(&[px[0], px[1], px[2], 255]);
                        }
                    }
                }
                true
            })
            .unwrap_or(false);
            if !ok {
                p.frame.failed();
                continue;
            }
            p.frame.flags(zwlr_screencopy_frame_v1::Flags::empty());
            if p.with_damage {
                p.frame.damage(0, 0, r.size.w as u32, r.size.h as u32);
            }
            let sec = ts.tv_sec as u64;
            p.frame.ready((sec >> 32) as u32, sec as u32, ts.tv_nsec as u32);
        }
    }
}

impl GlobalDispatch<ZwlrScreencopyManagerV1, ()> for Lumen {
    fn bind(_: &mut Self, _: &DisplayHandle, _: &Client, resource: New<ZwlrScreencopyManagerV1>, _: &(), data_init: &mut DataInit<'_, Self>) {
        data_init.init(resource, ());
    }
}

impl Dispatch<ZwlrScreencopyManagerV1, ()> for Lumen {
    fn request(
        _state: &mut Self,
        _: &Client,
        _: &ZwlrScreencopyManagerV1,
        request: zwlr_screencopy_manager_v1::Request,
        _: &(),
        _: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        let (frame, overlay_cursor, wl_output, region) = match request {
            zwlr_screencopy_manager_v1::Request::CaptureOutput { frame, overlay_cursor, output } => (frame, overlay_cursor, output, None),
            zwlr_screencopy_manager_v1::Request::CaptureOutputRegion { frame, overlay_cursor, output, x, y, width, height } => {
                (frame, overlay_cursor, output, Some((x, y, width, height)))
            }
            _ => return,
        };
        let Some(output) = Output::from_resource(&wl_output) else {
            // Output gone: a frame that fails at once.
            let f = data_init.init(
                frame,
                FrameData { output: Output::new("gone".into(), smithay::output::PhysicalProperties { size: (0, 0).into(), subpixel: smithay::output::Subpixel::Unknown, make: String::new(), model: String::new() }), region: Rectangle::default(), overlay_cursor: false },
            );
            f.failed();
            return;
        };
        let size = output.current_mode().map(|m| m.size).unwrap_or_default();
        let scale = output.current_scale().fractional_scale();
        let full = Rectangle::<i32, Physical>::from_size(size);
        let region = match region {
            None => full,
            Some((x, y, w, h)) => {
                let r = Rectangle::<f64, smithay::utils::Logical>::new((x as f64, y as f64).into(), (w as f64, h as f64).into())
                    .to_physical(scale)
                    .to_i32_round();
                r.intersection(full).unwrap_or_default()
            }
        };
        let f = data_init.init(frame, FrameData { output, region, overlay_cursor: overlay_cursor != 0 });
        if region.is_empty() {
            f.failed();
            return;
        }
        f.buffer(wl_shm::Format::Xrgb8888, region.size.w as u32, region.size.h as u32, region.size.w as u32 * 4);
        if f.version() >= 3 {
            f.buffer_done();
        }
    }
}

impl Dispatch<ZwlrScreencopyFrameV1, FrameData> for Lumen {
    fn request(
        state: &mut Self,
        _: &Client,
        frame: &ZwlrScreencopyFrameV1,
        request: zwlr_screencopy_frame_v1::Request,
        _: &FrameData,
        _: &DisplayHandle,
        _: &mut DataInit<'_, Self>,
    ) {
        let (buffer, with_damage) = match request {
            zwlr_screencopy_frame_v1::Request::Copy { buffer } => (buffer, false),
            zwlr_screencopy_frame_v1::Request::CopyWithDamage { buffer } => (buffer, true),
            zwlr_screencopy_frame_v1::Request::Destroy => {
                state.screencopy.pending.retain(|p| p.frame != *frame);
                return;
            }
            _ => return,
        };
        // Captures of a locked session would leak it.
        if state.lock.is_locked() {
            frame.failed();
            return;
        }
        state.screencopy.pending.push(PendingCopy { frame: frame.clone(), buffer, with_damage });
        if !with_damage {
            state.queue_redraw();
        }
    }

    fn destroyed(state: &mut Self, _: wayland_server::backend::ClientId, frame: &ZwlrScreencopyFrameV1, _: &FrameData) {
        state.screencopy.pending.retain(|p| p.frame != *frame);
    }
}
