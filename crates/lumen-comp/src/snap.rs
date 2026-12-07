//! Window tiling (macOS Sequoia). By dragging: the pointer at the left or right edge of the
//! screen fills that half, in a corner that quarter, at the menu bar the whole screen; a glass
//! preview shows where it will go before you let go. By keys: Super+Ctrl+arrows for halves,
//! Super+Ctrl+Return to fill, Super+Ctrl+C to centre, Super+Ctrl+R back to the old size.
//! Dragging a tiled window away gives it its old size back, under the pointer where you
//! grabbed it.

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
    Top,
    Bottom,
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    /// Fill (maximised).
    Max,
    /// Its own size, centred (not a tile: moving it keeps the size).
    Center,
}

/// How close to an edge the pointer must be.
const EDGE: f64 = 3.0;
/// How near a corner (along the edge) asks for a quarter.
const CORNER: f64 = 60.0;
/// The gap macOS leaves around tiled windows.
const GAP: i32 = 6;

const TILED: [XdgState; 5] = [XdgState::Maximized, XdgState::TiledLeft, XdgState::TiledRight, XdgState::TiledTop, XdgState::TiledBottom];

impl Lumen {
    /// Which tile the pointer at `p` asks for, and where that tile is (the window's own area).
    pub fn snap_target(&self, window: &Window, p: Point<f64, Logical>) -> Option<(Snap, Rectangle<i32, Logical>)> {
        window.toplevel()?;
        let output = self.space.output_under(p).next()?.clone();
        let geo = self.space.output_geometry(&output)?;
        let area = self.usable_area(&output);
        let (left, right) = (p.x <= geo.loc.x as f64 + EDGE, p.x >= (geo.loc.x + geo.size.w) as f64 - EDGE);
        let top = p.y <= area.loc.y as f64 + EDGE;
        let near_top = p.y <= area.loc.y as f64 + CORNER;
        let near_bottom = p.y >= (area.loc.y + area.size.h) as f64 - CORNER;
        let near_left = p.x <= geo.loc.x as f64 + CORNER;
        let near_right = p.x >= (geo.loc.x + geo.size.w) as f64 - CORNER;
        let snap = match () {
            _ if (left && near_top) || (top && near_left) => Snap::TopLeft,
            _ if (right && near_top) || (top && near_right) => Snap::TopRight,
            _ if left && near_bottom => Snap::BottomLeft,
            _ if right && near_bottom => Snap::BottomRight,
            _ if left => Snap::Left,
            _ if right => Snap::Right,
            _ if top => Snap::Max,
            _ => return None,
        };
        Some((snap, self.tile_rect(window, &output, snap)?))
    }

    /// Where `snap` puts `window` on `output` (the window's own area, below its title bar).
    pub fn tile_rect(&self, window: &Window, output: &smithay::output::Output, snap: Snap) -> Option<Rectangle<i32, Logical>> {
        let area = self.usable_area(output);
        let bar = if crate::titlebar::has_bar(window) { crate::titlebar::HEIGHT as i32 } else { 0 };
        let a = area;
        let (hw, hh) = ((a.size.w - 3 * GAP) / 2, (a.size.h - 3 * GAP) / 2);
        let (x0, x1) = (a.loc.x + GAP, a.loc.x + 2 * GAP + hw);
        let (y0, y1) = (a.loc.y + GAP, a.loc.y + 2 * GAP + hh);
        let full_w = a.size.w - 2 * GAP;
        let full_h = a.size.h - 2 * GAP;
        // (x, y, w, h) of the whole frame, title bar included.
        let (x, y, w, h) = match snap {
            Snap::Max => (a.loc.x, a.loc.y, a.size.w, a.size.h),
            Snap::Left => (x0, y0, hw, full_h),
            Snap::Right => (x1, y0, hw, full_h),
            Snap::Top => (x0, y0, full_w, hh),
            Snap::Bottom => (x0, y1, full_w, hh),
            Snap::TopLeft => (x0, y0, hw, hh),
            Snap::TopRight => (x1, y0, hw, hh),
            Snap::BottomLeft => (x0, y1, hw, hh),
            Snap::BottomRight => (x1, y1, hw, hh),
            Snap::Center => {
                let size = win_state(window, |s| s.restore.map(|r| r.size)).unwrap_or(window.geometry().size);
                let (w, h) = (size.w.min(full_w), (size.h + bar).min(full_h));
                (a.loc.x + (a.size.w - w) / 2, a.loc.y + ((a.size.h - h) as f64 * 0.4) as i32, w, h)
            }
        };
        Some(Rectangle::new((x, y + bar).into(), (w, (h - bar).max(1)).into()))
    }

    /// Let go over an edge (or a tiling key): tile the window. `from` is its rect before.
    pub fn snap_window(&mut self, window: &Window, snap: Snap, rect: Rectangle<i32, Logical>, from: Rectangle<i32, Logical>) {
        let Some(toplevel) = window.toplevel().cloned() else {
            return;
        };
        // Tiling a tiled window keeps the size it had before the first tile.
        win_state(window, |s| {
            if s.tile.is_none() || s.restore.is_none() {
                s.restore = Some(from);
            }
            s.tile = (snap != Snap::Center).then_some(snap);
        });
        if snap == Snap::Max {
            let s = toplevel.wl_surface().clone();
            self.set_maximized(&s, true);
            win_state(window, |s| s.tile = Some(Snap::Max));
            return;
        }
        let (l, r, t, b) = match snap {
            Snap::Left => (true, false, true, true),
            Snap::Right => (false, true, true, true),
            Snap::Top => (true, true, true, false),
            Snap::Bottom => (true, true, false, true),
            Snap::TopLeft => (true, false, true, false),
            Snap::TopRight => (false, true, true, false),
            Snap::BottomLeft => (true, false, false, true),
            Snap::BottomRight => (false, true, false, true),
            Snap::Max | Snap::Center => (false, false, false, false),
        };
        toplevel.with_pending_state(|s| {
            for st in TILED {
                s.states.unset(st);
            }
            for (on, st) in [(l, XdgState::TiledLeft), (r, XdgState::TiledRight), (t, XdgState::TiledTop), (b, XdgState::TiledBottom)] {
                if on {
                    s.states.set(st);
                }
            }
            s.size = Some(rect.size);
        });
        if snap == Snap::Center {
            win_state(window, |s| s.restore = None);
        }
        toplevel.send_pending_configure();
        self.space.map_element(window.clone(), rect.loc, true);
        self.queue_redraw();
    }

    /// Whether the window is tiled or maximised by us.
    pub fn is_tiled(window: &Window) -> bool {
        win_state(window, |s| s.tile.is_some()) || window.toplevel().is_some_and(|t| t.with_pending_state(|s| TILED.iter().any(|x| s.states.contains(*x))))
    }

    /// A tiled or maximised window being dragged away: its old size back. Returns the new
    /// window location keeping the grabbed point under the pointer (same fraction across).
    pub fn unsnap_for_drag(&mut self, window: &Window, pointer: Point<f64, Logical>) -> Option<Point<i32, Logical>> {
        let toplevel = window.toplevel()?.clone();
        if !Self::is_tiled(window) {
            return None;
        }
        let loc = self.space.element_location(window)?;
        let size = window.geometry().size;
        let restore = win_state(window, |s| {
            s.tile = None;
            s.restore.take()
        });
        let new_size = restore.map(|r| r.size).unwrap_or((size.w * 2 / 3, size.h * 2 / 3).into());
        let frac = ((pointer.x - loc.x as f64) / size.w.max(1) as f64).clamp(0.0, 1.0);
        toplevel.with_pending_state(|s| {
            for t in TILED {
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

    /// Back to the size and place it had before tiling. Returns whether it was tiled.
    pub fn untile(&mut self, window: &Window) -> bool {
        let Some(toplevel) = window.toplevel().cloned() else {
            return false;
        };
        if !Self::is_tiled(window) {
            return false;
        }
        let restore = win_state(window, |s| {
            s.tile = None;
            s.restore.take()
        });
        toplevel.with_pending_state(|s| {
            for t in TILED {
                s.states.unset(t);
            }
            s.size = restore.map(|r| r.size);
        });
        toplevel.send_pending_configure();
        if let Some(r) = restore {
            self.space.map_element(window.clone(), r.loc, true);
        }
        self.queue_redraw();
        true
    }

    /// The tiling keys on the focused window. Asking for the tile it is already in (or Max on a
    /// maximised one) puts it back.
    pub fn tile_focused(&mut self, snap: Option<Snap>) {
        let Some(window) = self.focused_window() else {
            return;
        };
        if window.toplevel().is_none() {
            // X11: only fill/unfill.
            if let Some(x) = window.x11_surface().cloned() {
                if matches!(snap, Some(Snap::Max) | None) {
                    let on = snap.is_some() && !x.is_maximized();
                    self.x11_set_tiled(&x, crate::xwayland::Tile::Maximized, on);
                }
            }
            return;
        }
        let current = win_state(&window, |s| s.tile);
        let Some(snap) = snap.filter(|s| current != Some(*s)) else {
            self.untile(&window);
            return;
        };
        let Some(output) = self.space.outputs_for_element(&window).into_iter().next().or_else(|| self.space.outputs().next().cloned()) else {
            return;
        };
        let loc = self.space.element_location(&window).unwrap_or_default();
        let from = Rectangle::new(loc, window.geometry().size);
        let Some(rect) = self.tile_rect(&window, &output, snap) else {
            return;
        };
        if current == Some(Snap::Max) && snap != Snap::Max {
            // Leave maximised first (keeps the restore rect).
            let r = win_state(&window, |s| s.restore);
            if let Some(t) = window.toplevel() {
                t.with_pending_state(|s| s.states.unset(XdgState::Maximized));
            }
            win_state(&window, |s| s.restore = r);
        }
        self.snap_window(&window, snap, rect, from);
    }
}
