pub mod gl_renderer;

use std::ffi::CString;
use std::path::Path;
use std::sync::Arc;

use libmpv2::events::Event;
use libmpv2::{Error as MpvError, Mpv, mpv_end_file_reason};

/// `MPV_ERROR_OPTION_NOT_FOUND` (`-5`): returned when an optional feature-gated option
/// (such as `osc` in libmpv builds compiled with `-Dlua=disabled`) is absent.
const MPV_ERROR_OPTION_NOT_FOUND: i32 = -5;

fn should_ignore_optional_option_error(err: &MpvError) -> bool {
    matches!(err, MpvError::Raw(code) if *code == MPV_ERROR_OPTION_NOT_FOUND)
}

fn log_mpv_err<T, E: std::fmt::Debug>(action: &str, res: Result<T, E>) {
    if let Err(err) = res {
        eprintln!("[vuly][player] {action} failed: {err:?}");
    }
}

/// Snapshot of player telemetry polled by the UI timer.
#[derive(Debug, Clone)]
pub struct PlaybackSnapshot {
    pub is_playing: bool,
    pub is_muted: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub volume_percent: f64,
    pub reached_eof: bool,
}

/// Thread-safe controller wrapper around `libmpv2::Mpv`.
///
/// Uses `vo=libmpv` and `hwdec=auto-safe` so video frames are decoded on the GPU
/// (VA-API/NVDEC on Linux, D3D11VA on Windows) and rendered into an OpenGL FBO
/// owned by `gl_renderer`.
pub struct MpvPlayer {
    mpv: Arc<Mpv>,
}

impl MpvPlayer {
    pub fn new(hwdec: &str, demuxer_cache_mib: u32) -> Result<Self, String> {
        // libmpv on Linux requires LC_NUMERIC="C" before mpv_initialize(); ensure it even if
        // a toolkit or environment changed the process locale.
        #[cfg(target_os = "linux")]
        {
            unsafe extern "C" {
                fn setlocale(
                    category: std::ffi::c_int,
                    locale: *const std::ffi::c_char,
                ) -> *const std::ffi::c_char;
            }
            const LC_NUMERIC_LINUX: std::ffi::c_int = 1;
            unsafe {
                setlocale(LC_NUMERIC_LINUX, c"C".as_ptr());
            }
        }

        let debug_logs = std::env::var_os("VULY_DEBUG").is_some();
        let cache_arg = format!("{demuxer_cache_mib}MiB");
        let mpv = Mpv::with_initializer(|init| {
            init.set_option("vo", "libmpv")?;
            init.set_option("hwdec", hwdec)?;
            init.set_option("idle", "yes")?;
            init.set_option("keep-open", "no")?;
            // `osc` only exists when libmpv is built with Lua scripting enabled; ignore
            // MPV_ERROR_OPTION_NOT_FOUND (-5) on lean `-Dlua=disabled` builds (e.g. Flatpak).
            if let Err(err) = init.set_option("osc", "no")
                && !should_ignore_optional_option_error(&err)
            {
                return Err(err);
            }
            init.set_option("osd-level", 0i64)?;
            init.set_option("sub-auto", "fuzzy")?;
            init.set_option("audio-display", "no")?;
            init.set_option("hr-seek-framedrop", "yes")?;
            init.set_option("demuxer-max-back-bytes", cache_arg.as_str())?;
            init.set_option("terminal", if debug_logs { "yes" } else { "no" })?;
            if debug_logs {
                init.set_option("msg-level", "all=v")?;
            }
            Ok(())
        })
        .map_err(|e| format!("Failed to initialize libmpv: {e:?}"))?;

        Ok(Self { mpv: Arc::new(mpv) })
    }

    /// Updates hardware decoding mode live.
    pub fn set_hwdec(&self, mode: &str) {
        log_mpv_err("set hwdec", self.mpv.set_property("hwdec", mode));
    }

    /// Updates back-seek demuxer cache size live.
    pub fn set_demuxer_cache_mib(&self, mib: u32) {
        let val = format!("{mib}MiB");
        log_mpv_err(
            "set demuxer-max-back-bytes",
            self.mpv.set_property("demuxer-max-back-bytes", val.as_str()),
        );
    }

    /// Returns a cloned handle to the underlying `Arc<Mpv>` for the
    /// OpenGL renderer setup.
    pub fn shared_handle(&self) -> Arc<Mpv> {
        Arc::clone(&self.mpv)
    }

    /// Sends a command asynchronously to libmpv so the UI thread never blocks.
    fn command_async(&self, name: &str, args: &[&str]) -> Result<(), String> {
        let mut cstrings = Vec::with_capacity(args.len() + 1);
        cstrings.push(CString::new(name).map_err(|e| e.to_string())?);
        for arg in args {
            cstrings.push(CString::new(*arg).map_err(|e| e.to_string())?);
        }
        let mut ptrs: Vec<*const std::ffi::c_char> =
            cstrings.iter().map(|s| s.as_ptr()).collect();
        ptrs.push(std::ptr::null());

        let err = unsafe {
            libmpv2_sys::mpv_command_async(self.mpv.ctx.as_ptr(), 0, ptrs.as_mut_ptr())
        };
        if err < 0 {
            Err(format!("mpv_command_async({name}) failed: {err}"))
        } else {
            Ok(())
        }
    }

    /// Loads and starts playing a local media file immediately without blocking the UI thread.
    pub fn load_file(&self, path: &Path) -> Result<(), String> {
        let path_str = path.to_string_lossy();
        self.command_async("loadfile", &[path_str.as_ref(), "replace"])?;
        log_mpv_err("set pause=false", self.mpv.set_property("pause", false));
        Ok(())
    }

    /// Stops playback and returns libmpv to idle state.
    pub fn stop(&self) {
        log_mpv_err("stop", self.command_async("stop", &[]));
    }

    /// Toggles pause state and returns the new `is_playing` state.
    pub fn toggle_pause(&self) -> bool {
        let paused = self.mpv.get_property::<bool>("pause").unwrap_or(false);
        let next_paused = !paused;
        log_mpv_err("toggle pause", self.mpv.set_property("pause", next_paused));
        !next_paused
    }

    /// Explicitly pauses or resumes playback.
    pub fn set_pause(&self, paused: bool) {
        log_mpv_err("set pause", self.mpv.set_property("pause", paused));
    }

    /// Seeks relative to current playback position (in seconds) without blocking.
    pub fn seek_relative(&self, delta_secs: f64) {
        let arg = format!("{delta_secs:.3}");
        log_mpv_err(
            "seek relative",
            self.command_async("seek", &[arg.as_str(), "relative+keyframes"]),
        );
    }

    /// Seeks to an absolute timestamp (in seconds) without blocking.
    /// Uses fast keyframe seeking during live scrub drag and exact seeking on commit.
    pub fn seek_absolute(&self, target_secs: f64, exact: bool) {
        let arg = format!("{:.3}", target_secs.max(0.0));
        let mode = if exact {
            "absolute+exact"
        } else {
            "absolute+keyframes"
        };
        log_mpv_err("seek absolute", self.command_async("seek", &[arg.as_str(), mode]));
    }

    /// Sets volume percentage (`0.0..=100.0`) and unmutes if raising above 0.
    pub fn set_volume_percent(&self, volume_percent: f64) -> f64 {
        let clamped = volume_percent.clamp(0.0, 100.0);
        log_mpv_err("set volume", self.mpv.set_property("volume", clamped));
        if clamped > 0.0 {
            log_mpv_err("unmute on volume change", self.mpv.set_property("mute", false));
        }
        clamped
    }

    /// Adjusts volume by `delta_percent` (`-100.0..=100.0`) and returns the new value.
    pub fn adjust_volume(&self, delta_percent: f64) -> f64 {
        let current = self.mpv.get_property::<f64>("volume").unwrap_or(100.0);
        let next = (current + delta_percent).clamp(0.0, 100.0);
        log_mpv_err("adjust volume", self.mpv.set_property("volume", next));
        if next > 0.0 {
            log_mpv_err("unmute on volume adjust", self.mpv.set_property("mute", false));
        }
        next
    }

    /// Toggles mute and returns the new `is_muted` state.
    pub fn toggle_mute(&self) -> bool {
        let muted = self.mpv.get_property::<bool>("mute").unwrap_or(false);
        let next = !muted;
        log_mpv_err("toggle mute", self.mpv.set_property("mute", next));
        next
    }

    /// Cycles the active audio track and returns a human-readable OSD string.
    pub fn cycle_audio_track(&self) -> String {
        log_mpv_err("cycle audio track", self.mpv.command("cycle", &["aid"]));
        describe_selected_track(&self.mpv, "audio", "Audio")
    }

    /// Cycles the active subtitle track (including Off) and returns a
    /// human-readable OSD string.
    pub fn cycle_subtitle_track(&self) -> String {
        log_mpv_err("cycle subtitle track", self.mpv.command("cycle", &["sid"]));
        describe_selected_track(&self.mpv, "sub", "Subtitles")
    }

    /// Drains pending libmpv events non-blockingly and returns a fresh playback snapshot.
    pub fn poll_snapshot(&self) -> PlaybackSnapshot {
        let mut reached_eof = false;
        while let Some(ev) = self.mpv.wait_event(0.0) {
            match ev {
                Ok(Event::EndFile(reason)) if reason == mpv_end_file_reason::Eof => {
                    reached_eof = true;
                }
                Ok(Event::EndFile(reason)) if reason == mpv_end_file_reason::Error => {
                    eprintln!("[vuly][player] playback ended with error");
                }
                Err(err) => {
                    eprintln!("[vuly][player] mpv event error: {err:?}");
                }
                _ => {}
            }
        }

        let paused = self.mpv.get_property::<bool>("pause").unwrap_or(true);
        let idle = self.mpv.get_property::<bool>("idle-active").unwrap_or(true);
        let is_muted = self.mpv.get_property::<bool>("mute").unwrap_or(false);
        let position_secs = self.mpv.get_property::<f64>("time-pos").unwrap_or(0.0).max(0.0);
        let duration_secs = self.mpv.get_property::<f64>("duration").unwrap_or(0.0).max(0.0);
        let volume_percent = self
            .mpv
            .get_property::<f64>("volume")
            .unwrap_or(100.0)
            .clamp(0.0, 100.0);

        PlaybackSnapshot {
            is_playing: !paused && !idle,
            is_muted,
            position_secs,
            duration_secs,
            volume_percent,
            reached_eof,
        }
    }
}

fn describe_selected_track(mpv: &Mpv, track_type: &str, label: &str) -> String {
    let count = mpv.get_property::<i64>("track-list/count").unwrap_or(0);
    let mut matching_total = 0i64;

    for i in 0..count {
        let ty = mpv
            .get_property::<String>(&format!("track-list/{i}/type"))
            .unwrap_or_default();
        if ty != track_type {
            continue;
        }
        matching_total += 1;

        let selected = mpv
            .get_property::<bool>(&format!("track-list/{i}/selected"))
            .unwrap_or(false);
        if !selected {
            continue;
        }

        let id = mpv
            .get_property::<i64>(&format!("track-list/{i}/id"))
            .unwrap_or(matching_total);
        let lang = mpv
            .get_property::<String>(&format!("track-list/{i}/lang"))
            .unwrap_or_default();
        let title = mpv
            .get_property::<String>(&format!("track-list/{i}/title"))
            .unwrap_or_default();

        let detail = match (lang.is_empty(), title.is_empty()) {
            (false, false) => format!("{lang} · {title}"),
            (false, true) => lang,
            (true, false) => title,
            (true, true) => format!("Track {id}"),
        };

        return format!("{label}: #{id} {detail}");
    }

    if matching_total == 0 {
        format!("{label}: None")
    } else {
        format!("{label}: Off")
    }
}

/// Formats seconds as `HH:MM:SS`.
pub fn format_hms(total_secs: f64) -> String {
    let secs = total_secs.max(0.0).floor() as u64;
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    format!("{h:02}:{m:02}:{s:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_hms_cleanly() {
        assert_eq!(format_hms(-5.0), "00:00:00");
        assert_eq!(format_hms(0.0), "00:00:00");
        assert_eq!(format_hms(68.9), "00:01:08");
        assert_eq!(format_hms(3661.0), "01:01:01");
        assert_eq!(format_hms(8154.0), "02:15:54");
    }

    #[test]
    fn ignores_option_not_found_for_optional_osc_and_initializes_mpv() {
        assert!(should_ignore_optional_option_error(&MpvError::Raw(
            MPV_ERROR_OPTION_NOT_FOUND
        )));
        assert!(!should_ignore_optional_option_error(&MpvError::Raw(-4)));
        assert!(!should_ignore_optional_option_error(&MpvError::Raw(-7)));

        // Verify live libmpv initialization succeeds cleanly with default settings.
        let player = MpvPlayer::new("auto-safe", 32);
        assert!(player.is_ok(), "MpvPlayer::new failed: {:?}", player.err());
    }
}
