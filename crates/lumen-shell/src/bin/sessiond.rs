//! lumen-sessiond: ties Lumen to logind. Locks the screen when logind asks
//! (`loginctl lock-session`, GNOME-style lock requests) and before suspend, holding a delay
//! inhibitor until the lock screen is up so the machine never wakes unlocked.

use std::{os::fd::OwnedFd, process::Child, time::Duration};

use zbus::blocking::{Connection, Proxy};

const LOGIN1: &str = "org.freedesktop.login1";

fn inhibit(manager: &Proxy) -> Option<OwnedFd> {
    manager
        .call::<_, _, zbus::zvariant::OwnedFd>("Inhibit", &("sleep", "Lumen", "Lock the screen before suspend", "delay"))
        .ok()
        .map(OwnedFd::from)
}

/// Starts lumen-lock unless one runs already; returns it to wait on.
fn lock(running: &mut Option<Child>) {
    if let Some(c) = running {
        if c.try_wait().ok().flatten().is_none() {
            return;
        }
    }
    let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.to_path_buf())).unwrap_or_default();
    *running = std::process::Command::new(dir.join("lumen-lock")).spawn().ok();
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let conn = Connection::system()?;
    let manager = Proxy::new(&conn, LOGIN1, "/org/freedesktop/login1", "org.freedesktop.login1.Manager")?;
    // Our own session, so Lock signals for other sessions are ignored.
    let by_id = std::env::var("XDG_SESSION_ID").ok().and_then(|id| manager.call::<_, _, zbus::zvariant::OwnedObjectPath>("GetSession", &(id,)).ok());
    let by_pid = || manager.call::<_, _, zbus::zvariant::OwnedObjectPath>("GetSessionByPID", &(std::process::id(),)).ok();
    // Last resort: the user's graphical session.
    let by_user = || -> Option<zbus::zvariant::OwnedObjectPath> {
        let uid = std::fs::metadata("/proc/self").ok().map(|m| std::os::unix::fs::MetadataExt::uid(&m))?;
        let user: zbus::zvariant::OwnedObjectPath = manager.call("GetUser", &(uid,)).ok()?;
        let u = Proxy::new(&conn, LOGIN1, user.as_str().to_owned(), "org.freedesktop.login1.User").ok()?;
        let (_, path): (String, zbus::zvariant::OwnedObjectPath) = u.get_property("Display").ok()?;
        Some(path)
    };
    let session_path = by_id.or_else(by_pid).or_else(by_user).ok_or("no logind session")?;
    eprintln!("lumen-sessiond: watching {}", session_path.as_str());
    let session = Proxy::new(&conn, LOGIN1, session_path.as_str().to_owned(), "org.freedesktop.login1.Session")?;
    let (tx, rx) = std::sync::mpsc::channel::<&'static str>();

    let t = tx.clone();
    let s2 = session.clone();
    std::thread::spawn(move || {
        if let Ok(signals) = s2.receive_signal("Lock") {
            for _ in signals {
                let _ = t.send("lock");
            }
        }
    });
    let t = tx.clone();
    let m2 = manager.clone();
    std::thread::spawn(move || {
        if let Ok(signals) = m2.receive_signal("PrepareForSleep") {
            for msg in signals {
                let going: bool = msg.body().deserialize().unwrap_or(false);
                let _ = t.send(if going { "sleep" } else { "wake" });
            }
        }
    });

    let mut inhibitor = inhibit(&manager);
    let mut running: Option<Child> = None;
    for event in rx {
        match event {
            "lock" => lock(&mut running),
            "sleep" => {
                lock(&mut running);
                // Give the lock screen a moment to cover the outputs, then let the system sleep.
                std::thread::sleep(Duration::from_millis(600));
                inhibitor = None;
            }
            "wake" => {
                if inhibitor.is_none() {
                    inhibitor = inhibit(&manager);
                }
            }
            _ => {}
        }
        let _ = &inhibitor;
    }
    Ok(())
}
