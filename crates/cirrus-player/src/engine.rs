//! libmpv audio engine. One event thread blocked in `mpv_wait_event(-1)`: no polling, no timers.

use libmpv2::{Format, Mpv, events::Event, mpv_end_file_reason};
use std::sync::Arc;
use tokio::sync::mpsc::UnboundedSender;

#[derive(Debug, Clone, PartialEq)]
pub enum EngineEvent {
    /// A file is loaded and playing (or paused) from its start position.
    Loaded,
    /// Playback resumed after a seek or buffering.
    Restarted,
    Paused(bool),
    Buffering(bool),
    Ended(EndReason),
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndReason {
    Eof,
    Error,
    /// Replaced by another loadfile or stopped by us.
    Stopped,
}

const OBS_PAUSE: u64 = 1;
const OBS_CACHE: u64 = 2;

pub struct Engine {
    mpv: Arc<Mpv>,
}

impl Engine {
    pub fn new(events: UnboundedSender<EngineEvent>, volume: u8) -> Result<Self, String> {
        let mpv = Mpv::with_initializer(|i| {
            for (k, v) in [
                ("vid", "no"),
                ("video", "no"),
                ("audio-display", "no"),
                ("terminal", "no"),
                ("input-default-bindings", "no"),
                ("input-vo-keyboard", "no"),
                ("osc", "no"),
                ("ytdl", "no"),
                ("load-scripts", "no"),
                ("config", "no"),
                ("idle", "yes"),
                ("cache", "yes"),
                // A stalled stream request fails in 10 s (default 60) so our retry can run.
                ("network-timeout", "10"),
                ("demuxer-max-bytes", "4MiB"),
                ("demuxer-max-back-bytes", "1MiB"),
                ("demuxer-readahead-secs", "20"),
                // Keep the audio stream open between tracks and while paused: Bluetooth/HDMI sinks
                // otherwise suspend and take seconds to wake up (the "starts 5 s late" bug).
                ("gapless-audio", "yes"),
                ("audio-stream-silence", "yes"),
                ("audio-client-name", "cirrus"),
                // One fixed output format: the device is never reopened between 44.1 and 48 kHz
                // tracks (a reopen is the click at a track start).
                ("audio-samplerate", "48000"),
                ("audio-channels", "stereo"),
                ("volume-max", "100"),
                ("user-agent", "Mozilla/5.0 (X11; Linux x86_64; rv:150.0) Gecko/20100101 Firefox/150.0"),
            ] {
                i.set_option(k, v)?;
            }
            i.set_option("volume", volume as i64)?;
            Ok(())
        })
        .map_err(|e| format!("mpv init: {e}"))?;
        mpv.observe_property("pause", Format::Flag, OBS_PAUSE).map_err(|e| e.to_string())?;
        mpv.observe_property("paused-for-cache", Format::Flag, OBS_CACHE).map_err(|e| e.to_string())?;
        // mpv's own warnings/errors go to our log (EngineEvent is not involved).
        let lvl = std::ffi::CString::new("warn").expect("cstr");
        // SAFETY: valid handle, NUL-terminated level string that outlives the call.
        unsafe { libmpv2_sys::mpv_request_log_messages(mpv.ctx.as_ptr(), lvl.as_ptr()) };
        let mpv = Arc::new(mpv);
        let m = mpv.clone();
        std::thread::Builder::new()
            .name("mpv-events".into())
            .spawn(move || event_loop(&m, &events))
            .map_err(|e| e.to_string())?;
        Ok(Self { mpv })
    }

    pub fn load(&self, url: &str, start_ms: u64, paused: bool) -> Result<(), String> {
        // The previous file may still sit there paused: unpause only after it is replaced, so not
        // a sample of it sounds.
        if paused {
            self.mpv.set_property("pause", true).map_err(|e| e.to_string())?;
        }
        let mut opts = format!("start={:.3}", start_ms as f64 / 1000.0);
        if start_ms == 0 {
            // 20 ms fade-in: no click from a track that starts at full level
            opts.push_str(",af=lavfi=[afade=t=in:d=0.02]");
        }
        self.mpv.command("loadfile", &[url, "replace", "-1", &opts]).map_err(|e| e.to_string())?;
        if !paused {
            self.mpv.set_property("pause", false).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    pub fn stop(&self) {
        let _ = self.mpv.command("stop", &[]);
    }

    pub fn set_paused(&self, paused: bool) {
        let _ = self.mpv.set_property("pause", paused);
    }

    pub fn seek(&self, ms: u64) {
        let s = format!("{:.3}", ms as f64 / 1000.0);
        let _ = self.mpv.command("seek", &[&s, "absolute"]);
    }

    /// Whether a paused stream keeps the audio device busy with silence (so it does not sleep).
    /// Costs ~2 % CPU while paused, so it is switched off after a grace period.
    pub fn set_keep_alive(&self, on: bool) {
        let _ = self.mpv.set_property("audio-stream-silence", on);
        // Only releasing the device needs a reload (silent: we are paused). Reloading when turning
        // it back on would reopen the device just as the music starts: an audible pop.
        if !on {
            let _ = self.mpv.command("ao-reload", &[]);
        }
    }

    pub fn set_volume(&self, v: u8) {
        let _ = self.mpv.set_property("volume", v.min(100) as i64);
    }

    /// Current position, asked on demand (time-pos is never observed: it would wake us every frame).
    pub fn position_ms(&self) -> Option<u64> {
        self.mpv.get_property::<f64>("time-pos").ok().map(|s| (s.max(0.0) * 1000.0) as u64)
    }

    pub fn quit(&self) {
        let _ = self.mpv.command("quit", &[]);
    }
}

fn event_loop(mpv: &Mpv, tx: &UnboundedSender<EngineEvent>) {
    loop {
        let ev = match mpv.wait_event(-1.0) {
            None => continue,
            Some(Ok(e)) => e,
            // libmpv2 hands a file that ended with an error (403 on an expired URL, a dropped
            // connection, an unreadable file) out as an Err, not as EndFile: unmapped, a failed
            // start waited for the daemon's watchdog instead of being retried at once.
            Some(Err(libmpv2::Error::Raw(code)))
                if [
                    libmpv2::mpv_error::LoadingFailed,
                    libmpv2::mpv_error::NothingToPlay,
                    libmpv2::mpv_error::UnknownFormat,
                    libmpv2::mpv_error::Unsupported,
                    libmpv2::mpv_error::AoInitFailed,
                    libmpv2::mpv_error::Generic,
                ]
                .contains(&code) =>
            {
                tracing::info!("mpv: the file failed ({code})");
                if tx.send(EngineEvent::Ended(EndReason::Error)).is_err() {
                    return;
                }
                continue;
            }
            Some(Err(e)) => {
                tracing::debug!("mpv event error: {e}");
                continue;
            }
        };
        let out = match ev {
            Event::FileLoaded => Some(EngineEvent::Loaded),
            Event::PlaybackRestart => Some(EngineEvent::Restarted),
            Event::EndFile(r) => Some(EngineEvent::Ended(match r {
                mpv_end_file_reason::Eof => EndReason::Eof,
                mpv_end_file_reason::Error => EndReason::Error,
                _ => EndReason::Stopped,
            })),
            Event::PropertyChange { reply_userdata: OBS_PAUSE, change: libmpv2::events::PropertyData::Flag(f), .. } => {
                Some(EngineEvent::Paused(f))
            }
            Event::PropertyChange { reply_userdata: OBS_CACHE, change: libmpv2::events::PropertyData::Flag(f), .. } => {
                Some(EngineEvent::Buffering(f))
            }
            Event::LogMessage { prefix, level, text, .. } => {
                tracing::warn!("mpv [{prefix}] {level}: {}", text.trim_end());
                None
            }
            Event::Shutdown => {
                let _ = tx.send(EngineEvent::Shutdown);
                return;
            }
            _ => None,
        };
        if let Some(e) = out
            && tx.send(e).is_err()
        {
            return;
        }
    }
}
