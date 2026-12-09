#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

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
use slint::{ComponentHandle, Image, Model, ModelRc, Timer, TimerMode, VecModel};

use crate::metadata::{MediaMetadata, MetadataCache, parse_filename_metadata};
use crate::player::gl_renderer::attach_mpv_gl_renderer;
use crate::player::{MpvPlayer, format_hms};
use crate::playlist::{Playlist, SUPPORTED_EXTENSIONS};
use crate::settings::{AppSettings, cache_stats, clear_cache, format_bytes};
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
    long_about = "Vuly is a lightweight, cross-platform desktop video player powered by libmpv and Slint.\n\nOpening a single video file automatically populates the playlist with supported sibling videos in natural sorted order."
)]
struct Cli {
    /// Open with the Haruna-style playlist drawer expanded
    #[arg(short = 'p', long = "playlist")]
    playlist: bool,

    /// Start in fullscreen mode
    #[arg(short = 'f', long = "fullscreen")]
    fullscreen: bool,

    /// Local video file or folder to play immediately
    #[arg(value_name = "FILE_OR_FOLDER")]
    file_or_folder: Option<PathBuf>,
}

struct AppContext {
    player: MpvPlayer,
    playlist: RefCell<Playlist>,
    settings: RefCell<AppSettings>,
    metadata_map: RefCell<HashMap<PathBuf, MediaMetadata>>,
    thumb_map: RefCell<HashMap<PathBuf, PathBuf>>,
    playlist_model: Rc<VecModel<PlaylistEntry>>,
    enrich_gen: Arc<AtomicU64>,
    hud_timer: Timer,
    osd_timer: Timer,
    duration_secs: Cell<f64>,
    last_scrub_seek: Cell<Option<Instant>>,
}

impl AppContext {
    fn new(player: MpvPlayer, settings: AppSettings) -> Self {
        Self {
            player,
            playlist: RefCell::new(Playlist::new()),
            settings: RefCell::new(settings),
            metadata_map: RefCell::new(HashMap::new()),
            thumb_map: RefCell::new(HashMap::new()),
            playlist_model: Rc::new(VecModel::default()),
            enrich_gen: Arc::new(AtomicU64::new(0)),
            hud_timer: Timer::default(),
            osd_timer: Timer::default(),
            duration_secs: Cell::new(0.0),
            last_scrub_seek: Cell::new(None),
        }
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
                {
                    ui.set_hud_visible(false);
                }
            });
    }

    fn refresh_cache_summary(&self, ui: &AppWindow) {
        let (count, bytes) = cache_stats();
        ui.set_cache_summary(format!("{count} files · {}", format_bytes(bytes)).into());
    }

    fn save_settings_and_log(&self) {
        if let Err(err) = self.settings.borrow().save() {
            eprintln!("[vuly][settings] {err}");
        }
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
            .unwrap_or_else(|| parse_filename_metadata(&item.path));

        let display_title = if meta.display_title.is_empty() {
            item.title.clone()
        } else {
            meta.display_title.clone()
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

    fn build_entry(&self, idx: usize, path: &Path, fallback_title: &str, is_current: bool) -> PlaylistEntry {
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

        let thumb_path = self
            .thumb_map
            .borrow()
            .get(path)
            .cloned()
            .or_else(|| {
                let p = cached_thumb_path(path);
                p.is_file().then_some(p)
            });

        let (thumbnail, has_thumbnail) = match thumb_path.and_then(|p| Image::load_from_path(&p).ok()) {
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
            .map(|(idx, item)| self.build_entry(idx, &item.path, &item.title, current == Some(idx)))
            .collect();

        self.playlist_model.set_vec(entries);
        ui.set_current_playlist_index(current.map(|i| i as i32).unwrap_or(-1));
        self.sync_now_playing_card(ui);
    }

    fn play_current(&self, ui: &AppWindow) {
        let current = self.playlist.borrow().current().cloned();
        match current {
            Some(item) => {
                if let Err(err) = self.player.load_file(&item.path) {
                    eprintln!("[vuly] {err}");
                    self.show_osd(ui, format!("Error: {err}"));
                    return;
                }
                self.duration_secs.set(0.0);
                self.last_scrub_seek.set(None);
                ui.set_has_media(true);
                ui.set_is_playing(true);
                ui.set_progress(0.0);
                ui.set_time_current("00:00:00".into());
                ui.set_time_duration("00:00:00".into());
                ui.set_window_title(format!("{} — Vuly", item.title).into());
                self.sync_playlist_ui(ui);
                self.bump_hud(ui);
            }
            None => {
                self.player.stop();
                self.duration_secs.set(0.0);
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
            }
        }
    }

    fn open_path(&self, ui: &AppWindow, path: &Path) -> bool {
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

fn trigger_enrichment(
    ctx: &Rc<AppContext>,
    tx: &std::sync::mpsc::Sender<EnrichmentUpdate>,
) {
    let (paths, current_idx) = {
        let pl = ctx.playlist.borrow();
        let list: Vec<PathBuf> = pl.items().iter().map(|i| i.path.clone()).collect();
        (list, pl.current_index())
    };
    if paths.is_empty() {
        return;
    }

    let (tmdb_key, gen_thumbs) = {
        let s = ctx.settings.borrow();
        (s.tmdb_api_key.clone(), s.generate_thumbnails)
    };

    let mut ordered = paths;
    if let Some(curr) = current_idx
        && curr < ordered.len()
    {
        let active = ordered.remove(curr);
        ordered.insert(0, active);
    }

    let generation = ctx.enrich_gen.fetch_add(1, Ordering::AcqRel) + 1;
    let gen_counter = Arc::clone(&ctx.enrich_gen);
    let tx = tx.clone();

    std::thread::spawn(move || {
        let mut cache = MetadataCache::load();
        for path in ordered {
            if gen_counter.load(Ordering::Acquire) != generation {
                break;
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

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    let settings = AppSettings::load();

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

    let ctx = Rc::new(AppContext::new(player, settings.clone()));
    ui.set_playlist_items(ModelRc::from(ctx.playlist_model.clone()));

    // Sync persisted settings into the Settings UI
    ui.set_setting_hwdec(settings.hwdec.into());
    ui.set_setting_demuxer_cache_mib(settings.demuxer_cache_mib as i32);
    ui.set_setting_hud_hide_ms(settings.hud_hide_ms as i32);
    ui.set_setting_auto_advance(settings.auto_advance);
    ui.set_setting_generate_thumbnails(settings.generate_thumbnails);
    ui.set_setting_tmdb_api_key(settings.tmdb_api_key.into());
    ctx.refresh_cache_summary(&ui);

    let (enrich_tx, enrich_rx) = std::sync::mpsc::channel::<EnrichmentUpdate>();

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
                trigger_enrichment(&ctx_ready, &tx);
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
                    if ctx_dnd.open_path(&ui, path) {
                        trigger_enrichment(&ctx_dnd, &tx);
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
                trigger_enrichment(&ctx, &tx);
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
                trigger_enrichment(&ctx, &tx);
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
                    trigger_enrichment(&ctx, &tx);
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
                    trigger_enrichment(&ctx, &tx);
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
            ui.set_progress(clamped);

            let duration = ctx.duration_secs.get();
            if duration <= 0.0 {
                return;
            }
            let target = (clamped as f64) * duration;
            ui.set_time_current(format_hms(target).into());

            if commit {
                ctx.last_scrub_seek.set(Some(Instant::now()));
                ctx.player.seek_absolute(target, true);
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
            ctx.player.seek_relative(delta as f64);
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

    // Settings dialog toggle
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_open_settings(move || {
            if let Some(ui) = ui_weak.upgrade() {
                let next = !ui.get_settings_open();
                if next {
                    ctx.refresh_cache_summary(&ui);
                }
                ui.set_settings_open(next);
            }
        });
    }

    // Live Settings callbacks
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
        let tx = enrich_tx.clone();
        ui.on_set_generate_thumbnails(move |enabled| {
            ctx.settings.borrow_mut().generate_thumbnails = enabled;
            ctx.save_settings_and_log();
            if enabled {
                trigger_enrichment(&ctx, &tx);
            }
        });
    }

    {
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
                trigger_enrichment(&ctx, &tx);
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
                    ctx.sync_playlist_ui(&ui);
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

    // Periodic playback telemetry, background enrichment drain & EOF auto-advance (10 Hz)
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
                ctx.metadata_map
                    .borrow_mut()
                    .insert(update.path.clone(), update.metadata);
                if let Some(tp) = update.thumb_path {
                    ctx.thumb_map.borrow_mut().insert(update.path.clone(), tp);
                }

                // Update the matching row in-place in the playlist VecModel.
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
                got_enrichment = true;
            }
            if got_enrichment {
                ctx.sync_now_playing_card(&ui);
                if ui.get_settings_open() {
                    ctx.refresh_cache_summary(&ui);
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

            // Never fight the user's cursor while they are dragging the seek bar.
            if !ui.get_is_scrubbing() {
                if snap.duration_secs > 0.0 {
                    let frac = (snap.position_secs / snap.duration_secs).clamp(0.0, 1.0) as f32;
                    ui.set_progress(frac);
                } else {
                    ui.set_progress(0.0);
                }
                ui.set_time_current(format_hms(snap.position_secs).into());
            }

            if snap.reached_eof {
                let auto_advance = ctx.settings.borrow().auto_advance;
                if auto_advance && ctx.playlist.borrow_mut().next().is_some() {
                    ctx.play_current(&ui);
                } else {
                    ui.set_is_playing(false);
                    ui.set_hud_visible(true);
                }
            }
        });
    }

    ui.run()?;
    Ok(())
}
