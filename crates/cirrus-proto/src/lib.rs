//! Messages between the cirrus UI and the cirrusd daemon over a unix socket.
//! Frame = u32 little-endian length + postcard bytes.

use serde::{Deserialize, Serialize};
use std::io;
use std::path::PathBuf;

pub const PROTO_VERSION: u32 = 1;
const MAX_FRAME: usize = 16 << 20;

/// What the daemon needs to play and show a track. Built by the UI from api models.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackRef {
    pub id: u64,
    pub title: String,
    pub artist: String,
    /// Large artwork URL (t500x500) for MPRIS/Discord; may be empty.
    pub artwork: String,
    pub duration_ms: u64,
    pub permalink_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Repeat {
    #[default]
    Off,
    All,
    One,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Request {
    /// Replace the queue and start at `start`. `context` is a label (e.g. "likes") for "playing from".
    /// `shuffle` sets the mode: false plays the list in order, true in a fresh random order.
    Play { tracks: Vec<TrackRef>, start: usize, context: String, shuffle: bool },
    PlayNext(Vec<TrackRef>),
    Enqueue(Vec<TrackRef>),
    /// Jump to a position in the current queue order.
    JumpTo(usize),
    TogglePause,
    SetPaused(bool),
    Next,
    Prev,
    SeekTo { ms: u64 },
    SetVolume(u8),
    SetShuffle(bool),
    SetRepeat(Repeat),
    SetAutoplay(bool),
    /// Ask for a full snapshot (sent on connect anyway).
    Snapshot,
    /// Stop playback and exit the daemon.
    Quit,
    /// Sent by the UI once after connecting.
    RegisterUi,
    /// Show the window: raise the running UI or start one (tray, MPRIS Raise).
    ShowUi,
    /// Tray icon click: show the window, or hide it to the tray if it is in front.
    ToggleUi,
    SetSettings(Settings),
    /// The pointer rests on this track: get its stream URL now, so a click starts it at once.
    Warm(u64),
    /// The login changed (imported / signed out in the UI): read the token from the keyring again.
    ReloadToken,
}

/// User settings shared by daemon and UI (stored by cirrus-core in ~/.config/cirrus/settings.toml).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub discord: bool,
    pub discord_when_paused: bool,
    pub notifications: bool,
    pub autoplay: bool,
    /// Closing the window exits the UI process; music keeps playing in the daemon.
    pub close_to_tray: bool,
    /// "auto", "en" or "ru".
    pub language: String,
    pub cache_limit_mb: u32,
    /// Feed shows reposts too.
    pub feed_reposts: bool,
    /// Tracks SoundCloud only serves with DRM: play the same recording from YouTube (yt-dlp).
    pub youtube_fallback: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            discord: true,
            discord_when_paused: true,
            notifications: false,
            autoplay: true,
            close_to_tray: true,
            language: "auto".into(),
            cache_limit_mb: 300,
            feed_reposts: true,
            youtube_fallback: true,
        }
    }
}

impl Settings {
    /// Resolved UI language code ("en" or "ru").
    pub fn lang(&self) -> &'static str {
        match self.language.as_str() {
            "ru" => "ru",
            "en" => "en",
            _ => {
                let l = std::env::var("LC_ALL").or_else(|_| std::env::var("LC_MESSAGES")).or_else(|_| std::env::var("LANG")).unwrap_or_default();
                if l.starts_with("ru") { "ru" } else { "en" }
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct Status {
    pub playing: bool,
    /// Position at `at_unix_ms`; clients extrapolate while `playing`.
    pub position_ms: u64,
    pub at_unix_ms: u64,
    pub volume: u8,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub autoplay: bool,
    pub buffering: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct QueueView {
    /// Tracks in play order (shuffle already applied).
    pub tracks: Vec<TrackRef>,
    pub current: Option<usize>,
    pub context: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    Hello { version: u32 },
    Snapshot { status: Status, queue: QueueView },
    Status(Status),
    Queue(QueueView),
    /// Something the user should see (e.g. "track skipped: no stream").
    Notice(String),
    Settings(Settings),
    /// The window should come to the front.
    Raise,
    /// Tray icon clicked: hide the window if the user is looking at it, else bring it up.
    Toggle,
}

pub fn socket_path() -> PathBuf {
    let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
    dir.join("cirrus.sock")
}

pub fn encode<T: Serialize>(msg: &T) -> io::Result<Vec<u8>> {
    let body = postcard::to_stdvec(msg).map_err(io::Error::other)?;
    let mut out = Vec::with_capacity(body.len() + 4);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    Ok(out)
}

/// Splits complete frames off the front of `buf`.
pub fn decode_frames<T: for<'de> Deserialize<'de>>(buf: &mut Vec<u8>) -> io::Result<Vec<T>> {
    let mut out = Vec::new();
    let mut off = 0;
    while buf.len() - off >= 4 {
        let n = u32::from_le_bytes(buf[off..off + 4].try_into().unwrap()) as usize;
        if n > MAX_FRAME {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "frame too large"));
        }
        if buf.len() - off - 4 < n {
            break;
        }
        out.push(postcard::from_bytes(&buf[off + 4..off + 4 + n]).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?);
        off += 4 + n;
    }
    buf.drain(..off);
    Ok(out)
}

pub fn unix_ms() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

impl Status {
    /// Current position, extrapolated from the last report.
    pub fn position_now(&self, now_unix_ms: u64) -> u64 {
        if self.playing && !self.buffering {
            self.position_ms + now_unix_ms.saturating_sub(self.at_unix_ms)
        } else {
            self.position_ms
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_roundtrip_and_partial() {
        let a = encode(&Request::SeekTo { ms: 42 }).unwrap();
        let b = encode(&Request::Play { tracks: vec![], start: 0, context: "likes".into(), shuffle: false }).unwrap();
        let mut buf = [a.clone(), b[..3].to_vec()].concat();
        let got: Vec<Request> = decode_frames(&mut buf).unwrap();
        assert!(matches!(got[..], [Request::SeekTo { ms: 42 }]));
        buf.extend_from_slice(&b[3..]);
        let got: Vec<Request> = decode_frames(&mut buf).unwrap();
        assert!(matches!(&got[..], [Request::Play { context, .. }] if context == "likes"));
        assert!(buf.is_empty());
    }

    #[test]
    fn position_extrapolates_only_when_playing() {
        let mut s = Status { playing: true, position_ms: 1000, at_unix_ms: 5000, ..Default::default() };
        assert_eq!(s.position_now(5500), 1500);
        s.playing = false;
        assert_eq!(s.position_now(9000), 1000);
    }
}
