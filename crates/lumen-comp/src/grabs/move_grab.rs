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
    utils::{Logical, Point, Rectangle},
};

pub struct MoveSurfaceGrab {
    pub start_data: PointerGrabStartData<Lumen>,
    pub window: Window,
    pub initial_window_location: Point<i32, Logical>,
    /// Where it was when the drag started (its size to come back to after tiling).
    pub from: Rectangle<i32, Logical>,
    /// The tile the pointer is asking for right now.
    pub snap: Option<(crate::snap::Snap, Rectangle<i32, Logical>)>,
    /// A tiled window was pulled out of its tile already.
    pub unsnapped: bool,
}

impl MoveSurfaceGrab {
    pub fn new(start_data: PointerGrabStartData<Lumen>, window: Window, initial_window_location: Point<i32, Logical>) -> Self {
        let from = Rectangle::new(initial_window_location, window.geometry().size);
        Self { start_data, window, initial_window_location, from, snap: None, unsnapped: false }
    }
}

impl PointerGrab<Lumen> for MoveSurfaceGrab {
    fn motion(
        &mut self,
        data: &mut Lumen,
        handle: &mut PointerInnerHandle<'_, Lumen>,
        _focus: Option<(WlSurface, Point<f64, Logical>)>,
        event: &MotionEvent,
    ) {
        // While the grab is active, no client has pointer focus
        handle.motion(data, None, event);

        let delta = event.location - self.start_data.location;
        // A tiled window pulled more than a few px: its old size back, under the pointer.
        if !self.unsnapped && (delta.x.abs() > 8.0 || delta.y.abs() > 8.0) {
            self.unsnapped = true;
            if let Some(loc) = data.unsnap_for_drag(&self.window, event.location) {
                self.initial_window_location = (loc.to_f64() - delta).to_i32_round();
                self.from = Rectangle::new(loc, self.from.size);
                if let Some(r) = crate::wm::win_state(&self.window, |s| s.restore) {
                    self.from.size = r.size;
                }
            }
        }
        let new_location = self.initial_window_location.to_f64() + delta;
        data.space
            .map_element(self.window.clone(), new_location.to_i32_round(), true);
        let snap = data.snap_target(&self.window, event.location);
        if snap.map(|s| s.1) != self.snap.map(|s| s.1) {
            data.snap_preview = snap.map(|s| (s.1, std::time::Instant::now()));
            data.queue_redraw();
        }
        self.snap = snap;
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
            // Let go over an edge: tile it.
            if let Some((snap, rect)) = self.snap.take() {
                let from = Rectangle::new(self.from.loc, self.window.geometry().size);
                data.snap_window(&self.window, snap, rect, from);
            }
            data.snap_preview = None;
            data.queue_redraw();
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
