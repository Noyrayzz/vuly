#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod player;
mod playlist;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use clap::Parser;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{ComponentHandle, ModelRc, Timer, TimerMode, VecModel};

use crate::player::gl_renderer::attach_mpv_gl_renderer;
use crate::player::{MpvPlayer, format_hms};
use crate::playlist::{Playlist, SUPPORTED_EXTENSIONS};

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
    hud_timer: Timer,
    osd_timer: Timer,
}

impl AppContext {
    fn new(player: MpvPlayer) -> Self {
        Self {
            player,
            playlist: RefCell::new(Playlist::new()),
            hud_timer: Timer::default(),
            osd_timer: Timer::default(),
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

        let ui_weak = ui.as_weak();
        self.hud_timer
            .start(TimerMode::SingleShot, Duration::from_millis(2500), move || {
                if let Some(ui) = ui_weak.upgrade()
                    && ui.get_is_playing()
                    && !ui.get_hud_hovered()
                {
                    ui.set_hud_visible(false);
                }
            });
    }

    fn sync_playlist_ui(&self, ui: &AppWindow) {
        let playlist = self.playlist.borrow();
        let current = playlist.current_index();

        let entries: Vec<PlaylistEntry> = playlist
            .items()
            .iter()
            .enumerate()
            .map(|(idx, item)| PlaylistEntry {
                index_label: format!("{}", idx + 1).into(),
                title: item.title.clone().into(),
                is_current: current == Some(idx),
            })
            .collect();

        ui.set_playlist_items(ModelRc::new(VecModel::from(entries)));
        ui.set_current_playlist_index(current.map(|i| i as i32).unwrap_or(-1));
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
                ui.set_has_media(true);
                ui.set_is_playing(true);
                ui.set_progress(0.0);
                ui.set_time_current("00:00:00".into());
                ui.set_time_duration("00:00:00".into());
                ui.set_current_title(item.title.clone().into());
                ui.set_window_title(format!("{} — Vuly", item.title).into());
                self.sync_playlist_ui(ui);
                self.bump_hud(ui);
            }
            None => {
                self.player.stop();
                ui.set_video_frame(slint::Image::default());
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

    fn open_path(&self, ui: &AppWindow, path: &Path) {
        let opened = self.playlist.borrow_mut().open_path(path).is_some();
        if opened {
            self.play_current(ui);
        } else {
            self.show_osd(ui, "No supported video files found");
        }
    }
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Explicitly select winit + FemtoVG so Slint provides an OpenGL context
    // natively on Windows, Linux X11, and Linux Wayland.
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("femtovg".into())
        .select()?;

    let player = MpvPlayer::new().map_err(|e| format!("libmpv initialization error: {e}"))?;
    let mpv_handle = player.shared_handle();

    let ui = AppWindow::new()?;
    attach_mpv_gl_renderer(&ui, mpv_handle)
        .map_err(|e| format!("OpenGL video bridge error: {e}"))?;

    let ctx = Rc::new(AppContext::new(player));

    // Defer any CLI target until `RenderingSetup` has created the mpv OpenGL RenderContext,
    // otherwise `vo=libmpv` rejects video tracks with "No render context set".
    {
        let ui_weak = ui.as_weak();
        let ctx_ready = Rc::clone(&ctx);
        let pending_cli_target = RefCell::new(cli.file_or_folder);
        ui.on_renderer_ready(move || {
            if let (Some(path), Some(ui)) =
                (pending_cli_target.borrow_mut().take(), ui_weak.upgrade())
            {
                ctx_ready.open_path(&ui, &path);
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
                    ctx_dnd.open_path(&ui, path);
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
        ui.on_open_file(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let picked = rfd::FileDialog::new()
                .set_title("Open Video — Vuly")
                .add_filter("Video Files", SUPPORTED_EXTENSIONS)
                .pick_file();
            if let Some(path) = picked {
                ctx.open_path(&ui, &path);
            }
        });
    }

    // Open folder
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_open_folder(move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let picked = rfd::FileDialog::new()
                .set_title("Open Folder — Vuly")
                .pick_folder();
            if let Some(dir) = picked {
                ctx.open_path(&ui, &dir);
            }
        });
    }

    // Append files to active playlist
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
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
                }
            }
        });
    }

    // Append folder to active playlist
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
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

    // Seek by progress fraction (0.0..=1.0)
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_seek_fraction(move |fraction| {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            let clamped = fraction.clamp(0.0, 1.0);
            ui.set_progress(clamped);
            ctx.player.seek_fraction(clamped as f64);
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

    // Pointer activity -> show HUD & reset 2.5s auto-hide timer
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        ui.on_pointer_activity(move || {
            if let Some(ui) = ui_weak.upgrade() {
                ctx.bump_hud(&ui);
            }
        });
    }

    // Periodic playback telemetry & EOF auto-advance (8 Hz, near-zero idle CPU)
    let poll_timer = Timer::default();
    {
        let ui_weak = ui.as_weak();
        let ctx = Rc::clone(&ctx);
        poll_timer.start(TimerMode::Repeated, Duration::from_millis(125), move || {
            let Some(ui) = ui_weak.upgrade() else {
                return;
            };
            if !ui.get_has_media() {
                return;
            }

            let snap = ctx.player.poll_snapshot();
            ui.set_is_playing(snap.is_playing);
            ui.set_is_muted(snap.is_muted);
            ui.set_volume((snap.volume_percent / 100.0) as f32);

            if snap.duration_secs > 0.0 {
                let frac = (snap.position_secs / snap.duration_secs).clamp(0.0, 1.0) as f32;
                ui.set_progress(frac);
            } else {
                ui.set_progress(0.0);
            }

            ui.set_time_current(format_hms(snap.position_secs).into());
            ui.set_time_duration(format_hms(snap.duration_secs).into());

            if snap.reached_eof {
                if ctx.playlist.borrow_mut().next().is_some() {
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
