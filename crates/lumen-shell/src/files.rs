//! A file-name index for Activities search (Spotlight's files part): the user folders walked
//! in the background, kept in $XDG_RUNTIME_DIR so the next search starts with it at once.
//! Names only; content search would need localsearch's index.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

const MAX: usize = 120_000;
const DEPTH: usize = 7;
/// An index this old is rebuilt (in the background; the old one is used meanwhile).
const STALE: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
pub struct Entry {
    pub path: PathBuf,
    pub name: String,
    lower: String,
    pub dir: bool,
}

fn cache() -> PathBuf {
    // tests keep theirs apart
    if let Some(p) = std::env::var_os("LUMEN_FILES_INDEX") {
        return PathBuf::from(p);
    }
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir).join("lumen-files-index")
}

fn roots() -> Vec<PathBuf> {
    let home = PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
    let dirs = std::fs::read_to_string(home.join(".config/user-dirs.dirs")).unwrap_or_default();
    let mut out: Vec<PathBuf> = ["DESKTOP", "DOCUMENTS", "DOWNLOAD", "MUSIC", "PICTURES", "VIDEOS"]
        .iter()
        .filter_map(|k| {
            let line = dirs.lines().find(|l| l.starts_with(&format!("XDG_{k}_DIR=")))?;
            let v = line.split_once('=')?.1.trim_matches('"').replace("$HOME", &home.to_string_lossy());
            let p = PathBuf::from(v);
            (p != home && p.is_dir()).then_some(p)
        })
        .collect();
    for d in ["Desktop", "Documents", "Downloads", "Music", "Pictures", "Videos"] {
        let p = home.join(d);
        if p.is_dir() && !out.contains(&p) {
            out.push(p);
        }
    }
    out
}

fn walk(dir: &Path, depth: usize, out: &mut Vec<Entry>) {
    if out.len() >= MAX {
        return;
    }
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name == "node_modules" || name == "target" || name == "__pycache__" {
            continue;
        }
        let Ok(ft) = e.file_type() else { continue };
        if ft.is_symlink() {
            continue;
        }
        let path = e.path();
        out.push(Entry { lower: name.to_lowercase(), name, path: path.clone(), dir: ft.is_dir() });
        if ft.is_dir() && depth > 0 {
            walk(&path, depth - 1, out);
        }
        if out.len() >= MAX {
            return;
        }
    }
}

/// Walks the user folders and writes the cache.
pub fn build() -> Vec<Entry> {
    let mut out = Vec::new();
    for r in roots() {
        walk(&r, DEPTH, &mut out);
    }
    let text: String = out.iter().map(|e| format!("{}\t{}\n", e.dir as u8, e.path.display())).collect();
    let tmp = cache().with_extension("tmp");
    if std::fs::write(&tmp, text).is_ok() {
        let _ = std::fs::rename(&tmp, cache());
    }
    out
}

/// The cached index, and whether it should be rebuilt.
pub fn cached() -> (Vec<Entry>, bool) {
    let p = cache();
    let stale = std::fs::metadata(&p).and_then(|m| m.modified()).map(|t| SystemTime::now().duration_since(t).unwrap_or_default() > STALE).unwrap_or(true);
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    let v = text
        .lines()
        .filter_map(|l| {
            let (d, path) = l.split_once('\t')?;
            let path = PathBuf::from(path);
            let name = path.file_name()?.to_string_lossy().into_owned();
            Some(Entry { lower: name.to_lowercase(), name, path, dir: d == "1" })
        })
        .collect();
    (v, stale)
}

/// Best matches for `q` (lowercase): name starts with it, then a word in it does, then
/// it is anywhere; shorter names and folders first among equals.
pub fn search<'a>(index: &'a [Entry], q: &str, n: usize) -> Vec<&'a Entry> {
    if q.chars().count() < 2 {
        return Vec::new();
    }
    let mut hits: Vec<(i32, &Entry)> = index
        .iter()
        .filter_map(|e| {
            let s = if e.lower.starts_with(q) {
                300
            } else if e.lower.split(|c: char| !c.is_alphanumeric()).any(|w| w.starts_with(q)) {
                200
            } else if e.lower.contains(q) {
                100
            } else {
                return None;
            };
            Some((s - e.name.len().min(90) as i32 + e.dir as i32 * 5, e))
        })
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.into_iter().take(n).map(|h| h.1).collect()
}

/// A themed icon name for a file.
pub fn icon_name(e: &Entry) -> &'static str {
    if e.dir {
        return "folder";
    }
    let ext = e.path.extension().map(|x| x.to_string_lossy().to_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" | "png" | "gif" | "webp" | "heic" | "arw" | "dng" | "svg" => "image-x-generic",
        "mp4" | "mov" | "mkv" | "webm" => "video-x-generic",
        "mp3" | "flac" | "wav" | "ogg" | "m4a" | "aiff" => "audio-x-generic",
        "pdf" => "application-pdf",
        "zip" | "tar" | "gz" | "xz" | "7z" | "rar" => "package-x-generic",
        _ => "text-x-generic",
    }
}
