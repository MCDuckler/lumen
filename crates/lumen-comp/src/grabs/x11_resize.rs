use crate::Lumen;
use smithay::{
    desktop::Window,
    input::pointer::{
        AxisFrame, ButtonEvent, GestureHoldBeginEvent, GestureHoldEndEvent, GesturePinchBeginEvent,
        GesturePinchEndEvent, GesturePinchUpdateEvent, GestureSwipeBeginEvent, GestureSwipeEndEvent,
        GestureSwipeUpdateEvent, GrabStartData as PointerGrabStartData, MotionEvent, PointerGrab,
        PointerInnerHandle, RelativeMotionEvent,
    },
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::{Logical, Point},
};

/// Resizing an X11 window by an edge or corner (the client asked, _NET_WM_MOVERESIZE).
pub struct X11ResizeGrab {
    pub start_data: PointerGrabStartData<Lumen>,
    pub window: Window,
    pub x11: smithay::xwayland::X11Surface,
    pub edges: smithay::xwayland::xwm::ResizeEdge,
    pub initial: smithay::utils::Rectangle<i32, Logical>,
}

impl PointerGrab<Lumen> for X11ResizeGrab {
    fn motion(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus
        handle.motion(data, None, event);

        use smithay::xwayland::xwm::ResizeEdge as E;
        let d = event.location - self.start_data.location;
        let (left, right, top, bottom) = match self.edges {
            E::Top => (false, false, true, false),
            E::Bottom => (false, false, false, true),
            E::Left => (true, false, false, false),
            E::Right => (false, true, false, false),
            E::TopLeft => (true, false, true, false),
            E::TopRight => (false, true, true, false),
            E::BottomLeft => (true, false, false, true),
            E::BottomRight => (false, true, false, true),
        };
        let min = self.x11.min_size().unwrap_or_default();
        let (min_w, min_h) = (min.w.max(64), min.h.max(48));
        let mut r = self.initial;
        if right {
            r.size.w = (self.initial.size.w + d.x as i32).max(min_w);
        }
        if bottom {
            r.size.h = (self.initial.size.h + d.y as i32).max(min_h);
        }
        if left {
            r.size.w = (self.initial.size.w - d.x as i32).max(min_w);
            r.loc.x = self.initial.loc.x + self.initial.size.w - r.size.w;
        }
        if top {
            r.size.h = (self.initial.size.h - d.y as i32).max(min_h);
            r.loc.y = self.initial.loc.y + self.initial.size.h - r.size.h;
        }
        let _ = self.x11.configure(r);
        data.space.map_element(self.window.clone(), r.loc, true);
    }

    fn relative_motion(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &RelativeMotionEvent,
    ) {
        handle.relative_motion(data, focus, event);
    }

    fn button(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &ButtonEvent,
    ) {
        handle.button(data, event);

        // The button is a button code as defined in the
        // Linux kernel's linux/input-event-codes.h header file, e.g. BTN_LEFT.
        const BTN_LEFT: u32 = 0x110;

        if !handle.current_pressed().contains(&BTN_LEFT) {
            // No more buttons are pressed, release the grab.
            handle.unset_grab(self, data, event.serial, event.time, true);
        }
    }

    fn axis(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        details: AxisFrame,
    ) {
        handle.axis(data, details)
    }

    fn frame(&mut self, data: &mut Lumen, handle: &mut PointerInnerHandle<'_, Lumen>) {
        handle.frame(data);
    }

    fn gesture_swipe_begin(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GestureSwipeBeginEvent,
    ) {
        handle.gesture_swipe_begin(data, event)
    }

    fn gesture_swipe_update(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GestureSwipeUpdateEvent,
    ) {
        handle.gesture_swipe_update(data, event)
    }

    fn gesture_swipe_end(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GestureSwipeEndEvent,
    ) {
        handle.gesture_swipe_end(data, event)
    }

    fn gesture_pinch_begin(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GesturePinchBeginEvent,
    ) {
        handle.gesture_pinch_begin(data, event)
    }

    fn gesture_pinch_update(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GesturePinchUpdateEvent,
    ) {
        handle.gesture_pinch_update(data, event)
    }

    fn gesture_pinch_end(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GesturePinchEndEvent,
    ) {
        handle.gesture_pinch_end(data, event)
    }

    fn gesture_hold_begin(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GestureHoldBeginEvent,
    ) {
        handle.gesture_hold_begin(data, event)
    }

    fn gesture_hold_end(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        event: &GestureHoldEndEvent,
    ) {
        handle.gesture_hold_end(data, event)
    }

    fn start_data(&self) -> &PointerGrabStartData<Lumen> {
        &self.start_data
    }

    fn unset(&mut self, _data: &mut Lumen) {}
}
