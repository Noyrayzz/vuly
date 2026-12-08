pub mod gl_renderer;

use std::path::Path;
use std::sync::Arc;

use libmpv2::events::Event;
use libmpv2::{Mpv, mpv_end_file_reason};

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
    pub fn new() -> Result<Self, String> {
        let debug_logs = std::env::var_os("VULY_DEBUG").is_some();
        let mpv = Mpv::with_initializer(|init| {
            init.set_option("vo", "libmpv")?;
            init.set_option("hwdec", "auto-safe")?;
            init.set_option("idle", "yes")?;
            init.set_option("keep-open", "no")?;
            init.set_option("osc", "no")?;
            init.set_option("osd-level", 0i64)?;
            init.set_option("sub-auto", "fuzzy")?;
            init.set_option("audio-display", "no")?;
            init.set_option("terminal", if debug_logs { "yes" } else { "no" })?;
            if debug_logs {
                init.set_option("msg-level", "all=v")?;
            }
            Ok(())
        })
        .map_err(|e| format!("Failed to initialize libmpv: {e:?}"))?;

        Ok(Self {
            mpv: Arc::new(mpv),
        })
    }

    /// Returns a cloned handle to the underlying `Arc<Mpv>` for the
    /// OpenGL renderer setup.
    pub fn shared_handle(&self) -> Arc<Mpv> {
        Arc::clone(&self.mpv)
    }

    /// Loads and starts playing a local media file immediately.
    pub fn load_file(&self, path: &Path) -> Result<(), String> {
        let path_str = path.to_string_lossy();
        self.mpv
            .command("loadfile", &[path_str.as_ref(), "replace"])
            .map_err(|e| format!("Failed to load file: {e:?}"))?;
        let _ = self.mpv.set_property("pause", false);
        Ok(())
    }

    /// Stops playback and returns libmpv to idle state.
    pub fn stop(&self) {
        let _ = self.mpv.command("stop", &[]);
    }

    /// Toggles pause state and returns the new `is_playing` state.
    pub fn toggle_pause(&self) -> bool {
        let paused = self.mpv.get_property::<bool>("pause").unwrap_or(false);
        let next_paused = !paused;
        let _ = self.mpv.set_property("pause", next_paused);
        !next_paused
    }

    /// Seeks relative to current playback position (in seconds).
    pub fn seek_relative(&self, delta_secs: f64) {
        let arg = format!("{delta_secs:.3}");
        let _ = self.mpv.command("seek", &[arg.as_str(), "relative"]);
    }

    /// Seeks to a normalized fraction (`0.0..=1.0`) of the media duration.
    pub fn seek_fraction(&self, fraction: f64) {
        let duration = self.mpv.get_property::<f64>("duration").unwrap_or(0.0);
        if duration > 0.0 {
            let target = (fraction.clamp(0.0, 1.0) * duration).max(0.0);
            let arg = format!("{target:.3}");
            let _ = self.mpv.command("seek", &[arg.as_str(), "absolute"]);
        }
    }

    /// Sets volume percentage (`0.0..=100.0`) and unmutes if raising above 0.
    pub fn set_volume_percent(&self, volume_percent: f64) -> f64 {
        let clamped = volume_percent.clamp(0.0, 100.0);
        let _ = self.mpv.set_property("volume", clamped);
        if clamped > 0.0 {
            let _ = self.mpv.set_property("mute", false);
        }
        clamped
    }

    /// Adjusts volume by `delta_percent` (`-100.0..=100.0`) and returns the new value.
    pub fn adjust_volume(&self, delta_percent: f64) -> f64 {
        let current = self.mpv.get_property::<f64>("volume").unwrap_or(100.0);
        let next = (current + delta_percent).clamp(0.0, 100.0);
        let _ = self.mpv.set_property("volume", next);
        if next > 0.0 {
            let _ = self.mpv.set_property("mute", false);
        }
        next
    }

    /// Toggles mute and returns the new `is_muted` state.
    pub fn toggle_mute(&self) -> bool {
        let muted = self.mpv.get_property::<bool>("mute").unwrap_or(false);
        let next = !muted;
        let _ = self.mpv.set_property("mute", next);
        next
    }

    /// Cycles the active audio track and returns a human-readable OSD string.
    pub fn cycle_audio_track(&self) -> String {
        let _ = self.mpv.command("cycle", &["aid"]);
        describe_selected_track(&self.mpv, "audio", "Audio")
    }

    /// Cycles the active subtitle track (including Off) and returns a
    /// human-readable OSD string.
    pub fn cycle_subtitle_track(&self) -> String {
        let _ = self.mpv.command("cycle", &["sid"]);
        describe_selected_track(&self.mpv, "sub", "Subtitles")
    }

    /// Drains pending libmpv events non-blockingly and returns a fresh playback snapshot.
    pub fn poll_snapshot(&self) -> PlaybackSnapshot {
        let mut reached_eof = false;
        while let Some(ev) = self.mpv.wait_event(0.0) {
            if let Ok(Event::EndFile(reason)) = ev
                && reason == mpv_end_file_reason::Eof
            {
                reached_eof = true;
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
