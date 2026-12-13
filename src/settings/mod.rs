use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Persistent user settings for Vuly, stored as JSON in the OS config directory.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct AppSettings {
    /// Hardware decoding mode passed to libmpv (`"auto-safe"`, `"auto-copy"`, or `"no"`).
    pub hwdec: String,
    /// Back-seek demuxer cache in MiB (`16`, `32`, or `50`).
    pub demuxer_cache_mib: u32,
    /// Auto-hide delay for the floating HUD during playback, in milliseconds.
    pub hud_hide_ms: u64,
    /// Automatically advance to the next playlist item on EOF.
    pub auto_advance: bool,
    /// Resume videos from their last saved watch position.
    pub resume_playback: bool,
    /// Generate and cache local video thumbnails for playlist items via `ffmpeg`.
    pub generate_thumbnails: bool,
    /// Preferred Library view layout (`"tiles"`, `"list"`, `"details"`, or `"content"`).
    pub library_layout: String,
    /// UI color theme (`"dark"` or `"light"`).
    pub theme: String,
    /// Currently selected folder in the standalone Library view.
    pub active_library_folder: String,
    /// Optional TMDB v3 API key for online movie/TV metadata & poster scraping.
    /// Local filename + `ffprobe` metadata parsing works even when this is empty.
    pub tmdb_api_key: String,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            hwdec: "auto-safe".to_string(),
            demuxer_cache_mib: 32,
            hud_hide_ms: 2500,
            auto_advance: true,
            resume_playback: true,
            generate_thumbnails: true,
            library_layout: "tiles".to_string(),
            theme: "dark".to_string(),
            active_library_folder: String::new(),
            tmdb_api_key: String::new(),
        }
    }
}

impl AppSettings {
    pub fn config_path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("vuly")
            .join("settings.json")
    }

    pub fn cache_dir() -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("vuly")
            .join("cache")
    }

    pub fn thumbs_dir() -> PathBuf {
        Self::cache_dir().join("thumbs")
    }

    pub fn posters_dir() -> PathBuf {
        Self::cache_dir().join("posters")
    }

    pub fn metadata_cache_path() -> PathBuf {
        Self::cache_dir().join("metadata.json")
    }

    pub fn library_db_path() -> PathBuf {
        dirs::data_local_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("vuly")
            .join("library.db")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        match fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Self>(&raw) {
                Ok(mut settings) => {
                    settings.sanitize();
                    settings
                }
                Err(err) => {
                    eprintln!("[vuly][settings] failed to parse {}: {err}", path.display());
                    Self::default()
                }
            },
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create config dir: {e}"))?;
        }
        let body = serde_json::to_string_pretty(self)
            .map_err(|e| format!("failed to serialize settings: {e}"))?;
        fs::write(&path, body).map_err(|e| format!("failed to write {}: {e}", path.display()))
    }

    pub fn sanitize(&mut self) {
        if !matches!(self.hwdec.as_str(), "auto-safe" | "auto-copy" | "no") {
            self.hwdec = "auto-safe".to_string();
        }
        if !matches!(self.demuxer_cache_mib, 16 | 32 | 50) {
            self.demuxer_cache_mib = 32;
        }
        if !matches!(self.hud_hide_ms, 1500 | 2500 | 4000) {
            self.hud_hide_ms = 2500;
        }
        if !matches!(
            self.library_layout.as_str(),
            "tiles" | "list" | "details" | "content"
        ) {
            self.library_layout = "tiles".to_string();
        }
        if !matches!(self.theme.as_str(), "dark" | "light") {
            self.theme = "dark".to_string();
        }
        self.active_library_folder = self.active_library_folder.trim().to_string();
        self.tmdb_api_key = self.tmdb_api_key.trim().to_string();
    }
}

/// Returns `(file_count, total_bytes)` currently stored in Vuly's thumbnail and metadata cache.
pub fn cache_stats() -> (usize, u64) {
    let dir = AppSettings::cache_dir();
    if !dir.exists() {
        return (0, 0);
    }
    walk_dir_stats(&dir)
}

fn walk_dir_stats(dir: &Path) -> (usize, u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0);
    };
    let mut count = 0usize;
    let mut bytes = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let (c, b) = walk_dir_stats(&path);
            count += c;
            bytes += b;
        } else if let Ok(meta) = entry.metadata() {
            count += 1;
            bytes += meta.len();
        }
    }
    (count, bytes)
}

/// Clears Vuly's cached thumbnails, posters, and scraped metadata.
pub fn clear_cache() -> Result<(usize, u64), String> {
    let stats = cache_stats();
    let dir = AppSettings::cache_dir();
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(|e| format!("failed to clear cache: {e}"))?;
    }
    Ok(stats)
}

/// Formats a byte count cleanly for the Settings UI (e.g., `"4.2 MB"`, `"0 KB"`).
pub fn format_bytes(bytes: u64) -> String {
    const MIB: f64 = 1024.0 * 1024.0;
    const KIB: f64 = 1024.0;
    if bytes as f64 >= MIB {
        format!("{:.1} MB", bytes as f64 / MIB)
    } else if bytes >= 1024 {
        format!("{:.0} KB", bytes as f64 / KIB)
    } else {
        format!("{bytes} B")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_and_sanitize() {
        let mut s = AppSettings {
            hwdec: "invalid".into(),
            demuxer_cache_mib: 999,
            hud_hide_ms: 42,
            auto_advance: false,
            resume_playback: false,
            generate_thumbnails: false,
            library_layout: "invalid".into(),
            theme: "neon".into(),
            active_library_folder: "  D:\\Movies  ".into(),
            tmdb_api_key: "  abc123  ".into(),
        };
        s.sanitize();
        assert_eq!(s.hwdec, "auto-safe");
        assert_eq!(s.demuxer_cache_mib, 32);
        assert_eq!(s.hud_hide_ms, 2500);
        assert_eq!(s.library_layout, "tiles");
        assert_eq!(s.theme, "dark");
        assert_eq!(s.active_library_folder, r"D:\Movies");
        assert_eq!(s.tmdb_api_key, "abc123");

        let json = serde_json::to_string(&s).unwrap();
        let parsed: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, s);
    }

    #[test]
    fn cache_dir_is_isolated_from_library_db() {
        let cache = AppSettings::cache_dir();
        let db = AppSettings::library_db_path();
        assert!(
            !db.starts_with(&cache),
            "library.db ({}) must never live inside cache_dir ({})",
            db.display(),
            cache.display()
        );
    }
}
