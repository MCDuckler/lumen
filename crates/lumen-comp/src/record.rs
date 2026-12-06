//! Screen recording (Super+Shift+5, as Cmd+Shift+5): the output's frames, read back after
//! drawing (at most 30 a second), piped to ffmpeg on a thread, saved to ~/Videos. While it
//! runs, $XDG_RUNTIME_DIR/lumen-recording exists: the menu bar shows a stop button, and taking
//! the file away (that button) stops the recording.

use std::io::Write;
use std::path::PathBuf;
use std::sync::mpsc::{sync_channel, SyncSender};
use std::time::{Duration, Instant};

const FPS: f64 = 30.0;

pub struct Recorder {
    pub output: String,
    tx: Option<SyncSender<image::RgbaImage>>,
    size: (u32, u32),
    last: Option<Instant>,
    pub started: Instant,
    worker: Option<std::thread::JoinHandle<()>>,
}

/// `$XDG_RUNTIME_DIR/lumen-request`: one word from a shell client (Control Center) asking for
/// something only the compositor does.
pub fn request_file() -> std::path::PathBuf {
    std::path::PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR").unwrap_or_else(|| "/tmp".into())).join("lumen-request")
}

pub fn flag() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("lumen-recording")
}

fn videos_dir() -> PathBuf {
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    std::process::Command::new("xdg-user-dir")
        .arg("VIDEOS")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| p.is_absolute() && *p != home)
        .unwrap_or_else(|| home.join("Videos"))
}

impl Recorder {
    pub fn start(output: String, w: u32, h: u32) -> Option<Recorder> {
        let dir = videos_dir();
        std::fs::create_dir_all(&dir).ok()?;
        let name = chrono::Local::now().format("%Y-%m-%d at %H.%M.%S").to_string();
        let path = dir.join(format!("Screen Recording {name}.mp4"));
        let mut child = std::process::Command::new("ffmpeg")
            .args(["-loglevel", "error", "-y", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{w}x{h}")])
            .args(["-use_wallclock_as_timestamps", "1", "-i", "-"])
            // Even sizes for yuv420; constant 30 fps (a still screen repeats its last frame).
            .args(["-vf", "fps=30,scale=trunc(iw/2)*2:trunc(ih/2)*2"])
            .args(["-c:v", "libx264", "-preset", "veryfast", "-crf", "23", "-pix_fmt", "yuv420p", "-movflags", "+faststart"])
            .arg(&path)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .map_err(|e| tracing::warn!("recording: ffmpeg: {e}"))
            .ok()?;
        let mut stdin = child.stdin.take()?;
        // Two frames in flight at most: a slow encoder drops frames, it never stalls drawing.
        let (tx, rx) = sync_channel::<image::RgbaImage>(2);
        let worker = std::thread::spawn(move || {
            for img in rx {
                if stdin.write_all(img.as_raw()).is_err() {
                    break;
                }
            }
            drop(stdin);
            let ok = child.wait().map(|s| s.success()).unwrap_or(false);
            let _ = std::fs::remove_file(flag());
            if ok {
                tracing::info!("recording: {}", path.display());
                saved(path);
            } else {
                tracing::warn!("recording failed: {}", path.display());
                let _ = std::process::Command::new("notify-send").args(["-a", "Screen Recording", "Screen recording failed", "ffmpeg could not write the video."]).spawn();
            }
        });
        let _ = std::fs::write(flag(), "recording\n");
        tracing::info!("recording {output} at {w}x{h}");
        Some(Recorder { output, tx: Some(tx), size: (w, h), last: None, started: Instant::now(), worker: Some(worker) })
    }

    /// Whether a frame should be taken now (30 a second).
    pub fn due(&self) -> bool {
        self.last.is_none_or(|t| t.elapsed() >= Duration::from_secs_f64(1.0 / FPS))
    }

    pub fn frame(&mut self, img: image::RgbaImage) {
        if img.dimensions() != self.size {
            return;
        }
        self.last = Some(Instant::now());
        if let Some(tx) = &self.tx {
            let _ = tx.try_send(img);
        }
    }

    /// Ends the recording; the video is finished and announced on the worker thread.
    pub fn stop(mut self) {
        self.tx.take();
        if let Some(w) = self.worker.take() {
            // Not joined: encoding the tail must not hold up the compositor.
            drop(w);
        }
    }
}

/// "Screen Recording saved" with Show and Share, as screenshots.
fn saved(path: PathBuf) {
    let out = std::process::Command::new("notify-send")
        .args(["-a", "Screen Recording", "-i", "video-x-generic", "-A", "share=Share", "-A", "default=Show"])
        .args(["Screen recording saved", &path.file_name().unwrap_or_default().to_string_lossy()])
        .output();
    let answer = out.ok().and_then(|o| String::from_utf8(o.stdout).ok()).unwrap_or_default();
    match answer.trim() {
        "share" => {
            let dir = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.to_path_buf())).unwrap_or_default();
            let _ = std::process::Command::new(dir.join("lumen-share")).arg(&path).spawn();
        }
        "default" => {
            let _ = std::process::Command::new("xdg-open").arg(&path).spawn();
        }
        _ => {}
    }
}
