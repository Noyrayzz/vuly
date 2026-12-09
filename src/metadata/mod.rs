use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::player::format_hms;
use crate::settings::AppSettings;
use crate::thumbnails::cache_key_for_path;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Metadata associated with a local video file (local filename/ffprobe + optional TMDB).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MediaMetadata {
    /// Clean human-readable title (parsed from filename or fetched from TMDB).
    pub display_title: String,
    /// Release year if known (e.g. `2014`).
    pub year: Option<u16>,
    /// TV season & episode if detected (e.g. `(1, 2)` for `S01E02`).
    pub season: Option<u16>,
    pub episode: Option<u16>,
    /// Technical specs from `ffprobe` (or filename tags as fallback).
    pub duration_secs: Option<f64>,
    pub resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    /// Online TMDB fields (populated when a TMDB API key is configured).
    pub rating: Option<f32>,
    pub overview: Option<String>,
    pub poster_path: Option<PathBuf>,
    /// Whether this record was enriched from TMDB.
    pub from_tmdb: bool,
}

impl MediaMetadata {
    /// Compact subtitle line for playlist rows (e.g. `"2014 · 1080p · HEVC · 02:15:54"`).
    pub fn compact_subtitle(&self) -> String {
        let mut parts = Vec::new();
        if let (Some(s), Some(e)) = (self.season, self.episode) {
            parts.push(format!("S{s:02}E{e:02}"));
        }
        if let Some(y) = self.year {
            parts.push(y.to_string());
        }
        if let Some(r) = self.rating
            && r > 0.0
        {
            parts.push(format!("★ {r:.1}"));
        }
        if let Some(res) = &self.resolution {
            parts.push(res.clone());
        }
        if let Some(vc) = &self.video_codec {
            parts.push(vc.clone());
        }
        if let Some(dur) = self.duration_secs
            && dur > 0.0
        {
            parts.push(format_hms(dur));
        }
        parts.join(" · ")
    }
}

/// Parses a movie/TV filename (e.g. `Captain.America.The.Winter.Soldier.2014.1080p.BluRay.x265.mp4`)
/// into clean title, year, season/episode, and resolution/codec hints.
pub fn parse_filename_metadata(path: &Path) -> MediaMetadata {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    // Normalize separators (dots, underscores, brackets) into spaces.
    let cleaned: String = stem
        .chars()
        .map(|c| match c {
            '.' | '_' | '[' | ']' | '(' | ')' => ' ',
            _ => c,
        })
        .collect();

    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    let mut title_tokens: Vec<&str> = Vec::new();
    let mut year: Option<u16> = None;
    let mut season: Option<u16> = None;
    let mut episode: Option<u16> = None;
    let mut resolution: Option<String> = None;
    let mut video_codec: Option<String> = None;
    let mut hit_metadata_boundary = false;

    for token in &tokens {
        let lower = token.to_ascii_lowercase();

        // Detect S01E02 pattern
        if let Some((s, e)) = parse_season_episode(&lower) {
            season = Some(s);
            episode = Some(e);
            hit_metadata_boundary = true;
            continue;
        }

        // Detect release year (1920..=2035) once we have at least one title token
        if !title_tokens.is_empty()
            && year.is_none()
            && token.len() == 4
            && let Ok(y) = token.parse::<u16>()
            && (1920..=2035).contains(&y)
        {
            year = Some(y);
            hit_metadata_boundary = true;
            continue;
        }

        // Detect resolution tags
        if matches!(lower.as_str(), "2160p" | "4k" | "1080p" | "720p" | "480p") {
            resolution = Some(if lower == "4k" {
                "4K".to_string()
            } else {
                lower
            });
            hit_metadata_boundary = true;
            continue;
        }

        // Detect codec tags
        if matches!(lower.as_str(), "x265" | "h265" | "hevc") {
            video_codec = Some("HEVC".to_string());
            hit_metadata_boundary = true;
            continue;
        }
        if matches!(lower.as_str(), "x264" | "h264" | "avc") {
            video_codec = Some("H.264".to_string());
            hit_metadata_boundary = true;
            continue;
        }
        if lower == "av1" {
            video_codec = Some("AV1".to_string());
            hit_metadata_boundary = true;
            continue;
        }

        // Stop collecting title words once we hit common release/source markers
        if is_release_tag(&lower) {
            hit_metadata_boundary = true;
            continue;
        }

        if !hit_metadata_boundary {
            title_tokens.push(token);
        }
    }

    let display_title = if title_tokens.is_empty() {
        stem
    } else {
        title_tokens.join(" ")
    };

    MediaMetadata {
        display_title,
        year,
        season,
        episode,
        resolution,
        video_codec,
        ..MediaMetadata::default()
    }
}

fn parse_season_episode(lower: &str) -> Option<(u16, u16)> {
    let bytes = lower.as_bytes();
    if bytes.first().copied() != Some(b's') {
        return None;
    }
    let e_pos = lower.find('e')?;
    if e_pos <= 1 || e_pos + 1 >= lower.len() {
        return None;
    }
    let s = lower[1..e_pos].parse::<u16>().ok()?;
    let e = lower[e_pos + 1..].parse::<u16>().ok()?;
    Some((s, e))
}

fn is_release_tag(lower: &str) -> bool {
    matches!(
        lower,
        "bluray"
            | "blu-ray"
            | "bdrip"
            | "brrip"
            | "webrip"
            | "web-dl"
            | "webdl"
            | "hdtv"
            | "dvdrip"
            | "remux"
            | "proper"
            | "repack"
            | "remastered"
            | "extended"
            | "unrated"
            | "10bit"
            | "hdr"
            | "hdr10"
            | "aac"
            | "ac3"
            | "dts"
            | "flac"
    )
}

/// Probes duration, resolution, and codecs via `ffprobe` (silently skipped if unavailable).
fn probe_with_ffprobe(path: &Path, meta: &mut MediaMetadata) {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration:stream=codec_type,codec_name,width,height",
        "-of",
        "json",
    ])
    .arg(path)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());

    #[cfg(target_os = "windows")]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let Ok(output) = cmd.output() else {
        return;
    };
    if !output.status.success() {
        return;
    }

    #[derive(Deserialize)]
    struct FfprobeOut {
        #[serde(default)]
        streams: Vec<FfStream>,
        format: Option<FfFormat>,
    }
    #[derive(Deserialize)]
    struct FfStream {
        codec_type: Option<String>,
        codec_name: Option<String>,
        width: Option<u32>,
        height: Option<u32>,
    }
    #[derive(Deserialize)]
    struct FfFormat {
        duration: Option<String>,
    }

    let Ok(parsed) = serde_json::from_slice::<FfprobeOut>(&output.stdout) else {
        return;
    };

    if let Some(dur) = parsed
        .format
        .and_then(|f| f.duration)
        .and_then(|d| d.parse::<f64>().ok())
        && dur > 0.0
    {
        meta.duration_secs = Some(dur);
    }

    for stream in parsed.streams {
        match stream.codec_type.as_deref() {
            Some("video") => {
                if let (Some(w), Some(h)) = (stream.width, stream.height)
                    && w > 0
                    && h > 0
                {
                    let label = match w {
                        3800.. => "4K".to_string(),
                        1800.. => "1080p".to_string(),
                        1200.. => "720p".to_string(),
                        _ => format!("{w}×{h}"),
                    };
                    meta.resolution = Some(label);
                }
                if let Some(codec) = stream.codec_name {
                    meta.video_codec = Some(match codec.as_str() {
                        "hevc" => "HEVC".to_string(),
                        "h264" => "H.264".to_string(),
                        "av1" => "AV1".to_string(),
                        "vp9" => "VP9".to_string(),
                        other => other.to_ascii_uppercase(),
                    });
                }
            }
            Some("audio") if meta.audio_codec.is_none() => {
                if let Some(codec) = stream.codec_name {
                    meta.audio_codec = Some(codec.to_ascii_uppercase());
                }
            }
            _ => {}
        }
    }
}

/// Queries TMDB v3 API to enrich `meta` with official title, rating, overview, and cached poster.
fn enrich_from_tmdb(api_key: &str, meta: &mut MediaMetadata) {
    let api_key = api_key.trim();
    if api_key.is_empty() || meta.display_title.trim().is_empty() {
        return;
    }

    let is_tv = meta.season.is_some();
    let endpoint = if is_tv {
        "https://api.themoviedb.org/3/search/tv"
    } else {
        "https://api.themoviedb.org/3/search/movie"
    };

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .build();
    let agent: ureq::Agent = config.into();

    let mut req = agent
        .get(endpoint)
        .query("api_key", api_key)
        .query("query", &meta.display_title);
    if let Some(y) = meta.year {
        let year_str = y.to_string();
        req = req.query(if is_tv { "first_air_date_year" } else { "year" }, &year_str);
    }

    #[derive(Deserialize)]
    struct TmdbResponse {
        #[serde(default)]
        results: Vec<TmdbItem>,
    }
    #[derive(Deserialize)]
    struct TmdbItem {
        id: u64,
        title: Option<String>,
        name: Option<String>,
        overview: Option<String>,
        vote_average: Option<f32>,
        poster_path: Option<String>,
        release_date: Option<String>,
        first_air_date: Option<String>,
    }

    let Ok(mut resp) = req.call() else {
        return;
    };
    let Ok(parsed) = resp.body_mut().read_json::<TmdbResponse>() else {
        return;
    };
    let Some(first) = parsed.results.into_iter().next() else {
        return;
    };

    if let Some(title) = first.title.or(first.name)
        && !title.trim().is_empty()
    {
        meta.display_title = title;
    }
    if let Some(date) = first.release_date.or(first.first_air_date)
        && date.len() >= 4
        && let Ok(y) = date[..4].parse::<u16>()
    {
        meta.year = Some(y);
    }
    if let Some(rating) = first.vote_average
        && rating > 0.0
    {
        meta.rating = Some(rating);
    }
    if let Some(overview) = first.overview
        && !overview.trim().is_empty()
    {
        meta.overview = Some(overview);
    }

    // Download and cache poster image (w342) if available
    if let Some(poster_rel) = first.poster_path {
        let posters_dir = AppSettings::posters_dir();
        if fs::create_dir_all(&posters_dir).is_ok() {
            let local_poster = posters_dir.join(format!("tmdb_{}.jpg", first.id));
            if local_poster.is_file() {
                meta.poster_path = Some(local_poster);
            } else {
                let url = format!("https://image.tmdb.org/t/p/w342{poster_rel}");
                if let Ok(mut img_resp) = agent.get(&url).call()
                    && let Ok(bytes) = img_resp.body_mut().read_to_vec()
                    && fs::write(&local_poster, bytes).is_ok()
                {
                    meta.poster_path = Some(local_poster);
                }
            }
        }
    }

    meta.from_tmdb = true;
}

/// Batch-oriented disk cache for `MediaMetadata` so large folders only read and
/// write `metadata.json` once per enrichment pass (atomically via temp + rename).
pub struct MetadataCache {
    entries: HashMap<String, MediaMetadata>,
    dirty: bool,
}

impl MetadataCache {
    pub fn load() -> Self {
        let path = AppSettings::metadata_cache_path();
        let entries = fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        Self {
            entries,
            dirty: false,
        }
    }

    pub fn resolve(&mut self, path: &Path, tmdb_api_key: &str) -> MediaMetadata {
        let key = cache_key_for_path(path);
        let wants_tmdb = !tmdb_api_key.trim().is_empty();

        if let Some(cached) = self.entries.get(&key)
            && (!wants_tmdb || cached.from_tmdb)
        {
            return cached.clone();
        }

        let mut meta = parse_filename_metadata(path);
        probe_with_ffprobe(path, &mut meta);
        if wants_tmdb {
            enrich_from_tmdb(tmdb_api_key, &mut meta);
        }

        self.entries.insert(key, meta.clone());
        self.dirty = true;
        meta
    }

    pub fn flush(&mut self) {
        if !self.dirty {
            return;
        }
        let path = AppSettings::metadata_cache_path();
        if let Some(parent) = path.parent()
            && let Err(err) = fs::create_dir_all(parent)
        {
            eprintln!("[vuly][metadata] failed to create cache dir: {err}");
            return;
        }
        let Ok(raw) = serde_json::to_string(&self.entries) else {
            return;
        };
        let tmp_path = path.with_extension("json.tmp");
        if let Err(err) = fs::write(&tmp_path, raw) {
            eprintln!("[vuly][metadata] failed to write temp cache: {err}");
            return;
        }
        if let Err(err) = fs::rename(&tmp_path, &path) {
            eprintln!("[vuly][metadata] failed to commit cache: {err}");
            let _ = fs::remove_file(&tmp_path);
            return;
        }
        self.dirty = false;
    }
}

impl Drop for MetadataCache {
    fn drop(&mut self) {
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_movie_release_filename() {
        let path = Path::new(
            "Captain.America.The.Winter.Soldier.2014.PROPER.REMASTERED.1080p.BluRay.x265.mp4",
        );
        let meta = parse_filename_metadata(path);
        assert_eq!(meta.display_title, "Captain America The Winter Soldier");
        assert_eq!(meta.year, Some(2014));
        assert_eq!(meta.resolution.as_deref(), Some("1080p"));
        assert_eq!(meta.video_codec.as_deref(), Some("HEVC"));
        assert_eq!(meta.season, None);
    }

    #[test]
    fn parses_tv_episode_filename() {
        let path = Path::new("Breaking.Bad.S01E02.720p.BluRay.x264.mkv");
        let meta = parse_filename_metadata(path);
        assert_eq!(meta.display_title, "Breaking Bad");
        assert_eq!(meta.season, Some(1));
        assert_eq!(meta.episode, Some(2));
        assert_eq!(meta.resolution.as_deref(), Some("720p"));
        assert_eq!(meta.video_codec.as_deref(), Some("H.264"));
    }
}
