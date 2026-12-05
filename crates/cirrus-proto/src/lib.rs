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
    Play { tracks: Vec<TrackRef>, start: usize, context: String },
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
        let b = encode(&Request::Play { tracks: vec![], start: 0, context: "likes".into() }).unwrap();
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
