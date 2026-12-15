#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod discord;
mod library;
mod metadata;
mod player;
mod playlist;
mod settings;
mod thumbnails;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use clap::Parser;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{CloseRequestResponse, ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::discord::{DiscordRpcController, PresenceState};
use crate::library::{LibraryDb, LibraryFilter, MediaRecord};
use crate::metadata::{MediaMetadata, MetadataCache, parse_filename_metadata};
use crate::player::gl_renderer::attach_mpv_gl_renderer;
use crate::player::{MpvPlayer, format_hms};
use crate::playlist::{Playlist, SUPPORTED_EXTENSIONS, clean_canonical_path};
use crate::settings::{
    AppSettings, KeyBindings, ShortcutAction, cache_stats, clear_cache, format_bytes,
    normalize_key_chord,
};
use crate::thumbnails::{cached_thumb_path, get_or_generate_thumbnail};

slint::include_modules!();

/// Vuly — Your video library, without the weight.
///
/// A lightweight, hardware-accelerated desktop video player powered by libmpv and Slint.
#[derive(Parser, Debug)]
#[command(
    name = "vuly",
    version,
    about = "Vuly — Your video library, without the weight.",
    long_about = "Vuly is a lightweight, cross-platform desktop video player and local media library powered by libmpv and Slint.\n\nOpening a single video file automatically populates the playlist with supported sibling videos in natural sorted order."
)]
struct Cli {
    /// Open with the Haruna-style playlist drawer expanded
    #[arg(short = 'p', long = "playlist")]
    playlist: bool,

    /// Start in fullscreen mode
    #[arg(short = 'f', long = "fullscreen")]
    fullscreen: bool,

    /// Start in the standalone poster grid library view
    #[arg(short = 'l', long = "library")]
    library: bool,

    /// Internal CI self-check: verify libmpv initializes cleanly and exit
    #[arg(long = "check-mpv", hide = true)]
    check_mpv: bool,

    /// Local video file or folder to play immediately
    #[arg(value_name = "FILE_OR_FOLDER")]
    file_or_folder: Option<PathBuf>,
}

struct AppContext {
    player: MpvPlayer,
    discord: DiscordRpcController,
    playlist: RefCell<Playlist>,
    library: RefCell<Option<LibraryDb>>,
    settings: RefCell<AppSettings>,
    metadata_map: RefCell<HashMap<PathBuf, MediaMetadata>>,
    thumb_map: RefCell<HashMap<PathBuf, PathBuf>>,
    playlist_model: Rc<VecModel<PlaylistEntry>>,
    library_model: Rc<VecModel<LibraryItem>>,
    folders_model: Rc<VecModel<LibraryFolderEntry>>,
    seasons_model: Rc<VecModel<SeasonEntry>>,
    shortcuts_model: Rc<VecModel<ShortcutEntry>>,
    enrich_gen: Arc<AtomicU64>,
    hud_timer: Timer,
    osd_timer: Timer,
    duration_secs: Cell<f64>,
    last_position_secs: Cell<f64>,
    pending_resume_secs: Cell<Option<f64>>,
    last_scrub_seek: Cell<Option<Instant>>,
    last_progress_save: Cell<Option<Instant>>,
    last_rpc_playing: Cell<Option<bool>>,
    last_rpc_has_duration: Cell<bool>,
}

impl AppContext {
    fn new(player: MpvPlayer, settings: AppSettings, library: Option<LibraryDb>) -> Self {
        let discord = DiscordRpcController::new(settings.discord_rpc, settings.discord_app_id.clone());
        Self {
            player,
            discord,
            playlist: RefCell::new(Playlist::new()),
            library: RefCell::new(library),
            settings: RefCell::new(settings),
            metadata_map: RefCell::new(HashMap::new()),
            thumb_map: RefCell::new(HashMap::new()),
            playlist_model: Rc::new(VecModel::default()),
            library_model: Rc::new(VecModel::default()),
            folders_model: Rc::new(VecModel::default()),
            seasons_model: Rc::new(VecModel::default()),
            shortcuts_model: Rc::new(VecModel::default()),
            enrich_gen: Arc::new(AtomicU64::new(0)),
            hud_timer: Timer::default(),
            osd_timer: Timer::default(),
            duration_secs: Cell::new(0.0),
            last_position_secs: Cell::new(0.0),
            pending_resume_secs: Cell::new(None),
            last_scrub_seek: Cell::new(None),
            last_progress_save: Cell::new(None),
            last_rpc_playing: Cell::new(None),
            last_rpc_has_duration: Cell::new(false),
        }
    }

    fn sync_discord_presence(&self, ui: &AppWindow) {
        if !ui.get_has_media() {
            self.last_rpc_playing.set(None);
            self.last_rpc_has_duration.set(false);
            self.discord.update(None);
            return;
        }
        let title = {
            let np = ui.get_now_playing_title().to_string();
            if !np.trim().is_empty() {
                np
            } else {
                ui.get_current_title().to_string()
            }
        };
        let subtitle = ui.get_now_playing_meta().to_string();
        let is_playing = ui.get_is_playing();
        let duration_secs = self.duration_secs.get();
        let position_secs = self.last_position_secs.get();

        self.last_rpc_playing.set(Some(is_playing));
        self.last_rpc_has_duration.set(duration_secs > 1.0);
        self.discord.update(Some(PresenceState {
            title,
            subtitle,
            is_playing,
            position_secs,
            duration_secs,
        }));
    }

    fn show_osd(&self, ui: &AppWindow, message: impl Into<String>) {
        ui.set_osd_text(message.into().into());
        ui.set_osd_visible(true);

        let ui_weak = ui.as_weak();
        self.osd_timer
            .start(TimerMode::SingleShot, Duration::from_millis(1800), move || {
                if let Some(ui) = ui_weak.upgrade() {
                    ui.set_osd_visible(false);
                }
            });
    }

    fn bump_hud(&self, ui: &AppWindow) {
        ui.set_hud_visible(true);
        let delay_ms = self.settings.borrow().hud_hide_ms;

        let ui_weak = ui.as_weak();
        self.hud_timer
            .start(TimerMode::SingleShot, Duration::from_millis(delay_ms), move || {
                if let Some(ui) = ui_weak.upgrade()
                    && ui.get_is_playing()
                    && !ui.get_hud_hovered()
                    && !ui.get_settings_open()
                    && !ui.get_show_library()
                {
                    ui.set_hud_visible(false);
                }
            });
    }

    fn refresh_cache_summary(&self, ui: &AppWindow) {
        let (count, bytes) = cache_stats();
        ui.set_cache_summary(format!("{count} files · {}", format_bytes(bytes)).into());
    }

    fn active_folder_path(&self, ui: &AppWindow) -> Option<PathBuf> {
        let raw = ui.get_active_library_folder().to_string();
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(PathBuf::from(trimmed))
        }
    }

    fn sync_shortcuts_ui(&self, ui: &AppWindow) {
        let bindings = self.settings.borrow().keybindings.clone();
        let entries: Vec<ShortcutEntry> = ShortcutAction::ALL
            .iter()
            .map(|&action| ShortcutEntry {
                id: action.id().into(),
                label: action.label().into(),
                key_label: bindings.get(action).into(),
            })
            .collect();
        self.shortcuts_model.set_vec(entries);
        ui.set_shortcut_footer(bindings.footer_summary().into());
    }

    fn active_season_filter(ui: &AppWindow) -> Option<u16> {
        let raw = ui.get_active_library_season();
        (raw >= 0).then_some(raw as u16)
    }

    fn set_active_folder(&self, ui: &AppWindow, folder: Option<&Path>) {
        let next = folder
            .map(|p| clean_canonical_path(p).to_string_lossy().into_owned())
            .unwrap_or_default();
        if ui.get_active_library_folder().as_str() != next {
            ui.set_active_library_folder(next.clone().into());
            ui.set_active_library_season(-1);
        }
        if self.settings.borrow().active_library_folder != next {
            self.settings.borrow_mut().active_library_folder = next;
            self.save_settings_and_log();
        }
    }

    fn refresh_library_summary(&self, ui: &AppWindow) {
        let active_dir = self.active_folder_path(ui);
        let (global_stats, folder_stats) = {
            let db_guard = self.library.borrow();
            match db_guard.as_ref() {
                Some(db) => {
                    let global = db.stats();
                    let scoped = match active_dir.as_deref() {
                        Some(dir) => db.stats_for_folder(Some(dir)),
                        None => crate::library::LibraryStats::default(),
                    };
                    (global, scoped)
                }
                None => (
                    crate::library::LibraryStats::default(),
                    crate::library::LibraryStats::default(),
                ),
            }
        };
        ui.set_library_total_count(folder_stats.total_items as i32);
        ui.set_library_summary(
            format!(
                "{} videos · {} watched · {} folders",
                global_stats.total_items, global_stats.watched_items, global_stats.folder_count
            )
            .into(),
        );
    }

    fn save_settings_and_log(&self) {
        if let Err(err) = self.settings.borrow().save() {
            eprintln!("[vuly][settings] {err}");
        }
    }

    /// Immediately checkpoints the currently active video's watch position into SQLite.
    fn flush_current_watch_progress(&self) {
        let duration = self.duration_secs.get();
        let position = self.last_position_secs.get();
        if duration <= 0.0 || position <= 0.0 {
            return;
        }
        let Some(current) = self.playlist.borrow().current().cloned() else {
            return;
        };
        if let Some(db) = self.library.borrow().as_ref()
            && let Err(err) = db.save_watch_progress(&current.path, position, duration)
        {
            eprintln!("[vuly][library] {err}");
        }
        self.last_progress_save.set(Some(Instant::now()));
    }

    fn build_library_item(record: &MediaRecord, filter: LibraryFilter) -> LibraryItem {
        let artwork_path = record.artwork_path().map(Path::to_path_buf).or_else(|| {
            let p = cached_thumb_path(&record.path);
            p.is_file().then_some(p)
        });
        let (artwork, has_artwork) = match artwork_path.and_then(|p| Image::load_from_path(&p).ok())
        {
            Some(img) => (img, true),
            None => (Image::default(), false),
        };

        LibraryItem {
            path: record.path.to_string_lossy().into_owned().into(),
            title: record.display_title.clone().into(),
            subtitle: record.card_subtitle(filter).into(),
            badge: record.badge_text().into(),
            episode_tag: record.episode_tag().into(),
            episode_title: record.episode_title_text().into(),
            size_text: record.size_text().into(),
            duration_text: record.duration_text().into(),
            specs_text: record.specs_text().into(),
            status_text: record.status_text().into(),
            overview: record.content_overview().into(),
            artwork,
            has_artwork,
            watch_progress: record.watch_progress(),
            watched: record.watched,
        }
    }

    fn refresh_library_seasons(&self, ui: &AppWindow, active_folder: Option<&Path>) -> Option<u16> {
        let seasons = match active_folder {
            Some(dir) => self
                .library
                .borrow()
                .as_ref()
                .map(|db| db.list_seasons(dir))
                .unwrap_or_default(),
            None => Vec::new(),
        };

        let mut season_filter = Self::active_season_filter(ui);
        if let Some(sel) = season_filter
            && !seasons.iter().any(|s| s.season == sel)
        {
            ui.set_active_library_season(-1);
            season_filter = None;
        }

        let season_entries: Vec<SeasonEntry> = seasons
            .iter()
            .map(|s| SeasonEntry {
                season: i32::from(s.season),
                label: s.label().into(),
                count_label: s.count_label().into(),
                progress: s.progress(),
                completed: s.completed(),
            })
            .collect();
        self.seasons_model.set_vec(season_entries);
        season_filter
    }

    fn refresh_library_hero(&self, ui: &AppWindow, active_folder: Option<&Path>) {
        let season_filter = Self::active_season_filter(ui);
        if let Some(dir) = active_folder
            && let Some(db) = self.library.borrow().as_ref()
        {
            let hero = db.folder_hero(dir, season_filter);
            let stats = hero.stats_line();
            let progress = hero.watch_progress();
            ui.set_library_hero_title(hero.folder_title.into());
            ui.set_library_hero_stats(stats.into());
            ui.set_library_hero_progress(progress);
            ui.set_library_hero_next_label(hero.next_up_label.into());
            let next_path = hero
                .next_up_path
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            ui.set_library_hero_next_path(next_path.into());
        } else {
            ui.set_library_hero_title("".into());
            ui.set_library_hero_stats("".into());
            ui.set_library_hero_progress(0.0);
            ui.set_library_hero_next_label("".into());
            ui.set_library_hero_next_path("".into());
        }
    }

    /// Reloads the standalone library view (strictly scoped to the currently active
    /// folder and optional season) plus registered folder & season chips from SQLite.
    fn sync_library_ui(&self, ui: &AppWindow) {
        let filter = LibraryFilter::from_index(ui.get_library_filter());
        let search = ui.get_library_search().to_string();

        let folders = {
            let db_guard = self.library.borrow();
            match db_guard.as_ref() {
                Some(db) => db.list_folders().unwrap_or_else(|err| {
                    eprintln!("[vuly][library] {err}");
                    Vec::new()
                }),
                None => Vec::new(),
            }
        };

        // Ensure an active registered folder is selected whenever folders exist;
        // if no folders are registered, show an empty library (never loose Open File items).
        let current_active = self.active_folder_path(ui);
        let active_folder: Option<PathBuf> = if folders.is_empty() {
            self.set_active_folder(ui, None);
            None
        } else if let Some(ref cur) = current_active
            && folders.iter().any(|f| f == cur)
        {
            Some(cur.clone())
        } else {
            let fallback = folders.last().cloned();
            self.set_active_folder(ui, fallback.as_deref());
            fallback
        };

        let season_filter = self.refresh_library_seasons(ui, active_folder.as_deref());

        let records = match active_folder.as_deref() {
            Some(dir) => {
                let db_guard = self.library.borrow();
                match db_guard.as_ref() {
                    Some(db) => db
                        .query(filter, &search, Some(dir), season_filter)
                        .unwrap_or_else(|err| {
                            eprintln!("[vuly][library] {err}");
                            Vec::new()
                        }),
                    None => Vec::new(),
                }
            }
            None => Vec::new(),
        };

        // Pre-seed in-memory metadata & thumbnail caches from SQLite records.
        {
            let mut meta_map = self.metadata_map.borrow_mut();
            let mut thumb_map = self.thumb_map.borrow_mut();
            for rec in &records {
                meta_map
                    .entry(rec.path.clone())
                    .or_insert_with(|| rec.to_metadata());
                if let Some(tp) = &rec.thumb_path
                    && tp.is_file()
                {
                    thumb_map
                        .entry(rec.path.clone())
                        .or_insert_with(|| tp.clone());
                }
            }
        }

        let items: Vec<LibraryItem> = records
            .iter()
            .map(|r| Self::build_library_item(r, filter))
            .collect();
        self.library_model.set_vec(items);

        let folder_entries: Vec<LibraryFolderEntry> = folders
            .into_iter()
            .map(|dir| {
                let label = dir
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| dir.to_string_lossy().into_owned());
                LibraryFolderEntry {
                    path: dir.to_string_lossy().into_owned().into(),
                    label: label.into(),
                }
            })
            .collect();
        self.folders_model.set_vec(folder_entries);
        self.refresh_library_hero(ui, active_folder.as_deref());
        self.refresh_library_summary(ui);
    }

    fn sync_now_playing_card(&self, ui: &AppWindow) {
        let current = self.playlist.borrow().current().cloned();
        let Some(item) = current else {
            ui.set_now_playing_title("".into());
            ui.set_now_playing_meta("".into());
            ui.set_now_playing_overview("".into());
            ui.set_now_playing_poster(Image::default());
            ui.set_now_playing_has_poster(false);
            return;
        };

        let meta = self
            .metadata_map
            .borrow()
            .get(&item.path)
            .cloned()
            .or_else(|| {
                self.library
                    .borrow()
                    .as_ref()
                    .and_then(|db| db.get_by_path(&item.path))
                    .map(|r| r.to_metadata())
            })
            .unwrap_or_else(|| parse_filename_metadata(&item.path));

        let base_title = if meta.display_title.is_empty() {
            item.title.clone()
        } else {
            meta.display_title.clone()
        };
        let display_title = match meta.episode_title.as_deref().map(str::trim) {
            Some(ep) if !ep.is_empty() => format!("{base_title} · {ep}"),
            _ => base_title,
        };

        ui.set_now_playing_title(display_title.clone().into());
        ui.set_now_playing_meta(meta.compact_subtitle().into());
        ui.set_now_playing_overview(meta.overview.clone().unwrap_or_default().into());
        ui.set_current_title(display_title.into());

        // Prefer TMDB poster if scraped; otherwise show the generated video thumbnail.
        let image_path = meta
            .poster_path
            .as_ref()
            .filter(|p| p.is_file())
            .cloned()
            .or_else(|| {
                self.thumb_map
                    .borrow()
                    .get(&item.path)
                    .filter(|p| p.is_file())
                    .cloned()
            })
            .or_else(|| {
                let p = cached_thumb_path(&item.path);
                p.is_file().then_some(p)
            });

        if let Some(p) = image_path
            && let Ok(img) = Image::load_from_path(&p)
        {
            ui.set_now_playing_poster(img);
            ui.set_now_playing_has_poster(true);
        } else {
            ui.set_now_playing_poster(Image::default());
            ui.set_now_playing_has_poster(false);
        }
    }

    fn build_entry(
        &self,
        idx: usize,
        path: &Path,
        fallback_title: &str,
        is_current: bool,
    ) -> PlaylistEntry {
        let meta = self
            .metadata_map
            .borrow()
            .get(path)
            .cloned()
            .unwrap_or_else(|| parse_filename_metadata(path));

        let title = if meta.display_title.is_empty() {
            fallback_title.to_string()
        } else {
            meta.display_title.clone()
        };

        let thumb_path = self.thumb_map.borrow().get(path).cloned().or_else(|| {
            let p = cached_thumb_path(path);
            p.is_file().then_some(p)
        });

        let (thumbnail, has_thumbnail) =
            match thumb_path.and_then(|p| Image::load_from_path(&p).ok()) {
                Some(img) => (img, true),
                None => (Image::default(), false),
            };

        PlaylistEntry {
            index_label: format!("{}", idx + 1).into(),
            title: title.into(),
            subtitle: meta.compact_subtitle().into(),
            thumbnail,
            has_thumbnail,
            is_current,
        }
    }

    fn sync_playlist_ui(&self, ui: &AppWindow) {
        let playlist = self.playlist.borrow();
        let current = playlist.current_index();

        let entries: Vec<PlaylistEntry> = playlist
            .items()
            .iter()
            .enumerate()
            .map(|(idx, item)| {
                self.build_entry(idx, &item.path, &item.title, current == Some(idx))
            })
            .collect();

        self.playlist_model.set_vec(entries);
        ui.set_current_playlist_index(current.map(|i| i as i32).unwrap_or(-1));
        self.sync_now_playing_card(ui);
    }

    fn play_current(&self, ui: &AppWindow) {
        // Save outgoing video's progress before loading the next item.
        self.flush_current_watch_progress();

        let current = self.playlist.borrow().current().cloned();
        match current {
            Some(item) => {
                // Record play start in SQLite & check for saved resume timestamp.
                let resume_secs = if let Some(db) = self.library.borrow().as_ref() {
                    match db.record_play_start(&item.path) {
                        Ok(pos) => pos,
                        Err(err) => {
                            eprintln!("[vuly][library] {err}");
                            0.0
                        }
                    }
                } else {
                    0.0
                };

                if let Err(err) = self.player.load_file(&item.path) {
                    eprintln!("[vuly] {err}");
                    self.show_osd(ui, format!("Error: {err}"));
                    return;
                }

                self.duration_secs.set(0.0);
                self.last_position_secs.set(0.0);
                self.last_scrub_seek.set(None);
                self.last_progress_save.set(Some(Instant::now()));

                let wants_resume = self.settings.borrow().resume_playback && resume_secs > 5.0;
                self.pending_resume_secs
                    .set(wants_resume.then_some(resume_secs));

                ui.set_show_library(false);
                ui.set_has_media(true);
                ui.set_is_playing(true);
                ui.set_progress(0.0);
                ui.set_time_current("00:00:00".into());
                ui.set_time_duration("00:00:00".into());
                ui.set_window_title(format!("{} — Vuly", item.title).into());
                self.sync_playlist_ui(ui);
                self.refresh_library_summary(ui);
                self.sync_discord_presence(ui);
                self.bump_hud(ui);
            }
            None => {
                self.player.stop();
                self.duration_secs.set(0.0);
                self.last_position_secs.set(0.0);
                self.pending_resume_secs.set(None);
                self.last_scrub_seek.set(None);
                ui.set_video_frame(Image::default());
                ui.set_has_media(false);
                ui.set_is_playing(false);
                ui.set_progress(0.0);
                ui.set_time_current("00:00:00".into());
                ui.set_time_duration("00:00:00".into());
                ui.set_current_title("".into());
                ui.set_window_title("Vuly".into());
                self.sync_playlist_ui(ui);
                self.sync_discord_presence(ui);
            }
        }
    }

    fn open_path(&self, ui: &AppWindow, path: &Path) -> bool {
        self.flush_current_watch_progress();
        let opened = self.playlist.borrow_mut().open_path(path).is_some();
        if opened {
            self.play_current(ui);
            true
        } else {
            self.show_osd(ui, "No supported video files found");
            false
        }
    }
}

struct EnrichmentUpdate {
    generation: u64,
    path: PathBuf,
    metadata: MediaMetadata,
    thumb_path: Option<PathBuf>,
}

fn spawn_enrichment_paths(
    ctx: &Rc<AppContext>,
    tx: &std::sync::mpsc::Sender<EnrichmentUpdate>,
    paths: Vec<PathBuf>,
) {
    if paths.is_empty() {
        return;
    }

    let (tmdb_key, gen_thumbs) = {
        let s = ctx.settings.borrow();
        (s.tmdb_api_key.clone(), s.generate_thumbnails)
    };

    let generation = ctx.enrich_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let gen_counter = Arc::clone(&ctx.enrich_gen);
    let tx = tx.clone();

    std::thread::spawn(move || {
        let mut cache = MetadataCache::load();
        for path in paths {
            if gen_counter.load(Ordering::Acquire) != generation {
                break;
            }
            if !path.is_file() {
                continue;
            }
            let meta = cache.resolve(&path, &tmdb_key);
            if gen_counter.load(Ordering::Acquire) != generation {
                break;
            }
            let thumb_path = if gen_thumbs {
                get_or_generate_thumbnail(&path, meta.duration_secs)
            } else {
                None
            };
            if tx
                .send(EnrichmentUpdate {
                    generation,
                    path,
                    metadata: meta,
                    thumb_path,
                })
                .is_err()
            {
                break;
            }
        }
        cache.flush();
    });
}

fn trigger_playlist_enrichment(
    ctx: &Rc<AppContext>,
    tx: &std::sync::mpsc::Sender<EnrichmentUpdate>,
) {
    let (mut ordered, current_idx) = {
        let pl = ctx.playlist.borrow();
        let list: Vec<PathBuf> = pl.items().iter().map(|i| i.path.clone()).collect();
        (list, pl.current_index())
    };
    if let Some(curr) = current_idx
        && curr < ordered.len()
    {
        let active = ordered.remove(curr);
        ordered.insert(0, active);
    }
    spawn_enrichment_paths(ctx, tx, ordered);
}

fn trigger_library_enrichment(
    ctx: &Rc<AppContext>,
    tx: &std::sync::mpsc::Sender<EnrichmentUpdate>,
    active_folder: Option<&Path>,
) {
    let Some(dir) = active_folder else {
        return;
    };
    let paths: Vec<PathBuf> = {
        let db_guard = ctx.library.borrow();
        match db_guard.as_ref() {
            Some(db) => db
                .query(LibraryFilter::All, "", Some(dir), None)
                .map(|recs| recs.into_iter().map(|r| r.path).collect())
                .unwrap_or_default(),
            None => Vec::new(),
        }
    };
    spawn_enrichment_paths(ctx, tx, paths);
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let settings = AppSettings::load();
    if cli.check_mpv {
        MpvPlayer::new(&settings.hwdec, settings.demuxer_cache_mib)
            .map_err(|e| format!("libmpv initialization error: {e}"))?;
        println!("libmpv ok");
        return Ok(());
    }
    let library = match LibraryDb::open() {
        Ok(db) => Some(db),
        Err(err) => {
            eprintln!("[vuly][library] failed to open SQLite database: {err}");
            None
        }
    };

    // Explicitly select winit + FemtoVG with native Desktop OpenGL (avoiding
    // Slint's default OpenGL ES 2.0/3.2 fallback, which breaks libplacebo on
    // AMD Windows drivers and blocks zero-copy hwdec interop).
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .require_opengl()
        .select()?;

    let player = MpvPlayer::new(&settings.hwdec, settings.demuxer_cache_mib)
        .map_err(|e| format!("libmpv initialization error: {e}"))?;
    let mpv_handle = player.shared_handle();

    let ui = AppWindow::new()?;
    attach_mpv_gl_renderer(&ui, mpv_handle)
        .map_err(|e| format!("OpenGL video bridge error: {e}"))?;

    let ctx = Rc::new(AppContext::new(player, settings.clone(), library));
    ui.set_playlist_items(ModelRc::from(ctx.playlist_model.clone()));
    ui.set_library_items(ModelRc::from(ctx.library_model.clone()));
    ui.set_library_folders(ModelRc::from(ctx.folders_model.clone()));
    ui.set_library_seasons(ModelRc::from(ctx.seasons_model.clone()));
    ui.set_shortcut_entries(ModelRc::from(ctx.shortcuts_model.clone()));

    // Sync persisted settings & SQLite library into the UI
    ui.set_setting_theme(settings.theme.clone().into());
    ui.global::<Theme>().set_light(settings.theme == "light");
    ui.set_setting_hwdec(settings.hwdec.into());
    ui.set_setting_demuxer_cache_mib(settings.demuxer_cache_mib as i32);
    ui.set_setting_hud_hide_ms(settings.hud_hide_ms as i32);
    ui.set_setting_auto_advance(settings.auto_advance);
    ui.set_setting_resume_playback(settings.resume_playback);
    ui.set_setting_generate_thumbnails(settings.generate_thumbnails);
    ui.set_library_layout(settings.library_layout.into());
    ui.set_active_library_folder(settings.active_library_folder.into());
    ui.set_setting_tmdb_api_key(settings.tmdb_api_key.into());
    ui.set_setting_discord_rpc(settings.discord_rpc);
    ui.set_setting_discord_app_id(settings.discord_app_id.into());
    ctx.sync_shortcuts_ui(&ui);
    ctx.refresh_cache_summary(&ui);
    ctx.sync_library_ui(&ui);

    let (enrich_tx, enrich_rx) = std::sync::mpsc::channel::<EnrichmentUpdate>();

    // If launched with `--library` or with no file when a library folder is registered,
    // open directly into the standalone library view.
    let start_in_library =
        cli.library || (cli.file_or_folder.is_none() && ctx.active_folder_path(&ui).is_some());
    if start_in_library {
        ui.set_show_library(true);
        let active = ctx.active_folder_path(&ui);
        trigger_library_enrichment(&ctx, &enrich_tx, active.as_deref());
    }

    // Save exact watch position to SQLite and clear Discord presence when the window closes.
    {
        let ctx = Rc::clone(&ctx);
        ui.window().on_close_requested(move || {
            ctx.flush_current_watch_progress();
            ctx.discord.update(None);
            CloseRequestResponse::HideWindow
        });
    }

    // Defer any CLI target until `RenderingSetup` has created the mpv OpenGL RenderContext,
    // otherwise `vo=libmpv` rejects video tracks with "No render context set".
    {
        let ui_weak = ui.as_weak();
        let ctx_ready = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        let pending_cli_target = RefCell::new(cli.file_or_folder);
        ui.on_renderer_ready(move || {
            if let (Some(path), Some(ui)) =
                (pending_cli_target.borrow_mut().take(), ui_weak.upgrade())
                && ctx_ready.open_path(&ui, &path)
            {
                trigger_playlist_enrichment(&ctx_ready, &tx);
            }
        });
    }

    // Apply CLI initial UI flags
    if cli.playlist {
        ui.set_playlist_open(true);
    }
    if cli.fullscreen {
        ui.set_is_fullscreen(true);
        ui.window().set_fullscreen(true);
    }

    // Wire OS drag-and-drop via winit window events
    {
        let ui_weak = ui.as_weak();
        let ctx_dnd = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.window().on_winit_window_event(move |_window, event| {
            let Some(ui) = ui_weak.upgrade() else {
                return EventResult::Propagate;
            };
            match event {
                WindowEvent::HoveredFile(_) => {
                    ui.set_is_drag_over(true);
                    EventResult::Propagate
                }
                WindowEvent::HoveredFileCancelled => {
                    ui.set_is_drag_over(false);
                    EventResult::Propagate
                }
                WindowEvent::DroppedFile(path) => {
                    ui.set_is_drag_over(false);
                    if ui.get_show_library() && path.is_dir() {
                        let indexed = {
                            let mut db_guard = ctx_dnd.library.borrow_mut();
                            db_guard.as_mut().map(|db| db.add_folder(path))
                        };
                        match indexed {
                            Some(Ok(count)) => {
                                ctx_dnd.set_active_folder(&ui, Some(path));
                                ctx_dnd.sync_library_ui(&ui);
                                let active = ctx_dnd.active_folder_path(&ui);
                                trigger_library_enrichment(&ctx_dnd, &tx, active.as_deref());
                                ctx_dnd.show_osd(&ui, format!("Indexed {count} video(s)"));
                            }
                            Some(Err(err)) => {
                                eprintln!("[vuly][library] {err}");
                                ctx_dnd.show_osd(&ui, "Failed to scan dropped folder");
                            }
                            None => {
                                if ctx_dnd.open_path(&ui, path) {
                                    trigger_playlist_enrichment(&ctx_dnd, &tx);
                                }
                            }
                        }
                    } else if ctx_dnd.open_path(&ui, path) {
                        trigger_playlist_enrichment(&ctx_dnd, &tx);
                    }
                    EventResult::PreventDefault
                }
                _ => EventResult::Propagate,
            }
        });
    }

    // Open single file (auto-populates sibling videos in natural sorted order)
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_open_file(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let picked = rfd::FileDialog::new()
                .set_title("Open Video — Vuly")
                .add_filter("Video Files", SUPPORTED_EXTENSIONS)
                .pick_file();
            if let Some(path) = picked
                && ctx.open_path(&ui, &path)
            {
                trigger_playlist_enrichment(&ctx, &tx);
            }
        });
    }

    // Open folder
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_open_folder(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let picked = rfd::FileDialog::new()
                .set_title("Open Folder — Vuly")
                .pick_folder();
            if let Some(dir) = picked
                && ctx.open_path(&ui, &dir)
            {
                trigger_playlist_enrichment(&ctx, &tx);
            }
        });
    }

    // Toggle Standalone Library Poster Grid View
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_toggle_library(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let next = !ui.get_show_library();
            if next {
                // Save progress and pause playback cleanly while browsing the library.
                ctx.flush_current_watch_progress();
                if ui.get_has_media() && ui.get_is_playing() {
                    ctx.player.set_pause(true);
                    ui.set_is_playing(false);
                    ctx.sync_discord_presence(&ui);
                }
                ui.set_playlist_open(false);
                ui.set_show_library(true);
                ctx.sync_library_ui(&ui);
                let active = ctx.active_folder_path(&ui);
                trigger_library_enrichment(&ctx, &tx, active.as_deref());
            } else {
                ui.set_show_library(false);
                if ui.get_has_media() {
                    ctx.bump_hud(&ui);
                }
            }
        });
    }

    // Play a poster card from the SQLite Library Grid
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_play_library_item(move |path_str| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let path = PathBuf::from(path_str.as_str());
            if !path.is_file() {
                ctx.show_osd(&ui, "File no longer exists on disk");
                return;
            }
            if ctx.open_path(&ui, &path) {
                trigger_playlist_enrichment(&ctx, &tx);
            }
        });
    }

    // Toggle watched state on a poster card
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_toggle_library_watched(move |path_str, watched| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let path = PathBuf::from(path_str.as_str());
            if let Some(db) = ctx.library.borrow().as_ref()
                && let Err(err) = db.mark_watched(&path, watched)
            {
                eprintln!("[vuly][library] {err}");
                return;
            }
            ctx.sync_library_ui(&ui);
            ctx.show_osd(
                &ui,
                if watched {
                    "Marked as watched"
                } else {
                    "Marked as unwatched"
                },
            );
        });
    }

    // Add a folder to the SQLite media library
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_add_library_folder(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let picked = rfd::FileDialog::new()
                .set_title("Add Folder to Vuly Library")
                .pick_folder();
            let Some(dir) = picked else {
                return;
            };
            let count = {
                let mut db_guard = ctx.library.borrow_mut();
                match db_guard.as_mut() {
                    Some(db) => match db.add_folder(&dir) {
                        Ok(n) => n,
                        Err(err) => {
                            eprintln!("[vuly][library] {err}");
                            ctx.show_osd(&ui, "Failed to scan folder");
                            return;
                        }
                    },
                    None => {
                        ctx.show_osd(&ui, "Library database unavailable");
                        return;
                    }
                }
            };
            ctx.set_active_folder(&ui, Some(&dir));
            ui.set_show_library(true);
            ctx.sync_library_ui(&ui);
            let active = ctx.active_folder_path(&ui);
            trigger_library_enrichment(&ctx, &tx, active.as_deref());
            ctx.show_osd(&ui, format!("Indexed {count} video(s)"));
        });
    }

    // Switch active folder in Library view
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_select_library_folder(move |path_str| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let dir = PathBuf::from(path_str.as_str());
            ctx.set_active_folder(&ui, Some(&dir));
            ctx.sync_library_ui(&ui);
            let active = ctx.active_folder_path(&ui);
            trigger_library_enrichment(&ctx, &tx, active.as_deref());
        });
    }

    // Remove a folder from the SQLite media library
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_remove_library_folder(move |path_str| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let dir = PathBuf::from(path_str.as_str());
            {
                let mut db_guard = ctx.library.borrow_mut();
                if let Some(db) = db_guard.as_mut()
                    && let Err(err) = db.remove_folder(&dir)
                {
                    eprintln!("[vuly][library] {err}");
                    ctx.show_osd(&ui, "Failed to remove folder");
                    return;
                }
            }
            ctx.enrich_gen.fetch_add(1, Ordering::AcqRel);
            ctx.sync_library_ui(&ui);
            let active = ctx.active_folder_path(&ui);
            trigger_library_enrichment(&ctx, &tx, active.as_deref());
            ctx.show_osd(&ui, "Removed folder from library");
        });
    }

    // Rescan all registered library folders
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_rescan_library(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let count = {
                let mut db_guard = ctx.library.borrow_mut();
                match db_guard.as_mut() {
                    Some(db) => match db.rescan_all_folders() {
                        Ok(n) => n,
                        Err(err) => {
                            eprintln!("[vuly][library] {err}");
                            ctx.show_osd(&ui, "Library rescan failed");
                            return;
                        }
                    },
                    None => return,
                }
            };
            ctx.sync_library_ui(&ui);
            let active = ctx.active_folder_path(&ui);
            trigger_library_enrichment(&ctx, &tx, active.as_deref());
            ctx.show_osd(&ui, format!("Library rescanned ({count} videos)"));
        });
    }

    // Switch active season filter in Library view
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_select_library_season(move |season| {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_active_library_season(season);
                ctx.sync_library_ui(&ui);
            }
        });
    }

    // Filter tab changed in Library View
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_library_filter_changed(move |_idx| {
            if let Some(ui) = ui_weak.upgrade() {
                ctx.sync_library_ui(&ui);
            }
        });
    }

    // Library layout mode changed (Tiles / List / Details / Content)
    {
        let ctx = Rc::clone(&ctx);
        ui.on_set_library_layout(move |mode| {
            let mode_str = mode.to_string();
            if matches!(mode_str.as_str(), "tiles" | "list" | "details" | "content") {
                ctx.settings.borrow_mut().library_layout = mode_str;
                ctx.save_settings_and_log();
            }
        });
    }

    // Search query changed in Library View
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_library_search_changed(move |_query| {
            if let Some(ui) = ui_weak.upgrade() {
                ctx.sync_library_ui(&ui);
            }
        });
    }

    // Append files to active playlist
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_add_files(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let picked = rfd::FileDialog::new()
                .set_title("Add Videos to Playlist — Vuly")
                .add_filter("Video Files", SUPPORTED_EXTENSIONS)
                .pick_files();
            if let Some(paths) = picked {
                let was_empty = ctx.playlist.borrow().is_empty();
                let added = ctx.playlist.borrow_mut().append_files(paths);
                ctx.sync_playlist_ui(&ui);
                if added > 0 {
                    if was_empty || !ui.get_has_media() {
                        ctx.play_current(&ui);
                    } else {
                        ctx.show_osd(&ui, format!("Added {added} item(s) to playlist"));
                    }
                    trigger_playlist_enrichment(&ctx, &tx);
                }
            }
        });
    }

    // Append folder to active playlist
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_add_folder(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let picked = rfd::FileDialog::new()
                .set_title("Add Folder to Playlist — Vuly")
                .pick_folder();
            if let Some(dir) = picked {
                let was_empty = ctx.playlist.borrow().is_empty();
                let added = ctx.playlist.borrow_mut().append_folder(&dir);
                ctx.sync_playlist_ui(&ui);
                if added > 0 {
                    if was_empty || !ui.get_has_media() {
                        ctx.play_current(&ui);
                    } else {
                        ctx.show_osd(&ui, format!("Added {added} item(s) to playlist"));
                    }
                    trigger_playlist_enrichment(&ctx, &tx);
                } else {
                    ctx.show_osd(&ui, "No new video files in folder");
                }
            }
        });
    }

    // Clear playlist
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_clear_playlist(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            ctx.flush_current_watch_progress();
            ctx.enrich_gen.fetch_add(1, Ordering::AcqRel);
            ctx.playlist.borrow_mut().clear();
            ctx.play_current(&ui);
        });
    }

    // Select playlist item
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_select_playlist_item(move |idx| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if idx >= 0 && ctx.playlist.borrow_mut().jump_to(idx as usize).is_some() {
                ctx.play_current(&ui);
            }
        });
    }

    // Play / Pause
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_toggle_play(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if !ui.get_has_media() {
                return;
            }
            let playing = ctx.player.toggle_pause();
            ui.set_is_playing(playing);
            if !playing {
                ctx.flush_current_watch_progress();
            }
            ctx.sync_discord_presence(&ui);
            ctx.bump_hud(&ui);
        });
    }

    // Previous playlist item
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_prev_item(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if ctx.playlist.borrow_mut().previous().is_some() {
                ctx.play_current(&ui);
            } else {
                ctx.show_osd(&ui, "Start of playlist");
            }
        });
    }

    // Next playlist item
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_next_item(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if ctx.playlist.borrow_mut().next().is_some() {
                ctx.play_current(&ui);
            } else {
                ctx.show_osd(&ui, "End of playlist");
            }
        });
    }

    // Seek by progress fraction (0.0..=1.0).
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_seek_fraction(move |fraction, commit| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let clamped = fraction.clamp(0.0, 1.0);
            ctx.pending_resume_secs.set(None);
            ui.set_progress(clamped);

            let duration = ctx.duration_secs.get();
            if duration <= 0.0 {
                return;
            }
            let target = (clamped as f64) * duration;
            ctx.last_position_secs.set(target);
            ui.set_time_current(format_hms(target).into());

            if commit {
                ctx.last_scrub_seek.set(Some(Instant::now()));
                ctx.player.seek_absolute(target, true);
                ctx.flush_current_watch_progress();
                ctx.sync_discord_presence(&ui);
            } else {
                let now = Instant::now();
                let should_dispatch = ctx
                    .last_scrub_seek
                    .get()
                    .is_none_or(|prev| now.duration_since(prev) >= Duration::from_millis(35));
                if should_dispatch {
                    ctx.last_scrub_seek.set(Some(now));
                    ctx.player.seek_absolute(target, false);
                }
            }
        });
    }

    // Seek relative (seconds)
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_seek_relative(move |delta| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if !ui.get_has_media() {
                return;
            }
            ctx.pending_resume_secs.set(None);
            ctx.player.seek_relative(delta as f64);
            let next_pos = (ctx.last_position_secs.get() + delta as f64)
                .clamp(0.0, ctx.duration_secs.get().max(0.0));
            ctx.last_position_secs.set(next_pos);
            ctx.sync_discord_presence(&ui);
            let sign = if delta >= 0.0 { "+" } else { "" };
            ctx.show_osd(&ui, format!("Seek {sign}{}s", delta as i32));
        });
    }

    // Volume slider (0.0..=1.0)
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_set_volume(move |vol| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let pct = ctx.player.set_volume_percent((vol as f64) * 100.0);
            ui.set_volume((pct / 100.0) as f32);
            if pct > 0.0 {
                ui.set_is_muted(false);
            }
        });
    }

    // Adjust volume by delta percentage
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_adjust_volume(move |delta| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let pct = ctx.player.adjust_volume(delta as f64);
            ui.set_volume((pct / 100.0) as f32);
            if pct > 0.0 {
                ui.set_is_muted(false);
            }
            ctx.show_osd(&ui, format!("Volume: {}%", pct.round() as i32));
        });
    }

    // Mute toggle
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_toggle_mute(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let muted = ctx.player.toggle_mute();
            ui.set_is_muted(muted);
            ctx.show_osd(&ui, if muted { "Muted" } else { "Unmuted" });
        });
    }

    // Audio track cycle
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_cycle_audio(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let msg = ctx.player.cycle_audio_track();
            ctx.show_osd(&ui, msg);
        });
    }

    // Subtitle track cycle
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_cycle_subtitle(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let msg = ctx.player.cycle_subtitle_track();
            ctx.show_osd(&ui, msg);
        });
    }

    // Playlist drawer toggle
    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_playlist(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_playlist_open(!ui.get_playlist_open());
            }
        });
    }

    // Customizable keyboard shortcut dispatch
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_handle_shortcut(move |key, shift, ctrl, alt| {
            let Some(ui) = ui_weak.upgrade() else {
                return false;
            };
            let Some(chord) = normalize_key_chord(key.as_str(), shift, ctrl, alt) else {
                return false;
            };
            let action = ctx.settings.borrow().keybindings.match_action(&chord);
            let Some(action) = action else {
                return false;
            };
            match action {
                ShortcutAction::PlayPause => {
                    ui.invoke_toggle_play();
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::SeekBack => {
                    ui.invoke_seek_relative(-5.0);
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::SeekForward => {
                    ui.invoke_seek_relative(5.0);
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::SeekBackLong => {
                    ui.invoke_seek_relative(-30.0);
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::SeekForwardLong => {
                    ui.invoke_seek_relative(30.0);
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::VolumeUp => {
                    ui.invoke_adjust_volume(5.0);
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::VolumeDown => {
                    ui.invoke_adjust_volume(-5.0);
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::Mute => {
                    ui.invoke_toggle_mute();
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::Fullscreen => {
                    ui.invoke_toggle_fullscreen();
                }
                ShortcutAction::Playlist => {
                    ui.invoke_toggle_playlist();
                }
                ShortcutAction::Library => {
                    ui.invoke_toggle_library();
                }
                ShortcutAction::NextItem => {
                    ui.invoke_next_item();
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::PrevItem => {
                    ui.invoke_prev_item();
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::CycleAudio => {
                    ui.invoke_cycle_audio();
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::CycleSubtitle => {
                    ui.invoke_cycle_subtitle();
                    ui.invoke_pointer_activity();
                }
                ShortcutAction::Settings => {
                    ui.invoke_open_settings();
                }
            }
            true
        });
    }

    // Rebind a keyboard shortcut in Settings
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_capture_shortcut_key(move |id, key, shift, ctrl, alt| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            ui.set_capturing_shortcut_id("".into());
            let Some(action) = ShortcutAction::from_id(id.as_str()) else {
                return;
            };
            let Some(chord) = normalize_key_chord(key.as_str(), shift, ctrl, alt) else {
                ctx.show_osd(&ui, "Key cannot be bound");
                return;
            };
            let displaced = {
                let mut settings = ctx.settings.borrow_mut();
                settings.keybindings.rebind(action, chord.clone())
            };
            ctx.save_settings_and_log();
            ctx.sync_shortcuts_ui(&ui);
            let msg = match displaced {
                Some(prev) => format!(
                    "{}: {chord} (unbound {})",
                    action.label(),
                    prev.label()
                ),
                None => format!("{}: {chord}", action.label()),
            };
            ctx.show_osd(&ui, msg);
        });
    }

    // Reset all keyboard shortcuts to defaults
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_reset_shortcuts(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            ui.set_capturing_shortcut_id("".into());
            ctx.settings.borrow_mut().keybindings = KeyBindings::default();
            ctx.save_settings_and_log();
            ctx.sync_shortcuts_ui(&ui);
            ctx.show_osd(&ui, "Keyboard shortcuts reset to defaults");
        });
    }

    // Settings dialog toggle
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_open_settings(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let next = !ui.get_settings_open();
                ui.set_capturing_shortcut_id("".into());
                ui.set_discord_warning_open(false);
                if next {
                    ctx.refresh_cache_summary(&ui);
                    ctx.refresh_library_summary(&ui);
                }
                ui.set_settings_open(next);
            }
        });
    }

    // Live Settings callbacks
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_set_theme(move |mode| {
            let normalized = if mode.as_str() == "light" {
                "light"
            } else {
                "dark"
            };
            let is_light = normalized == "light";
            ctx.settings.borrow_mut().theme = normalized.to_string();
            ctx.save_settings_and_log();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_setting_theme(normalized.into());
                ui.global::<Theme>().set_light(is_light);
                ctx.show_osd(&ui, if is_light { "Light mode" } else { "Dark mode" });
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_toggle_theme(move || {
            let next = if ctx.settings.borrow().theme == "light" {
                "dark"
            } else {
                "light"
            };
            let is_light = next == "light";
            ctx.settings.borrow_mut().theme = next.to_string();
            ctx.save_settings_and_log();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_setting_theme(next.into());
                ui.global::<Theme>().set_light(is_light);
                ctx.show_osd(&ui, if is_light { "Light mode" } else { "Dark mode" });
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_set_hwdec(move |mode| {
            let mode_str = mode.to_string();
            ctx.settings.borrow_mut().hwdec = mode_str.clone();
            ctx.save_settings_and_log();
            ctx.player.set_hwdec(&mode_str);
            if let Some(ui) = ui_weak.upgrade() {
                ctx.show_osd(&ui, format!("Hardware decode: {mode_str}"));
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_set_demuxer_cache(move |mib| {
            let mib_u32 = mib.max(16) as u32;
            ctx.settings.borrow_mut().demuxer_cache_mib = mib_u32;
            ctx.save_settings_and_log();
            ctx.player.set_demuxer_cache_mib(mib_u32);
            if let Some(ui) = ui_weak.upgrade() {
                ctx.show_osd(&ui, format!("Back-seek cache: {mib_u32} MB"));
            }
        });
    }

    {
        let ctx = Rc::clone(&ctx);
        ui.on_set_hud_hide(move |ms| {
            ctx.settings.borrow_mut().hud_hide_ms = ms.max(1000) as u64;
            ctx.save_settings_and_log();
        });
    }

    {
        let ctx = Rc::clone(&ctx);
        ui.on_set_auto_advance(move |enabled| {
            ctx.settings.borrow_mut().auto_advance = enabled;
            ctx.save_settings_and_log();
        });
    }

    {
        let ctx = Rc::clone(&ctx);
        ui.on_set_resume_playback(move |enabled| {
            ctx.settings.borrow_mut().resume_playback = enabled;
            ctx.save_settings_and_log();
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        ui.on_set_generate_thumbnails(move |enabled| {
            ctx.settings.borrow_mut().generate_thumbnails = enabled;
            ctx.save_settings_and_log();
            if enabled && let Some(ui) = ui_weak.upgrade() {
                if ui.get_show_library() {
                    let active = ctx.active_folder_path(&ui);
                    trigger_library_enrichment(&ctx, &tx, active.as_deref());
                } else {
                    trigger_playlist_enrichment(&ctx, &tx);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        let tx = enrich_tx.clone();
        let last_scraped_key = RefCell::new(ctx.settings.borrow().tmdb_api_key.clone());
        ui.on_set_tmdb_api_key(move |key, commit| {
            let trimmed = key.trim().to_string();
            if ctx.settings.borrow().tmdb_api_key != trimmed {
                ctx.settings.borrow_mut().tmdb_api_key = trimmed.clone();
                ctx.save_settings_and_log();
            }
            if commit && !trimmed.is_empty() && *last_scraped_key.borrow() != trimmed {
                *last_scraped_key.borrow_mut() = trimmed;
                if let Some(ui) = ui_weak.upgrade() {
                    if ui.get_show_library() {
                        let active = ctx.active_folder_path(&ui);
                        trigger_library_enrichment(&ctx, &tx, active.as_deref());
                    } else {
                        trigger_playlist_enrichment(&ctx, &tx);
                    }
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_set_discord_rpc(move |enabled| {
            let app_id = {
                let mut s = ctx.settings.borrow_mut();
                s.discord_rpc = enabled;
                s.discord_app_id.clone()
            };
            ctx.save_settings_and_log();
            ctx.discord.configure(enabled, app_id.clone());
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_setting_discord_rpc(enabled);
                if enabled {
                    ctx.sync_discord_presence(&ui);
                    if app_id.is_empty() {
                        ctx.show_osd(&ui, "Discord RPC enabled. Add an Application ID in Settings.");
                    } else {
                        ctx.show_osd(&ui, "Discord Rich Presence enabled");
                    }
                } else {
                    ctx.show_osd(&ui, "Discord Rich Presence disabled");
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_set_discord_app_id(move |raw_id, commit| {
            let digits = sanitize_discord_app_id(raw_id.as_str());
            let (changed, enabled) = {
                let mut s = ctx.settings.borrow_mut();
                let changed = s.discord_app_id != digits;
                if changed {
                    s.discord_app_id = digits.clone();
                }
                (changed, s.discord_rpc)
            };
            if commit
                && let Some(ui) = ui_weak.upgrade()
                && ui.get_setting_discord_app_id().as_str() != digits
            {
                ui.set_setting_discord_app_id(digits.clone().into());
            }
            if should_configure_discord_id(&digits, changed, commit) {
                ctx.save_settings_and_log();
                ctx.discord.configure(enabled, digits);
                if enabled && let Some(ui) = ui_weak.upgrade() {
                    ctx.sync_discord_presence(&ui);
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_clear_cache(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            ctx.enrich_gen.fetch_add(1, Ordering::AcqRel);
            match clear_cache() {
                Ok((count, bytes)) => {
                    ctx.metadata_map.borrow_mut().clear();
                    ctx.thumb_map.borrow_mut().clear();
                    if let Some(db) = ctx.library.borrow().as_ref()
                        && let Err(err) = db.clear_cached_artwork_paths()
                    {
                        eprintln!("[vuly][library] {err}");
                    }
                    ctx.sync_playlist_ui(&ui);
                    ctx.sync_library_ui(&ui);
                    ctx.refresh_cache_summary(&ui);
                    ctx.show_osd(
                        &ui,
                        format!("Cleared {count} cached files ({})", format_bytes(bytes)),
                    );
                }
                Err(err) => {
                    eprintln!("[vuly][settings] {err}");
                    ctx.show_osd(&ui, "Failed to clear cache");
                }
            }
        });
    }

    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_clear_watch_history(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if let Some(db) = ctx.library.borrow().as_ref() {
                match db.clear_watch_history() {
                    Ok(_) => {
                        ctx.pending_resume_secs.set(None);
                        ctx.sync_library_ui(&ui);
                        ctx.show_osd(&ui, "Watch history cleared");
                    }
                    Err(err) => {
                        eprintln!("[vuly][library] {err}");
                        ctx.show_osd(&ui, "Failed to clear watch history");
                    }
                }
            }
        });
    }

    // Fullscreen toggle
    {
        let ui_weak = ui.as_weak();
        ui.on_toggle_fullscreen(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let next = !ui.get_is_fullscreen();
                ui.set_is_fullscreen(next);
                ui.window().set_fullscreen(next);
            }
        });
    }

    // Exit fullscreen (Esc)
    {
        let ui_weak = ui.as_weak();
        ui.on_exit_fullscreen(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_is_fullscreen(false);
                ui.window().set_fullscreen(false);
            }
        });
    }

    // Pointer activity -> show HUD & reset auto-hide timer
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_pointer_activity(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ctx.bump_hud(&ui);
            }
        });
    }

    // Periodic playback telemetry, background enrichment drain & watch history checkpointing (10 Hz)
    let poll_timer = Timer::default();
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };

            // Drain any finished background metadata/thumbnail updates without blocking.
            let mut got_enrichment = false;
            while let Ok(update) = enrich_rx.try_recv() {
                if update.generation != ctx.enrich_gen.load(Ordering::Acquire) {
                    continue;
                }

                // Persist enriched metadata & thumbnail path into SQLite.
                if let Some(db) = ctx.library.borrow().as_ref()
                    && let Err(err) = db.update_enrichment(
                        &update.path,
                        &update.metadata,
                        update.thumb_path.as_deref(),
                    )
                {
                    eprintln!("[vuly][library] {err}");
                }

                ctx.metadata_map
                    .borrow_mut()
                    .insert(update.path.clone(), update.metadata);
                if let Some(tp) = update.thumb_path {
                    ctx.thumb_map.borrow_mut().insert(update.path.clone(), tp);
                }

                // Update matching row in-place in the playlist drawer.
                {
                    let pl = ctx.playlist.borrow();
                    if let Some(idx) = pl.items().iter().position(|item| item.path == update.path)
                        && idx < ctx.playlist_model.row_count()
                    {
                        let is_current = pl.current_index() == Some(idx);
                        let entry = ctx.build_entry(
                            idx,
                            &update.path,
                            &pl.items()[idx].title,
                            is_current,
                        );
                        ctx.playlist_model.set_row_data(idx, entry);
                    }
                }

                // Update matching card in-place in the standalone poster grid.
                if let Some(record) = ctx
                    .library
                    .borrow()
                    .as_ref()
                    .and_then(|db| db.get_by_path(&update.path))
                {
                    let target_str = record.path.to_string_lossy();
                    let row_count = ctx.library_model.row_count();
                    let filter = LibraryFilter::from_index(ui.get_library_filter());
                    for idx in 0..row_count {
                        if let Some(existing) = ctx.library_model.row_data(idx)
                            && existing.path.as_str() == target_str.as_ref()
                        {
                            ctx.library_model
                                .set_row_data(idx, AppContext::build_library_item(&record, filter));
                            break;
                        }
                    }
                }

                got_enrichment = true;
            }
            if got_enrichment {
                ctx.sync_now_playing_card(&ui);
                if ui.get_has_media() {
                    ctx.sync_discord_presence(&ui);
                }
                if ui.get_show_library() {
                    let active = ctx.active_folder_path(&ui);
                    ctx.refresh_library_seasons(&ui, active.as_deref());
                    ctx.refresh_library_hero(&ui, active.as_deref());
                }
                if ui.get_settings_open() {
                    ctx.refresh_cache_summary(&ui);
                    ctx.refresh_library_summary(&ui);
                }
            }

            if !ui.get_has_media() {
                return;
            }

            let snap = ctx.player.poll_snapshot();
            ctx.duration_secs.set(snap.duration_secs);
            ui.set_is_playing(snap.is_playing);
            ui.set_is_muted(snap.is_muted);
            ui.set_volume((snap.volume_percent / 100.0) as f32);
            ui.set_time_duration(format_hms(snap.duration_secs).into());

            // Apply pending auto-resume seek once libmpv reports valid media duration.
            let mut resumed_now = false;
            if snap.duration_secs > 5.0
                && let Some(resume_pos) = ctx.pending_resume_secs.take()
            {
                let clamped_resume = resume_pos.min((snap.duration_secs - 5.0).max(0.0));
                if clamped_resume > 5.0 {
                    ctx.player.seek_absolute(clamped_resume, false);
                    ctx.last_position_secs.set(clamped_resume);
                    ctx.show_osd(&ui, format!("Resumed at {}", format_hms(clamped_resume)));
                    resumed_now = true;
                }
            }

            // Never fight the user's cursor while they are dragging the seek bar.
            if !ui.get_is_scrubbing() {
                if !resumed_now {
                    ctx.last_position_secs.set(snap.position_secs);
                }
                if snap.duration_secs > 0.0 {
                    let frac = (ctx.last_position_secs.get() / snap.duration_secs).clamp(0.0, 1.0) as f32;
                    ui.set_progress(frac);
                } else {
                    ui.set_progress(0.0);
                }
                ui.set_time_current(format_hms(ctx.last_position_secs.get()).into());
            }

            // Sync Discord RPC only when play/pause state changes, duration first loads, or auto-resume jumps.
            let has_duration_now = snap.duration_secs > 1.0;
            if resumed_now
                || ctx.last_rpc_playing.get() != Some(snap.is_playing)
                || (has_duration_now && !ctx.last_rpc_has_duration.get())
            {
                ctx.sync_discord_presence(&ui);
            }

            // Periodically checkpoint watch position into SQLite every 3 seconds during playback.
            if snap.is_playing && snap.duration_secs > 0.0 && snap.position_secs > 1.0 {
                let now = Instant::now();
                let due = ctx
                    .last_progress_save
                    .get()
                    .is_none_or(|prev| now.duration_since(prev) >= Duration::from_secs(3));
                if due {
                    ctx.flush_current_watch_progress();
                }
            }

            if snap.reached_eof {
                // Mark completed item as watched in SQLite.
                if let Some(curr) = ctx.playlist.borrow().current().cloned()
                    && let Some(db) = ctx.library.borrow().as_ref()
                    && let Err(err) = db.mark_watched(&curr.path, true)
                {
                    eprintln!("[vuly][library] {err}");
                }
                ctx.last_position_secs.set(0.0);
                ctx.refresh_library_summary(&ui);

                let auto_advance = ctx.settings.borrow().auto_advance;
                if auto_advance && ctx.playlist.borrow_mut().next().is_some() {
                    ctx.play_current(&ui);
                } else {
                    ui.set_is_playing(false);
                    ui.set_hud_visible(true);
                    ctx.sync_discord_presence(&ui);
                }
            }
        });
    }

    ui.run()?;
    Ok(())
}

fn sanitize_discord_app_id(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_digit())
        .take(24)
        .collect()
}

fn should_configure_discord_id(digits: &str, changed: bool, commit: bool) -> bool {
    commit || (changed && (digits.is_empty() || digits.len() >= 17))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_library_fullscreen_playlist_and_path() {
        let cli = Cli::try_parse_from(["vuly", "-p", "-f", "-l", "movie.mkv"]).unwrap();
        assert!(cli.playlist);
        assert!(cli.fullscreen);
        assert!(cli.library);
        assert_eq!(cli.file_or_folder, Some(PathBuf::from("movie.mkv")));
    }

    #[test]
    fn discord_app_id_debounce_skips_partial_keystrokes_and_fires_on_snowflake_or_commit() {
        assert_eq!(sanitize_discord_app_id("  abc12345  "), "12345");
        assert!(!should_configure_discord_id("123456", true, false));
        assert!(should_configure_discord_id("123456", false, true));
        assert!(should_configure_discord_id("", true, false));
        assert!(should_configure_discord_id("123456789012345678", true, false));
        assert!(!should_configure_discord_id("123456789012345678", false, false));
    }
}
