use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use crate::metadata::{MediaMetadata, clean_folder_title, parse_filename_metadata};
use crate::player::format_hms;
use crate::playlist::{clean_canonical_path, is_supported_video, sort_paths_naturally};
use crate::settings::AppSettings;

/// Filter tabs supported by the standalone poster grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LibraryFilter {
    All,
    ContinueWatching,
    History,
    Unwatched,
}

impl LibraryFilter {
    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::ContinueWatching,
            2 => Self::History,
            3 => Self::Unwatched,
            _ => Self::All,
        }
    }
}

/// A persisted media library entry with scraped metadata and watch history.
#[derive(Debug, Clone)]
pub struct MediaRecord {
    pub path: PathBuf,
    pub filename: String,
    pub display_title: String,
    pub year: Option<u16>,
    pub season: Option<u16>,
    pub episode: Option<u16>,
    pub episode_title: Option<String>,
    pub duration_secs: f64,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub rating: Option<f32>,
    pub overview: Option<String>,
    pub poster_path: Option<PathBuf>,
    pub thumb_path: Option<PathBuf>,
    pub from_tmdb: bool,
    pub file_size: u64,
    pub position_secs: f64,
    pub watched: bool,
    pub last_played_at: Option<i64>,
    pub play_count: u32,
}

impl MediaRecord {
    /// Returns normalized watch progress in `0.0..=1.0`.
    pub fn watch_progress(&self) -> f32 {
        if self.watched {
            return 1.0;
        }
        if self.duration_secs.is_finite()
            && self.position_secs.is_finite()
            && self.duration_secs > 1.0
            && self.position_secs > 0.0
        {
            (self.position_secs / self.duration_secs).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    /// Returns a clean subtitle line for the poster card footer.
    pub fn card_subtitle(&self, filter: LibraryFilter) -> String {
        if !self.watched
            && self.position_secs.is_finite()
            && self.duration_secs.is_finite()
            && self.position_secs > 5.0
            && self.duration_secs > 10.0
        {
            let remaining = (self.duration_secs - self.position_secs).max(0.0);
            return format!(
                "{} left · {}",
                format_short_duration(remaining),
                format_hms(self.position_secs)
            );
        }

        if filter == LibraryFilter::History
            && let Some(ts) = self.last_played_at
        {
            let ago = format_relative_time(ts);
            if self.play_count > 1 {
                return format!("{ago} · {} plays", self.play_count);
            }
            return ago;
        }

        let mut parts = Vec::new();
        if let (Some(s), Some(e)) = (self.season, self.episode) {
            parts.push(format!("S{s:02}E{e:02}"));
        }
        if let Some(ep_title) = self.episode_title.as_deref().map(str::trim)
            && !ep_title.is_empty()
        {
            parts.push(ep_title.to_string());
        } else {
            if let Some(y) = self.year {
                parts.push(y.to_string());
            }
            if let Some(res) = &self.resolution {
                parts.push(res.clone());
            }
            if let Some(vc) = &self.video_codec {
                parts.push(vc.clone());
            }
        }
        if parts.is_empty() && self.duration_secs > 0.0 {
            parts.push(format_hms(self.duration_secs));
        }
        parts.join(" · ")
    }

    /// Returns a top-left corner badge (`★ 7.7`, `4K`, `1080p`, etc.) if available.
    pub fn badge_text(&self) -> String {
        if let Some(r) = self.rating
            && r > 0.0
        {
            return format!("★ {r:.1}");
        }
        if let Some(res) = &self.resolution {
            return res.clone();
        }
        String::new()
    }

    /// Returns formatted duration (`HH:MM:SS`) or `—` when unknown.
    pub fn duration_text(&self) -> String {
        if self.duration_secs.is_finite() && self.duration_secs > 0.0 {
            format_hms(self.duration_secs)
        } else {
            "—".to_string()
        }
    }

    /// Returns formatted file size (e.g. `"348.2 MB"`, `"1.4 GB"`) or empty string when unknown.
    pub fn size_text(&self) -> String {
        if self.file_size > 0 {
            format_media_size(self.file_size)
        } else {
            String::new()
        }
    }

    /// Returns the trimmed episode title if known, or an empty string.
    pub fn episode_title_text(&self) -> String {
        self.episode_title
            .as_deref()
            .map(str::trim)
            .unwrap_or("")
            .to_string()
    }

    /// Returns compact episode or release-year tag (`"S01E39"`, `"2021"`, or empty string).
    pub fn episode_tag(&self) -> String {
        if let (Some(s), Some(e)) = (self.season, self.episode) {
            format!("S{s:02}E{e:02}")
        } else if let Some(y) = self.year {
            y.to_string()
        } else {
            String::new()
        }
    }

    /// Returns technical/release specs for Details and Content views.
    pub fn specs_text(&self) -> String {
        let mut parts = Vec::new();
        if let (Some(s), Some(e)) = (self.season, self.episode) {
            parts.push(format!("S{s:02}E{e:02}"));
        }
        if let Some(y) = self.year {
            parts.push(y.to_string());
        }
        if let Some(res) = &self.resolution {
            parts.push(res.clone());
        }
        if let Some(vc) = &self.video_codec {
            parts.push(vc.clone());
        }
        if let Some(ac) = &self.audio_codec {
            parts.push(ac.clone());
        }
        parts.join(" · ")
    }

    /// Returns concise watch status text for List, Details, and Content layouts.
    pub fn status_text(&self) -> String {
        if !self.watched
            && self.position_secs.is_finite()
            && self.duration_secs.is_finite()
            && self.position_secs > 5.0
            && self.duration_secs > 10.0
        {
            let remaining = (self.duration_secs - self.position_secs).max(0.0);
            return format!("{} left", format_short_duration(remaining));
        }
        if self.watched {
            if self.play_count > 1 {
                return format!("Watched · {} plays", self.play_count);
            }
            return "Watched".to_string();
        }
        if let Some(ts) = self.last_played_at {
            return format_relative_time(ts);
        }
        "Unwatched".to_string()
    }

    /// Returns TMDB synopsis if available, or a clean folder + filename fallback for Content view.
    pub fn content_overview(&self) -> String {
        if let Some(ov) = &self.overview {
            let trimmed = ov.trim();
            if !trimmed.is_empty() {
                return trimmed.to_string();
            }
        }
        let parent_name = self
            .path
            .parent()
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().into_owned());
        match parent_name {
            Some(folder) if !folder.is_empty() => format!("{folder} · {}", self.filename),
            _ => self.filename.clone(),
        }
    }

    /// Returns the preferred artwork file on disk (TMDB poster first, then video thumbnail).
    pub fn artwork_path(&self) -> Option<&Path> {
        if let Some(p) = self.poster_path.as_deref()
            && p.is_file()
        {
            return Some(p);
        }
        if let Some(t) = self.thumb_path.as_deref()
            && t.is_file()
        {
            return Some(t);
        }
        None
    }

    pub fn to_metadata(&self) -> MediaMetadata {
        MediaMetadata {
            display_title: self.display_title.clone(),
            year: self.year,
            season: self.season,
            episode: self.episode,
            episode_title: self.episode_title.clone(),
            duration_secs: (self.duration_secs > 0.0).then_some(self.duration_secs),
            resolution: self.resolution.clone(),
            video_codec: self.video_codec.clone(),
            audio_codec: self.audio_codec.clone(),
            rating: self.rating,
            overview: self.overview.clone(),
            poster_path: self.poster_path.clone(),
            from_tmdb: self.from_tmdb,
        }
    }
}

/// Summary counts for the Settings & Library UI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LibraryStats {
    pub total_items: usize,
    pub watched_items: usize,
    pub in_progress_items: usize,
    pub folder_count: usize,
}

/// Per-season rollup for TV / anime folders so episodes group automatically into seasons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeasonSummary {
    pub season: u16,
    pub total_episodes: usize,
    pub watched_episodes: usize,
    pub in_progress_episodes: usize,
}

impl SeasonSummary {
    pub fn label(&self) -> String {
        season_display_label(self.season)
    }

    pub fn count_label(&self) -> String {
        format!("{}/{}", self.watched_episodes, self.total_episodes)
    }

    pub fn progress(&self) -> f32 {
        if self.total_episodes > 0 {
            (self.watched_episodes as f32 / self.total_episodes as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    pub fn completed(&self) -> bool {
        self.total_episodes > 0 && self.watched_episodes >= self.total_episodes
    }
}

pub fn season_display_label(season: u16) -> String {
    if season == 0 {
        "Specials".to_string()
    } else {
        format!("Season {season}")
    }
}

/// Folder-level hero summary banner data and 1-click next-up target.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct FolderHeroSummary {
    pub folder_title: String,
    pub total_items: usize,
    pub watched_items: usize,
    pub total_duration_secs: f64,
    pub total_bytes: u64,
    pub next_up_path: Option<PathBuf>,
    pub next_up_label: String,
}

impl FolderHeroSummary {
    /// Returns normalized folder completion progress in `0.0..=1.0`.
    pub fn watch_progress(&self) -> f32 {
        if self.total_items > 0 {
            (self.watched_items as f32 / self.total_items as f32).clamp(0.0, 1.0)
        } else {
            0.0
        }
    }

    /// Formats the hero stats summary (e.g. `"42 videos · 0 / 42 watched · 16h 12m · 14.8 GB"`),
    /// omitting duration and size segments when 0.
    pub fn stats_line(&self) -> String {
        let video_word = if self.total_items == 1 {
            "video"
        } else {
            "videos"
        };
        let mut parts = vec![
            format!("{} {video_word}", self.total_items),
            format!("{} / {} watched", self.watched_items, self.total_items),
        ];
        if self.total_duration_secs.is_finite() && self.total_duration_secs > 0.0 {
            parts.push(format_hero_duration(self.total_duration_secs));
        }
        if self.total_bytes > 0 {
            parts.push(format_media_size(self.total_bytes));
        }
        parts.join(" · ")
    }
}

/// SQLite-backed local media library and persistent watch history store.
pub struct LibraryDb {
    conn: Connection,
}

impl LibraryDb {
    /// Opens (or creates) the persistent SQLite database in the OS local data directory.
    pub fn open() -> Result<Self, String> {
        let db_path = AppSettings::library_db_path();
        if let Some(parent) = db_path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create library data dir: {e}"))?;
        }
        let conn = Connection::open(&db_path)
            .map_err(|e| format!("failed to open {}: {e}", db_path.display()))?;
        Self::init_connection(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self, String> {
        conn.execute_batch(
            "PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;

             CREATE TABLE IF NOT EXISTS library_folders (
                 id       INTEGER PRIMARY KEY AUTOINCREMENT,
                 path     TEXT NOT NULL UNIQUE,
                 added_at INTEGER NOT NULL
             );

             CREATE TABLE IF NOT EXISTS media_items (
                 id             INTEGER PRIMARY KEY AUTOINCREMENT,
                 path           TEXT NOT NULL UNIQUE,
                 folder_path    TEXT NOT NULL DEFAULT '',
                 filename       TEXT NOT NULL,
                 display_title  TEXT NOT NULL,
                 year           INTEGER,
                 season         INTEGER,
                 episode        INTEGER,
                 episode_title  TEXT,
                 duration_secs  REAL NOT NULL DEFAULT 0.0,
                 resolution     TEXT,
                 video_codec    TEXT,
                 audio_codec    TEXT,
                 rating         REAL,
                 overview       TEXT,
                 poster_path    TEXT,
                 thumb_path     TEXT,
                 from_tmdb      INTEGER NOT NULL DEFAULT 0,
                 file_size      INTEGER NOT NULL DEFAULT 0,
                 mtime          INTEGER NOT NULL DEFAULT 0,
                 position_secs  REAL NOT NULL DEFAULT 0.0,
                 watched        INTEGER NOT NULL DEFAULT 0,
                 last_played_at INTEGER,
                 play_count     INTEGER NOT NULL DEFAULT 0,
                 added_at       INTEGER NOT NULL
             );

             CREATE INDEX IF NOT EXISTS idx_media_folder ON media_items(folder_path);
             CREATE INDEX IF NOT EXISTS idx_media_folder_season ON media_items(folder_path, season, episode);
             CREATE INDEX IF NOT EXISTS idx_media_last_played ON media_items(last_played_at DESC);
             CREATE INDEX IF NOT EXISTS idx_media_title ON media_items(display_title COLLATE NOCASE);",
        )
        .map_err(|e| format!("failed to initialize SQLite schema: {e}"))?;

        // Idempotent schema migration for pre-v0.1.x databases missing `episode_title`.
        let has_episode_title: bool = {
            let mut stmt = conn
                .prepare("PRAGMA table_info(media_items)")
                .map_err(|e| format!("failed to inspect media_items columns: {e}"))?;
            let cols = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| format!("failed to read media_items columns: {e}"))?;
            cols.flatten().any(|name| name == "episode_title")
        };
        if !has_episode_title {
            conn.execute("ALTER TABLE media_items ADD COLUMN episode_title TEXT", [])
                .map_err(|e| format!("failed to add episode_title column: {e}"))?;
        }

        // Normalize any legacy Windows verbatim `\\?\` paths stored prior to clean_canonical_path.
        #[cfg(target_os = "windows")]
        if let Err(err) = conn.execute_batch(
            "UPDATE OR IGNORE media_items
             SET path = substr(path, 5)
             WHERE path LIKE '\\\\?\\%' AND path NOT LIKE '\\\\?\\UNC\\%';
             UPDATE media_items
             SET folder_path = substr(folder_path, 5)
             WHERE folder_path LIKE '\\\\?\\%' AND folder_path NOT LIKE '\\\\?\\UNC\\%';
             UPDATE OR IGNORE library_folders
             SET path = substr(path, 5)
             WHERE path LIKE '\\\\?\\%' AND path NOT LIKE '\\\\?\\UNC\\%';",
        ) {
            eprintln!("[vuly][library] path migration warning: {err}");
        }

        let mut db = Self { conn };
        if let Err(err) = db.cleanup_legacy_display_titles() {
            eprintln!("[vuly][library] title cleanup warning: {err}");
        }
        Ok(db)
    }

    /// Re-parses non-TMDB rows whose stored `display_title` contains trailing/leading dash
    /// remnants, bracketed release tags, or missing episode/season fields from older schemas.
    fn cleanup_legacy_display_titles(&mut self) -> Result<(), String> {
        struct LegacyRow {
            id: i64,
            path: String,
            display_title: String,
            season: Option<i64>,
            episode: Option<i64>,
            episode_title: Option<String>,
        }

        let candidates: Vec<LegacyRow> = {
            let mut stmt = self
                .conn
                .prepare(
                    "SELECT id, path, display_title, season, episode, episode_title
                     FROM media_items
                     WHERE from_tmdb = 0
                       AND (display_title LIKE '%-'
                            OR display_title LIKE '%–'
                            OR display_title LIKE '%—'
                            OR display_title LIKE '-%'
                            OR display_title LIKE '–%'
                            OR display_title LIKE '—%'
                            OR display_title LIKE '%[%'
                            OR filename LIKE '%[%'
                            OR season IS NULL
                            OR episode IS NULL
                            OR episode_title IS NULL)",
                )
                .map_err(|e| format!("failed to prepare title cleanup query: {e}"))?;
            let rows = stmt
                .query_map([], |row| {
                    Ok(LegacyRow {
                        id: row.get(0)?,
                        path: row.get(1)?,
                        display_title: row.get(2)?,
                        season: row.get(3)?,
                        episode: row.get(4)?,
                        episode_title: row.get(5)?,
                    })
                })
                .map_err(|e| format!("failed to query dirty titles: {e}"))?;
            rows.flatten().collect()
        };

        let mut updates = Vec::new();
        for row in candidates {
            let parsed = parse_filename_metadata(Path::new(&row.path));
            let title_changed =
                !parsed.display_title.is_empty() && parsed.display_title != row.display_title;
            let season_changed =
                parsed.season.is_some() && row.season != parsed.season.map(i64::from);
            let episode_changed =
                parsed.episode.is_some() && row.episode != parsed.episode.map(i64::from);
            let fills_episode_title =
                row.episode_title.is_none() && parsed.episode_title.is_some();
            if title_changed || season_changed || episode_changed || fills_episode_title {
                updates.push((row.id, parsed));
            }
        }
        if updates.is_empty() {
            return Ok(());
        }

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("failed to start title cleanup tx: {e}"))?;
        {
            let mut update_stmt = tx
                .prepare(
                    "UPDATE media_items SET
                         display_title = ?2,
                         year = COALESCE(year, ?3),
                         season = COALESCE(?4, season),
                         episode = COALESCE(?5, episode),
                         episode_title = COALESCE(episode_title, ?6),
                         resolution = COALESCE(resolution, ?7),
                         video_codec = COALESCE(video_codec, ?8)
                     WHERE id = ?1 AND from_tmdb = 0",
                )
                .map_err(|e| format!("failed to prepare title cleanup update: {e}"))?;
            for (id, parsed) in updates {
                update_stmt
                    .execute(params![
                        id,
                        parsed.display_title,
                        parsed.year.map(i64::from),
                        parsed.season.map(i64::from),
                        parsed.episode.map(i64::from),
                        parsed.episode_title,
                        parsed.resolution,
                        parsed.video_codec,
                    ])
                    .map_err(|e| format!("failed to clean title for id {id}: {e}"))?;
            }
        }
        tx.commit()
            .map_err(|e| format!("failed to commit title cleanup tx: {e}"))?;
        Ok(())
    }

    /// Registers a folder in the library and recursively scans it for supported video files.
    /// Returns the number of discovered video files in that folder.
    pub fn add_folder(&mut self, dir: &Path) -> Result<usize, String> {
        if !dir.is_dir() {
            return Err(format!("not a directory: {}", dir.display()));
        }
        let canon_dir = normalize_path(dir);
        let dir_str = path_key(&canon_dir);
        let now = unix_now();

        self.conn
            .execute(
                "INSERT OR IGNORE INTO library_folders (path, added_at) VALUES (?1, ?2)",
                params![dir_str, now],
            )
            .map_err(|e| format!("failed to register folder: {e}"))?;

        self.scan_folder_into_db(&canon_dir)
    }

    /// Removes a registered folder and its indexed `media_items` from the library.
    pub fn remove_folder(&mut self, dir: &Path) -> Result<(), String> {
        let canon_dir = normalize_path(dir);
        let dir_str = path_key(&canon_dir);

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("failed to start remove_folder tx: {e}"))?;
        tx.execute(
            "DELETE FROM media_items WHERE folder_path = ?1",
            params![dir_str],
        )
        .map_err(|e| format!("failed to delete folder items: {e}"))?;
        tx.execute(
            "DELETE FROM library_folders WHERE path = ?1",
            params![dir_str],
        )
        .map_err(|e| format!("failed to delete folder record: {e}"))?;
        tx.commit()
            .map_err(|e| format!("failed to commit remove_folder tx: {e}"))?;
        Ok(())
    }

    /// Lists all registered library folders in insertion order.
    pub fn list_folders(&self) -> Result<Vec<PathBuf>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT path FROM library_folders ORDER BY added_at ASC")
            .map_err(|e| format!("failed to prepare list_folders: {e}"))?;
        let rows = stmt
            .query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| format!("failed to query folders: {e}"))?;

        let mut out = Vec::new();
        for row in rows.flatten() {
            out.push(PathBuf::from(row));
        }
        Ok(out)
    }

    /// Re-scans all registered library folders, adding newly found videos and pruning
    /// entries whose files no longer exist on disk.
    pub fn rescan_all_folders(&mut self) -> Result<usize, String> {
        let folders = self.list_folders()?;
        let mut total = 0usize;
        for folder in folders {
            if folder.is_dir() {
                total += self.scan_folder_into_db(&folder)?;
            }
        }
        Ok(total)
    }

    fn scan_folder_into_db(&mut self, canon_dir: &Path) -> Result<usize, String> {
        let dir_str = path_key(canon_dir);
        let mut files = Vec::new();
        collect_videos_recursive(canon_dir, &mut files, 0);
        sort_paths_naturally(&mut files);

        let now = unix_now();
        let mut seen_keys = HashSet::with_capacity(files.len());

        let tx = self
            .conn
            .transaction()
            .map_err(|e| format!("failed to start scan tx: {e}"))?;

        for path in &files {
            let canon_file = normalize_path(path);
            let key = path_key(&canon_file);
            seen_keys.insert(key.clone());

            let (file_size, mtime) = file_stat(&canon_file);
            let filename = canon_file
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| key.clone());
            let parsed = parse_filename_metadata(&canon_file);
            let display_title = if parsed.display_title.is_empty() {
                filename.clone()
            } else {
                parsed.display_title
            };

            tx.execute(
                "INSERT INTO media_items (
                     path, folder_path, filename, display_title, year, season, episode,
                     episode_title, resolution, video_codec, file_size, mtime, added_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
                 ON CONFLICT(path) DO UPDATE SET
                     folder_path = excluded.folder_path,
                     filename = excluded.filename,
                     display_title = CASE WHEN from_tmdb = 0 THEN excluded.display_title ELSE display_title END,
                     year = COALESCE(year, excluded.year),
                     season = CASE WHEN from_tmdb = 0 THEN COALESCE(excluded.season, season) ELSE COALESCE(season, excluded.season) END,
                     episode = CASE WHEN from_tmdb = 0 THEN COALESCE(excluded.episode, episode) ELSE COALESCE(episode, excluded.episode) END,
                     episode_title = CASE WHEN from_tmdb = 0 THEN COALESCE(episode_title, excluded.episode_title) ELSE episode_title END,
                     resolution = COALESCE(resolution, excluded.resolution),
                     video_codec = COALESCE(video_codec, excluded.video_codec),
                     file_size = excluded.file_size,
                     mtime = excluded.mtime",
                params![
                    key,
                    dir_str,
                    filename,
                    display_title,
                    parsed.year.map(i64::from),
                    parsed.season.map(i64::from),
                    parsed.episode.map(i64::from),
                    parsed.episode_title,
                    parsed.resolution,
                    parsed.video_codec,
                    file_size,
                    mtime,
                    now,
                ],
            )
            .map_err(|e| format!("failed to upsert {}: {e}", canon_file.display()))?;
        }

        // Prune items from this folder that were deleted from disk.
        let existing_paths: Vec<String> = {
            let mut stmt = tx
                .prepare("SELECT path FROM media_items WHERE folder_path = ?1")
                .map_err(|e| format!("failed to query folder items: {e}"))?;
            let rows = stmt
                .query_map(params![dir_str], |row| row.get::<_, String>(0))
                .map_err(|e| format!("failed to read folder items: {e}"))?;
            rows.flatten().collect()
        };

        for old_path in existing_paths {
            if !seen_keys.contains(&old_path) {
                tx.execute("DELETE FROM media_items WHERE path = ?1", params![old_path])
                    .map_err(|e| format!("failed to prune missing item: {e}"))?;
            }
        }

        tx.commit()
            .map_err(|e| format!("failed to commit scan tx: {e}"))?;

        Ok(files.len())
    }

    /// Ensures any played file (even outside registered library folders) exists in
    /// `media_items` so its watch history and metadata persist cleanly.
    pub fn ensure_file(&self, path: &Path) -> Result<(), String> {
        let canon = normalize_path(path);
        let key = path_key(&canon);
        let (file_size, mtime) = file_stat(&canon);
        let filename = canon
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| key.clone());
        let parsed = parse_filename_metadata(&canon);
        let display_title = if parsed.display_title.is_empty() {
            filename.clone()
        } else {
            parsed.display_title
        };
        let now = unix_now();

        self.conn
            .execute(
                "INSERT OR IGNORE INTO media_items (
                     path, folder_path, filename, display_title, year, season, episode,
                     episode_title, resolution, video_codec, file_size, mtime, added_at
                 ) VALUES (?1, '', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                params![
                    key,
                    filename,
                    display_title,
                    parsed.year.map(i64::from),
                    parsed.season.map(i64::from),
                    parsed.episode.map(i64::from),
                    parsed.episode_title,
                    parsed.resolution,
                    parsed.video_codec,
                    file_size,
                    mtime,
                    now,
                ],
            )
            .map_err(|e| format!("failed to ensure media item: {e}"))?;
        Ok(())
    }

    /// Persists scraped metadata (from `ffprobe` / TMDB) and cached thumbnail path.
    pub fn update_enrichment(
        &self,
        path: &Path,
        meta: &MediaMetadata,
        thumb_path: Option<&Path>,
    ) -> Result<(), String> {
        self.ensure_file(path)?;
        let key = path_key(&normalize_path(path));
        let poster_str = meta
            .poster_path
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned());
        let thumb_str = thumb_path.map(|p| p.to_string_lossy().into_owned());

        self.conn
            .execute(
                "UPDATE media_items SET
                     display_title = CASE WHEN ?2 != '' AND (from_tmdb = 0 OR ?14 != 0) THEN ?2 ELSE display_title END,
                     year = COALESCE(?3, year),
                     season = COALESCE(?4, season),
                     episode = COALESCE(?5, episode),
                     episode_title = CASE WHEN ?15 IS NOT NULL AND ?15 != '' AND (from_tmdb = 0 OR ?14 != 0) THEN ?15 ELSE episode_title END,
                     duration_secs = CASE WHEN ?6 > 0.0 THEN ?6 ELSE duration_secs END,
                     resolution = COALESCE(?7, resolution),
                     video_codec = COALESCE(?8, video_codec),
                     audio_codec = COALESCE(?9, audio_codec),
                     rating = COALESCE(?10, rating),
                     overview = CASE WHEN ?11 IS NOT NULL AND ?11 != '' AND (from_tmdb = 0 OR ?14 != 0) THEN ?11 ELSE overview END,
                     poster_path = COALESCE(?12, poster_path),
                     thumb_path = COALESCE(?13, thumb_path),
                     from_tmdb = CASE WHEN ?14 != 0 THEN 1 ELSE from_tmdb END
                 WHERE path = ?1",
                params![
                    key,
                    meta.display_title,
                    meta.year.map(i64::from),
                    meta.season.map(i64::from),
                    meta.episode.map(i64::from),
                    meta.duration_secs
                        .filter(|d| d.is_finite() && *d > 0.0)
                        .unwrap_or(0.0),
                    meta.resolution,
                    meta.video_codec,
                    meta.audio_codec,
                    meta.rating.map(f64::from),
                    meta.overview,
                    poster_str,
                    thumb_str,
                    i64::from(meta.from_tmdb),
                    meta.episode_title,
                ],
            )
            .map_err(|e| format!("failed to update enrichment: {e}"))?;
        Ok(())
    }

    /// Records the start of playback (incrementing `play_count` and setting `last_played_at`)
    /// and returns the saved resume timestamp in seconds (or `0.0` if watched or near start).
    pub fn record_play_start(&self, path: &Path) -> Result<f64, String> {
        self.ensure_file(path)?;
        let key = path_key(&normalize_path(path));
        let now = unix_now();

        let resume: Option<(f64, i64)> = self
            .conn
            .query_row(
                "SELECT position_secs, watched FROM media_items WHERE path = ?1",
                params![key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|e| format!("failed to read resume state: {e}"))?;

        self.conn
            .execute(
                "UPDATE media_items
                 SET last_played_at = ?2, play_count = play_count + 1
                 WHERE path = ?1",
                params![key, now],
            )
            .map_err(|e| format!("failed to update play count: {e}"))?;

        let resume_secs = match resume {
            Some((pos, 0)) if pos > 5.0 => pos,
            _ => 0.0,
        };
        Ok(resume_secs)
    }

    /// Persists live playback position and marks the item watched once >= 92% complete.
    pub fn save_watch_progress(
        &self,
        path: &Path,
        position_secs: f64,
        duration_secs: f64,
    ) -> Result<(), String> {
        if !duration_secs.is_finite() || duration_secs <= 0.0 || !position_secs.is_finite() {
            return Ok(());
        }
        self.ensure_file(path)?;
        let key = path_key(&normalize_path(path));
        let now = unix_now();

        let completed = duration_secs > 15.0 && (position_secs / duration_secs) >= 0.92;
        let active_rewatch = !completed && position_secs > 10.0;
        let stored_pos = if completed {
            0.0
        } else {
            position_secs.clamp(0.0, duration_secs)
        };
        // 1 = mark watched, 0 = mark unwatched (mid-rewatch), -1 = preserve existing flag (<= 10s)
        let watched_action: i64 = if completed {
            1
        } else if active_rewatch {
            0
        } else {
            -1
        };

        self.conn
            .execute(
                "UPDATE media_items SET
                     duration_secs = ?2,
                     position_secs = ?3,
                     watched = CASE
                         WHEN ?4 = 1 THEN 1
                         WHEN ?4 = 0 THEN 0
                         ELSE watched
                     END,
                     last_played_at = ?5
                 WHERE path = ?1",
                params![key, duration_secs, stored_pos, watched_action, now],
            )
            .map_err(|e| format!("failed to save watch progress: {e}"))?;
        Ok(())
    }

    /// Explicitly marks an item as watched (resetting saved resume position to 0) or unwatched.
    pub fn mark_watched(&self, path: &Path, watched: bool) -> Result<(), String> {
        self.ensure_file(path)?;
        let key = path_key(&normalize_path(path));
        let now = unix_now();
        self.conn
            .execute(
                "UPDATE media_items SET
                     watched = ?2,
                     position_secs = CASE WHEN ?2 = 1 THEN 0.0 ELSE position_secs END,
                     last_played_at = COALESCE(last_played_at, ?3)
                 WHERE path = ?1",
                params![key, i64::from(watched), now],
            )
            .map_err(|e| format!("failed to mark watched: {e}"))?;
        Ok(())
    }

    /// Clears all watch progress, watched flags, and play timestamps while preserving
    /// indexed library folders and metadata.
    pub fn clear_watch_history(&self) -> Result<usize, String> {
        self.conn
            .execute(
                "UPDATE media_items
                 SET position_secs = 0.0, watched = 0, last_played_at = NULL, play_count = 0",
                [],
            )
            .map_err(|e| format!("failed to clear watch history: {e}"))
    }

    /// Clears stored `poster_path` and `thumb_path` references after cache deletion.
    pub fn clear_cached_artwork_paths(&self) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE media_items SET poster_path = NULL, thumb_path = NULL, from_tmdb = 0",
                [],
            )
            .map_err(|e| format!("failed to clear artwork paths: {e}"))?;
        Ok(())
    }

    /// Lists detected seasons inside a registered folder along with per-season progress counts.
    /// Regular seasons (`1, 2, ...`) appear in ascending order, followed by `Specials` (`0`).
    pub fn list_seasons(&self, folder: &Path) -> Vec<SeasonSummary> {
        let fk = path_key(&normalize_path(folder));
        let Ok(mut stmt) = self.conn.prepare(
            "SELECT
                 season,
                 COUNT(*),
                 COALESCE(SUM(CASE WHEN watched = 1 THEN 1 ELSE 0 END), 0),
                 COALESCE(SUM(CASE WHEN watched = 0 AND position_secs > 5.0 THEN 1 ELSE 0 END), 0)
             FROM media_items
             WHERE folder_path != '' AND folder_path = ?1 AND season IS NOT NULL
             GROUP BY season
             ORDER BY CASE WHEN season = 0 THEN 1 ELSE 0 END ASC, season ASC",
        ) else {
            return Vec::new();
        };

        let Ok(rows) = stmt.query_map(params![fk], |row| {
            Ok(SeasonSummary {
                season: row.get::<_, i64>(0)?.max(0) as u16,
                total_episodes: row.get::<_, i64>(1)?.max(0) as usize,
                watched_episodes: row.get::<_, i64>(2)?.max(0) as usize,
                in_progress_episodes: row.get::<_, i64>(3)?.max(0) as usize,
            })
        }) else {
            return Vec::new();
        };
        rows.flatten().collect()
    }

    /// Queries the SQLite library with the selected filter tab, search query, optional
    /// active folder scope, and optional season filter. One-off files opened outside
    /// registered folders (`folder_path = ''`) are excluded while retaining watch history.
    pub fn query(
        &self,
        filter: LibraryFilter,
        search: &str,
        folder_filter: Option<&Path>,
        season_filter: Option<u16>,
    ) -> Result<Vec<MediaRecord>, String> {
        let search_trimmed = search.trim();
        let like_pattern = format!("%{}%", escape_like_pattern(search_trimmed));
        let has_search = !search_trimmed.is_empty();
        let folder_key = folder_filter.map(|p| path_key(&normalize_path(p)));

        let filter_clause = match filter {
            LibraryFilter::All => "folder_path != ''",
            LibraryFilter::ContinueWatching => {
                "folder_path != '' AND watched = 0 AND position_secs > 5.0"
            }
            LibraryFilter::History => "folder_path != '' AND last_played_at IS NOT NULL",
            LibraryFilter::Unwatched => "folder_path != '' AND watched = 0",
        };

        let order_clause = match filter {
            LibraryFilter::ContinueWatching | LibraryFilter::History => {
                "ORDER BY last_played_at DESC, display_title COLLATE NOCASE ASC"
            }
            LibraryFilter::All | LibraryFilter::Unwatched if season_filter.is_some() => {
                "ORDER BY season ASC, episode ASC, display_title COLLATE NOCASE ASC"
            }
            LibraryFilter::All | LibraryFilter::Unwatched => {
                "ORDER BY display_title COLLATE NOCASE ASC, season ASC, episode ASC"
            }
        };

        let mut clauses = vec![filter_clause.to_string()];
        let mut bound: Vec<Value> = Vec::new();

        if let Some(fk) = folder_key {
            bound.push(Value::Text(fk));
            clauses.push(format!("folder_path = ?{}", bound.len()));
        }
        if let Some(season) = season_filter {
            bound.push(Value::Integer(i64::from(season)));
            clauses.push(format!("season = ?{}", bound.len()));
        }
        if has_search {
            bound.push(Value::Text(like_pattern));
            let p = bound.len();
            clauses.push(format!(
                "(display_title LIKE ?{p} ESCAPE '\\' COLLATE NOCASE
                  OR COALESCE(episode_title, '') LIKE ?{p} ESCAPE '\\' COLLATE NOCASE
                  OR COALESCE(overview, '') LIKE ?{p} ESCAPE '\\' COLLATE NOCASE
                  OR filename LIKE ?{p} ESCAPE '\\' COLLATE NOCASE
                  OR CAST(COALESCE(year, '') AS TEXT) LIKE ?{p} ESCAPE '\\'
                  OR COALESCE(video_codec, '') LIKE ?{p} ESCAPE '\\' COLLATE NOCASE
                  OR COALESCE(resolution, '') LIKE ?{p} ESCAPE '\\' COLLATE NOCASE)"
            ));
        }

        let sql = format!(
            "SELECT path, filename, display_title, year, season, episode, episode_title,
                    duration_secs, resolution, video_codec, audio_codec,
                    rating, overview, poster_path, thumb_path, from_tmdb,
                    file_size, position_secs, watched, last_played_at, play_count
             FROM media_items
             WHERE {}
             {order_clause}",
            clauses.join(" AND ")
        );

        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("failed to prepare library query: {e}"))?;

        let rows = stmt
            .query_map(params_from_iter(bound), map_media_row)
            .map_err(|e| format!("failed to run library query: {e}"))?;

        let mut records: Vec<MediaRecord> = rows.flatten().collect();

        // Apply natural title / episode ordering for All / Unwatched so "Ep 2" precedes "Ep 10".
        if matches!(filter, LibraryFilter::All | LibraryFilter::Unwatched) {
            if season_filter.is_some() {
                records.sort_by(|a, b| {
                    a.season
                        .cmp(&b.season)
                        .then_with(|| a.episode.cmp(&b.episode))
                        .then_with(|| {
                            natord::compare(
                                &a.display_title.to_lowercase(),
                                &b.display_title.to_lowercase(),
                            )
                        })
                        .then_with(|| natord::compare(&a.filename, &b.filename))
                });
            } else {
                records.sort_by(|a, b| {
                    natord::compare(
                        &a.display_title.to_lowercase(),
                        &b.display_title.to_lowercase(),
                    )
                    .then_with(|| a.season.cmp(&b.season))
                    .then_with(|| a.episode.cmp(&b.episode))
                    .then_with(|| natord::compare(&a.filename, &b.filename))
                });
            }
        }

        Ok(records)
    }

    /// Returns aggregate counts for registered library folders (excluding standalone played files).
    pub fn stats(&self) -> LibraryStats {
        self.stats_for_folder(None)
    }

    /// Returns aggregate counts scoped to `folder_filter` (or all registered folders if `None`).
    pub fn stats_for_folder(&self, folder_filter: Option<&Path>) -> LibraryStats {
        let (total_items, watched_items, in_progress_items): (i64, i64, i64) =
            if let Some(dir) = folder_filter {
                let fk = path_key(&normalize_path(dir));
                self.conn
                    .query_row(
                        "SELECT
                             COUNT(*),
                             COALESCE(SUM(CASE WHEN watched = 1 THEN 1 ELSE 0 END), 0),
                             COALESCE(SUM(CASE WHEN watched = 0 AND position_secs > 5.0 THEN 1 ELSE 0 END), 0)
                         FROM media_items
                         WHERE folder_path != '' AND folder_path = ?1",
                        params![fk],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap_or((0, 0, 0))
            } else {
                self.conn
                    .query_row(
                        "SELECT
                             COUNT(*),
                             COALESCE(SUM(CASE WHEN watched = 1 THEN 1 ELSE 0 END), 0),
                             COALESCE(SUM(CASE WHEN watched = 0 AND position_secs > 5.0 THEN 1 ELSE 0 END), 0)
                         FROM media_items
                         WHERE folder_path != ''",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )
                    .unwrap_or((0, 0, 0))
            };
        let folder_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM library_folders", [], |r| r.get(0))
            .unwrap_or(0);

        LibraryStats {
            total_items: total_items.max(0) as usize,
            watched_items: watched_items.max(0) as usize,
            in_progress_items: in_progress_items.max(0) as usize,
            folder_count: folder_count.max(0) as usize,
        }
    }

    /// Computes folder-level (or season-scoped) totals and picks the 1-click
    /// "Continue / Play Next / Play Again" target.
    pub fn folder_hero(&self, folder: &Path, season_filter: Option<u16>) -> FolderHeroSummary {
        let base_title = clean_folder_title(folder);
        let folder_title = match season_filter {
            Some(s) => format!("{base_title} · {}", season_display_label(s)),
            None => base_title,
        };
        let records = self
            .query(LibraryFilter::All, "", Some(folder), season_filter)
            .unwrap_or_default();

        let total_items = records.len();
        let watched_items = records.iter().filter(|r| r.watched).count();
        let total_duration_secs: f64 = records
            .iter()
            .filter(|r| r.duration_secs.is_finite() && r.duration_secs > 0.0)
            .map(|r| r.duration_secs)
            .sum();
        let total_bytes: u64 = records
            .iter()
            .map(|r| r.file_size)
            .fold(0u64, u64::saturating_add);

        // (a) Most recently played in-progress item (watched = 0 AND position_secs > 5.0)
        let in_progress = records
            .iter()
            .filter(|r| !r.watched && r.position_secs > 5.0)
            .max_by_key(|r| r.last_played_at.unwrap_or(i64::MIN));

        let (next_up_path, next_up_label) = if let Some(rec) = in_progress {
            let label = match (rec.season, rec.episode) {
                (Some(s), Some(e)) => format!("Continue S{s:02}E{e:02}"),
                _ => format!("Continue: {}", rec.display_title),
            };
            (Some(rec.path.clone()), label)
        } else if let Some(rec) = records.iter().find(|r| !r.watched) {
            // (b) First unwatched item in natural order
            let label = match (rec.season, rec.episode) {
                (Some(s), Some(e)) => format!("Play Next: S{s:02}E{e:02}"),
                _ => format!("Play: {}", rec.display_title),
            };
            (Some(rec.path.clone()), label)
        } else if let Some(first) = records.first() {
            // (c) All watched -> first item in natural order
            (Some(first.path.clone()), "Play Again".to_string())
        } else {
            (None, String::new())
        };

        FolderHeroSummary {
            folder_title,
            total_items,
            watched_items,
            total_duration_secs,
            total_bytes,
            next_up_path,
            next_up_label,
        }
    }

    /// Looks up a single media record by path if present in SQLite.
    pub fn get_by_path(&self, path: &Path) -> Option<MediaRecord> {
        let key = path_key(&normalize_path(path));
        self.conn
            .query_row(
                "SELECT path, filename, display_title, year, season, episode, episode_title,
                        duration_secs, resolution, video_codec, audio_codec,
                        rating, overview, poster_path, thumb_path, from_tmdb,
                        file_size, position_secs, watched, last_played_at, play_count
                 FROM media_items WHERE path = ?1",
                params![key],
                map_media_row,
            )
            .optional()
            .ok()
            .flatten()
    }
}

fn map_media_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<MediaRecord> {
    Ok(MediaRecord {
        path: PathBuf::from(row.get::<_, String>(0)?),
        filename: row.get(1)?,
        display_title: row.get(2)?,
        year: row.get::<_, Option<i64>>(3)?.map(|v| v as u16),
        season: row.get::<_, Option<i64>>(4)?.map(|v| v as u16),
        episode: row.get::<_, Option<i64>>(5)?.map(|v| v as u16),
        episode_title: row.get(6)?,
        duration_secs: row.get(7)?,
        resolution: row.get(8)?,
        video_codec: row.get(9)?,
        audio_codec: row.get(10)?,
        rating: row.get::<_, Option<f64>>(11)?.map(|v| v as f32),
        overview: row.get(12)?,
        poster_path: row.get::<_, Option<String>>(13)?.map(PathBuf::from),
        thumb_path: row.get::<_, Option<String>>(14)?.map(PathBuf::from),
        from_tmdb: row.get::<_, i64>(15)? != 0,
        file_size: row.get::<_, i64>(16)?.max(0) as u64,
        position_secs: row.get(17)?,
        watched: row.get::<_, i64>(18)? != 0,
        last_played_at: row.get(19)?,
        play_count: row.get::<_, i64>(20)?.max(0) as u32,
    })
}

fn collect_videos_recursive(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    // Guard against cyclic symlinks or excessively deep trees.
    if depth > 6 {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with('.')
        {
            continue;
        }
        if path.is_dir() {
            collect_videos_recursive(&path, out, depth + 1);
        } else if path.is_file() && is_supported_video(&path) {
            out.push(path);
        }
    }
}

fn normalize_path(path: &Path) -> PathBuf {
    clean_canonical_path(path)
}

fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out
}

fn path_key(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn file_stat(path: &Path) -> (i64, i64) {
    let Ok(meta) = fs::metadata(path) else {
        return (0, 0);
    };
    let size = meta.len() as i64;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    (size, mtime)
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn format_media_size(bytes: u64) -> String {
    const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
    if bytes as f64 >= GIB {
        format!("{:.1} GB", bytes as f64 / GIB)
    } else {
        crate::settings::format_bytes(bytes)
    }
}

fn format_hero_duration(total_secs: f64) -> String {
    let mins = (total_secs.max(0.0) / 60.0).round() as u64;
    let mins = mins.max(1);
    if mins >= 60 {
        let h = mins / 60;
        let m = mins % 60;
        if m == 0 {
            format!("{h}h")
        } else {
            format!("{h}h {m}m")
        }
    } else {
        format!("{mins}m")
    }
}

fn format_short_duration(total_secs: f64) -> String {
    let mins = (total_secs.max(0.0) / 60.0).ceil() as u64;
    if mins >= 60 {
        format!("{}h {}m", mins / 60, mins % 60)
    } else {
        format!("{mins}m")
    }
}

fn format_relative_time(timestamp: i64) -> String {
    let delta = (unix_now() - timestamp).max(0);
    if delta < 60 {
        "Just now".to_string()
    } else if delta < 3600 {
        format!("{}m ago", delta / 60)
    } else if delta < 86_400 {
        format!("{}h ago", delta / 3600)
    } else {
        format!("{}d ago", delta / 86_400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vuly_lib_test_{label}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn scans_folder_prunes_deleted_and_queries_filters() {
        let dir = temp_dir("scan");
        let sub = dir.join("Season 1");
        fs::create_dir_all(&sub).unwrap();
        let f1 = dir.join("Dune.2021.1080p.BluRay.x265.mp4");
        let f2 = sub.join("Andor.S01E02.720p.mkv");
        let f3 = sub.join("Andor.S01E10.720p.mkv");
        let ignore = dir.join("readme.txt");
        fs::write(&f1, b"a").unwrap();
        fs::write(&f2, b"b").unwrap();
        fs::write(&f3, b"c").unwrap();
        fs::write(&ignore, b"d").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        assert_eq!(db.add_folder(&dir).unwrap(), 3);
        assert_eq!(db.list_folders().unwrap().len(), 1);

        let all = db.query(LibraryFilter::All, "", Some(&dir), None).unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].display_title, "Andor");
        assert_eq!(all[0].episode, Some(2));
        assert_eq!(all[1].episode, Some(10));
        assert_eq!(all[2].display_title, "Dune");
        assert_eq!(all[2].year, Some(2021));

        // Search filter
        let found = db
            .query(LibraryFilter::All, "dune", Some(&dir), None)
            .unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].display_title, "Dune");

        // Prune deleted file on rescan
        fs::remove_file(&f3).unwrap();
        assert_eq!(db.rescan_all_folders().unwrap(), 2);
        assert_eq!(
            db.query(LibraryFilter::All, "", Some(&dir), None)
                .unwrap()
                .len(),
            2
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watch_history_persists_resume_and_marks_completed() {
        let dir = temp_dir("history");
        let vid = dir.join("Inception.2010.1080p.mp4");
        fs::write(&vid, b"video").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        db.add_folder(&dir).unwrap();

        // First play has 0 resume position
        assert_eq!(db.record_play_start(&vid).unwrap(), 0.0);

        // Save mid-movie progress -> shows in Continue Watching and History
        db.save_watch_progress(&vid, 1200.0, 8880.0).unwrap();
        let cw = db
            .query(LibraryFilter::ContinueWatching, "", Some(&dir), None)
            .unwrap();
        assert_eq!(cw.len(), 1);
        assert!((cw[0].position_secs - 1200.0).abs() < 0.01);
        assert!(!cw[0].watched);

        // Second play resumes at 1200s
        assert!((db.record_play_start(&vid).unwrap() - 1200.0).abs() < 0.01);

        // Reaching >= 92% marks watched and resets resume position to 0
        db.save_watch_progress(&vid, 8300.0, 8880.0).unwrap();
        assert!(
            db.query(LibraryFilter::ContinueWatching, "", Some(&dir), None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            db.query(LibraryFilter::History, "", Some(&dir), None)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(db.stats().watched_items, 1);
        assert_eq!(db.record_play_start(&vid).unwrap(), 0.0);

        // Clearing watch history preserves the indexed media item
        db.clear_watch_history().unwrap();
        assert_eq!(db.stats().total_items, 1);
        assert_eq!(db.stats().watched_items, 0);
        assert!(
            db.query(LibraryFilter::History, "", Some(&dir), None)
                .unwrap()
                .is_empty()
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rewatching_completed_video_reenters_continue_watching() {
        let dir = temp_dir("rewatch");
        let vid = dir.join("Interstellar.2014.mp4");
        fs::write(&vid, b"video").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        db.add_folder(&dir).unwrap();
        db.mark_watched(&vid, true).unwrap();
        assert_eq!(db.stats().watched_items, 1);

        // Briefly opening (< 10s) preserves watched status
        db.save_watch_progress(&vid, 4.0, 10000.0).unwrap();
        assert_eq!(db.stats().watched_items, 1);

        // Watching past 10s and pausing mid-way moves it back to Continue Watching
        db.save_watch_progress(&vid, 2400.0, 10000.0).unwrap();
        assert_eq!(db.stats().watched_items, 0);
        assert_eq!(db.stats().in_progress_items, 1);
        assert!((db.record_play_start(&vid).unwrap() - 2400.0).abs() < 0.01);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn search_escapes_sql_like_wildcards_and_removes_folder() {
        let dir = temp_dir("like_rm");
        let f1 = dir.join("Clip_100%_Final.mp4");
        let f2 = dir.join("ClipA100XFinal.mp4");
        fs::write(&f1, b"1").unwrap();
        fs::write(&f2, b"2").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        assert_eq!(db.add_folder(&dir).unwrap(), 2);

        // Searching literal "100%" should only match f1, not f2
        let pct = db
            .query(LibraryFilter::All, "100%", Some(&dir), None)
            .unwrap();
        assert_eq!(pct.len(), 1);
        assert_eq!(pct[0].filename, "Clip_100%_Final.mp4");

        // Searching literal "_100" should only match f1 (not wildcard '_' matching 'A')
        let under = db
            .query(LibraryFilter::All, "_100", Some(&dir), None)
            .unwrap();
        assert_eq!(under.len(), 1);
        assert_eq!(under[0].filename, "Clip_100%_Final.mp4");

        // Enrichment updates persist and clear_cached_artwork_paths resets artwork
        let mut meta = parse_filename_metadata(&f1);
        meta.rating = Some(8.4);
        meta.from_tmdb = true;
        db.update_enrichment(&f1, &meta, Some(Path::new("thumb.png")))
            .unwrap();
        let rec = db.get_by_path(&f1).unwrap();
        assert_eq!(rec.rating, Some(8.4));
        assert!(rec.from_tmdb);
        db.clear_cached_artwork_paths().unwrap();
        let cleared = db.get_by_path(&f1).unwrap();
        assert!(cleared.thumb_path.is_none());
        assert!(!cleared.from_tmdb);

        // Removing folder removes its items and folder registration
        db.remove_folder(&dir).unwrap();
        assert_eq!(db.stats().folder_count, 0);
        assert_eq!(db.stats().total_items, 0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn query_scopes_to_selected_folder_and_hides_standalone_played_files() {
        let dir_a = temp_dir("scope_a");
        let dir_b = temp_dir("scope_b");
        let dir_loose = temp_dir("scope_loose");

        let a_vid = dir_a.join("Alpha.2022.mp4");
        let b_vid = dir_b.join("Beta.2023.mkv");
        let loose_vid = dir_loose.join("LooseClip.mp4");
        fs::write(&a_vid, b"a").unwrap();
        fs::write(&b_vid, b"b").unwrap();
        fs::write(&loose_vid, b"c").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        // Playing a loose file persists resume position, but must stay hidden from Library
        db.record_play_start(&loose_vid).unwrap();
        db.save_watch_progress(&loose_vid, 45.0, 300.0).unwrap();
        assert!((db.record_play_start(&loose_vid).unwrap() - 45.0).abs() < 0.01);
        assert!(
            db.query(LibraryFilter::All, "", None, None)
                .unwrap()
                .is_empty()
        );
        assert!(
            db.query(LibraryFilter::ContinueWatching, "", None, None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(db.stats().total_items, 0);

        // Adding folders A and B scopes results strictly to whichever folder is active
        db.add_folder(&dir_a).unwrap();
        db.add_folder(&dir_b).unwrap();

        let only_a = db
            .query(LibraryFilter::All, "", Some(&dir_a), None)
            .unwrap();
        assert_eq!(only_a.len(), 1);
        assert_eq!(only_a[0].display_title, "Alpha");

        let only_b = db
            .query(LibraryFilter::All, "", Some(&dir_b), None)
            .unwrap();
        assert_eq!(only_b.len(), 1);
        assert_eq!(only_b[0].display_title, "Beta");

        assert_eq!(db.stats_for_folder(Some(&dir_a)).total_items, 1);
        assert_eq!(db.stats().total_items, 2);

        fs::remove_dir_all(&dir_a).unwrap();
        fs::remove_dir_all(&dir_b).unwrap();
        fs::remove_dir_all(&dir_loose).unwrap();
    }

    #[test]
    fn record_layout_helpers_format_details_and_content_cleanly() {
        let rec = MediaRecord {
            path: PathBuf::from(r"C:\Videos\Movies\Dune.2021.1080p.x265.mp4"),
            filename: "Dune.2021.1080p.x265.mp4".into(),
            display_title: "Dune".into(),
            year: Some(2021),
            season: None,
            episode: None,
            episode_title: None,
            duration_secs: 9300.0,
            resolution: Some("1080p".into()),
            video_codec: Some("HEVC".into()),
            audio_codec: Some("AAC".into()),
            rating: Some(8.0),
            overview: None,
            poster_path: None,
            thumb_path: None,
            from_tmdb: false,
            file_size: 2 * 1024 * 1024,
            position_secs: 1800.0,
            watched: false,
            last_played_at: None,
            play_count: 1,
        };

        assert_eq!(rec.duration_text(), "02:35:00");
        assert_eq!(rec.size_text(), "2.0 MB");
        assert_eq!(rec.episode_tag(), "2021");
        assert_eq!(rec.specs_text(), "2021 · 1080p · HEVC · AAC");
        assert_eq!(rec.status_text(), "2h 5m left");
        assert_eq!(rec.content_overview(), "Movies · Dune.2021.1080p.x265.mp4");

        // Edge case: non-finite duration, TV episode tag, zero file size & TMDB overview override
        let mut rec2 = rec;
        rec2.duration_secs = f64::NAN;
        rec2.file_size = 0;
        rec2.season = Some(1);
        rec2.episode = Some(39);
        rec2.watched = true;
        rec2.play_count = 3;
        rec2.overview = Some("  A mythic hero's journey. ".into());
        assert_eq!(rec2.duration_text(), "—");
        assert_eq!(rec2.size_text(), "");
        assert_eq!(rec2.episode_tag(), "S01E39");
        assert_eq!(rec2.status_text(), "Watched · 3 plays");
        assert_eq!(rec2.content_overview(), "A mythic hero's journey.");

        // Neither season/episode nor year -> empty episode_tag
        rec2.season = None;
        rec2.episode = None;
        rec2.year = None;
        assert_eq!(rec2.episode_tag(), "");
    }

    #[test]
    fn folder_hero_tracks_totals_sizes_and_next_up_priority() {
        let root = temp_dir("hero");
        let dir = root.join("[FLAV1N] World Trigger (BD 1080p 10bit AV1 Opus)");
        fs::create_dir_all(&dir).unwrap();

        let ep1 = dir.join("[FLAV1N] World Trigger - S01E01 (BD 1080p 10bit AV1 Opus).mkv");
        let ep2 = dir.join("[FLAV1N] World Trigger - S01E02 (BD 1080p 10bit AV1 Opus).mkv");
        let ep3 = dir.join("[FLAV1N] World Trigger - S01E03 (BD 1080p 10bit AV1 Opus).mkv");
        fs::write(&ep1, vec![0u8; 2048]).unwrap();
        fs::write(&ep2, vec![0u8; 4096]).unwrap();
        fs::write(&ep3, vec![0u8; 2048]).unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        db.add_folder(&dir).unwrap();

        // file_size is persisted and returned by query & get_by_path
        let rec1 = db.get_by_path(&ep1).unwrap();
        assert_eq!(rec1.display_title, "World Trigger");
        assert_eq!(rec1.file_size, 2048);
        assert_eq!(rec1.size_text(), "2 KB");
        assert_eq!(rec1.episode_tag(), "S01E01");

        // (b) Initial state: first unwatched episode in natural order
        let hero_initial = db.folder_hero(&dir, None);
        assert_eq!(hero_initial.folder_title, "World Trigger");
        assert_eq!(hero_initial.total_items, 3);
        assert_eq!(hero_initial.watched_items, 0);
        assert_eq!(hero_initial.total_bytes, 8192);
        assert_eq!(hero_initial.next_up_label, "Play Next: S01E01");
        assert_eq!(hero_initial.next_up_path, Some(normalize_path(&ep1)));
        assert_eq!(hero_initial.stats_line(), "3 videos · 0 / 3 watched · 8 KB");

        // Mark ep1 watched and save mid-episode progress on ep2 -> (a) Continue S01E02
        db.mark_watched(&ep1, true).unwrap();
        db.save_watch_progress(&ep2, 600.0, 1440.0).unwrap();
        let hero_progress = db.folder_hero(&dir, None);
        assert_eq!(hero_progress.watched_items, 1);
        assert_eq!(hero_progress.next_up_label, "Continue S01E02");
        assert_eq!(hero_progress.next_up_path, Some(normalize_path(&ep2)));
        assert_eq!(
            hero_progress.stats_line(),
            "3 videos · 1 / 3 watched · 24m · 8 KB"
        );

        // Mark all watched -> (c) Play Again pointing to first item in natural order
        db.mark_watched(&ep2, true).unwrap();
        db.mark_watched(&ep3, true).unwrap();
        let hero_done = db.folder_hero(&dir, None);
        assert_eq!(hero_done.watched_items, 3);
        assert!((hero_done.watch_progress() - 1.0).abs() < 0.001);
        assert_eq!(hero_done.next_up_label, "Play Again");
        assert_eq!(hero_done.next_up_path, Some(normalize_path(&ep1)));

        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn rescan_cleans_legacy_non_tmdb_titles_and_preserves_tmdb() {
        let dir = temp_dir("rescan_clean");
        let ep1 = dir.join("[FLAV1N] World Trigger - S01E39 (BD 1080p 10bit AV1 Opus).mkv");
        let ep2 = dir.join("[FLAV1N] World Trigger - S01E40 (BD 1080p 10bit AV1 Opus).mkv");
        fs::write(&ep1, b"1").unwrap();
        fs::write(&ep2, b"2").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        db.add_folder(&dir).unwrap();

        // Simulate legacy dirty titles in DB (ep1 non-TMDB, ep2 TMDB)
        let k1 = path_key(&normalize_path(&ep1));
        let k2 = path_key(&normalize_path(&ep2));
        db.conn
            .execute(
                "UPDATE media_items SET display_title = 'FLAV1N World Trigger -', from_tmdb = 0 WHERE path = ?1",
                params![k1],
            )
            .unwrap();
        db.conn
            .execute(
                "UPDATE media_items SET display_title = 'World Trigger (Official)', from_tmdb = 1 WHERE path = ?1",
                params![k2],
            )
            .unwrap();

        db.rescan_all_folders().unwrap();
        assert_eq!(db.get_by_path(&ep1).unwrap().display_title, "World Trigger");
        assert_eq!(
            db.get_by_path(&ep2).unwrap().display_title,
            "World Trigger (Official)"
        );

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cleanup_legacy_display_titles_fixes_non_tmdb_and_preserves_tmdb() {
        let dir = temp_dir("startup_clean");
        let ep1 = dir.join("[FLAV1N] World Trigger - S01E39 (BD 1080p 10bit AV1 Opus).mkv");
        let ep2 = dir.join("[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv");
        let ep3 = dir.join("[FLAV1N] World Trigger - S01E40 (BD 1080p 10bit AV1 Opus).mkv");
        fs::write(&ep1, b"1").unwrap();
        fs::write(&ep2, b"2").unwrap();
        fs::write(&ep3, b"3").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        db.add_folder(&dir).unwrap();

        let k1 = path_key(&normalize_path(&ep1));
        let k2 = path_key(&normalize_path(&ep2));
        let k3 = path_key(&normalize_path(&ep3));
        db.conn
            .execute(
                "UPDATE media_items SET display_title = '— FLAV1N World Trigger -', from_tmdb = 0 WHERE path = ?1",
                params![k1],
            )
            .unwrap();
        db.conn
            .execute(
                "UPDATE media_items SET display_title = 'Frieren - 01', season = NULL, episode = NULL, from_tmdb = 0 WHERE path = ?1",
                params![k2],
            )
            .unwrap();
        db.conn
            .execute(
                "UPDATE media_items SET display_title = 'World Trigger — Official', from_tmdb = 1 WHERE path = ?1",
                params![k3],
            )
            .unwrap();

        db.cleanup_legacy_display_titles().unwrap();

        assert_eq!(db.get_by_path(&ep1).unwrap().display_title, "World Trigger");
        let rec2 = db.get_by_path(&ep2).unwrap();
        assert_eq!(rec2.display_title, "Frieren");
        assert_eq!(rec2.season, Some(1));
        assert_eq!(rec2.episode, Some(1));
        assert_eq!(
            db.get_by_path(&ep3).unwrap().display_title,
            "World Trigger — Official"
        );

        // Non-TMDB enrichment must never overwrite a TMDB title
        let mut non_tmdb = parse_filename_metadata(&ep3);
        non_tmdb.from_tmdb = false;
        non_tmdb.duration_secs = Some(f64::NAN);
        db.update_enrichment(&ep3, &non_tmdb, None).unwrap();
        let rec3 = db.get_by_path(&ep3).unwrap();
        assert_eq!(rec3.display_title, "World Trigger — Official");
        assert_eq!(rec3.duration_secs, 0.0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn folder_hero_handles_empty_singular_nan_and_large_sizes() {
        let dir = temp_dir("hero_edge");
        let db = LibraryDb::open_in_memory().unwrap();

        // 0 items
        let empty = db.folder_hero(&dir, None);
        assert_eq!(empty.total_items, 0);
        assert_eq!(empty.watch_progress(), 0.0);
        assert_eq!(empty.next_up_path, None);
        assert_eq!(empty.next_up_label, "");
        assert_eq!(empty.stats_line(), "0 videos · 0 / 0 watched");

        // Singular video, negative/NaN durations ignored, GB vs MB formatting
        let single_mb = FolderHeroSummary {
            folder_title: "Clips".into(),
            total_items: 1,
            watched_items: 0,
            total_duration_secs: f64::NAN,
            total_bytes: 500 * 1024 * 1024,
            next_up_path: None,
            next_up_label: String::new(),
        };
        assert_eq!(single_mb.stats_line(), "1 video · 0 / 1 watched · 500.0 MB");

        let multi_gb = FolderHeroSummary {
            folder_title: "Movies".into(),
            total_items: 2,
            watched_items: 1,
            total_duration_secs: -120.0,
            total_bytes: (1.4 * 1024.0 * 1024.0 * 1024.0) as u64,
            next_up_path: None,
            next_up_label: String::new(),
        };
        assert_eq!(multi_gb.stats_line(), "2 videos · 1 / 2 watched · 1.4 GB");
        assert!((multi_gb.watch_progress() - 0.5).abs() < 0.001);

        // NaN watch progress is safely ignored instead of corrupting SQLite
        let vid = dir.join("Clip.mp4");
        fs::write(&vid, b"123").unwrap();
        db.save_watch_progress(&vid, f64::NAN, 100.0).unwrap();
        db.save_watch_progress(&vid, 50.0, f64::NAN).unwrap();
        assert!(db.get_by_path(&vid).is_none());

        // stats_for_folder with empty path never leaks standalone files
        db.ensure_file(&vid).unwrap();
        assert_eq!(db.stats_for_folder(Some(Path::new(""))).total_items, 0);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn groups_episodes_by_season_tracks_progress_and_searches_descriptions() {
        let dir = temp_dir("seasons");
        let s1 = dir.join("Season 1");
        let s2 = dir.join("Season 2");
        let specials = dir.join("Specials");
        fs::create_dir_all(&s1).unwrap();
        fs::create_dir_all(&s2).unwrap();
        fs::create_dir_all(&specials).unwrap();

        let s1e1 = s1.join("Andor.S01E01.Kassa.1080p.mkv");
        let s1e2 = s1.join("Andor.S01E02.That.Would.Be.Me.1080p.mkv");
        let s2e1 = s2.join("Andor.S02E01.One.Year.Later.1080p.mkv");
        let sp1 = specials.join("Andor - Ep 01 - Behind the Scenes.mkv");
        fs::write(&s1e1, b"1").unwrap();
        fs::write(&s1e2, b"2").unwrap();
        fs::write(&s2e1, b"3").unwrap();
        fs::write(&sp1, b"4").unwrap();

        let mut db = LibraryDb::open_in_memory().unwrap();
        assert_eq!(db.add_folder(&dir).unwrap(), 4);

        // Persist episode progress & description
        db.mark_watched(&s1e1, true).unwrap();
        db.save_watch_progress(&s1e2, 420.0, 2400.0).unwrap();
        let mut s2_meta = parse_filename_metadata(&s2e1);
        s2_meta.overview = Some("Cassian steals an experimental TIE prototype.".into());
        s2_meta.from_tmdb = true;
        db.update_enrichment(&s2e1, &s2_meta, None).unwrap();

        // Season summaries group automatically into Season 1 (1/2), Season 2 (0/1), then Specials (0/1)
        let seasons = db.list_seasons(&dir);
        assert_eq!(seasons.len(), 3);
        assert_eq!(seasons[0].season, 1);
        assert_eq!(seasons[0].label(), "Season 1");
        assert_eq!(seasons[0].count_label(), "1/2");
        assert_eq!(seasons[0].in_progress_episodes, 1);
        assert!(!seasons[0].completed());
        assert_eq!(seasons[1].season, 2);
        assert_eq!(seasons[1].count_label(), "0/1");
        assert_eq!(seasons[2].season, 0);
        assert_eq!(seasons[2].label(), "Specials");

        // Filtering by season returns strictly that season's episodes in order
        let only_s1 = db
            .query(LibraryFilter::All, "", Some(&dir), Some(1))
            .unwrap();
        assert_eq!(only_s1.len(), 2);
        assert_eq!(only_s1[0].episode_title.as_deref(), Some("Kassa"));
        assert_eq!(only_s1[1].episode_title.as_deref(), Some("That Would Be Me"));

        // Hero banner scoped to Season 2 targets S02E01
        let hero_s2 = db.folder_hero(&dir, Some(2));
        assert!(hero_s2.folder_title.ends_with("· Season 2"));
        assert_eq!(hero_s2.total_items, 1);
        assert_eq!(hero_s2.next_up_label, "Play Next: S02E01");

        // Search matches episode titles and descriptions
        let by_ep_title = db
            .query(LibraryFilter::All, "Kassa", Some(&dir), None)
            .unwrap();
        assert_eq!(by_ep_title.len(), 1);
        assert_eq!(by_ep_title[0].episode, Some(1));

        let by_desc = db
            .query(LibraryFilter::All, "prototype", Some(&dir), None)
            .unwrap();
        assert_eq!(by_desc.len(), 1);
        assert_eq!(by_desc[0].season, Some(2));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn migrates_legacy_db_missing_episode_title_column() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE library_folders (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 path TEXT NOT NULL UNIQUE,
                 added_at INTEGER NOT NULL
             );
             CREATE TABLE media_items (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 path TEXT NOT NULL UNIQUE,
                 folder_path TEXT NOT NULL DEFAULT '',
                 filename TEXT NOT NULL,
                 display_title TEXT NOT NULL,
                 year INTEGER,
                 season INTEGER,
                 episode INTEGER,
                 duration_secs REAL NOT NULL DEFAULT 0.0,
                 resolution TEXT,
                 video_codec TEXT,
                 audio_codec TEXT,
                 rating REAL,
                 overview TEXT,
                 poster_path TEXT,
                 thumb_path TEXT,
                 from_tmdb INTEGER NOT NULL DEFAULT 0,
                 file_size INTEGER NOT NULL DEFAULT 0,
                 mtime INTEGER NOT NULL DEFAULT 0,
                 position_secs REAL NOT NULL DEFAULT 0.0,
                 watched INTEGER NOT NULL DEFAULT 0,
                 last_played_at INTEGER,
                 play_count INTEGER NOT NULL DEFAULT 0,
                 added_at INTEGER NOT NULL
             );",
        )
        .unwrap();

        // Insert pre-existing legacy rows: one missing `episode_title`, and one fansub episode
        // inside `Season 2` that older parsing defaulted to `season = 1`.
        conn.execute(
            "INSERT INTO media_items (path, folder_path, filename, display_title, season, episode, added_at)
             VALUES (?1, ?2, ?3, 'Andor', 1, 1, 1)",
            params![
                r"D:\Shows\Andor\Season 1\Andor.S01E01.Kassa.1080p.mkv",
                r"D:\Shows\Andor",
                "Andor.S01E01.Kassa.1080p.mkv"
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO media_items (path, folder_path, filename, display_title, season, episode, added_at)
             VALUES (?1, ?2, ?3, 'Frieren', 1, 5, 1)",
            params![
                r"D:\Anime\Frieren\Season 2\[SubsPlease] Frieren - 05 (1080p).mkv",
                r"D:\Anime\Frieren",
                "[SubsPlease] Frieren - 05 (1080p).mkv"
            ],
        )
        .unwrap();

        let db = LibraryDb::init_connection(conn).unwrap();
        let migrated_row = db
            .get_by_path(Path::new(r"D:\Shows\Andor\Season 1\Andor.S01E01.Kassa.1080p.mkv"))
            .unwrap();
        assert_eq!(migrated_row.episode_title.as_deref(), Some("Kassa"));
        let upgraded_s2 = db
            .get_by_path(Path::new(
                r"D:\Anime\Frieren\Season 2\[SubsPlease] Frieren - 05 (1080p).mkv",
            ))
            .unwrap();
        assert_eq!(upgraded_s2.season, Some(2));

        // Verify migrated schema also accepts new ensure_file + episode_title queries cleanly
        db.ensure_file(Path::new("Breaking.Bad.S01E02.Cat's.in.the.Bag.1080p.mkv"))
            .unwrap();
        let rec = db
            .get_by_path(Path::new("Breaking.Bad.S01E02.Cat's.in.the.Bag.1080p.mkv"))
            .unwrap();
        assert_eq!(rec.episode_title.as_deref(), Some("Cat's in the Bag"));
    }
}
