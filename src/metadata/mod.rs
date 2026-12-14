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
    /// Episode title (parsed from filename, embedded container tag, or TMDB episode API).
    #[serde(default)]
    pub episode_title: Option<String>,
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
/// into clean title, year, season/episode, episode title, and resolution/codec hints.
/// Also inspects parent folder names (e.g. `Season 2`, `S02`, `Specials`) when a filename
/// contains an episode number without an explicit season prefix.
pub fn parse_filename_metadata(path: &Path) -> MediaMetadata {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();

    let (mut meta, season_explicit) = parse_title_and_metadata_inner(&stem);

    if let Some(parent_season) = infer_season_from_parent(path) {
        if meta.episode.is_some() && !season_explicit {
            meta.season = Some(parent_season);
        } else if meta.episode.is_none()
            && meta.season.is_none()
            && let Some((ep, ep_title)) = parse_leading_episode_in_season_folder(&stem)
        {
            meta.season = Some(parent_season);
            meta.episode = Some(ep);
            if meta.episode_title.is_none() {
                meta.episode_title = ep_title;
            }
            // Prefer grandparent folder as series display title when filename is purely `"01 - Pilot"`.
            if let Some(show_dir) = path.parent().and_then(|p| p.parent()) {
                let show_name = clean_folder_title(show_dir);
                if !show_name.is_empty() && !show_name.ends_with('\\') && !show_name.ends_with('/') {
                    meta.display_title = show_name;
                }
            }
        }
    }

    meta
}

/// Cleans a folder name the same way as video filenames (stripping bracketed release
/// groups, resolution/codec/audio tags, and stray separator dashes).
pub fn clean_folder_title(path: &Path) -> String {
    let raw = match path.file_name() {
        Some(name) => name.to_string_lossy().into_owned(),
        None => return path.to_string_lossy().into_owned(),
    };
    let (parsed, _) = parse_title_and_metadata_inner(&raw);
    let trimmed = parsed.display_title.trim();
    if trimmed.is_empty() {
        raw.trim().to_string()
    } else {
        trimmed.to_string()
    }
}

/// Sentinel token marking where a parenthesized `(...)` group begins in the filename so
/// release tags inside parentheses are not misread as episode titles.
const PAREN_SENTINEL: &str = "\x1f";

fn parse_title_and_metadata_inner(raw: &str) -> (MediaMetadata, bool) {
    let (without_brackets, stripped_brackets) = strip_bracketed_tags(raw);

    // Normalize separators (dots, underscores, brackets, parens) into spaces while keeping
    // a lightweight marker at `(` so post-episode parenthesized specs don't become episode titles.
    let mut cleaned = String::with_capacity(without_brackets.len() + 8);
    for c in without_brackets.chars() {
        match c {
            '(' => {
                cleaned.push(' ');
                cleaned.push_str(PAREN_SENTINEL);
                cleaned.push(' ');
            }
            '.' | '_' | '[' | ']' | ')' => cleaned.push(' '),
            _ => cleaned.push(c),
        }
    }

    let tokens: Vec<&str> = cleaned.split_whitespace().collect();
    let mut title_tokens: Vec<&str> = Vec::new();
    let mut episode_title_tokens: Vec<&str> = Vec::new();
    let mut year: Option<u16> = None;
    let mut season: Option<u16> = None;
    let mut episode: Option<u16> = None;
    let mut season_explicit = false;
    let mut resolution: Option<String> = None;
    let mut video_codec: Option<String> = None;
    let mut hit_metadata_boundary = false;
    let mut collecting_episode_title = false;
    let mut idx = 0usize;

    while idx < tokens.len() {
        let token = tokens[idx];
        if token == PAREN_SENTINEL {
            // Stop collecting episode title when a `(...)` release group starts (e.g.
            // `(BD 1080p)` or `(SubGroup 1080p)`), while preserving `(Part 1)` suffixes.
            if collecting_episode_title {
                let is_part_paren = !episode_title_tokens.is_empty()
                    && tokens
                        .get(idx + 1)
                        .is_some_and(|next| next.eq_ignore_ascii_case("part"));
                if !is_part_paren {
                    collecting_episode_title = false;
                }
            }
            idx += 1;
            continue;
        }

        let lower = token.to_ascii_lowercase();

        // Detect S01E02 / S01E02v2 / S01E02E03 pattern
        if let Some((s, e)) = parse_season_episode(&lower) {
            season = Some(s);
            episode = Some(e);
            season_explicit = true;
            hit_metadata_boundary = true;
            collecting_episode_title = true;
            idx += 1;
            continue;
        }

        // Detect 1x02 / 02x14 pattern (requires at least one title token before it)
        if !title_tokens.is_empty()
            && season.is_none()
            && episode.is_none()
            && let Some((s, e)) = parse_x_season_episode(&lower)
        {
            season = Some(s);
            episode = Some(e);
            season_explicit = true;
            hit_metadata_boundary = true;
            collecting_episode_title = true;
            idx += 1;
            continue;
        }

        // Detect two-token `Season 2 Episode 5` or `S02 E05`
        if !title_tokens.is_empty()
            && season.is_none()
            && episode.is_none()
            && let Some((s, e, consumed)) = parse_split_season_episode(&tokens[idx..])
        {
            season = Some(s);
            episode = Some(e);
            season_explicit = true;
            hit_metadata_boundary = true;
            collecting_episode_title = true;
            idx += consumed;
            continue;
        }

        // Detect `Ep05` / `Ep 05` / `Episode 05` / `E05` (episode without explicit season)
        if !title_tokens.is_empty()
            && season.is_none()
            && episode.is_none()
            && let Some((ep, consumed)) = parse_episode_only(&tokens[idx..])
        {
            season = Some(1);
            episode = Some(ep);
            season_explicit = false;
            hit_metadata_boundary = true;
            collecting_episode_title = true;
            idx += consumed;
            continue;
        }

        // Detect fansub dash-episode pattern (e.g. `[SubsPlease] Frieren - 01 (1080p)` or `- 12v2`)
        if !hit_metadata_boundary
            && season.is_none()
            && episode.is_none()
            && title_tokens.len() >= 2
            && title_tokens.last().is_some_and(|t| is_dash_token(t))
            && let Some(ep) = parse_fansub_episode(&lower)
        {
            let next_non_paren = tokens[idx + 1..].iter().copied().find(|t| *t != PAREN_SENTINEL);
            let next_is_boundary = next_non_paren.is_none_or(|next| {
                let next_lower = next.to_ascii_lowercase();
                is_dash_token(next)
                    || parse_resolution_tag(&next_lower).is_some()
                    || parse_video_codec_tag(&next_lower).is_some()
                    || is_release_tag(&next_lower)
            });
            if next_is_boundary {
                season = Some(1);
                episode = Some(ep);
                season_explicit = false;
                hit_metadata_boundary = true;
                collecting_episode_title = true;
                idx += 1;
                continue;
            }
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
            collecting_episode_title = false;
            idx += 1;
            continue;
        }

        // Detect resolution tags
        if let Some(res) = parse_resolution_tag(&lower) {
            resolution = Some(res);
            hit_metadata_boundary = true;
            collecting_episode_title = false;
            idx += 1;
            continue;
        }

        // Detect codec tags
        if let Some(codec) = parse_video_codec_tag(&lower) {
            video_codec = Some(codec);
            hit_metadata_boundary = true;
            collecting_episode_title = false;
            idx += 1;
            continue;
        }

        // Stop collecting title words once we hit common release/source/audio markers
        if is_release_tag(&lower) {
            hit_metadata_boundary = true;
            collecting_episode_title = false;
            idx += 1;
            continue;
        }

        if !hit_metadata_boundary {
            title_tokens.push(token);
        } else if collecting_episode_title {
            if is_episode_title_stop_tag(&lower) {
                collecting_episode_title = false;
            } else if episode_title_tokens.is_empty() && is_separator_token(token) {
                // Skip separator between `S01E02` and `- Episode Name`
            } else {
                episode_title_tokens.push(token);
            }
        }

        idx += 1;
    }

    // Still harvest resolution/codec hints that were inside stripped `[...]` tags.
    for inner in &stripped_brackets {
        for tok in inner.split(|c: char| !c.is_ascii_alphanumeric() && c != '-') {
            let lower = tok.to_ascii_lowercase();
            if resolution.is_none()
                && let Some(res) = parse_resolution_tag(&lower)
            {
                resolution = Some(res);
            }
            if video_codec.is_none()
                && let Some(codec) = parse_video_codec_tag(&lower)
            {
                video_codec = Some(codec);
            }
        }
    }

    while title_tokens.first().is_some_and(|t| is_separator_token(t)) {
        title_tokens.remove(0);
    }
    while title_tokens.last().is_some_and(|t| is_separator_token(t)) {
        title_tokens.pop();
    }

    while episode_title_tokens
        .first()
        .is_some_and(|t| is_separator_token(t))
    {
        episode_title_tokens.remove(0);
    }
    while episode_title_tokens
        .last()
        .is_some_and(|t| is_separator_token(t))
    {
        episode_title_tokens.pop();
    }

    let episode_title = if !episode_title_tokens.is_empty() {
        let joined_ep = episode_title_tokens.join(" ");
        let trimmed_ep = joined_ep
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | ':' | '|'))
            .trim();
        if trimmed_ep.len() >= 2 && trimmed_ep.chars().any(|c| c.is_alphabetic()) {
            Some(trimmed_ep.to_string())
        } else {
            None
        }
    } else {
        None
    };

    let joined = title_tokens.join(" ");
    let cleaned_title = joined
        .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—'))
        .trim();

    let display_title = if !cleaned_title.is_empty() {
        cleaned_title.to_string()
    } else {
        let fallback = without_brackets
            .trim_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—'))
            .trim();
        if !fallback.is_empty() {
            fallback.to_string()
        } else {
            raw.trim().to_string()
        }
    };

    (
        MediaMetadata {
            display_title,
            year,
            season,
            episode,
            episode_title,
            resolution,
            video_codec,
            ..MediaMetadata::default()
        },
        season_explicit,
    )
}

/// Strips bracketed tags like `[FLAV1N]`, `[SubsPlease]`, `[ABC12345]` unless the
/// bracket contents contain an `SxxExx` episode tag.
fn strip_bracketed_tags(raw: &str) -> (String, Vec<String>) {
    let mut kept = String::with_capacity(raw.len());
    let mut stripped = Vec::new();
    let mut rest = raw;

    while let Some(open_idx) = rest.find('[') {
        kept.push_str(&rest[..open_idx]);
        let after_open = &rest[open_idx + 1..];
        if let Some(close_idx) = after_open.find(']') {
            let inner = &after_open[..close_idx];
            let has_episode = inner
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|tok| parse_season_episode(&tok.to_ascii_lowercase()).is_some());
            if has_episode {
                kept.push(' ');
                kept.push_str(inner);
                kept.push(' ');
            } else {
                kept.push(' ');
                stripped.push(inner.to_string());
            }
            rest = &after_open[close_idx + 1..];
        } else {
            kept.push('[');
            rest = after_open;
        }
    }
    kept.push_str(rest);
    (kept, stripped)
}

fn is_dash_token(token: &str) -> bool {
    !token.is_empty() && token.chars().all(|c| matches!(c, '-' | '–' | '—'))
}

/// Parses fansub-style standalone episode numbers such as `01`, `12v2`, or `104`
/// (requiring 2-3 digits so single-digit movie sequels and 4-digit years are never matched).
fn parse_fansub_episode(lower: &str) -> Option<u16> {
    let digits = match lower.split_once('v') {
        Some((num, ver)) if !ver.is_empty() && ver.bytes().all(|b| b.is_ascii_digit()) => num,
        Some(_) => return None,
        None => lower,
    };
    if !(2..=3).contains(&digits.len()) || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let ep = digits.parse::<u16>().ok()?;
    (ep > 0).then_some(ep)
}

fn is_separator_token(token: &str) -> bool {
    !token.is_empty()
        && token
            .chars()
            .all(|c| matches!(c, '-' | '–' | '—' | ':' | '|'))
}

fn parse_resolution_tag(lower: &str) -> Option<String> {
    match lower {
        "2160p" | "1080p" | "720p" | "480p" => Some(lower.to_string()),
        "4k" => Some("4K".to_string()),
        _ => None,
    }
}

fn parse_video_codec_tag(lower: &str) -> Option<String> {
    match lower {
        "x265" | "h265" | "hevc" => Some("HEVC".to_string()),
        "x264" | "h264" | "avc" => Some("H.264".to_string()),
        "av1" => Some("AV1".to_string()),
        _ => None,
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
    let ep_part = &lower[e_pos + 1..];
    // Support `s01e02`, `s01e02v2`, and multi-episode `s01e02e03` / `s01e02-e03`.
    let ep_digits: String = ep_part
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    if ep_digits.is_empty() {
        return None;
    }
    let rest = &ep_part[ep_digits.len()..];
    let rest_valid = rest.is_empty()
        || (rest.starts_with('v') && rest[1..].bytes().all(|b| b.is_ascii_digit()) && rest.len() > 1)
        || (rest.starts_with('e') && rest[1..].bytes().all(|b| b.is_ascii_digit()) && rest.len() > 1)
        || (rest.starts_with("-e")
            && rest[2..].bytes().all(|b| b.is_ascii_digit())
            && rest.len() > 2);
    if !rest_valid {
        return None;
    }
    let e = ep_digits.parse::<u16>().ok()?;
    Some((s, e))
}

/// Parses `1x02` / `02x14` season/episode markers while avoiding video resolutions (`1920x1080`).
fn parse_x_season_episode(lower: &str) -> Option<(u16, u16)> {
    let (s_part, e_part) = lower.split_once('x')?;
    if !(1..=2).contains(&s_part.len()) || !(1..=3).contains(&e_part.len()) {
        return None;
    }
    if !s_part.bytes().all(|b| b.is_ascii_digit()) || !e_part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let s = s_part.parse::<u16>().ok()?;
    let e = e_part.parse::<u16>().ok()?;
    if s <= 50 && e > 0 && (e_part.len() >= 2 || s > 0) {
        Some((s, e))
    } else {
        None
    }
}

/// Parses two- to five-token split patterns such as `S02 E05`, `S02 - E05`, or `Season 2 Episode 5`.
fn parse_split_season_episode(tokens: &[&str]) -> Option<(u16, u16, usize)> {
    let t0 = tokens.first()?.to_ascii_lowercase();
    // `S02 E05` / `S02 - E05` / `S02 Ep05`
    if let Some(s_str) = t0.strip_prefix('s')
        && (1..=2).contains(&s_str.len())
        && s_str.bytes().all(|b| b.is_ascii_digit())
        && let Ok(s) = s_str.parse::<u16>()
    {
        let sep_skip = usize::from(tokens.get(1).is_some_and(|t| is_dash_token(t)));
        if let Some((ep, ep_consumed)) = parse_episode_only(&tokens[1 + sep_skip..]) {
            return Some((s, ep, 1 + sep_skip + ep_consumed));
        }
    }

    // `Season 2 Episode 5` / `Season 2 - Episode 5` / `Season 02 Ep 05`
    if t0 == "season"
        && let Some(s_tok) = tokens.get(1)
        && (1..=2).contains(&s_tok.len())
        && s_tok.bytes().all(|b| b.is_ascii_digit())
        && let Ok(s) = s_tok.parse::<u16>()
    {
        let sep_skip = usize::from(tokens.get(2).is_some_and(|t| is_dash_token(t)));
        if let Some((ep, ep_consumed)) = parse_episode_only(&tokens[2 + sep_skip..]) {
            return Some((s, ep, 2 + sep_skip + ep_consumed));
        }
    }

    None
}

/// Parses episode-only markers: `E05`, `Ep05`, `Ep 05`, `Episode 05`.
fn parse_episode_only(tokens: &[&str]) -> Option<(u16, usize)> {
    let t0 = tokens.first()?.to_ascii_lowercase();
    if let Some(rest) = t0.strip_prefix("ep")
        && (1..=3).contains(&rest.len())
        && rest.bytes().all(|b| b.is_ascii_digit())
        && let Ok(ep) = rest.parse::<u16>()
        && ep > 0
    {
        return Some((ep, 1));
    }
    if let Some(rest) = t0.strip_prefix('e')
        && (2..=3).contains(&rest.len())
        && rest.bytes().all(|b| b.is_ascii_digit())
        && let Ok(ep) = rest.parse::<u16>()
        && ep > 0
    {
        return Some((ep, 1));
    }
    if matches!(t0.as_str(), "ep" | "episode")
        && let Some(num) = tokens.get(1)
        && (1..=3).contains(&num.len())
        && num.bytes().all(|b| b.is_ascii_digit())
        && let Ok(ep) = num.parse::<u16>()
        && ep > 0
    {
        return Some((ep, 2));
    }
    None
}

/// Detects a season number from the file's parent folder name (`Season 2`, `S02`, `Specials`, etc.).
fn infer_season_from_parent(path: &Path) -> Option<u16> {
    let parent_name = path.parent()?.file_name()?.to_string_lossy();
    parse_season_from_folder_name(&parent_name)
}

fn parse_season_from_folder_name(name: &str) -> Option<u16> {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '.' | '_' | '-' | '[' | ']' | '(' | ')' => ' ',
            _ => c,
        })
        .collect();
    let tokens: Vec<String> = cleaned
        .split_whitespace()
        .map(|t| t.to_ascii_lowercase())
        .collect();
    if tokens.is_empty() {
        return None;
    }
    if tokens.len() == 1 && matches!(tokens[0].as_str(), "specials" | "ova" | "ovas") {
        return Some(0);
    }
    for i in 0..tokens.len() {
        let tok = &tokens[i];
        if tok == "season"
            && let Some(next) = tokens.get(i + 1)
            && (1..=2).contains(&next.len())
            && next.bytes().all(|b| b.is_ascii_digit())
            && let Ok(s) = next.parse::<u16>()
        {
            return Some(s);
        }
        if let Some(rest) = tok.strip_prefix('s')
            && (1..=2).contains(&rest.len())
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(s) = rest.parse::<u16>()
            && (tokens.len() == 1 || i + 1 == tokens.len())
        {
            return Some(s);
        }
    }
    None
}

/// Inside an explicit `Season N` directory, recognizes bare numbered episode files such as
/// `01 - Pilot.mkv`, `1 - Secrets.mkv`, or `04. The Departure.mkv`.
fn parse_leading_episode_in_season_folder(stem: &str) -> Option<(u16, Option<String>)> {
    let (without_brackets, _) = strip_bracketed_tags(stem);
    let trimmed = without_brackets.trim();
    let num_len = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if !(1..=3).contains(&num_len) {
        return None;
    }
    let ep = trimmed[..num_len].parse::<u16>().ok()?;
    if ep == 0 {
        return None;
    }
    let rest_raw = &trimmed[num_len..];
    let rest = rest_raw.trim();
    let has_explicit_sep = rest.starts_with(['-', '–', '—', '.', '_']);
    if num_len == 1 && !rest.is_empty() && !has_explicit_sep {
        return None;
    }
    if !rest.is_empty() && !has_explicit_sep && !rest_raw.starts_with(' ') {
        return None;
    }
    let rest_clean = rest
        .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '-' | '–' | '—' | '.' | '_'))
        .trim();
    if rest_clean.is_empty() {
        return Some((ep, None));
    }
    let (parsed, _) = parse_title_and_metadata_inner(rest_clean);
    let ep_title = if !parsed.display_title.is_empty()
        && parsed.display_title.chars().any(|c| c.is_alphabetic())
    {
        Some(parsed.display_title)
    } else {
        None
    };
    Some((ep, ep_title))
}

fn is_episode_title_stop_tag(lower: &str) -> bool {
    matches!(
        lower,
        "dual"
            | "multi"
            | "subbed"
            | "dubbed"
            | "uncensored"
            | "uncut"
            | "internal"
            | "limited"
            | "xvid"
            | "divx"
            | "aac2"
            | "dd5"
            | "ddp5"
            | "ac3"
            | "5ch"
            | "2ch"
            | "h264"
            | "h265"
            | "x264"
            | "x265"
    ) || (lower.len() == 8 && lower.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn is_release_tag(lower: &str) -> bool {
    matches!(
        lower,
        "bluray"
            | "blu-ray"
            | "bd"
            | "bdrip"
            | "bdremux"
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
            | "8bit"
            | "10bit"
            | "hdr"
            | "hdr10"
            | "aac"
            | "ac3"
            | "eac3"
            | "ddp"
            | "dts"
            | "flac"
            | "opus"
            | "truehd"
            | "atmos"
            | "hevc"
            | "av1"
            | "dual-audio"
    )
}

/// Probes duration, resolution, codecs, and embedded container tags (`title`, `description`,
/// `synopsis`, `comment`) via `ffprobe` (silently skipped if unavailable).
fn probe_with_ffprobe(path: &Path, meta: &mut MediaMetadata) {
    let mut cmd = Command::new("ffprobe");
    cmd.args([
        "-v",
        "error",
        "-show_entries",
        "format=duration:format_tags=title,description,comment,synopsis:stream=codec_type,codec_name,width,height",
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
        #[serde(default)]
        tags: HashMap<String, String>,
    }

    let Ok(parsed) = serde_json::from_slice::<FfprobeOut>(&output.stdout) else {
        return;
    };

    if let Some(format) = parsed.format {
        if let Some(dur) = format
            .duration
            .as_deref()
            .and_then(|d| d.parse::<f64>().ok())
            && dur > 0.0
        {
            meta.duration_secs = Some(dur);
        }
        apply_embedded_format_tags(path, &format.tags, meta);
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

/// Populates offline `overview` and `episode_title` from embedded MKV/MP4 container tags
/// while filtering out noisy encoder strings and raw release filenames.
fn apply_embedded_format_tags(
    path: &Path,
    tags: &HashMap<String, String>,
    meta: &mut MediaMetadata,
) {
    let find_tag = |key: &str| -> Option<&str> {
        tags.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim())
            .filter(|v| !v.is_empty())
    };

    if meta.overview.is_none() {
        let candidate = find_tag("synopsis")
            .or_else(|| find_tag("description"))
            .or_else(|| {
                find_tag("comment").filter(|c| {
                    let lower = c.to_ascii_lowercase();
                    !lower.starts_with("http://")
                        && !lower.starts_with("https://")
                        && !lower.starts_with("encoded by")
                        && !lower.starts_with("ripped by")
                        && !lower.starts_with("lavf")
                        && c.len() >= 12
                })
            });
        if let Some(desc) = candidate {
            meta.overview = Some(desc.to_string());
        }
    }

    if meta.episode.is_some()
        && meta.episode_title.is_none()
        && let Some(raw_title) = find_tag("title")
    {
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let lower = raw_title.to_ascii_lowercase();
        let looks_like_release = lower.contains("1080p")
            || lower.contains("720p")
            || lower.contains("2160p")
            || lower.contains("x264")
            || lower.contains("x265")
            || lower.contains("bluray")
            || lower.ends_with(".mkv")
            || lower.ends_with(".mp4");
        if !looks_like_release
            && !raw_title.eq_ignore_ascii_case(&meta.display_title)
            && !raw_title.eq_ignore_ascii_case(&stem)
        {
            // If the embedded title repeats `"Show - S01E02 - Episode Name"`, extract only
            // the clean episode subtitle; if it is purely `"Show - S01E02"`, skip it.
            let (tag_parsed, _) = parse_title_and_metadata_inner(raw_title);
            if tag_parsed.season.is_some() || tag_parsed.episode.is_some() {
                if let Some(clean_ep) = tag_parsed.episode_title {
                    meta.episode_title = Some(clean_ep);
                }
            } else {
                meta.episode_title = Some(raw_title.to_string());
            }
        }
    }
}

#[derive(Debug, Clone)]
struct TmdbShowInfo {
    id: u64,
    name: String,
    year: Option<u16>,
    overview: Option<String>,
    rating: Option<f32>,
    poster_path: Option<PathBuf>,
}

/// Queries TMDB v3 API to enrich `meta` with official title, episode title, episode/movie
/// description, rating, and cached poster. Reuses per-pass `tmdb_shows` cache across episodes.
fn enrich_from_tmdb(
    api_key: &str,
    meta: &mut MediaMetadata,
    tmdb_shows: &mut HashMap<(String, Option<u16>), Option<TmdbShowInfo>>,
) {
    let api_key = api_key.trim();
    if api_key.is_empty() || meta.display_title.trim().is_empty() {
        return;
    }

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(6)))
        .build();
    let agent: ureq::Agent = config.into();

    let is_tv = meta.season.is_some();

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
    #[derive(Deserialize)]
    struct TmdbEpisode {
        name: Option<String>,
        overview: Option<String>,
        vote_average: Option<f32>,
    }

    if is_tv {
        let cache_key = (meta.display_title.to_ascii_lowercase(), meta.year);
        let show = if let Some(cached) = tmdb_shows.get(&cache_key) {
            cached.clone()
        } else {
            let mut req = agent
                .get("https://api.themoviedb.org/3/search/tv")
                .query("api_key", api_key)
                .query("query", &meta.display_title);
            if let Some(y) = meta.year {
                let year_str = y.to_string();
                req = req.query("first_air_date_year", &year_str);
            }
            let fetched = req
                .call()
                .ok()
                .and_then(|mut resp| resp.body_mut().read_json::<TmdbResponse>().ok())
                .and_then(|parsed| parsed.results.into_iter().next())
                .map(|first| {
                    let poster_path = first
                        .poster_path
                        .as_deref()
                        .and_then(|rel| download_tmdb_poster(&agent, first.id, rel));
                    let year = first
                        .first_air_date
                        .as_deref()
                        .filter(|d| d.len() >= 4)
                        .and_then(|d| d[..4].parse::<u16>().ok());
                    TmdbShowInfo {
                        id: first.id,
                        name: first
                            .name
                            .or(first.title)
                            .filter(|s| !s.trim().is_empty())
                            .unwrap_or_else(|| meta.display_title.clone()),
                        year,
                        overview: first.overview.filter(|s| !s.trim().is_empty()),
                        rating: first.vote_average.filter(|r| *r > 0.0),
                        poster_path,
                    }
                });
            tmdb_shows.insert(cache_key, fetched.clone());
            fetched
        };

        let Some(show) = show else {
            return;
        };

        meta.display_title = show.name;
        if let Some(y) = show.year {
            meta.year = Some(y);
        }
        if let Some(r) = show.rating {
            meta.rating = Some(r);
        }
        if let Some(ov) = show.overview {
            meta.overview = Some(ov);
        }
        if let Some(poster) = show.poster_path {
            meta.poster_path = Some(poster);
        }

        // Fetch individual episode title & description from TMDB TV Episode endpoint.
        if let (Some(s), Some(e)) = (meta.season, meta.episode) {
            let ep_url = format!(
                "https://api.themoviedb.org/3/tv/{}/season/{s}/episode/{e}",
                show.id
            );
            if let Ok(mut resp) = agent.get(&ep_url).query("api_key", api_key).call()
                && let Ok(ep) = resp.body_mut().read_json::<TmdbEpisode>()
            {
                if let Some(name) = ep.name
                    && !name.trim().is_empty()
                {
                    meta.episode_title = Some(name.trim().to_string());
                }
                if let Some(ov) = ep.overview
                    && !ov.trim().is_empty()
                {
                    meta.overview = Some(ov.trim().to_string());
                }
                if let Some(r) = ep.vote_average
                    && r > 0.0
                {
                    meta.rating = Some(r);
                }
            }
        }

        meta.from_tmdb = true;
        return;
    }

    let mut req = agent
        .get("https://api.themoviedb.org/3/search/movie")
        .query("api_key", api_key)
        .query("query", &meta.display_title);
    if let Some(y) = meta.year {
        let year_str = y.to_string();
        req = req.query("year", &year_str);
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

    if let Some(poster_rel) = first.poster_path.as_deref()
        && let Some(local_poster) = download_tmdb_poster(&agent, first.id, poster_rel)
    {
        meta.poster_path = Some(local_poster);
    }

    meta.from_tmdb = true;
}

fn download_tmdb_poster(agent: &ureq::Agent, id: u64, poster_rel: &str) -> Option<PathBuf> {
    let posters_dir = AppSettings::posters_dir();
    fs::create_dir_all(&posters_dir).ok()?;
    let local_poster = posters_dir.join(format!("tmdb_{id}.jpg"));
    if local_poster.is_file() {
        return Some(local_poster);
    }
    let url = format!("https://image.tmdb.org/t/p/w342{poster_rel}");
    let mut img_resp = agent.get(&url).call().ok()?;
    let bytes = img_resp.body_mut().read_to_vec().ok()?;
    fs::write(&local_poster, bytes).ok()?;
    Some(local_poster)
}

/// Batch-oriented disk cache for `MediaMetadata` so large folders only read and
/// write `metadata.json` once per enrichment pass (atomically via temp + rename).
pub struct MetadataCache {
    entries: HashMap<String, MediaMetadata>,
    tmdb_shows: HashMap<(String, Option<u16>), Option<TmdbShowInfo>>,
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
            tmdb_shows: HashMap::new(),
            dirty: false,
        }
    }

    pub fn resolve(&mut self, path: &Path, tmdb_api_key: &str) -> MediaMetadata {
        let key = cache_key_for_path(path);
        let wants_tmdb = !tmdb_api_key.trim().is_empty();

        if let Some(cached) = self.entries.get(&key)
            && (!wants_tmdb || cached.from_tmdb)
        {
            let mut result = cached.clone();
            if !result.from_tmdb {
                let reparsed = parse_filename_metadata(path);
                let title_changed = !reparsed.display_title.is_empty()
                    && reparsed.display_title != result.display_title;
                let season_changed =
                    reparsed.season.is_some() && reparsed.season != result.season;
                let episode_changed =
                    reparsed.episode.is_some() && reparsed.episode != result.episode;
                let filled_missing = (result.year.is_none() && reparsed.year.is_some())
                    || (result.episode_title.is_none() && reparsed.episode_title.is_some())
                    || (result.resolution.is_none() && reparsed.resolution.is_some())
                    || (result.video_codec.is_none() && reparsed.video_codec.is_some());
                if title_changed || season_changed || episode_changed || filled_missing {
                    if title_changed {
                        result.display_title = reparsed.display_title;
                    }
                    result.year = result.year.or(reparsed.year);
                    if season_changed {
                        result.season = reparsed.season;
                    }
                    if episode_changed {
                        result.episode = reparsed.episode;
                    }
                    result.episode_title = result.episode_title.or(reparsed.episode_title);
                    result.resolution = result.resolution.or(reparsed.resolution);
                    result.video_codec = result.video_codec.or(reparsed.video_codec);
                    self.entries.insert(key, result.clone());
                    self.dirty = true;
                }
            }
            return result;
        }

        let mut meta = parse_filename_metadata(path);
        probe_with_ffprobe(path, &mut meta);
        if wants_tmdb {
            enrich_from_tmdb(tmdb_api_key, &mut meta, &mut self.tmdb_shows);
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
            if let Err(rm_err) = fs::remove_file(&tmp_path) {
                eprintln!("[vuly][metadata] failed to remove temp cache: {rm_err}");
            }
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

    #[test]
    fn parses_anime_bracketed_release_filename() {
        let path = Path::new("[FLAV1N] World Trigger - S01E39 (BD 1080p 10bit AV1 Opus).mkv");
        let meta = parse_filename_metadata(path);
        assert_eq!(meta.display_title, "World Trigger");
        assert_eq!(meta.season, Some(1));
        assert_eq!(meta.episode, Some(39));
        assert_eq!(meta.resolution.as_deref(), Some("1080p"));
        assert_eq!(meta.video_codec.as_deref(), Some("AV1"));

        // Preserves bracketed SxxExx while still stripping release group & checksum tags
        let alt = Path::new("[SubsPlease] Frieren – [S01E04] [1080p][HEVC][ABC12345].mkv");
        let alt_meta = parse_filename_metadata(alt);
        assert_eq!(alt_meta.display_title, "Frieren");
        assert_eq!(alt_meta.season, Some(1));
        assert_eq!(alt_meta.episode, Some(4));
        assert_eq!(alt_meta.resolution.as_deref(), Some("1080p"));
        assert_eq!(alt_meta.video_codec.as_deref(), Some("HEVC"));

        // Fansub dash-episode format (`- 01`, `- 12v2`)
        let fansub = Path::new("[SubsPlease] Frieren - 01 (1080p) [ABC12345].mkv");
        let fansub_meta = parse_filename_metadata(fansub);
        assert_eq!(fansub_meta.display_title, "Frieren");
        assert_eq!(fansub_meta.season, Some(1));
        assert_eq!(fansub_meta.episode, Some(1));
        assert_eq!(fansub_meta.resolution.as_deref(), Some("1080p"));

        let rev = Path::new("[SubsPlease] Frieren - 12v2 (1080p) [DEADBEEF].mkv");
        let rev_meta = parse_filename_metadata(rev);
        assert_eq!(rev_meta.display_title, "Frieren");
        assert_eq!(rev_meta.season, Some(1));
        assert_eq!(rev_meta.episode, Some(12));
    }

    #[test]
    fn preserves_interior_hyphens_and_leading_year_titles() {
        let spider = parse_filename_metadata(Path::new("Spider-Man.No.Way.Home.2021.1080p.mp4"));
        assert_eq!(spider.display_title, "Spider-Man No Way Home");
        assert_eq!(spider.year, Some(2021));
        assert_eq!(spider.resolution.as_deref(), Some("1080p"));
        assert_eq!(spider.season, None);
        assert_eq!(spider.episode, None);

        let xmen = parse_filename_metadata(Path::new("X-Men - Days of Future Past (2014).mkv"));
        assert_eq!(xmen.display_title, "X-Men - Days of Future Past");
        assert_eq!(xmen.year, Some(2014));
        assert_eq!(xmen.season, None);

        let odyssey =
            parse_filename_metadata(Path::new("[Group] 2001 A Space Odyssey (1968).mkv"));
        assert_eq!(odyssey.display_title, "2001 A Space Odyssey");
        assert_eq!(odyssey.year, Some(1968));
        assert_eq!(odyssey.season, None);
    }

    #[test]
    fn cleans_folder_titles() {
        assert_eq!(
            clean_folder_title(Path::new(
                r"D:\Anime\[FLAV1N] World Trigger (BD 1080p 10bit AV1 Opus)"
            )),
            "World Trigger"
        );
        assert_eq!(
            clean_folder_title(Path::new(
                r"D:\Shows\World.Trigger.2014.BDRemux.1080p.DDP.HEVC"
            )),
            "World Trigger"
        );
        assert_eq!(
            clean_folder_title(Path::new(r"D:\Videos\Movies")),
            "Movies"
        );
        // Drive root / plain root falls back safely without panicking or emptying
        assert_eq!(clean_folder_title(Path::new(r"D:\")), r"D:\");
    }

    #[test]
    fn parses_extended_series_patterns_inline_titles_and_parent_seasons() {
        // S01E02 with inline episode title
        let bb = parse_filename_metadata(Path::new(
            "Breaking.Bad.S01E02.Cat's.in.the.Bag.1080p.BluRay.x264.mkv",
        ));
        assert_eq!(bb.display_title, "Breaking Bad");
        assert_eq!(bb.season, Some(1));
        assert_eq!(bb.episode, Some(2));
        assert_eq!(bb.episode_title.as_deref(), Some("Cat's in the Bag"));
        assert_eq!(bb.resolution.as_deref(), Some("1080p"));
        assert_eq!(bb.video_codec.as_deref(), Some("H.264"));

        // 1x02 pattern with inline episode title
        let xpat = parse_filename_metadata(Path::new(
            "The.Expanse.2x05.Home.720p.WEB-DL.mkv",
        ));
        assert_eq!(xpat.display_title, "The Expanse");
        assert_eq!(xpat.season, Some(2));
        assert_eq!(xpat.episode, Some(5));
        assert_eq!(xpat.episode_title.as_deref(), Some("Home"));

        // Split `Season 2 Episode 10` pattern
        let split = parse_filename_metadata(Path::new(
            "Severance Season 2 Episode 10 - Cold Harbor (1080p).mkv",
        ));
        assert_eq!(split.display_title, "Severance");
        assert_eq!(split.season, Some(2));
        assert_eq!(split.episode, Some(10));
        assert_eq!(split.episode_title.as_deref(), Some("Cold Harbor"));

        // Fansub episode inside `Season 2` folder inherits season 2 instead of defaulting to 1
        let s2_fansub = parse_filename_metadata(Path::new(
            r"D:\Anime\Frieren\Season 2\[SubsPlease] Frieren - 05 (1080p) [ABC12345].mkv",
        ));
        assert_eq!(s2_fansub.display_title, "Frieren");
        assert_eq!(s2_fansub.season, Some(2));
        assert_eq!(s2_fansub.episode, Some(5));
        assert_eq!(s2_fansub.episode_title, None);

        // Bare numbered episode inside `Season 3` uses grandparent folder for show title
        let bare = parse_filename_metadata(Path::new(
            r"D:\Shows\Dark\Season 3\01 - Deja-vu.mkv",
        ));
        assert_eq!(bare.display_title, "Dark");
        assert_eq!(bare.season, Some(3));
        assert_eq!(bare.episode, Some(1));
        assert_eq!(bare.episode_title.as_deref(), Some("Deja-vu"));

        // Specials folder maps to season 0
        let special = parse_filename_metadata(Path::new(
            r"D:\Anime\Mob Psycho\Specials\Mob Psycho - Ep 01 - Reigen.mkv",
        ));
        assert_eq!(special.display_title, "Mob Psycho");
        assert_eq!(special.season, Some(0));
        assert_eq!(special.episode, Some(1));
        assert_eq!(special.episode_title.as_deref(), Some("Reigen"));
    }

    #[test]
    fn extracts_embedded_ffprobe_tags_and_skips_noise() {
        let path = Path::new("Andor.S01E01.mkv");
        let mut meta = parse_filename_metadata(path);
        let mut tags = HashMap::new();
        tags.insert("TITLE".to_string(), "Kassa".to_string());
        tags.insert(
            "DESCRIPTION".to_string(),
            "Cassian Andor's reckless search for his sister triggers an Imperial investigation."
                .to_string(),
        );
        apply_embedded_format_tags(path, &tags, &mut meta);
        assert_eq!(meta.episode_title.as_deref(), Some("Kassa"));
        assert!(meta.overview.as_deref().unwrap().starts_with("Cassian Andor"));

        // Noisy encoder comment and release-like title are ignored
        let mut noisy_meta = parse_filename_metadata(path);
        let mut noisy = HashMap::new();
        noisy.insert("title".to_string(), "Andor.S01E01.1080p.x265.mkv".to_string());
        noisy.insert("comment".to_string(), "Encoded by ReleaseGroup".to_string());
        apply_embedded_format_tags(path, &noisy, &mut noisy_meta);
        assert_eq!(noisy_meta.episode_title, None);
        assert_eq!(noisy_meta.overview, None);

        // Audit regression: embedded titles repeating "Show - S01E01" are skipped, while
        // "Show - S01E01 - Episode Name" strips the redundant show/episode prefix.
        let mut dup_meta = parse_filename_metadata(path);
        let mut dup = HashMap::new();
        dup.insert("title".to_string(), "Andor - S01E01".to_string());
        apply_embedded_format_tags(path, &dup, &mut dup_meta);
        assert_eq!(dup_meta.episode_title, None);

        let mut prefixed_meta = parse_filename_metadata(path);
        let mut prefixed = HashMap::new();
        prefixed.insert("title".to_string(), "Andor - S01E01 - Kassa".to_string());
        apply_embedded_format_tags(path, &prefixed, &mut prefixed_meta);
        assert_eq!(prefixed_meta.episode_title.as_deref(), Some("Kassa"));

        // Audit regression: dash-separated `S01 - E02` parses cleanly
        let dash_split = parse_filename_metadata(Path::new("Andor - S01 - E02 - That Would Be Me.mkv"));
        assert_eq!(dash_split.display_title, "Andor");
        assert_eq!(dash_split.season, Some(1));
        assert_eq!(dash_split.episode, Some(2));
        assert_eq!(dash_split.episode_title.as_deref(), Some("That Would Be Me"));

        // Audit regression: parenthesized group tags after an inline episode title do not leak
        // into `episode_title`, while `(Part 1)` suffixes are preserved.
        let with_group =
            parse_filename_metadata(Path::new("[Group] Frieren - 01 - The Journey's End (SubGroup 1080p).mkv"));
        assert_eq!(with_group.episode_title.as_deref(), Some("The Journey's End"));
        assert_eq!(with_group.resolution.as_deref(), Some("1080p"));

        let with_part =
            parse_filename_metadata(Path::new("Andor - S01E03 - Reckoning (Part 1) (1080p).mkv"));
        assert_eq!(with_part.episode_title.as_deref(), Some("Reckoning Part 1"));

        // Audit regression: single-digit numbered episode files inside `Season N` folders parse cleanly
        let single_digit =
            parse_filename_metadata(Path::new(r"D:\Shows\Dark\Season 1\1 - Secrets.mkv"));
        assert_eq!(single_digit.display_title, "Dark");
        assert_eq!(single_digit.season, Some(1));
        assert_eq!(single_digit.episode, Some(1));
        assert_eq!(single_digit.episode_title.as_deref(), Some("Secrets"));

        // Audit regression: MetadataCache::resolve upgrades stale non-TMDB season=1 to parent Season 2
        let s2_path = Path::new(r"D:\Anime\Frieren\Season 2\[SubsPlease] Frieren - 05 (1080p).mkv");
        let mut stale = parse_filename_metadata(s2_path);
        stale.season = Some(1);
        let mut cache = MetadataCache {
            entries: HashMap::from([(cache_key_for_path(s2_path), stale)]),
            tmdb_shows: HashMap::new(),
            dirty: false,
        };
        let upgraded = cache.resolve(s2_path, "");
        assert_eq!(upgraded.season, Some(2));
        assert!(cache.dirty);
        cache.dirty = false; // prevent Drop from touching real user cache on disk
    }
}
