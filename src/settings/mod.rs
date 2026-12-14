use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Actions that can be bound to custom keyboard shortcuts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShortcutAction {
    PlayPause,
    SeekBack,
    SeekForward,
    SeekBackLong,
    SeekForwardLong,
    VolumeUp,
    VolumeDown,
    Mute,
    Fullscreen,
    Playlist,
    Library,
    NextItem,
    PrevItem,
    CycleAudio,
    CycleSubtitle,
    Settings,
}

impl ShortcutAction {
    pub const ALL: &'static [Self] = &[
        Self::PlayPause,
        Self::SeekBack,
        Self::SeekForward,
        Self::SeekBackLong,
        Self::SeekForwardLong,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::Mute,
        Self::Fullscreen,
        Self::Playlist,
        Self::Library,
        Self::NextItem,
        Self::PrevItem,
        Self::CycleAudio,
        Self::CycleSubtitle,
        Self::Settings,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::PlayPause => "play_pause",
            Self::SeekBack => "seek_back",
            Self::SeekForward => "seek_forward",
            Self::SeekBackLong => "seek_back_long",
            Self::SeekForwardLong => "seek_forward_long",
            Self::VolumeUp => "volume_up",
            Self::VolumeDown => "volume_down",
            Self::Mute => "mute",
            Self::Fullscreen => "fullscreen",
            Self::Playlist => "playlist",
            Self::Library => "library",
            Self::NextItem => "next_item",
            Self::PrevItem => "prev_item",
            Self::CycleAudio => "cycle_audio",
            Self::CycleSubtitle => "cycle_subtitle",
            Self::Settings => "settings",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::PlayPause => "Play / Pause",
            Self::SeekBack => "Seek Back (-5s)",
            Self::SeekForward => "Seek Forward (+5s)",
            Self::SeekBackLong => "Seek Back (-30s)",
            Self::SeekForwardLong => "Seek Forward (+30s)",
            Self::VolumeUp => "Volume Up (+5%)",
            Self::VolumeDown => "Volume Down (-5%)",
            Self::Mute => "Mute / Unmute",
            Self::Fullscreen => "Toggle Fullscreen",
            Self::Playlist => "Toggle Playlist",
            Self::Library => "Toggle Library",
            Self::NextItem => "Next Item",
            Self::PrevItem => "Previous Item",
            Self::CycleAudio => "Cycle Audio Track",
            Self::CycleSubtitle => "Cycle Subtitle Track",
            Self::Settings => "Open Settings",
        }
    }

    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.id() == id)
    }
}

/// Persistent user-customizable keyboard shortcuts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct KeyBindings {
    pub play_pause: String,
    pub seek_back: String,
    pub seek_forward: String,
    pub seek_back_long: String,
    pub seek_forward_long: String,
    pub volume_up: String,
    pub volume_down: String,
    pub mute: String,
    pub fullscreen: String,
    pub playlist: String,
    pub library: String,
    pub next_item: String,
    pub prev_item: String,
    pub cycle_audio: String,
    pub cycle_subtitle: String,
    pub settings: String,
}

impl Default for KeyBindings {
    fn default() -> Self {
        Self {
            play_pause: "Space".to_string(),
            seek_back: "Left".to_string(),
            seek_forward: "Right".to_string(),
            seek_back_long: "Shift+Left".to_string(),
            seek_forward_long: "Shift+Right".to_string(),
            volume_up: "Up".to_string(),
            volume_down: "Down".to_string(),
            mute: "M".to_string(),
            fullscreen: "F".to_string(),
            playlist: "P".to_string(),
            library: "L".to_string(),
            next_item: "N".to_string(),
            prev_item: "Shift+N".to_string(),
            cycle_audio: "A".to_string(),
            cycle_subtitle: "V".to_string(),
            settings: ",".to_string(),
        }
    }
}

impl KeyBindings {
    pub fn get(&self, action: ShortcutAction) -> &str {
        match action {
            ShortcutAction::PlayPause => &self.play_pause,
            ShortcutAction::SeekBack => &self.seek_back,
            ShortcutAction::SeekForward => &self.seek_forward,
            ShortcutAction::SeekBackLong => &self.seek_back_long,
            ShortcutAction::SeekForwardLong => &self.seek_forward_long,
            ShortcutAction::VolumeUp => &self.volume_up,
            ShortcutAction::VolumeDown => &self.volume_down,
            ShortcutAction::Mute => &self.mute,
            ShortcutAction::Fullscreen => &self.fullscreen,
            ShortcutAction::Playlist => &self.playlist,
            ShortcutAction::Library => &self.library,
            ShortcutAction::NextItem => &self.next_item,
            ShortcutAction::PrevItem => &self.prev_item,
            ShortcutAction::CycleAudio => &self.cycle_audio,
            ShortcutAction::CycleSubtitle => &self.cycle_subtitle,
            ShortcutAction::Settings => &self.settings,
        }
    }

    fn get_mut(&mut self, action: ShortcutAction) -> &mut String {
        match action {
            ShortcutAction::PlayPause => &mut self.play_pause,
            ShortcutAction::SeekBack => &mut self.seek_back,
            ShortcutAction::SeekForward => &mut self.seek_forward,
            ShortcutAction::SeekBackLong => &mut self.seek_back_long,
            ShortcutAction::SeekForwardLong => &mut self.seek_forward_long,
            ShortcutAction::VolumeUp => &mut self.volume_up,
            ShortcutAction::VolumeDown => &mut self.volume_down,
            ShortcutAction::Mute => &mut self.mute,
            ShortcutAction::Fullscreen => &mut self.fullscreen,
            ShortcutAction::Playlist => &mut self.playlist,
            ShortcutAction::Library => &mut self.library,
            ShortcutAction::NextItem => &mut self.next_item,
            ShortcutAction::PrevItem => &mut self.prev_item,
            ShortcutAction::CycleAudio => &mut self.cycle_audio,
            ShortcutAction::CycleSubtitle => &mut self.cycle_subtitle,
            ShortcutAction::Settings => &mut self.settings,
        }
    }

    /// Rebinds `action` to `chord`, clearing any conflicting binding on another action.
    /// Returns the displaced action (if any) so the UI can report it cleanly.
    pub fn rebind(
        &mut self,
        action: ShortcutAction,
        chord: String,
    ) -> Option<ShortcutAction> {
        let mut displaced = None;
        for &other in ShortcutAction::ALL {
            if other != action && self.get(other).eq_ignore_ascii_case(&chord) {
                self.get_mut(other).clear();
                displaced = Some(other);
            }
        }
        *self.get_mut(action) = chord;
        displaced
    }

    /// Matches a normalized chord against configured shortcuts (with PageDown/PageUp
    /// fallback for Next/Previous if those keys are not explicitly bound elsewhere).
    pub fn match_action(&self, chord: &str) -> Option<ShortcutAction> {
        if chord.is_empty() {
            return None;
        }
        for &action in ShortcutAction::ALL {
            let bound = self.get(action);
            if !bound.is_empty() && bound.eq_ignore_ascii_case(chord) {
                return Some(action);
            }
        }
        if chord.eq_ignore_ascii_case("PageDown") {
            return Some(ShortcutAction::NextItem);
        }
        if chord.eq_ignore_ascii_case("PageUp") {
            return Some(ShortcutAction::PrevItem);
        }
        None
    }

    pub fn sanitize(&mut self) {
        let defaults = Self::default();
        let mut seen: Vec<String> = Vec::with_capacity(ShortcutAction::ALL.len());
        for &action in ShortcutAction::ALL {
            let val = self.get_mut(action);
            let trimmed = val.trim().to_string();
            if trimmed.is_empty() {
                *val = String::new();
                continue;
            }
            let valid = is_valid_stored_chord(&trimmed);
            let normalized = if valid {
                trimmed
            } else {
                defaults.get(action).to_string()
            };
            if !normalized.is_empty()
                && seen.iter().any(|s| s.eq_ignore_ascii_case(&normalized))
            {
                *val = String::new();
            } else {
                if !normalized.is_empty() {
                    seen.push(normalized.clone());
                }
                *val = normalized;
            }
        }
    }

    /// Builds the compact shortcut reference footer shown on the Empty State.
    pub fn footer_summary(&self) -> String {
        let entries = [
            (self.play_pause.as_str(), "Play/Pause"),
            (self.fullscreen.as_str(), "Fullscreen"),
            (self.playlist.as_str(), "Playlist"),
            (self.library.as_str(), "Library"),
            (self.settings.as_str(), "Settings"),
        ];
        entries
            .into_iter()
            .filter(|(k, _)| !k.is_empty())
            .map(|(k, label)| format!("{k} {label}"))
            .collect::<Vec<_>>()
            .join("   ·   ")
    }
}

/// Validates a chord loaded from `settings.json` (rejects `Escape`, control/PUA chars,
/// and overlong strings).
fn is_valid_stored_chord(chord: &str) -> bool {
    if chord.is_empty() || chord.len() > 32 {
        return false;
    }
    if chord
        .chars()
        .any(|c| c.is_control() || ('\u{E000}'..='\u{F8FF}').contains(&c))
    {
        return false;
    }
    let parts: Vec<&str> = chord.split('+').collect();
    // Handle trailing literal `+` key like `"+"` or `"Ctrl++"`
    let base = if chord.ends_with("++") || chord == "+" {
        "+"
    } else {
        match parts.last() {
            Some(b) if !b.is_empty() => *b,
            _ => return false,
        }
    };
    !base.eq_ignore_ascii_case("Escape")
}

/// Normalizes a Slint key name + modifier flags into a canonical shortcut chord string
/// (e.g. `"Space"`, `"Left"`, `"Shift+Left"`, `"Ctrl+K"`, `"M"`, `","`).
/// Returns `None` for empty or non-bindable keys like `Escape` or Private-Use special keys.
pub fn normalize_key_chord(key: &str, shift: bool, ctrl: bool, alt: bool) -> Option<String> {
    let raw = key;
    if raw.is_empty() || raw.eq_ignore_ascii_case("Escape") {
        return None;
    }

    let (base, shift_consumed_by_symbol) = match raw {
        " " | "Space" => ("Space".to_string(), false),
        "Left" | "Right" | "Up" | "Down" | "PageUp" | "PageDown" | "Home" | "End" | "Tab"
        | "Enter" | "Backspace" | "Delete" => (raw.to_string(), false),
        _ => {
            let mut chars = raw.chars();
            let first = chars.next()?;
            if chars.next().is_some() {
                // Multi-char named key (e.g. F1..F12)
                if first.eq_ignore_ascii_case(&'f')
                    && raw[1..].chars().all(|c| c.is_ascii_digit())
                    && !raw[1..].is_empty()
                {
                    (raw.to_ascii_uppercase(), false)
                } else {
                    return None;
                }
            } else if ctrl && ('\x01'..='\x1a').contains(&first) {
                // On Windows/winit, Ctrl+A..Z can emit ASCII control codes 0x01..0x1A.
                let letter = ((first as u8) - 1 + b'A') as char;
                (letter.to_string(), false)
            } else if first.is_control()
                || ('\u{E000}'..='\u{F8FF}').contains(&first)
                || !first.is_ascii_graphic()
            {
                return None;
            } else if first.is_ascii_alphabetic() {
                (first.to_ascii_uppercase().to_string(), false)
            } else {
                // Punctuation/symbol like `,`, `.`, `[`, `]`, `?`, `+`:
                // Shift may already be baked into the character (e.g. `?` or `+`), so avoid `Shift+?`.
                let is_shifted_punct = !first.is_ascii_alphanumeric() && shift;
                (first.to_string(), is_shifted_punct)
            }
        }
    };

    let mut parts: Vec<&str> = Vec::new();
    if ctrl {
        parts.push("Ctrl");
    }
    if alt {
        parts.push("Alt");
    }
    if shift && !shift_consumed_by_symbol {
        parts.push("Shift");
    }
    parts.push(&base);
    Some(parts.join("+"))
}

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
    /// Opt-in Discord Rich Presence sharing (disabled by default for privacy).
    pub discord_rpc: bool,
    /// Discord Developer Application ID used when Discord Rich Presence is enabled.
    pub discord_app_id: String,
    /// Currently selected folder in the standalone Library view.
    pub active_library_folder: String,
    /// Optional TMDB v3 API key for online movie/TV metadata & poster scraping.
    /// Local filename + `ffprobe` metadata parsing works even when this is empty.
    pub tmdb_api_key: String,
    /// User-customizable keyboard shortcuts.
    pub keybindings: KeyBindings,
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
            discord_rpc: false,
            discord_app_id: String::new(),
            active_library_folder: String::new(),
            tmdb_api_key: String::new(),
            keybindings: KeyBindings::default(),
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
        self.discord_app_id = self
            .discord_app_id
            .chars()
            .filter(|c| c.is_ascii_digit())
            .take(24)
            .collect();
        self.active_library_folder = self.active_library_folder.trim().to_string();
        self.tmdb_api_key = self.tmdb_api_key.trim().to_string();
        self.keybindings.sanitize();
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
            discord_rpc: true,
            discord_app_id: " 123456789012345678 ".into(),
            active_library_folder: "  D:\\Movies  ".into(),
            tmdb_api_key: "  abc123  ".into(),
            keybindings: KeyBindings::default(),
        };
        s.sanitize();
        assert_eq!(s.hwdec, "auto-safe");
        assert_eq!(s.demuxer_cache_mib, 32);
        assert_eq!(s.hud_hide_ms, 2500);
        assert_eq!(s.library_layout, "tiles");
        assert_eq!(s.theme, "dark");
        assert!(s.discord_rpc);
        assert_eq!(s.discord_app_id, "123456789012345678");

        // Audit regression: cap oversized mixed discord_app_id to 24 ASCII digits
        s.discord_app_id = "id: 1234567890123456789012345678901234567890".into();
        s.sanitize();
        assert_eq!(s.discord_app_id.len(), 24);
        assert!(s.discord_app_id.chars().all(|c| c.is_ascii_digit()));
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

    #[test]
    fn keybindings_normalize_match_rebind_and_deduplicate() {
        assert_eq!(normalize_key_chord(" ", false, false, false).as_deref(), Some("Space"));
        assert_eq!(normalize_key_chord("n", true, false, false).as_deref(), Some("Shift+N"));
        assert_eq!(normalize_key_chord("Left", true, false, false).as_deref(), Some("Shift+Left"));
        assert_eq!(normalize_key_chord("k", false, true, false).as_deref(), Some("Ctrl+K"));
        assert_eq!(normalize_key_chord("Escape", false, false, false), None);

        let mut kb = KeyBindings::default();
        assert_eq!(kb.match_action("Space"), Some(ShortcutAction::PlayPause));
        assert_eq!(kb.match_action("Shift+N"), Some(ShortcutAction::PrevItem));
        assert_eq!(kb.match_action("PageDown"), Some(ShortcutAction::NextItem));

        // Rebinding PlayPause to "F" clears Fullscreen cleanly (no duplicate binding)
        let displaced = kb.rebind(ShortcutAction::PlayPause, "F".into());
        assert_eq!(displaced, Some(ShortcutAction::Fullscreen));
        assert_eq!(kb.match_action("F"), Some(ShortcutAction::PlayPause));
        assert_eq!(kb.fullscreen, "");
        assert_eq!(kb.match_action("Space"), None);

        // Audit regressions: PUA special keys rejected, Windows Ctrl+A..Z control codes decoded,
        // and sanitize rejects Escape/PUA and deduplicates conflicting bindings from JSON.
        assert_eq!(normalize_key_chord("\u{F727}", false, false, false), None);
        assert_eq!(
            normalize_key_chord("\x0b", false, true, false).as_deref(),
            Some("Ctrl+K")
        );
        assert_eq!(
            normalize_key_chord("\x01", true, true, false).as_deref(),
            Some("Ctrl+Shift+A")
        );
        assert_eq!(normalize_key_chord("\x01", false, false, false), None);

        let mut dirty = KeyBindings {
            play_pause: "Escape".into(),
            fullscreen: "Space".into(),
            mute: "\u{F700}".into(),
            ..KeyBindings::default()
        };
        dirty.sanitize();
        assert_eq!(dirty.play_pause, "Space");
        assert_eq!(dirty.fullscreen, "");
        assert_eq!(dirty.mute, "M");
        assert_eq!(dirty.match_action("pagedown"), Some(ShortcutAction::NextItem));
    }
}
