use smithay::{
    backend::input::{
        AbsolutePositionEvent, Axis, KeyState, PointerMotionEvent, AxisSource, ButtonState, Event, InputBackend, InputEvent,
        KeyboardKeyEvent, PointerAxisEvent, PointerButtonEvent,
    },
    input::{
        keyboard::FilterResult,
        pointer::{AxisFrame, ButtonEvent, MotionEvent},
    },

    utils::SERIAL_COUNTER,
};

use smithay::utils::Rectangle;
use crate::state::Lumen;

enum Action {
    Quit,
    SwitchVt(i32),
    Close,
    Minimize,
    Hide,
    Osd(crate::osd::Job),
    Edit(lumen_protocols::server::lumen_shell_v1::Action),
    SwitchNext,
    SwitchPrev,
    SwitchCancel,
    SwitchQuit,
    SwitchPick,
    NextLayout,
    Launcher,
    Lock,
    /// Swallow the key.
    Swallow,
    Screenshot,
    ScreenshotRegion,
    Record,
    Overview,
    CancelRegion,
    Tile(Option<crate::snap::Snap>),
    Fullscreen,
    CycleApp(i32),
    HideOthers,
    QuitApp,
    ShowDesktop,
    ToggleMaximize,
}

impl Lumen {
    /// Starts recording the output under the pointer, or stops the running recording.
    /// Acts on a word a shell client left in the request file (see record::request_file).
    pub fn take_request(&mut self) {
        let p = crate::record::request_file();
        let Ok(word) = std::fs::read_to_string(&p) else { return };
        let _ = std::fs::remove_file(&p);
        tracing::info!("request: {}", word.trim());
        match word.trim() {
            "record" => self.toggle_recording(),
            "activities" => self.toggle_activities(),
            "screenshot" => self.capture_pending = true,
            "screenshot-region" => {
                self.region = Some(None);
                let pointer = self.seat.get_pointer().unwrap();
                let loc = pointer.current_location();
                let serial = smithay::utils::SERIAL_COUNTER.next_serial();
                pointer.motion(self, None, &MotionEvent { location: loc, serial, time: self.start_time.elapsed().as_millis() as u32 });
                pointer.frame(self);
            }
            "lock" => {
                if self.lock_spawned.is_none_or(|t| t.elapsed().as_secs() > 2) {
                    self.lock_spawned = Some(std::time::Instant::now());
                    self.spawn_client("lumen-lock");
                }
            }
            "logout" => self.loop_signal.stop(),
            "next-layout" => self.next_layout(),
            other => tracing::warn!("unknown request {other:?}"),
        }
        self.queue_redraw();
    }

    pub fn toggle_recording(&mut self) {
        if let Some(r) = self.recorder.take() {
            r.stop();
            let _ = std::fs::remove_file(crate::record::flag());
            self.queue_redraw();
            return;
        }
        let pos = self.seat.get_pointer().unwrap().current_location();
        let output = self
            .space
            .outputs()
            .find(|o| self.space.output_geometry(o).is_some_and(|g| g.to_f64().contains(pos)))
            .or_else(|| self.space.outputs().next())
            .cloned();
        if let Some(o) = output {
            let size = o.current_mode().map(|m| m.size).unwrap_or_default();
            self.recorder = crate::record::Recorder::start(o.name(), size.w as u32, size.h as u32);
            self.queue_redraw();
        }
    }

    /// The region drag from `a` ended at `b`: capture that part of the screen.
    pub fn finish_region(&mut self, a: smithay::utils::Point<f64, smithay::utils::Logical>, b: smithay::utils::Point<f64, smithay::utils::Logical>) {
        self.region = None;
        let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
        let (w, h) = ((a.x - b.x).abs(), (a.y - b.y).abs());
        if w < 4.0 || h < 4.0 {
            return;
        }
        let origin = self
            .space
            .outputs()
            .find_map(|o| self.space.output_geometry(o).filter(|g| g.to_f64().contains(a)))
            .map(|g| g.loc.to_f64())
            .unwrap_or_default();
        self.capture_crop = Some(Rectangle::new((x0 - origin.x, y0 - origin.y).into(), (w, h).into()));
        self.capture_pending = true;
    }

    pub fn process_input_event<I: InputBackend>(&mut self, event: InputEvent<I>) {
        // Pointer motion alone only moves the pointer: a cheap frame, unless the motion drags
        // something or drives a compositor screen (overview, region, switcher, tiling preview).
        let motion = matches!(event, InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. });
        if motion {
            self.cursor_moved = true;
            if let Some(p) = &self.redraw_ping {
                p.ping();
            }
        } else {
            self.queue_redraw();
        }
        let before = (self.overview.is_some(), self.region.is_some(), self.switcher.is_some(), self.snap_preview.is_some());
        self.process_input_event_inner(event);
        if motion {
            let pointer = self.seat.get_pointer().unwrap();
            let after = (self.overview.is_some(), self.region.is_some(), self.switcher.is_some(), self.snap_preview.is_some());
            if pointer.is_grabbed() || before != after || after.0 || after.1 || after.3 {
                self.queue_redraw();
            }
        }
    }

    fn process_input_event_inner<I: InputBackend>(&mut self, event: InputEvent<I>) {
        self.last_activity = std::time::Instant::now();
        self.screen_off = false;
        match event {
            InputEvent::Keyboard { event, .. } => {
                let serial = SERIAL_COUNTER.next_serial();
                let time = Event::time_msec(&event);

                let pressed = event.state() == KeyState::Pressed;
                let locked = self.lock.is_locked();
                let region = self.region.is_some();
                let overview = self.overview.as_ref().is_some_and(|o| !o.closing);
                let search = overview && self.search_layer_open();
                if locked && pressed {
                    self.lock_respawn();
                }
                let action = self.seat.get_keyboard().unwrap().input::<Action, _>(
                    self,
                    event.key_code(),
                    event.state(),
                    serial,
                    time,
                    |state, mods, handle| {
                        let sym = handle.modified_sym().raw();
                        // Super alone (pressed and released with nothing in between) opens
                        // Activities; both key events still reach the client.
                        let is_super = sym == 0xffeb || sym == 0xffec;
                        if pressed {
                            state.super_alone = is_super && !locked;
                        } else if is_super && std::mem::take(&mut state.super_alone) {
                            state.activities_pending = true;
                        }
                        // The app switcher: letting go of Super picks (the release still
                        // reaches the client, which saw the press).
                        if state.switcher.is_some() {
                            if !pressed {
                                return FilterResult::Forward;
                            }
                            return FilterResult::Intercept(match sym {
                                0xff09 if mods.shift => Action::SwitchPrev,
                                0xff09 | 0xff53 | 0xff54 => Action::SwitchNext, // Tab, Right, Down
                                0xfe20 | 0xff51 | 0xff52 => Action::SwitchPrev, // Shift+Tab, Left, Up
                                0xff1b => Action::SwitchCancel,
                                0x71 | 0x51 => Action::SwitchQuit,               // q
                                0xff0d => Action::SwitchPick,                    // Return
                                _ => Action::Swallow,
                            });
                        }
                        if !pressed {
                            return FilterResult::Forward;
                        }
                        // Ctrl+Alt+F1..F12 arrive as XF86Switch_VT_1..12.
                        if (0x1008FE01..=0x1008FE0C).contains(&sym) {
                            return FilterResult::Intercept(Action::SwitchVt((sym - 0x1008FE00) as i32));
                        }
                        // Volume, screen and keyboard light keys (also on the lock screen).
                        let osd = match sym {
                            0x1008ff13 => Some(crate::osd::Job::Volume(1)),
                            0x1008ff11 => Some(crate::osd::Job::Volume(-1)),
                            0x1008ff12 => Some(crate::osd::Job::Mute),
                            0x1008ff02 => Some(crate::osd::Job::Brightness(1)),
                            0x1008ff03 => Some(crate::osd::Job::Brightness(-1)),
                            0x1008ff05 => Some(crate::osd::Job::Keyboard(1)),
                            0x1008ff06 => Some(crate::osd::Job::Keyboard(-1)),
                            0x1008ff14 | 0x1008ff31 => Some(crate::osd::Job::Media("PlayPause")), // Play, Pause
                            0x1008ff17 => Some(crate::osd::Job::Media("Next")),
                            0x1008ff16 => Some(crate::osd::Job::Media("Previous")),
                            0x1008ff15 => Some(crate::osd::Job::Media("Stop")),
                            _ => None,
                        };
                        if let Some(job) = osd {
                            return FilterResult::Intercept(Action::Osd(job));
                        }
                        if mods.ctrl && mods.alt && sym == 0xff08 {
                            return FilterResult::Intercept(Action::Quit);
                        }
                        if locked {
                            return FilterResult::Forward;
                        }
                        // Super+Shift+3, as Cmd+Shift+3 on macOS; by key position, so any layout.
                        if region {
                            // Choosing a screenshot region: keys go nowhere, Escape cancels.
                            return FilterResult::Intercept(if sym == 0xff1b { Action::CancelRegion } else { Action::Swallow });
                        }
                        let latin = handle.raw_latin_sym_or_raw_current_sym().map(|s| s.raw());
                        // Window tiling: Super+Ctrl+arrows halves, Return fills, C centres, R
                        // gives the old size back, F full screen (macOS: Fn+Ctrl / Cmd+Ctrl+F).
                        if mods.logo && mods.ctrl && !overview {
                            use crate::snap::Snap;
                            let a = match (sym, latin) {
                                (0xff51, _) => Some(Action::Tile(Some(if mods.shift { Snap::TopLeft } else { Snap::Left }))),
                                (0xff53, _) => Some(Action::Tile(Some(if mods.shift { Snap::BottomRight } else { Snap::Right }))),
                                (0xff52, _) => Some(Action::Tile(Some(if mods.shift { Snap::TopRight } else { Snap::Top }))),
                                (0xff54, _) => Some(Action::Tile(Some(if mods.shift { Snap::BottomLeft } else { Snap::Bottom }))),
                                (0xff0d, _) => Some(Action::Tile(Some(Snap::Max))),
                                (_, Some(0x63)) => Some(Action::Tile(Some(Snap::Center))),
                                (_, Some(0x72)) => Some(Action::Tile(None)),
                                (_, Some(0x66)) => Some(Action::Fullscreen),
                                _ => None,
                            };
                            if let Some(a) = a {
                                return FilterResult::Intercept(a);
                            }
                        }
                        // Mission Control: Super+Up, F3 / the Mission Control key; Escape leaves.
                        if (mods.logo && sym == 0xff52) || (!mods.ctrl && !mods.alt && (sym == 0xffc0 || sym == 0x1008ff4a)) || (overview && !search && sym == 0xff1b) {
                            return FilterResult::Intercept(Action::Overview);
                        }
                        if overview {
                            // Typing goes to the search field.
                            return if search { FilterResult::Forward } else { FilterResult::Intercept(Action::Swallow) };
                        }
                        if mods.logo && mods.shift && latin == Some(0x33) {
                            return FilterResult::Intercept(Action::Screenshot);
                        }
                        if mods.logo && mods.shift && latin == Some(0x34) {
                            return FilterResult::Intercept(Action::ScreenshotRegion);
                        }
                        if mods.logo && mods.shift && latin == Some(0x35) {
                            return FilterResult::Intercept(Action::Record);
                        }
                        // Super as Cmd for the Edit shortcuts: sent to the app as Ctrl (+Shift in
                        // terminals) through the same path as the menu bar's Edit menu.
                        if mods.logo && !mods.ctrl && !mods.alt {
                            use lumen_protocols::server::lumen_shell_v1::Action as A;
                            let edit = match latin {
                                Some(0x63) => Some(A::Copy),
                                Some(0x76) => Some(A::Paste),
                                Some(0x78) => Some(A::Cut),
                                Some(0x61) => Some(A::SelectAll),
                                Some(0x66) => Some(A::Find),
                                Some(0x74) => Some(A::NewTab),
                                Some(0x7a) if mods.shift => Some(A::Redo),
                                Some(0x7a) => Some(A::Undo),
                                _ => None,
                            };
                            if let Some(a) = edit {
                                return FilterResult::Intercept(Action::Edit(a));
                            }
                        }
                        // GNOME's own shortcuts.
                        {
                            use crate::snap::Snap;
                            let gnome = match (sym, latin) {
                                (_, Some(0x64)) if mods.logo && !mods.ctrl && !mods.alt && !mods.shift => Some(Action::ShowDesktop), // Super+D
                                (0xffc1, _) if mods.alt && !mods.logo && !mods.ctrl => Some(Action::Close),                          // Alt+F4
                                (0xffc7, _) if mods.alt && !mods.logo && !mods.ctrl => Some(Action::ToggleMaximize),                 // Alt+F10
                                (0xffbf, _) if mods.alt && !mods.logo && !mods.ctrl => Some(Action::Launcher),                       // Alt+F2
                                (0xff51, _) if mods.logo && !mods.ctrl && !mods.alt && !mods.shift => Some(Action::Tile(Some(Snap::Left))),
                                (0xff53, _) if mods.logo && !mods.ctrl && !mods.alt && !mods.shift => Some(Action::Tile(Some(Snap::Right))),
                                (0xff54, _) if mods.logo && !mods.ctrl && !mods.alt && !mods.shift => Some(Action::Tile(None)),     // Super+Down: restore
                                (0xff61, _) if mods.shift && !mods.alt => Some(Action::Screenshot),                                  // Shift+Print
                                (0xff61, _) if mods.alt => Some(Action::Screenshot),                                                 // Alt+Print
                                (0xff61, _) => Some(Action::ScreenshotRegion),                                                       // Print
                                (_, Some(0x60)) if mods.alt && !mods.logo && !mods.ctrl => Some(Action::CycleApp(if mods.shift { -1 } else { 1 })), // Alt+`
                                _ => None,
                            };
                            if let Some(a) = gnome {
                                return FilterResult::Intercept(a);
                            }
                        }
                        // Alt+Tab: the same app switcher as Super+Tab (letting go of Alt picks).
                        if mods.alt && !mods.logo && !mods.ctrl && (sym == 0xff09 || sym == 0xfe20) {
                            return FilterResult::Intercept(if mods.shift || sym == 0xfe20 { Action::SwitchPrev } else { Action::SwitchNext });
                        }
                        if mods.logo && !mods.ctrl && latin == Some(0x60) {
                            return FilterResult::Intercept(Action::CycleApp(if mods.shift { -1 } else { 1 }));
                        }
                        if mods.logo && mods.alt && latin == Some(0x68) {
                            return FilterResult::Intercept(Action::HideOthers);
                        }
                        if mods.logo && !mods.ctrl && latin == Some(0x71) {
                            return FilterResult::Intercept(Action::QuitApp);
                        }
                        if mods.logo {
                            let action = match sym {
                                0x77 => Some(Action::Close), // w
                                0x6d => Some(Action::Minimize),     // m
                                0x68 => Some(Action::Hide),         // h
                                0xff09 if mods.shift => Some(Action::SwitchPrev),
                                0xfe20 => Some(Action::SwitchPrev),   // ISO_Left_Tab
                                0xff09 => Some(Action::SwitchNext),   // Tab
                                0x20 => Some(Action::Launcher),         // space
                                0x6c => Some(Action::Lock),             // l
                                _ => None,
                            };
                            if let Some(a) = action {
                                return FilterResult::Intercept(a);
                            }
                        }
                        if mods.ctrl && !mods.alt && !mods.logo && sym == 0x20 {
                            return FilterResult::Intercept(Action::NextLayout);
                        }
                        FilterResult::Forward
                    },
                );
                match action {
                    Some(Action::Quit) => {
                        tracing::info!("Ctrl+Alt+Backspace: quitting");
                        self.loop_signal.stop();
                    }
                    Some(Action::SwitchVt(vt)) => {
                        self.vt_request = Some(vt);
                    }
                    Some(Action::Close) => self.close_focused(),
                    Some(Action::Tile(snap)) => self.tile_focused(snap),
                    Some(Action::Fullscreen) => {
                        if let Some(t) = self.focused_window().and_then(|w| w.toplevel().cloned()) {
                            let on = !t.current_state().states.contains(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Fullscreen);
                            let s = t.wl_surface().clone();
                            self.set_fullscreen(&s, on);
                        }
                    }
                    Some(Action::CycleApp(d)) => self.cycle_app_windows(d),
                    Some(Action::HideOthers) => self.hide_others(),
                    Some(Action::QuitApp) => self.quit_focused_app(),
                    Some(Action::ShowDesktop) => self.toggle_desktop(),
                    Some(Action::ToggleMaximize) => {
                        if let Some(t) = self.focused_window().and_then(|w| w.toplevel().cloned()) {
                            let on = !t.current_state().states.contains(smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::State::Maximized);
                            let s = t.wl_surface().clone();
                            self.set_maximized(&s, on);
                        }
                    }
                    Some(Action::Minimize) => self.minimize_focused(),
                    Some(Action::Hide) => self.hide_focused_app(),
                    Some(Action::Osd(job)) => self.osd_key(job),
                    Some(Action::Edit(a)) => {
                        let id = self.shell.active;
                        self.window_action(id, a);
                    }
                    Some(Action::SwitchNext) => self.switcher_step(1),
                    Some(Action::SwitchPrev) => self.switcher_step(-1),
                    Some(Action::SwitchCancel) => self.switcher_cancel(),
                    Some(Action::SwitchQuit) => self.switcher_quit(),
                    Some(Action::SwitchPick) => self.switcher_commit(),
                    Some(Action::NextLayout) => self.next_layout(),
                    Some(Action::Launcher) => self.toggle_activities(),
                    Some(Action::Screenshot) => {
                        self.capture_pending = true;
                    }
                    Some(Action::Record) => self.toggle_recording(),
                    Some(Action::ScreenshotRegion) => {
                        self.region = Some(None);
                        // Clients lose the pointer while choosing.
                        let pointer = self.seat.get_pointer().unwrap();
                        let loc = pointer.current_location();
                        pointer.motion(self, None, &MotionEvent { location: loc, serial, time });
                        pointer.frame(self);
                    }
                    Some(Action::CancelRegion) => self.region = None,
                    Some(Action::Overview) => {
                        self.toggle_activities();
                        if self.overview.as_ref().is_some_and(|o| !o.closing) {
                            let pointer = self.seat.get_pointer().unwrap();
                            let loc = pointer.current_location();
                            pointer.motion(self, None, &MotionEvent { location: loc, serial, time });
                            pointer.frame(self);
                        }
                    }
                    Some(Action::Swallow) => {}
                    Some(Action::Lock) => {
                        self.lock_spawned = Some(std::time::Instant::now());
                        self.spawn_client("lumen-lock");
                    }
                    None => {}
                }
                // Super (or Alt) let go while switching: pick.
                let m = self.seat.get_keyboard().unwrap().modifier_state();
                if self.switcher.is_some() && !m.logo && !m.alt {
                    self.switcher_commit();
                }
                if std::mem::take(&mut self.activities_pending) {
                    self.toggle_activities();
                }
            }
            InputEvent::PointerMotion { event, .. } => {
                let pointer = self.seat.get_pointer().unwrap();
                let here = pointer.current_location();
                let focus = self.surface_under(here);
                pointer.relative_motion(
                    self,
                    focus.clone(),
                    &smithay::input::pointer::RelativeMotionEvent {
                        delta: event.delta(),
                        delta_unaccel: event.delta_unaccel(),
                        utime: event.time(),
                    },
                );
                // A locked pointer (games, 3D views) stays where it is.
                if let Some((surface, _)) = &focus {
                    let locked = smithay::wayland::pointer_constraints::with_pointer_constraint(surface, &pointer, |c| {
                        c.is_some_and(|c| c.is_active() && matches!(&*c, smithay::wayland::pointer_constraints::PointerConstraint::Locked(_)))
                    });
                    if locked {
                        pointer.frame(self);
                        return;
                    }
                }
                let mut pos = here + event.delta();
                // Keep the pointer on the outputs.
                let bounds = self
                    .space
                    .outputs()
                    .filter_map(|o| self.space.output_geometry(o))
                    .reduce(|a, b| a.merge(b));
                if let Some(b) = bounds {
                    pos.x = pos.x.clamp(b.loc.x as f64, (b.loc.x + b.size.w) as f64 - 1.0);
                    pos.y = pos.y.clamp(b.loc.y as f64, (b.loc.y + b.size.h) as f64 - 1.0);
                }
                let serial = SERIAL_COUNTER.next_serial();
                self.hot_corner(pos);
                if !self.seat.get_pointer().unwrap().is_grabbed() {
                    self.update_edge_cursor(pos);
                }
                self.update_fs_reveal(pos);
                let under = if self.region.is_some() { None } else if self.overview.is_some() { self.search_under(pos) } else { self.surface_under(pos) };
                pointer.motion(self, under, &MotionEvent { location: pos, serial, time: event.time_msec() });
                pointer.frame(self);
            }
            InputEvent::PointerMotionAbsolute { event, .. } => {
                let output = self.space.outputs().next().unwrap();

                let output_geo = self.space.output_geometry(output).unwrap();

                let pos = event.position_transformed(output_geo.size) + output_geo.loc.to_f64();

                let serial = SERIAL_COUNTER.next_serial();

                let pointer = self.seat.get_pointer().unwrap();

                self.hot_corner(pos);
                if !self.seat.get_pointer().unwrap().is_grabbed() {
                    self.update_edge_cursor(pos);
                }
                self.update_fs_reveal(pos);
                let under = if self.region.is_some() { None } else if self.overview.is_some() { self.search_under(pos) } else { self.surface_under(pos) };

                pointer.motion(
                    self,
                    under,
                    &MotionEvent {
                        location: pos,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::PointerButton { event, .. } => {
                {
                    use smithay::backend::input::Device;
                    tracing::info!(
                        "button {:#x} {:?} from {} at {} ms",
                        event.button_code(),
                        event.state(),
                        event.device().name(),
                        event.time_msec()
                    );
                }
                let pointer = self.seat.get_pointer().unwrap();
                self.super_alone = false;
                let on_search = self.overview.is_some() && self.search_under(pointer.current_location()).is_some();
                if self.overview.is_some() && !on_search {
                    // Mission Control: a click picks a window (or just leaves).
                    if event.state() == ButtonState::Pressed && self.overview.as_ref().is_some_and(|o| !o.closing) {
                        if let Some(w) = self.overview_hit(pointer.current_location()) {
                            if let Some(s) = smithay::wayland::seat::WaylandFocus::wl_surface(&w) {
                                // From its tile straight back, without the dock animation.
                                if self.unminimize(&s) {
                                    crate::wm::win_state(&w, |st| st.genie = None);
                                }
                            }
                            self.focus_window(&w);
                        }
                        self.toggle_activities();
                    }
                    return;
                }
                if event.state() == ButtonState::Pressed && self.close_menus_outside(pointer.current_location()) {
                    return;
                }
                if let Some(start) = self.region {
                    // Choosing a screenshot region: left drag picks it, any other button cancels.
                    let loc = pointer.current_location();
                    match (event.button_code(), event.state(), start) {
                        (0x110, ButtonState::Pressed, _) => self.region = Some(Some(loc)),
                        (0x110, ButtonState::Released, Some(a)) => self.finish_region(a, loc),
                        (0x110, _, _) => {}
                        _ => self.region = None,
                    }
                    return;
                }
                let keyboard = self.seat.get_keyboard().unwrap();

                let serial = SERIAL_COUNTER.next_serial();

                let button = event.button_code();

                let button_state = event.state();

                let super_held = keyboard.modifier_state().logo && !self.lock.is_locked();
                if ButtonState::Pressed == button_state && super_held && !pointer.is_grabbed() && button == 0x110 {
                    let loc = pointer.current_location();
                    if self.start_super_move(button, loc) {
                        return;
                    }
                }
                // Super+right-drag: resize from the nearest corner.
                if ButtonState::Pressed == button_state && super_held && !pointer.is_grabbed() && button == 0x111 {
                    let loc = pointer.current_location();
                    if self.start_super_resize(button, loc) {
                        return;
                    }
                }
                // The edges of windows with our title bar.
                if ButtonState::Pressed == button_state && !pointer.is_grabbed() && button == 0x110 && !self.layer_under(pointer.current_location()) {
                    let at = pointer.current_location();
                    if let Some((window, edges)) = self.resize_edge_under(at) {
                        if self.start_resize(window, edges, button, at) {
                            return;
                        }
                    }
                }
                if ButtonState::Pressed == button_state && !pointer.is_grabbed() && !self.lock.is_locked() && !self.layer_under(pointer.current_location()) {
                    let at = pointer.current_location();
                    if let Some((window, part)) = self.titlebar_under(at) {
                        self.titlebar_press(window, part, button, at);
                        return;
                    }
                    if let Some((window, _loc)) = self
                        .space
                        .element_under(pointer.current_location())
                        .map(|(w, l)| (w.clone(), l))
                    {
                        // Override-redirect X11 windows (menus, tooltips) never take focus.
                        if !window.x11_surface().is_some_and(|x| x.is_override_redirect()) {
                            self.focus_window(&window);
                        }
                    } else {
                        self.space.elements().for_each(|window| {
                            window.set_activated(false);
                            if let Some(t) = window.toplevel() {
                                t.send_pending_configure();
                            }
                        });
                        keyboard.set_focus(self, Option::<crate::focus::KbFocus>::None, serial);
                    }
                };

                pointer.button(
                    self,
                    &ButtonEvent {
                        button,
                        state: button_state,
                        serial,
                        time: event.time_msec(),
                    },
                );
                pointer.frame(self);
            }
            InputEvent::GestureSwipeBegin { event, .. } => {
                use smithay::backend::input::GestureBeginEvent;
                if event.fingers() == 3 {
                    // Three fingers up: Mission Control; down: back (macOS default).
                    self.swipe3 = Some(0.0);
                    return;
                }
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_swipe_begin(self, &smithay::input::pointer::GestureSwipeBeginEvent { serial, time: event.time_msec(), fingers: event.fingers() });
                pointer.frame(self);
            }
            InputEvent::GestureSwipeUpdate { event, .. } => {
                use smithay::backend::input::GestureSwipeUpdateEvent;
                if let Some(dy) = self.swipe3.as_mut() {
                    *dy += event.delta_y();
                    return;
                }
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_swipe_update(self, &smithay::input::pointer::GestureSwipeUpdateEvent { time: event.time_msec(), delta: event.delta() });
                pointer.frame(self);
            }
            InputEvent::GestureSwipeEnd { event, .. } => {
                use smithay::backend::input::GestureEndEvent;
                if let Some(dy) = self.swipe3.take() {
                    let open = self.overview.as_ref().is_some_and(|o| !o.closing);
                    if !event.cancelled() && ((dy < -60.0 && !open) || (dy > 60.0 && open)) {
                        self.toggle_activities();
                    }
                    return;
                }
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_swipe_end(self, &smithay::input::pointer::GestureSwipeEndEvent { serial, time: event.time_msec(), cancelled: event.cancelled() });
                pointer.frame(self);
            }
            InputEvent::GesturePinchBegin { event, .. } => {
                use smithay::backend::input::GestureBeginEvent;
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_pinch_begin(self, &smithay::input::pointer::GesturePinchBeginEvent { serial, time: event.time_msec(), fingers: event.fingers() });
                pointer.frame(self);
            }
            InputEvent::GesturePinchUpdate { event, .. } => {
                use smithay::backend::input::GesturePinchUpdateEvent;
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_pinch_update(
                    self,
                    &smithay::input::pointer::GesturePinchUpdateEvent { time: event.time_msec(), delta: event.delta(), scale: event.scale(), rotation: event.rotation() },
                );
                pointer.frame(self);
            }
            InputEvent::GesturePinchEnd { event, .. } => {
                use smithay::backend::input::GestureEndEvent;
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_pinch_end(self, &smithay::input::pointer::GesturePinchEndEvent { serial, time: event.time_msec(), cancelled: event.cancelled() });
                pointer.frame(self);
            }
            InputEvent::GestureHoldBegin { event, .. } => {
                use smithay::backend::input::GestureBeginEvent;
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_hold_begin(self, &smithay::input::pointer::GestureHoldBeginEvent { serial, time: event.time_msec(), fingers: event.fingers() });
                pointer.frame(self);
            }
            InputEvent::GestureHoldEnd { event, .. } => {
                use smithay::backend::input::GestureEndEvent;
                let serial = SERIAL_COUNTER.next_serial();
                let pointer = self.seat.get_pointer().unwrap();
                pointer.gesture_hold_end(self, &smithay::input::pointer::GestureHoldEndEvent { serial, time: event.time_msec(), cancelled: event.cancelled() });
                pointer.frame(self);
            }
            InputEvent::PointerAxis { event, .. } => {
                let source = event.source();

                let horizontal_amount = event
                    .amount(Axis::Horizontal)
                    .unwrap_or_else(|| event.amount_v120(Axis::Horizontal).unwrap_or(0.0) * 15.0 / 120.);
                let vertical_amount = event
                    .amount(Axis::Vertical)
                    .unwrap_or_else(|| event.amount_v120(Axis::Vertical).unwrap_or(0.0) * 15.0 / 120.);
                let horizontal_amount_discrete = event.amount_v120(Axis::Horizontal);
                let vertical_amount_discrete = event.amount_v120(Axis::Vertical);

                let mut frame = AxisFrame::new(event.time_msec()).source(source);
                if horizontal_amount != 0.0 {
                    frame = frame.value(Axis::Horizontal, horizontal_amount);
                    if let Some(discrete) = horizontal_amount_discrete {
                        frame = frame.v120(Axis::Horizontal, discrete as i32);
                    }
                }
                if vertical_amount != 0.0 {
                    frame = frame.value(Axis::Vertical, vertical_amount);
                    if let Some(discrete) = vertical_amount_discrete {
                        frame = frame.v120(Axis::Vertical, discrete as i32);
                    }
                }

                if source == AxisSource::Finger {
                    if event.amount(Axis::Horizontal) == Some(0.0) {
                        frame = frame.stop(Axis::Horizontal);
                    }
                    if event.amount(Axis::Vertical) == Some(0.0) {
                        frame = frame.stop(Axis::Vertical);
                    }
                }

                let pointer = self.seat.get_pointer().unwrap();
                pointer.axis(self, frame);
                pointer.frame(self);
            }
            _ => {}
        }
    }
}
