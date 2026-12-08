#![allow(irrefutable_let_patterns)]

mod app_glass;
mod backend;
mod record;
mod glass;
mod grabs;
mod handlers;
mod input;
mod render;
mod state;
mod wm;
mod focus;
mod xwayland;
mod titlebar;
mod closing;
mod switcher;
mod osd;
mod snap;
mod manage;
mod displays;
mod settings;
mod wallpaper;

use std::path::PathBuf;

use smithay::reexports::{
    calloop::EventLoop,
    wayland_server::{Display, DisplayHandle},
};
pub use state::Lumen;

pub struct CalloopData {
    state: Lumen,
    display_handle: DisplayHandle,
}

const USAGE: &str = "\
lumen-comp: a Wayland compositor with Liquid Glass built into the renderer

usage: lumen-comp [options]
  --backend winit|headless|udev
                             winit (default) runs in a window of the current desktop;
                             udev runs as the session on a free VT (build with --features udev)
  --no-xwayland              do not start Xwayland (X11 apps)
  --wallpaper PATH|gnome|test  wallpaper image (default: GNOME's; headless: the test pattern)
  --demo                     built-in glass menu bar and dock where no client provides one
  --shell                    start lumen-panel, lumen-dock, lumen-notifyd and lumen-portal (same directory);
                             with --backend udev also lumen-sessiond (logind lock + lock before suspend)
  --blur N                   blur passes (default 3)
  --idle-lock SECS           lock after SECS without input (udev only; default 300, 0 = never)
  --scale F                  output scale (default 1)
  --spawn CMD                run CMD (via sh -c) once the socket is up; repeatable
 headless and udev:
  --exit-after SECS          stop after SECS (headless default: after the last shot)
 headless only:
  --size WxH                 output size in px (default 1920x1200)
  --shot SECS:PATH           save the frame at SECS seconds to PATH (PNG); repeatable
  --render-node PATH         default /dev/dri/renderD128
";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    if let Ok(env_filter) = tracing_subscriber::EnvFilter::try_from_default_env() {
        tracing_subscriber::fmt().with_env_filter(env_filter).init();
    } else {
        tracing_subscriber::fmt().with_env_filter("info").init();
    }

    let mut config = state::Config { blur_passes: 3, idle_lock_secs: 300, ..Default::default() };
    let mut backend = String::from("winit");
    let mut spawn = Vec::new();
    let mut scale = 1.0;
    let mut size = (1920, 1200);
    let mut shots = Vec::new();
    let mut xwayland = true;
    let mut keep_alive: Vec<String> = Vec::new();
    let mut exit_after = None;
    let mut render_node = PathBuf::from("/dev/dri/renderD128");
    let mut pinned = settings::Pinned::default();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().ok_or_else(|| format!("{arg} needs a value"));
        match arg.as_str() {
            "--backend" => backend = value()?,
            "--wallpaper" => {
                config.wallpaper = Some(value()?.into());
                pinned.wallpaper = true;
            }
            "--demo" => config.demo = true,
            "--shell" => {
                let dir = std::env::current_exe()?.parent().map(|p| p.to_path_buf()).unwrap_or_default();
                for bin in ["lumen-panel", "lumen-dock", "lumen-notifyd", "lumen-portal"] {
                    keep_alive.push(dir.join(bin).to_string_lossy().into_owned());
                }
            }
            "--blur" => {
                config.blur_passes = value()?.parse()?;
                pinned.frost = true;
            }
            "--idle-lock" => {
                config.idle_lock_secs = value()?.parse()?;
                pinned.lock_after = true;
            }
            "--scale" => scale = value()?.parse()?,
            "--spawn" => spawn.push(value()?),
            "--size" => {
                let v = value()?;
                let (w, h) = v.split_once('x').ok_or("--size WxH")?;
                size = (w.parse()?, h.parse()?);
            }
            "--shot" => {
                let v = value()?;
                let (t, p) = v.split_once(':').ok_or("--shot SECS:PATH")?;
                shots.push((t.parse::<f64>()?, PathBuf::from(p)));
            }
            "--exit-after" => exit_after = Some(value()?.parse()?),
            "--no-xwayland" => xwayland = false,
            "--render-node" => render_node = value()?.into(),
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(());
            }
            other => return Err(format!("unknown option {other}\n\n{USAGE}").into()),
        }
    }

    let mut event_loop: EventLoop<CalloopData> = EventLoop::try_new()?;
    let display: Display<Lumen> = Display::new()?;
    let display_handle = display.handle();
    let state = Lumen::new(&mut event_loop, display, config);
    let mut data = CalloopData { state, display_handle };

    // Tests: LUMEN_TEST_MINIMIZE=SECS[,SECS] minimises the focused window, then restores it.
    if let Ok(v) = std::env::var("LUMEN_TEST_MINIMIZE") {
        let mut it = v.split(',').filter_map(|x| x.parse::<f64>().ok());
        let timer = smithay::reexports::calloop::timer::Timer::from_duration;
        if let Some(down) = it.next() {
            event_loop.handle().insert_source(timer(std::time::Duration::from_secs_f64(down)), |_, _, data| {
                if let Some(s) = data.state.focused_surface() {
                    data.state.minimize(&s);
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            })?;
        }
        if let Some(up) = it.next() {
            event_loop.handle().insert_source(timer(std::time::Duration::from_secs_f64(up)), |_, _, data| {
                let last = data.state.minimized.last().and_then(|(w, _)| smithay::wayland::seat::WaylandFocus::wl_surface(w).map(|s| s.into_owned()));
                if let Some(s) = last {
                    data.state.unminimize(&s);
                }
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            })?;
        }
    }

    // Tests: LUMEN_TEST_ACTIVITIES=SECS[,SECS...] toggles Activities at those times.
    if let Ok(v) = std::env::var("LUMEN_TEST_ACTIVITIES") {
        for secs in v.split(',').filter_map(|x| x.parse::<f64>().ok()) {
            event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs_f64(secs)), |_, _, data| {
                data.state.toggle_activities();
                smithay::reexports::calloop::timer::TimeoutAction::Drop
            })?;
        }
    }

    // Tests: LUMEN_TEST_OSD=SECS:N presses volume up N times (with LUMEN_OSD_DRY nothing changes).
    if let Some((secs, n)) = std::env::var("LUMEN_TEST_OSD").ok().and_then(|v| {
        let (a, b) = v.split_once(':')?;
        Some((a.parse::<f64>().ok()?, b.parse::<i32>().ok()?))
    }) {
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs_f64(secs)), move |_, _, data| {
            for _ in 0..n.abs() {
                data.state.osd_key(crate::osd::Job::Volume(n.signum()));
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        })?;
    }

    // Tests: LUMEN_TEST_TILE=SECS:WHAT,SECS:WHAT,... runs a tiling key on the focused window
    // (WHAT: left right top bottom tl tr bl br max center restore cycle hideothers).
    if let Ok(v) = std::env::var("LUMEN_TEST_TILE") {
        use crate::snap::Snap;
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        for step in v.split(',') {
            let Some((t, what)) = step.split_once(':') else { continue };
            let Ok(t) = t.parse::<f64>() else { continue };
            let what = what.to_string();
            event_loop.handle().insert_source(Timer::from_duration(std::time::Duration::from_secs_f64(t)), move |_, _, data| {
                let st = &mut data.state;
                if st.focused_window().is_none() {
                    if let Some(w) = st.space.elements().last().cloned() {
                        st.focus_window(&w);
                    }
                }
                let snap = match what.as_str() {
                    "left" => Some(Some(Snap::Left)),
                    "right" => Some(Some(Snap::Right)),
                    "top" => Some(Some(Snap::Top)),
                    "bottom" => Some(Some(Snap::Bottom)),
                    "tl" => Some(Some(Snap::TopLeft)),
                    "tr" => Some(Some(Snap::TopRight)),
                    "bl" => Some(Some(Snap::BottomLeft)),
                    "br" => Some(Some(Snap::BottomRight)),
                    "max" => Some(Some(Snap::Max)),
                    "center" => Some(Some(Snap::Center)),
                    "restore" => Some(None),
                    _ => None,
                };
                match (snap, what.as_str()) {
                    (Some(s), _) => st.tile_focused(s),
                    (None, "cycle") => st.cycle_app_windows(1),
                    (None, "hideothers") => st.hide_others(),
                    (None, "fs") => {
                        if let Some(t) = st.focused_window().and_then(|w| w.toplevel().cloned()) {
                            let sf = t.wl_surface().clone();
                            st.set_fullscreen(&sf, true);
                        }
                    }
                    (None, "reveal") => st.fs_reveal = (true, false),
                    _ => {}
                }
                if let Some(w) = st.focused_window() {
                    tracing::info!("tile test {what}: {:?} {:?}", st.space.element_location(&w), w.geometry().size);
                }
                st.queue_redraw();
                TimeoutAction::Drop
            })?;
        }
    }

    // Tests: LUMEN_TEST_SNAP=PREVIEW_SECS:SNAP_SECS shows the left-half preview for the top window,
    // then tiles it there.
    if let Some((p, t)) = std::env::var("LUMEN_TEST_SNAP").ok().and_then(|v| {
        let (a, b) = v.split_once(':')?;
        Some((a.parse::<f64>().ok()?, b.parse::<f64>().ok()?))
    }) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        fn target(state: &Lumen) -> Option<(smithay::desktop::Window, crate::snap::Snap, smithay::utils::Rectangle<i32, smithay::utils::Logical>)> {
            let w = state.space.elements().last()?.clone();
            let o = state.space.outputs().next()?;
            let geo = state.space.output_geometry(o)?;
            let (s, r) = state.snap_target(&w, (geo.loc.x as f64 + 1.0, geo.loc.y as f64 + geo.size.h as f64 / 2.0).into())?;
            Some((w, s, r))
        }
        event_loop.handle().insert_source(Timer::from_duration(std::time::Duration::from_secs_f64(p)), |_, _, data| {
            if let Some((_, _, r)) = target(&data.state) {
                data.state.snap_preview = Some((r, std::time::Instant::now()));
                data.state.queue_redraw();
            }
            TimeoutAction::Drop
        })?;
        event_loop.handle().insert_source(Timer::from_duration(std::time::Duration::from_secs_f64(t)), |_, _, data| {
            data.state.snap_preview = None;
            if let Some((w, s, r)) = target(&data.state) {
                let from = smithay::utils::Rectangle::new(data.state.space.element_location(&w).unwrap_or_default(), w.geometry().size);
                data.state.snap_window(&w, s, r, from);
            }
            TimeoutAction::Drop
        })?;
    }

    // Tests: LUMEN_TEST_SWITCH=SECS:STEPS:COMMIT_SECS holds Super+Tab STEPS times, lets go later.
    if let Some((secs, steps, commit)) = std::env::var("LUMEN_TEST_SWITCH").ok().and_then(|v| {
        let mut p = v.split(':');
        Some((p.next()?.parse::<f64>().ok()?, p.next()?.parse::<i32>().ok()?, p.next()?.parse::<f64>().ok()?))
    }) {
        use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
        event_loop.handle().insert_source(Timer::from_duration(std::time::Duration::from_secs_f64(secs)), move |_, _, data| {
            for _ in 0..steps {
                data.state.switcher_step(1);
            }
            TimeoutAction::Drop
        })?;
        event_loop.handle().insert_source(Timer::from_duration(std::time::Duration::from_secs_f64(commit)), |_, _, data| {
            data.state.switcher_commit();
            TimeoutAction::Drop
        })?;
    }

    // Tests: LUMEN_TEST_ACTION=SECS:N runs menu command N (lumen_shell_v1 action) on the
    // active window.
    if let Some((secs, n)) = std::env::var("LUMEN_TEST_ACTION").ok().and_then(|v| {
        let (a, b) = v.split_once(':')?;
        Some((a.parse::<f64>().ok()?, b.parse::<u32>().ok()?))
    }) {
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs_f64(secs)), move |_, _, data| {
            let id = data.state.shell.active;
            if let Ok(a) = lumen_protocols::server::lumen_shell_v1::Action::try_from(n) {
                data.state.window_action(id, a);
            }
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        })?;
    }

    // Tests: LUMEN_TEST_CLOSE=SECS asks the focused window to close.
    if let Some(secs) = std::env::var("LUMEN_TEST_CLOSE").ok().and_then(|v| v.parse::<f64>().ok()) {
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs_f64(secs)), |_, _, data| {
            data.state.close_focused();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        })?;
    }

    // Idle lock only for a real session: a nested window or headless run has no idle user.
    data.state.settings.pinned = pinned;
    data.state.idle_lock_allowed = backend == "udev";
    if backend != "udev" {
        data.state.config.idle_lock_secs = 0;
    } else {
        let idle = smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs(5));
        event_loop.handle().insert_source(idle, |_, _, data| {
            data.state.check_idle();
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_secs(5))
        })?;
    }
    data.state.reload_settings(true);
    // A recording flag left by a crash would show a stop button for nothing.
    let _ = std::fs::remove_file(crate::record::flag());
    // Recording: a frame at least 10 times a second (a still screen still records), and the
    // menu bar's stop button (it takes the flag file away).
    {
        let every = std::time::Duration::from_millis(100);
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(every), move |_, _, data| {
            data.state.take_request();
            if data.state.recorder.is_some() {
                if !crate::record::flag().exists() && data.state.recorder.as_ref().is_some_and(|r| r.started.elapsed().as_secs_f64() > 0.5) {
                    data.state.toggle_recording();
                } else {
                    data.state.queue_redraw();
                }
            }
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(every)
        })?;
    }
    if let Some(secs) = std::env::var("LUMEN_TEST_RECORD").ok().and_then(|v| v.parse::<f64>().ok()) {
        // Tests: record from 1 s for `secs`.
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs(1)), |_, _, data| {
            data.state.toggle_recording();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        })?;
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs_f64(1.0 + secs)), |_, _, data| {
            data.state.toggle_recording();
            smithay::reexports::calloop::timer::TimeoutAction::Drop
        })?;
    }
    // The live wallpaper's clock: it says when the next picture is due.
    event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(200)), |_, _, data| {
        smithay::reexports::calloop::timer::TimeoutAction::ToDuration(crate::wallpaper::tick(&mut data.state))
    })?;
    {
        let every = std::time::Duration::from_secs(1);
        event_loop.handle().insert_source(smithay::reexports::calloop::timer::Timer::from_duration(every), move |_, _, data| {
            data.state.reload_settings(false);
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(every)
        })?;
    }
    // Only a real session talks to logind (lock on request and before suspend); nested and
    // headless runs would otherwise react to the host session's signals.
    if backend == "udev" && keep_alive.iter().any(|b| b.ends_with("lumen-panel")) {
        let dir = std::env::current_exe()?.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        keep_alive.push(dir.join("lumen-sessiond").to_string_lossy().into_owned());
        // AirDrop (LocalSend-compatible) only in a real session: tests stay off the network.
        keep_alive.push(dir.join("lumen-drop").to_string_lossy().into_owned());
        // The polkit agent registers with the system polkitd for this login session: real
        // sessions only, or a nested test would answer the host session's password prompts.
        keep_alive.push(dir.join("lumen-polkit").to_string_lossy().into_owned());
    }
    if data.state.config.wallpaper.is_none() && backend != "headless" {
        data.state.config.wallpaper = Some("gnome".into());
    }
    match backend.as_str() {
        "winit" => backend::winit::init(&mut event_loop, &mut data, scale)?,
        "headless" => backend::headless::init(
            &mut event_loop,
            &mut data,
            backend::headless::Options { size, scale, shots, exit_after, render_node },
        )?,
        #[cfg(feature = "udev")]
        "udev" => backend::udev::init(&mut event_loop, &mut data, scale, exit_after)?,
        other => return Err(format!("unknown backend {other}").into()),
    }

    let socket = data.state.socket_name.clone();
    tracing::info!("listening on WAYLAND_DISPLAY={}", socket.to_string_lossy());
    let launch = {
        let socket = socket.clone();
        move |cmd: &str, display: Option<u32>| -> Option<std::process::Child> {
            // Children talk to us, not to the desktop we may be nested in.
            let mut c = std::process::Command::new("sh");
            c.arg("-c")
                .arg(cmd)
                .env("WAYLAND_DISPLAY", &socket)
                .env_remove("DISPLAY")
                .env("GDK_BACKEND", "wayland")
                .env("QT_QPA_PLATFORM", "wayland;xcb")
                .env("WINIT_UNIX_BACKEND", "wayland");
            if let Some(d) = display {
                c.env("DISPLAY", format!(":{d}"));
            }
            match c.spawn() {
                Ok(child) => Some(child),
                Err(e) => {
                    tracing::warn!("spawn {cmd}: {e}");
                    None
                }
            }
        }
    };
    // The menu bar and dock come back if they crash (at most every 2 s).
    let handle = event_loop.handle();
    let spawn_all = move |display: Option<u32>| {
        let mut kept: Vec<(String, Option<std::process::Child>)> =
            keep_alive.iter().map(|cmd| (cmd.clone(), launch(cmd, display))).collect();
        // A menu bar on every display (as macOS): the first output gets the kept one, every other
        // output its own, started and stopped with the output.
        let panel = keep_alive.iter().find(|c| c.ends_with("lumen-panel")).cloned();
        let mut extras: Vec<(String, Option<std::process::Child>, std::time::Instant)> = Vec::new();
        if let Some(panel) = panel {
            let launch = launch.clone();
            let timer = smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_millis(500));
            let r = handle.insert_source(timer, move |_, _, data| {
                let names: Vec<String> = data.state.space.outputs().skip(1).map(|o| o.name()).collect();
                extras.retain_mut(|(name, child, at)| {
                    if !names.contains(name) {
                        if let Some(c) = child.as_mut() {
                            let _ = c.kill();
                            let _ = c.wait();
                        }
                        tracing::info!("menu bar on {name} stopped (output gone)");
                        return false;
                    }
                    // Crashed: back at most every 2 s.
                    if at.elapsed().as_secs() >= 2 && child.as_mut().is_none_or(|c| !matches!(c.try_wait(), Ok(None))) {
                        *at = std::time::Instant::now();
                        *child = launch(&format!("LUMEN_OUTPUT='{name}' {panel}"), display);
                    }
                    true
                });
                for name in names {
                    if !extras.iter().any(|(n, _, _)| *n == name) {
                        tracing::info!("menu bar on {name}");
                        let child = launch(&format!("LUMEN_OUTPUT='{name}' {panel}"), display);
                        extras.push((name, child, std::time::Instant::now()));
                    }
                }
                smithay::reexports::calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_millis(500))
            });
            if let Err(e) = r {
                tracing::warn!("menu bars per display: {e}");
            }
        }
        for cmd in &spawn {
            if let Some(mut child) = launch(cmd, display) {
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
            }
        }
        if kept.is_empty() {
            return;
        }
        let timer = smithay::reexports::calloop::timer::Timer::from_duration(std::time::Duration::from_secs(2));
        let r = handle.insert_source(timer, move |_, _, _| {
            for (cmd, child) in kept.iter_mut() {
                // Restart crashes; a clean exit (e.g. lumen-notifyd finding another notification
                // server) stays exited.
                let crashed = match child {
                    Some(c) => match c.try_wait() {
                        Ok(None) => false,
                        Ok(Some(status)) => {
                            if status.success() {
                                *child = None;
                                cmd.clear();
                            }
                            !status.success()
                        }
                        Err(_) => true,
                    },
                    None => !cmd.is_empty(),
                };
                if crashed {
                    tracing::warn!("{cmd} exited, restarting");
                    *child = launch(cmd, display);
                }
            }
            smithay::reexports::calloop::timer::TimeoutAction::ToDuration(std::time::Duration::from_secs(2))
        });
        if let Err(e) = r {
            tracing::warn!("keep-alive timer: {e}");
        }
    };
    if xwayland {
        // Clients start once Xwayland is up, so X11 apps among them find it.
        crate::xwayland::start(&event_loop.handle(), &mut data, move |_, display| spawn_all(display));
    } else {
        spawn_all(None);
    }

    // Replies go out after every turn of the loop, not only after a frame: on the real display
    // nothing is drawn while the screen is still, and a starting client would wait for each
    // round trip until something else changed on screen.
    event_loop.run(None, &mut data, |data| {
        let _ = data.display_handle.flush_clients();
    })?;
    Ok(())
}
