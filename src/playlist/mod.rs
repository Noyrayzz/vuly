use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// Video file extensions supported by Vuly v0.1.
pub const SUPPORTED_EXTENSIONS: &[&str] = &["mp4", "mkv", "webm", "avi", "mov", "m4v", "flv", "ts"];

/// A single media entry in the active playlist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaylistItem {
    pub path: PathBuf,
    pub title: String,
}

impl PlaylistItem {
    pub fn from_path(path: PathBuf) -> Self {
        let path = clean_canonical_path(&path);
        let title = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_string_lossy().into_owned());
        Self { path, title }
    }
}

/// Returns true if `path` has a supported video extension (case-insensitive).
pub fn is_supported_video(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            SUPPORTED_EXTENSIONS
                .iter()
                .any(|supported| ext.eq_ignore_ascii_case(supported))
        })
}

/// Scans `dir` (non-recursively) for supported video files and returns them in
/// case-insensitive natural sorted order (e.g., `Ep 2.mkv` before `Ep 10.mkv`).
pub fn scan_directory_videos(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };

    let mut files: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && is_supported_video(path))
        .collect();

    sort_paths_naturally(&mut files);
    files
}

/// Sorts paths in natural order by filename (case-insensitive), falling back
/// to full path natural comparison for deterministic tie-breaking.
pub fn sort_paths_naturally(paths: &mut [PathBuf]) {
    paths.sort_by(|a, b| {
        let name_a = a
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();
        let name_b = b
            .file_name()
            .map(|n| n.to_string_lossy().to_lowercase())
            .unwrap_or_default();

        natord::compare(&name_a, &name_b)
            .then_with(|| natord::compare(&a.to_string_lossy(), &b.to_string_lossy()))
    });
}

/// Canonicalizes `path` (falling back to `path` if unavailable) and strips the
/// Windows verbatim `\\?\` prefix for standard drive/UNC paths so SQLite keys,
/// playlist entries, and in-memory caches match identically across platforms.
pub fn clean_canonical_path(path: &Path) -> PathBuf {
    let canon = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_windows_verbatim_prefix(canon)
}

fn strip_windows_verbatim_prefix(path: PathBuf) -> PathBuf {
    #[cfg(target_os = "windows")]
    {
        let s = path.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
            return PathBuf::from(format!(r"\\{rest}"));
        }
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            return PathBuf::from(rest);
        }
    }
    path
}

fn normalize_path(path: &Path) -> PathBuf {
    clean_canonical_path(path)
}

/// Manages the active playback queue and cursor.
/// Designed to stay decoupled from UI/player so v0.2's media library can feed
/// items directly into it.
#[derive(Debug, Default)]
pub struct Playlist {
    items: Vec<PlaylistItem>,
    current_index: Option<usize>,
}

impl Playlist {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn items(&self) -> &[PlaylistItem] {
        &self.items
    }

    pub fn current_index(&self) -> Option<usize> {
        self.current_index
    }

    pub fn current(&self) -> Option<&PlaylistItem> {
        self.current_index.and_then(|idx| self.items.get(idx))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// Opens either a single video file (auto-populating its sibling videos)
    /// or a directory (loading all supported videos inside it).
    pub fn open_path(&mut self, path: &Path) -> Option<&PlaylistItem> {
        if path.is_dir() {
            self.open_folder(path)
        } else {
            self.open_file(path)
        }
    }

    /// Opens a single video file, automatically populates the playlist with all
    /// supported sibling video files in the same folder in natural sorted order,
    /// and positions the cursor on the selected file.
    pub fn open_file(&mut self, path: &Path) -> Option<&PlaylistItem> {
        let target_norm = normalize_path(path);

        let mut files = path
            .parent()
            .map(scan_directory_videos)
            .unwrap_or_default();

        // Ensure the explicitly opened file is always included even if it has
        // an unusual extension or parent directory wasn't readable.
        if !files.iter().any(|p| normalize_path(p) == target_norm) && path.is_file() {
            files.push(path.to_path_buf());
            sort_paths_naturally(&mut files);
        }

        if files.is_empty() {
            return None;
        }

        let selected = files
            .iter()
            .position(|p| normalize_path(p) == target_norm)
            .unwrap_or(0);

        self.items = files.into_iter().map(PlaylistItem::from_path).collect();
        self.current_index = Some(selected);
        self.current()
    }

    /// Loads all supported video files from `dir` in natural sorted order and
    /// selects the first item.
    pub fn open_folder(&mut self, dir: &Path) -> Option<&PlaylistItem> {
        let files = scan_directory_videos(dir);
        if files.is_empty() {
            return None;
        }

        self.items = files.into_iter().map(PlaylistItem::from_path).collect();
        self.current_index = Some(0);
        self.current()
    }

    /// Appends supported video files to the active playlist (skipping paths
    /// already present). Returns the number of newly added items.
    pub fn append_files(&mut self, mut paths: Vec<PathBuf>) -> usize {
        paths.retain(|p| p.is_file() && is_supported_video(p));
        sort_paths_naturally(&mut paths);

        let mut existing: HashSet<PathBuf> = self
            .items
            .iter()
            .map(|item| normalize_path(&item.path))
            .collect();

        let mut added = 0;
        for path in paths {
            let norm = normalize_path(&path);
            if existing.insert(norm) {
                self.items.push(PlaylistItem::from_path(path));
                added += 1;
            }
        }

        if self.current_index.is_none() && !self.items.is_empty() {
            self.current_index = Some(0);
        }

        added
    }

    /// Appends all supported video files from `dir` to the active playlist.
    pub fn append_folder(&mut self, dir: &Path) -> usize {
        let files = scan_directory_videos(dir);
        self.append_files(files)
    }

    /// Advances to the next playlist item if one exists.
    pub fn next(&mut self) -> Option<&PlaylistItem> {
        let next_idx = self.current_index?.checked_add(1)?;
        if next_idx < self.items.len() {
            self.current_index = Some(next_idx);
            self.current()
        } else {
            None
        }
    }

    /// Moves to the previous playlist item if one exists.
    pub fn previous(&mut self) -> Option<&PlaylistItem> {
        let curr = self.current_index?;
        if curr > 0 {
            self.current_index = Some(curr - 1);
            self.current()
        } else {
            None
        }
    }

    /// Jumps directly to `index` if in bounds.
    pub fn jump_to(&mut self, index: usize) -> Option<&PlaylistItem> {
        if index < self.items.len() {
            self.current_index = Some(index);
            self.current()
        } else {
            None
        }
    }

    /// Clears all playlist entries and resets the cursor.
    pub fn clear(&mut self) {
        self.items.clear();
        self.current_index = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn make_temp_dir(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("vuly_test_{name}_{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn natural_sorting_places_ep2_before_ep10() {
        let dir = make_temp_dir("natord");
        for name in ["Ep 10.mkv", "Ep 2.mkv", "Ep 1.mkv", "notes.txt", "Ep 3.MP4"] {
            fs::write(dir.join(name), b"").unwrap();
        }

        let mut playlist = Playlist::new();
        let selected = playlist.open_file(&dir.join("Ep 2.mkv")).unwrap();
        assert_eq!(selected.title, "Ep 2.mkv");
        assert_eq!(playlist.current_index(), Some(1));

        let titles: Vec<&str> = playlist.items().iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["Ep 1.mkv", "Ep 2.mkv", "Ep 3.MP4", "Ep 10.mkv"]);

        assert_eq!(playlist.next().unwrap().title, "Ep 3.MP4");
        assert_eq!(playlist.previous().unwrap().title, "Ep 2.mkv");
        assert_eq!(playlist.jump_to(3).unwrap().title, "Ep 10.mkv");
        assert!(playlist.next().is_none());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn append_deduplicates_existing_entries() {
        let dir = make_temp_dir("append");
        let a = dir.join("clip1.webm");
        let b = dir.join("clip2.mp4");
        fs::write(&a, b"").unwrap();
        fs::write(&b, b"").unwrap();

        let mut playlist = Playlist::new();
        assert_eq!(playlist.append_files(vec![a.clone()]), 1);
        assert_eq!(playlist.append_files(vec![a.clone(), b.clone()]), 1);
        assert_eq!(playlist.items().len(), 2);

        playlist.clear();
        assert!(playlist.is_empty());
        assert_eq!(playlist.current_index(), None);

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn clean_canonical_path_strips_windows_verbatim_prefix() {
        let dir = make_temp_dir("canon");
        let f = dir.join("sample.mp4");
        fs::write(&f, b"").unwrap();

        let cleaned = clean_canonical_path(&f);
        let s = cleaned.to_string_lossy();
        assert!(
            !s.starts_with(r"\\?\"),
            "clean_canonical_path must strip Windows verbatim prefix: {s}"
        );
        assert!(cleaned.is_file());

        fs::remove_dir_all(&dir).unwrap();
    }
}
