//! Apple AirDrop through owly (https://github.com/t4t5/owly): its daemon owlyd lends the Wi-Fi
//! card to AWDL (Apple's own Wi-Fi link) and its `owly` command speaks AirDrop on it. While the
//! radio is up normal Wi-Fi is paused (an Intel AX211 can't do both), so Lumen only brings it
//! up for "Everyone for 10 Minutes" and while sending. `owly radio up` holds the lease; if we
//! die, owlyd notices we left the bus and gives Wi-Fi back by itself.
//!
//! Tests: `LUMEN_OWLY=/path/to/fake-owly` stands in for the command.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// `owly …` that gets SIGTERM if we die, so a crash never leaves Wi-Fi paused.
fn cmd() -> Command {
    use std::os::unix::process::CommandExt;
    let mut c = Command::new(owly());
    unsafe {
        c.pre_exec(|| {
            libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM);
            Ok(())
        });
    }
    c
}

fn owly() -> String {
    std::env::var("LUMEN_OWLY").unwrap_or_else(|_| "owly".into())
}

/// owly is installed (the command and its daemon).
pub fn available() -> bool {
    if let Ok(p) = std::env::var("LUMEN_OWLY") {
        return Path::new(&p).exists();
    }
    Path::new("/usr/lib/owly/owlyd").exists()
        && std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("owly").exists()))
}

fn stop(child: &mut Child) {
    unsafe {
        libc::kill(child.id() as i32, libc::SIGTERM);
    }
    let t0 = Instant::now();
    while t0.elapsed() < Duration::from_secs(15) {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Undoes `{:?}` on a string: `"Jane\'s \"iPhone\""` → `Jane's "iPhone"`.
pub fn unquote(s: &str) -> String {
    let s = s.trim();
    let s = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')).unwrap_or(s);
    let mut out = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('0') => out.push('\0'),
            Some('u') => {
                // \u{1f600}
                let hex: String = it.by_ref().skip_while(|c| *c == '{').take_while(|c| *c != '}').collect();
                if let Some(ch) = u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    out.push(ch);
                }
            }
            Some(o) => out.push(o),
            None => {}
        }
    }
    out
}

/// The first `{:?}` string in `s` and the rest after it.
fn quoted(s: &str) -> Option<(String, &str)> {
    let start = s.find('"')?;
    let b = s.as_bytes();
    let mut i = start + 1;
    while i < b.len() {
        match b[i] {
            b'\\' => i += 2,
            b'"' => return Some((unquote(&s[start..=i]), &s[i + 1..])),
            _ => i += 1,
        }
    }
    None
}

/// Apple's link is up already (lumen-drop holds it for "Everyone for 10 Minutes").
pub fn link_up() -> bool {
    std::env::var_os("LUMEN_OWLY_LINK_UP").is_some() || Path::new("/sys/class/net/awdl0").exists()
}

/// The AWDL radio, held while this lives.
pub struct Radio {
    child: Child,
}

impl Radio {
    /// Brings it up (Wi-Fi pauses). Waits until it is, or says why not.
    pub fn up() -> Result<Radio, String> {
        let mut child = cmd()
            .args(["radio", "up"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("owly: {e}"))?;
        let err = child.stderr.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(err).lines().map_while(Result::ok) {
                eprintln!("lumen-drop: {line}");
                let _ = tx.send(line);
            }
        });
        let t0 = Instant::now();
        let mut last = String::new();
        while t0.elapsed() < Duration::from_secs(40) {
            match rx.recv_timeout(Duration::from_millis(200)) {
                Ok(l) if l.contains(" is up:") => {
                    // keep draining its stderr in the thread
                    return Ok(Radio { child });
                }
                Ok(l) => {
                    if let Some(r) = l.strip_prefix("owly: ") {
                        last = r.to_string();
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            }
            if let Ok(Some(_)) = child.try_wait() {
                break;
            }
        }
        stop(&mut child);
        Err(if last.is_empty() { "the Wi-Fi card didn't switch to AirDrop".into() } else { last })
    }

    /// Still up (owly didn't give it back on its own).
    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Radio {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

/// One file in a request.
#[derive(Debug, Clone, PartialEq)]
pub struct Offered {
    pub name: String,
    pub kind: String,
    pub size: u64,
}

#[derive(Debug, PartialEq)]
pub enum Event {
    /// Someone wants to send: answer with `Receiver::answer` (within 15 s; owly declines after).
    Request { from: String, model: String, files: Vec<Offered>, urls: Vec<String> },
    Withdrawn,
    Received(Vec<PathBuf>),
    Url(String),
    Failed(String),
}

/// `owly receive` on the radio that is up.
pub struct Receiver {
    child: Child,
    stdin: ChildStdin,
}

/// Turns owly's stderr into events. The prompt `accept? [y/N] ` has no newline.
struct Parser {
    pending: Option<(String, String, Vec<Offered>, Vec<String>)>,
}

impl Parser {
    fn line(&mut self, l: &str) -> Option<Event> {
        if let Some(rest) = l.strip_suffix(" wants to send:") {
            let (from, rest) = quoted(rest)?;
            let model = quoted(rest).map(|m| m.0).unwrap_or_default();
            self.pending = Some((from, model, Vec::new(), Vec::new()));
            return None;
        }
        if let Some(item) = l.strip_prefix("  ") {
            let p = self.pending.as_mut()?;
            let (name, rest) = quoted(item)?;
            let mut words = rest.split_whitespace();
            let kind = words.next().unwrap_or("").to_string();
            let size = words.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            if kind.is_empty() {
                p.3.push(name);
            } else {
                p.2.push(Offered { name, kind, size });
            }
            return None;
        }
        if l.starts_with("accept? [y/N]") {
            let (from, model, files, urls) = self.pending.take()?;
            return Some(Event::Request { from, model, files, urls });
        }
        if l.contains("the request was withdrawn") {
            return Some(Event::Withdrawn);
        }
        if let Some(r) = l.strip_prefix("transfer failed: ") {
            return Some(Event::Failed(r.to_string()));
        }
        None
    }
}

impl Receiver {
    /// Starts receiving into `dir` as `name`; events go to `tx`.
    pub fn start(dir: &Path, name: &str, tx: mpsc::Sender<Event>) -> Result<Receiver, String> {
        let mut child = cmd()
            .arg("receive")
            .arg("--dir")
            .arg(dir)
            .arg("--name")
            .arg(name)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("owly: {e}"))?;
        let stdin = child.stdin.take().unwrap();
        let mut err = child.stderr.take().unwrap();
        let out = child.stdout.take().unwrap();
        let t = tx.clone();
        std::thread::spawn(move || {
            let mut p = Parser { pending: None };
            let mut buf = Vec::new();
            let mut byte = [0u8; 1];
            while let Ok(1) = err.read(&mut byte) {
                if byte[0] != b'\n' {
                    buf.push(byte[0]);
                    if buf.ends_with(b"accept? [y/N] ") {
                        if let Some(e) = p.line("accept? [y/N] ") {
                            let _ = t.send(e);
                        }
                        buf.clear();
                    }
                    continue;
                }
                let l = String::from_utf8_lossy(&buf).into_owned();
                buf.clear();
                eprintln!("lumen-drop: owly: {l}");
                if let Some(e) = p.line(&l) {
                    let _ = t.send(e);
                }
            }
        });
        // stdout: received paths one per line (a transfer's together), links as {:?} strings.
        std::thread::spawn(move || {
            let (ltx, lrx) = mpsc::channel::<String>();
            std::thread::spawn(move || {
                for l in BufReader::new(out).lines().map_while(Result::ok) {
                    let _ = ltx.send(l);
                }
            });
            let mut batch: Vec<PathBuf> = Vec::new();
            loop {
                match lrx.recv_timeout(Duration::from_millis(400)) {
                    Ok(l) if l.starts_with('"') => {
                        let _ = tx.send(Event::Url(unquote(&l)));
                    }
                    Ok(l) if !l.trim().is_empty() => batch.push(PathBuf::from(l.trim())),
                    Ok(_) => {}
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        if !batch.is_empty() {
                            let _ = tx.send(Event::Received(std::mem::take(&mut batch)));
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
            if !batch.is_empty() {
                let _ = tx.send(Event::Received(batch));
            }
        });
        Ok(Receiver { child, stdin })
    }

    pub fn answer(&mut self, accept: bool) {
        let _ = self.stdin.write_all(if accept { b"y\n" } else { b"n\n" });
        let _ = self.stdin.flush();
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Receiver {
    fn drop(&mut self) {
        stop(&mut self.child);
    }
}

/// An Apple device that answered.
#[derive(Debug, Clone, PartialEq)]
pub struct Device {
    pub id: String,
    pub name: String,
}

/// Who answers AirDrop on the radio that is up, looking for `secs` seconds; each as found.
pub fn browse(secs: u32, mut found: impl FnMut(Device)) {
    let Ok(mut child) = cmd().args(["browse", "--seconds", &secs.to_string()]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return;
    };
    let out = child.stdout.take().unwrap();
    for l in BufReader::new(out).lines().map_while(Result::ok) {
        let id = l.split_whitespace().next().unwrap_or("").to_string();
        if let Some((name, _)) = quoted(&l) {
            found(Device { id, name });
        }
    }
    let _ = child.wait();
}

pub enum SendUpdate {
    Accepted,
    Progress(u64, u64),
}

/// Sends `files` to `to` (a name from `browse`). Ok on delivered, Err("declined" or why).
pub fn send(to: &str, files: &[PathBuf], mut update: impl FnMut(SendUpdate)) -> Result<(), String> {
    let mut child = cmd()
        .args(["send", "--seconds", "20", "--to", to])
        .args(files)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("owly: {e}"))?;
    let out = child.stdout.take().unwrap();
    let mut err = child.stderr.take().unwrap();
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let mut b = [0u8; 1];
        while let Ok(1) = err.read(&mut b) {
            if b[0] == b'\n' || b[0] == b'\r' {
                if !buf.is_empty() {
                    let _ = tx.send(String::from_utf8_lossy(&buf).into_owned());
                }
                buf.clear();
            } else {
                buf.push(b[0]);
            }
        }
    });
    let reader = std::thread::spawn(move || BufReader::new(out).lines().map_while(Result::ok).collect::<Vec<_>>());
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(l) => {
                if l == "accepted" {
                    update(SendUpdate::Accepted);
                } else if let Some((a, b)) = l.strip_suffix(" bytes").and_then(|r| r.split_once(" / ")) {
                    if let (Ok(a), Ok(b)) = (a.trim().parse(), b.trim().parse()) {
                        update(SendUpdate::Progress(a, b));
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let lines = reader.join().unwrap_or_default();
    let _ = child.wait();
    match lines.iter().rev().find(|l| !l.trim().is_empty()).map(|s| s.trim()) {
        Some("delivered") => Ok(()),
        Some("declined") => Err("declined".into()),
        Some(f) => Err(f.strip_prefix("failed: ").unwrap_or(f).to_string()),
        None => Err("not found".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unquotes_debug_strings() {
        assert_eq!(unquote(r#""Jane\'s \"iPhone\"""#), "Jane's \"iPhone\"");
        assert_eq!(unquote(r#""caf\u{e9}""#), "café");
        assert_eq!(quoted(r#"  "IMG 1.PNG" public.png 1819233 bytes"#).map(|q| q.0), Some("IMG 1.PNG".into()));
    }

    #[test]
    fn parses_a_request() {
        let mut p = Parser { pending: None };
        assert_eq!(p.line(r#""Chris’s iPhone" ("iPhone") wants to send:"#), None);
        assert_eq!(p.line(r#"  "IMG_2957.PNG" public.png 1819233 bytes"#), None);
        assert_eq!(p.line(r#"  "https://example.com""#), None);
        match p.line("accept? [y/N] ") {
            Some(Event::Request { from, model, files, urls }) => {
                assert_eq!(from, "Chris’s iPhone");
                assert_eq!(model, "iPhone");
                assert_eq!(files, vec![Offered { name: "IMG_2957.PNG".into(), kind: "public.png".into(), size: 1819233 }]);
                assert_eq!(urls, vec!["https://example.com".to_string()]);
            }
            e => panic!("{e:?}"),
        }
        assert_eq!(p.line("transfer failed: reset"), Some(Event::Failed("reset".into())));
    }
}
