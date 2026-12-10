use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::UNIX_EPOCH;

use crate::playlist::clean_canonical_path;
use crate::settings::AppSettings;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Computes a deterministic 64-bit FNV-1a cache key from a file's path and mtime.
pub fn cache_key_for_path(path: &Path) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };

    let norm = clean_canonical_path(path);
    feed(&mut hash, norm.to_string_lossy().as_bytes());

    if let Ok(meta) = fs::metadata(path) {
        feed(&mut hash, &meta.len().to_le_bytes());
        if let Ok(mtime) = meta.modified()
            && let Ok(dur) = mtime.duration_since(UNIX_EPOCH)
        {
            feed(&mut hash, &dur.as_secs().to_le_bytes());
        }
    }

    format!("{hash:016x}")
}

/// Returns the expected cached thumbnail path for `video_path`.
pub fn cached_thumb_path(video_path: &Path) -> PathBuf {
    AppSettings::thumbs_dir().join(format!("{}.png", cache_key_for_path(video_path)))
}

/// Generates (or returns cached) a crisp 320x180 PNG thumbnail for `video_path` using `ffmpeg`.
/// Designed to be called from a background worker thread so the UI never blocks.
pub fn get_or_generate_thumbnail(video_path: &Path, duration_secs: Option<f64>) -> Option<PathBuf> {
    let out_path = cached_thumb_path(video_path);
    if out_path.is_file() {
        return Some(out_path);
    }

    let thumbs_dir = AppSettings::thumbs_dir();
    if let Err(err) = fs::create_dir_all(&thumbs_dir) {
        eprintln!("[vuly][thumbs] failed to create cache dir: {err}");
        return None;
    }

    // Grab a frame ~15% into the video (clamped between 2s and 90s) to avoid black intros.
    let seek_secs = duration_secs
        .filter(|&d| d > 2.0)
        .map(|d| (d * 0.15).clamp(2.0, 90.0))
        .unwrap_or(5.0);

    // Try fast input-seek first; if the clip is shorter than `seek_secs`, fall back to 0s.
    if run_ffmpeg_thumb(video_path, &out_path, seek_secs) && out_path.is_file() {
        return Some(out_path);
    }
    if seek_secs > 0.0 && run_ffmpeg_thumb(video_path, &out_path, 0.0) && out_path.is_file() {
        return Some(out_path);
    }

    None
}

fn run_ffmpeg_thumb(video_path: &Path, out_path: &Path, seek_secs: f64) -> bool {
    let seek_arg = format!("{seek_secs:.2}");
    let mut cmd = Command::new("ffmpeg");
    cmd.args([
        "-hide_banner",
        "-loglevel",
        "error",
        "-y",
        "-ss",
        &seek_arg,
        "-i",
    ])
    .arg(video_path)
    .args([
        "-frames:v",
        "1",
        "-vf",
        "scale=320:180:force_original_aspect_ratio=increase,crop=320:180",
    ])
    .arg(out_path)
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    cmd.status().map(|s| s.success()).unwrap_or(false)
}
