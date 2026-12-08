//! Popover-style clients (launcher, Control Center, calendar): one at a time, and starting one
//! again closes it, so the same key or button toggles it.

use std::path::PathBuf;

pub struct Guard(Option<PathBuf>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Returns None when an instance of `name` was running (it is closed now): the caller exits.
/// One instance, the newest: an older one (still animating out, say) is stopped.
pub fn replace(name: &str) -> Guard {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return Guard(None);
    };
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default().replace('/', "_");
    let lock = dir.join(format!("{name}-{display}.pid"));
    if let Ok(pid) = std::fs::read_to_string(&lock) {
        let pid = pid.trim();
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        if !pid.is_empty() && name.starts_with(comm.trim()) && !comm.trim().is_empty() {
            let _ = std::process::Command::new("kill").arg(pid).status();
        }
    }
    debug(&format!("{name}: opening"));
    let _ = std::fs::write(&lock, std::process::id().to_string());
    Guard(Some(lock))
}

pub fn toggle(name: &str) -> Option<Guard> {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return Some(Guard(None));
    };
    // Per display: a nested or test session never closes the real session's popovers.
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default().replace('/', "_");
    let lock = dir.join(format!("{name}-{display}.pid"));
    if let Ok(pid) = std::fs::read_to_string(&lock) {
        let pid = pid.trim();
        let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default();
        // comm is cut at 15 bytes.
        if !pid.is_empty() && name.starts_with(comm.trim()) && !comm.trim().is_empty() {
            debug(&format!("{name}: already open (pid {pid}), closing it"));
            let _ = std::process::Command::new("kill").arg(pid).status();
            let _ = std::fs::remove_file(&lock);
            return None;
        }
    }
    debug(&format!("{name}: opening"));
    let _ = std::fs::write(&lock, std::process::id().to_string());
    Some(Guard(Some(lock)))
}

/// True while an instance of popover `name` runs on this display.
pub fn is_open(name: &str) -> bool {
    let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) else {
        return false;
    };
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default().replace('/', "_");
    let Ok(pid) = std::fs::read_to_string(dir.join(format!("{name}-{display}.pid"))) else {
        return false;
    };
    let comm = std::fs::read_to_string(format!("/proc/{}/comm", pid.trim())).unwrap_or_default();
    !comm.trim().is_empty() && name.starts_with(comm.trim())
}

/// Prints `msg` when LUMEN_SHELL_DEBUG is set.
pub fn debug(msg: &str) {
    if std::env::var_os("LUMEN_SHELL_DEBUG").is_some() {
        // Milliseconds since this process started, to see where startup time goes.
        static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
        let t = T0.get_or_init(std::time::Instant::now).elapsed().as_millis();
        let now = chrono::Utc::now().format("%H:%M:%S%.3f");
        eprintln!("[shell {now} +{t}ms] {msg}");
    }
}

/// Starts another Lumen shell binary from this one's directory, detached.
pub fn spawn_sibling(bin: &str, args: &[&str]) {
    let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default();
    match std::process::Command::new(dir.join(bin)).args(args).spawn() {
        // Reaped on its own thread: a zombie keeps /proc/PID/comm, so it would also look like
        // a running instance to toggle() and is_open().
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
        }
        Err(e) => eprintln!("spawn {bin}: {e}"),
    }
}
