use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::metadata::{MediaMetadata, parse_filename_metadata};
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
    pub duration_secs: f64,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub rating: Option<f32>,
    pub overview: Option<String>,
    pub poster_path: Option<PathBuf>,
    pub thumb_path: Option<PathBuf>,
    pub from_tmdb: bool,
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
        if self.duration_secs > 1.0 && self.position_secs > 0.0 {
            (self.position_secs / self.duration_secs).clamp(0.0, 1.0) as f32
        } else {
            0.0
        }
    }

    /// Returns a clean subtitle line for the poster card footer.
    pub fn card_subtitle(&self, filter: LibraryFilter) -> String {
        if !self.watched && self.position_secs > 5.0 && self.duration_secs > 10.0 {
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
        if let Some(y) = self.year {
            parts.push(y.to_string());
        }
        if let Some(res) = &self.resolution {
            parts.push(res.clone());
        }
        if let Some(vc) = &self.video_codec {
            parts.push(vc.clone());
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
             CREATE INDEX IF NOT EXISTS idx_media_last_played ON media_items(last_played_at DESC);
             CREATE INDEX IF NOT EXISTS idx_media_title ON media_items(display_title COLLATE NOCASE);",
        )
        .map_err(|e| format!("failed to initialize SQLite schema: {e}"))?;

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

        Ok(Self { conn })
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
                     resolution, video_codec, file_size, mtime, added_at
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)
                 ON CONFLICT(path) DO UPDATE SET
                     folder_path = excluded.folder_path,
                     filename = excluded.filename,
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
                     resolution, video_codec, file_size, mtime, added_at
                 ) VALUES (?1, '', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
                params![
                    key,
                    filename,
                    display_title,
                    parsed.year.map(i64::from),
                    parsed.season.map(i64::from),
                    parsed.episode.map(i64::from),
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
                     display_title = CASE WHEN ?2 != '' THEN ?2 ELSE display_title END,
                     year = COALESCE(?3, year),
                     season = COALESCE(?4, season),
                     episode = COALESCE(?5, episode),
                     duration_secs = CASE WHEN ?6 > 0.0 THEN ?6 ELSE duration_secs END,
                     resolution = COALESCE(?7, resolution),
                     video_codec = COALESCE(?8, video_codec),
                     audio_codec = COALESCE(?9, audio_codec),
                     rating = COALESCE(?10, rating),
                     overview = COALESCE(?11, overview),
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
                    meta.duration_secs.unwrap_or(0.0),
                    meta.resolution,
                    meta.video_codec,
                    meta.audio_codec,
                    meta.rating.map(f64::from),
                    meta.overview,
                    poster_str,
                    thumb_str,
                    i64::from(meta.from_tmdb),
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
        if duration_secs <= 0.0 {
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

    /// Queries the SQLite library with the selected filter tab and search query.
    pub fn query(&self, filter: LibraryFilter, search: &str) -> Result<Vec<MediaRecord>, String> {
        let search_trimmed = search.trim();
        let like_pattern = format!("%{}%", escape_like_pattern(search_trimmed));
        let has_search = !search_trimmed.is_empty();

        let filter_clause = match filter {
            LibraryFilter::All => "1=1",
            LibraryFilter::ContinueWatching => "watched = 0 AND position_secs > 5.0",
            LibraryFilter::History => "last_played_at IS NOT NULL",
            LibraryFilter::Unwatched => "watched = 0",
        };

        let order_clause = match filter {
            LibraryFilter::ContinueWatching | LibraryFilter::History => {
                "ORDER BY last_played_at DESC, display_title COLLATE NOCASE ASC"
            }
            LibraryFilter::All | LibraryFilter::Unwatched => {
                "ORDER BY display_title COLLATE NOCASE ASC, season ASC, episode ASC"
            }
        };

        let search_clause = if has_search {
            "AND (display_title LIKE ?1 ESCAPE '\\' COLLATE NOCASE
                  OR filename LIKE ?1 ESCAPE '\\' COLLATE NOCASE
                  OR CAST(COALESCE(year, '') AS TEXT) LIKE ?1 ESCAPE '\\'
                  OR COALESCE(video_codec, '') LIKE ?1 ESCAPE '\\' COLLATE NOCASE
                  OR COALESCE(resolution, '') LIKE ?1 ESCAPE '\\' COLLATE NOCASE)"
        } else {
            ""
        };

        let sql = format!(
            "SELECT path, filename, display_title, year, season, episode,
                    duration_secs, resolution, video_codec, audio_codec,
                    rating, overview, poster_path, thumb_path, from_tmdb,
                    position_secs, watched, last_played_at, play_count
             FROM media_items
             WHERE {filter_clause} {search_clause}
             {order_clause}"
        );

        let mut stmt = self
            .conn
            .prepare(&sql)
            .map_err(|e| format!("failed to prepare library query: {e}"))?;

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<MediaRecord> {
            Ok(MediaRecord {
                path: PathBuf::from(row.get::<_, String>(0)?),
                filename: row.get(1)?,
                display_title: row.get(2)?,
                year: row.get::<_, Option<i64>>(3)?.map(|v| v as u16),
                season: row.get::<_, Option<i64>>(4)?.map(|v| v as u16),
                episode: row.get::<_, Option<i64>>(5)?.map(|v| v as u16),
                duration_secs: row.get(6)?,
                resolution: row.get(7)?,
                video_codec: row.get(8)?,
                audio_codec: row.get(9)?,
                rating: row.get::<_, Option<f64>>(10)?.map(|v| v as f32),
                overview: row.get(11)?,
                poster_path: row.get::<_, Option<String>>(12)?.map(PathBuf::from),
                thumb_path: row.get::<_, Option<String>>(13)?.map(PathBuf::from),
                from_tmdb: row.get::<_, i64>(14)? != 0,
                position_secs: row.get(15)?,
                watched: row.get::<_, i64>(16)? != 0,
                last_played_at: row.get(17)?,
                play_count: row.get::<_, i64>(18)?.max(0) as u32,
            })
        };

        let mut records = Vec::new();
        if has_search {
            let rows = stmt
                .query_map(params![like_pattern], map_row)
                .map_err(|e| format!("failed to run filtered query: {e}"))?;
            for r in rows.flatten() {
                records.push(r);
            }
        } else {
            let rows = stmt
                .query_map([], map_row)
                .map_err(|e| format!("failed to run library query: {e}"))?;
            for r in rows.flatten() {
                records.push(r);
            }
        }

        // Apply natural title ordering for All / Unwatched so "Ep 2" precedes "Ep 10".
        if matches!(filter, LibraryFilter::All | LibraryFilter::Unwatched) {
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

        Ok(records)
    }

    /// Returns aggregate counts for Settings & Library headers.
    pub fn stats(&self) -> LibraryStats {
        let (total_items, watched_items, in_progress_items): (i64, i64, i64) = self
            .conn
            .query_row(
                "SELECT
                     COUNT(*),
                     COALESCE(SUM(CASE WHEN watched = 1 THEN 1 ELSE 0 END), 0),
                     COALESCE(SUM(CASE WHEN watched = 0 AND position_secs > 5.0 THEN 1 ELSE 0 END), 0)
                 FROM media_items",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap_or((0, 0, 0));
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

    /// Looks up a single media record by path if present in SQLite.
    pub fn get_by_path(&self, path: &Path) -> Option<MediaRecord> {
        let key = path_key(&normalize_path(path));
        self.conn
            .query_row(
                "SELECT path, filename, display_title, year, season, episode,
                        duration_secs, resolution, video_codec, audio_codec,
                        rating, overview, poster_path, thumb_path, from_tmdb,
                        position_secs, watched, last_played_at, play_count
                 FROM media_items WHERE path = ?1",
                params![key],
                |row| {
                    Ok(MediaRecord {
                        path: PathBuf::from(row.get::<_, String>(0)?),
                        filename: row.get(1)?,
                        display_title: row.get(2)?,
                        year: row.get::<_, Option<i64>>(3)?.map(|v| v as u16),
                        season: row.get::<_, Option<i64>>(4)?.map(|v| v as u16),
                        episode: row.get::<_, Option<i64>>(5)?.map(|v| v as u16),
                        duration_secs: row.get(6)?,
                        resolution: row.get(7)?,
                        video_codec: row.get(8)?,
                        audio_codec: row.get(9)?,
                        rating: row.get::<_, Option<f64>>(10)?.map(|v| v as f32),
                        overview: row.get(11)?,
                        poster_path: row.get::<_, Option<String>>(12)?.map(PathBuf::from),
                        thumb_path: row.get::<_, Option<String>>(13)?.map(PathBuf::from),
                        from_tmdb: row.get::<_, i64>(14)? != 0,
                        position_secs: row.get(15)?,
                        watched: row.get::<_, i64>(16)? != 0,
                        last_played_at: row.get(17)?,
                        play_count: row.get::<_, i64>(18)?.max(0) as u32,
                    })
                },
            )
            .optional()
            .ok()
            .flatten()
    }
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

        let all = db.query(LibraryFilter::All, "").unwrap();
        assert_eq!(all.len(), 3);
        assert_eq!(all[0].display_title, "Andor");
        assert_eq!(all[0].episode, Some(2));
        assert_eq!(all[1].episode, Some(10));
        assert_eq!(all[2].display_title, "Dune");
        assert_eq!(all[2].year, Some(2021));

        // Search filter
        let found = db.query(LibraryFilter::All, "dune").unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].display_title, "Dune");

        // Prune deleted file on rescan
        fs::remove_file(&f3).unwrap();
        assert_eq!(db.rescan_all_folders().unwrap(), 2);
        assert_eq!(db.query(LibraryFilter::All, "").unwrap().len(), 2);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn watch_history_persists_resume_and_marks_completed() {
        let dir = temp_dir("history");
        let vid = dir.join("Inception.2010.1080p.mp4");
        fs::write(&vid, b"video").unwrap();

        let db = LibraryDb::open_in_memory().unwrap();
        // First play has 0 resume position
        assert_eq!(db.record_play_start(&vid).unwrap(), 0.0);

        // Save mid-movie progress -> shows in Continue Watching and History
        db.save_watch_progress(&vid, 1200.0, 8880.0).unwrap();
        let cw = db.query(LibraryFilter::ContinueWatching, "").unwrap();
        assert_eq!(cw.len(), 1);
        assert!((cw[0].position_secs - 1200.0).abs() < 0.01);
        assert!(!cw[0].watched);

        // Second play resumes at 1200s
        assert!((db.record_play_start(&vid).unwrap() - 1200.0).abs() < 0.01);

        // Reaching >= 92% marks watched and resets resume position to 0
        db.save_watch_progress(&vid, 8300.0, 8880.0).unwrap();
        assert!(db.query(LibraryFilter::ContinueWatching, "").unwrap().is_empty());
        assert_eq!(db.query(LibraryFilter::History, "").unwrap().len(), 1);
        assert_eq!(db.stats().watched_items, 1);
        assert_eq!(db.record_play_start(&vid).unwrap(), 0.0);

        // Clearing watch history preserves the indexed media item
        db.clear_watch_history().unwrap();
        assert_eq!(db.stats().total_items, 1);
        assert_eq!(db.stats().watched_items, 0);
        assert!(db.query(LibraryFilter::History, "").unwrap().is_empty());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn rewatching_completed_video_reenters_continue_watching() {
        let dir = temp_dir("rewatch");
        let vid = dir.join("Interstellar.2014.mp4");
        fs::write(&vid, b"video").unwrap();

        let db = LibraryDb::open_in_memory().unwrap();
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
        let pct = db.query(LibraryFilter::All, "100%").unwrap();
        assert_eq!(pct.len(), 1);
        assert_eq!(pct[0].filename, "Clip_100%_Final.mp4");

        // Searching literal "_100" should only match f1 (not wildcard '_' matching 'A')
        let under = db.query(LibraryFilter::All, "_100").unwrap();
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
}
