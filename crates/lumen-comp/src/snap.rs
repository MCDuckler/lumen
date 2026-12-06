//! Window tiling by dragging (macOS Sequoia): drag a window's pointer to the left or right edge
//! of the screen and it fills that half, to the menu bar and it fills the screen; a glass
//! preview shows where it will go before you let go. Dragging a tiled window away gives it its
//! old size back, under the pointer where you grabbed it.

use smithay::{
    desktop::Window,
    reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State as XdgState,
    utils::{Logical, Point, Rectangle},
};

use crate::{wm::win_state, Lumen};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Snap {
    Left,
    Right,
    Max,
}

/// How close to an edge the pointer must be.
const EDGE: f64 = 3.0;
/// The gap macOS leaves around tiled windows.
const GAP: i32 = 6;

impl Lumen {
    /// Which tile the pointer at `p` asks for, and where that tile is (the window's own area).
    pub fn snap_target(&self, window: &Window, p: Point<f64, Logical>) -> Option<(Snap, Rectangle<i32, Logical>)> {
        window.toplevel()?;
        let output = self.space.output_under(p).next()?.clone();
        let geo = self.space.output_geometry(&output)?;
        let area = self.usable_area(&output);
        let snap = if p.x <= geo.loc.x as f64 + EDGE {
            Snap::Left
        } else if p.x >= (geo.loc.x + geo.size.w) as f64 - EDGE {
            Snap::Right
        } else if p.y <= area.loc.y as f64 + EDGE {
            Snap::Max
        } else {
            return None;
        };
        let bar = if crate::titlebar::has_bar(window) { crate::titlebar::HEIGHT as i32 } else { 0 };
        let mut a = area;
        a.loc.y += bar;
        a.size.h -= bar;
        let rect = match snap {
            Snap::Max => a,
            Snap::Left | Snap::Right => {
                let w = (a.size.w - 3 * GAP) / 2;
                let x = if snap == Snap::Left { a.loc.x + GAP } else { a.loc.x + 2 * GAP + w };
                Rectangle::new((x, a.loc.y + GAP).into(), (w, a.size.h - 2 * GAP).into())
            }
        };
        Some((snap, rect))
    }

    /// Let go over an edge: tile the window.
    pub fn snap_window(&mut self, window: &Window, snap: Snap, rect: Rectangle<i32, Logical>, from: Rectangle<i32, Logical>) {
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        if snap == Snap::Max {
            win_state(window, |s| s.restore = Some(from));
            let s = toplevel.wl_surface().clone();
            self.set_maximized(&s, true);
            return;
        }
        win_state(window, |s| s.restore = Some(from));
        let (side, other) = if snap == Snap::Left { (XdgState::TiledLeft, XdgState::TiledRight) } else { (XdgState::TiledRight, XdgState::TiledLeft) };
        toplevel.with_pending_state(|s| {
            s.states.unset(XdgState::Maximized);
            s.states.unset(other);
            s.states.set(side);
            s.states.set(XdgState::TiledTop);
            s.states.set(XdgState::TiledBottom);
            s.size = Some(rect.size);
        });
        toplevel.send_pending_configure();
        self.space.map_element(window.clone(), rect.loc, true);
        self.queue_redraw();
    }

    /// A tiled or maximised window being dragged away: its old size back. Returns the new
    /// window location keeping the grabbed point under the pointer (same fraction across).
    pub fn unsnap_for_drag(&mut self, window: &Window, pointer: Point<f64, Logical>) -> Option<Point<i32, Logical>> {
        let toplevel = window.toplevel()?.clone();
        let tiled = toplevel.with_pending_state(|s| {
            [XdgState::Maximized, XdgState::TiledLeft, XdgState::TiledRight].iter().any(|t| s.states.contains(*t))
        });
        if !tiled {
            return None;
        }
        let loc = self.space.element_location(window)?;
        let size = window.geometry().size;
        let restore = win_state(window, |s| s.restore.take());
        let new_size = restore.map(|r| r.size).unwrap_or((size.w * 2 / 3, size.h * 2 / 3).into());
        let frac = ((pointer.x - loc.x as f64) / size.w.max(1) as f64).clamp(0.0, 1.0);
        toplevel.with_pending_state(|s| {
            for t in [XdgState::Maximized, XdgState::TiledLeft, XdgState::TiledRight, XdgState::TiledTop, XdgState::TiledBottom] {
                s.states.unset(t);
            }
            s.size = Some(new_size);
        });
        toplevel.send_pending_configure();
        let x = pointer.x - frac * new_size.w as f64;
        let new_loc = Point::<i32, Logical>::from((x.round() as i32, loc.y));
        self.space.map_element(window.clone(), new_loc, true);
        Some(new_loc)
    }
}
