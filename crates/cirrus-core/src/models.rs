//! api-v2 models: only the fields cirrus uses; everything optional where SoundCloud is inconsistent.

use serde::{Deserialize, Serialize};

pub type Id = u64;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct User {
    pub id: Id,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub permalink: String,
    #[serde(default)]
    pub permalink_url: String,
    pub avatar_url: Option<String>,
    #[serde(default)]
    pub followers_count: Option<u64>,
    #[serde(default)]
    pub followings_count: Option<u64>,
    #[serde(default)]
    pub track_count: Option<u64>,
    #[serde(default)]
    pub playlist_count: Option<u64>,
    #[serde(default)]
    pub likes_count: Option<u64>,
    #[serde(default)]
    pub verified: bool,
    pub visuals: Option<Visuals>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub city: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Visuals {
    #[serde(default)]
    pub visuals: Vec<Visual>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Visual {
    pub visual_url: String,
}

impl User {
    /// Profile header image, if the user has one.
    pub fn banner_url(&self) -> Option<&str> {
        self.visuals.as_ref()?.visuals.first().map(|v| v.visual_url.as_str())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Track {
    pub id: Id,
    /// Stub tracks inside playlists carry only `id` (and `kind`).
    #[serde(default)]
    pub title: String,
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub duration: u64,
    pub full_duration: Option<u64>,
    #[serde(default)]
    pub permalink_url: String,
    pub waveform_url: Option<String>,
    pub track_authorization: Option<String>,
    pub policy: Option<String>,
    pub likes_count: Option<u64>,
    pub playback_count: Option<u64>,
    pub reposts_count: Option<u64>,
    pub genre: Option<String>,
    pub created_at: Option<String>,
    pub user: Option<UserStub>,
    pub media: Option<Media>,
    pub publisher_metadata: Option<PublisherMetadata>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct UserStub {
    pub id: Id,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub permalink_url: String,
    pub avatar_url: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct PublisherMetadata {
    pub artist: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Media {
    #[serde(default)]
    pub transcodings: Vec<Transcoding>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Transcoding {
    pub url: String,
    #[serde(default)]
    pub preset: String,
    #[serde(default)]
    pub snipped: bool,
    pub format: TranscodingFormat,
    pub quality: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct TranscodingFormat {
    pub protocol: String,
    #[serde(default)]
    pub mime_type: String,
}

/// Whether and how a track can be played here. Decided from transcodings, not from `policy`
/// (DRM-only tracks are reported with `policy = ALLOW`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Playability {
    Playable,
    /// Only a 30-second preview is offered (Go+ for this account).
    Preview,
    /// Only Widevine/FairPlay-encrypted streams: needs a browser. Never circumvented.
    Drm,
    /// Nothing streamable (region block, removed...).
    Blocked,
}

fn is_drm(protocol: &str) -> bool {
    protocol.starts_with("ctr-") || protocol.starts_with("cbc-")
}

/// DRM-only / preview / blocked tracks are played from YouTube (yt-dlp) when this is on.
pub static FALLBACK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turn the YouTube fallback on if wanted and yt-dlp is installed.
pub fn set_fallback(want: bool) {
    // own YouTube client; yt-dlp is only the slow backup
    FALLBACK.store(want, std::sync::atomic::Ordering::Relaxed);
}

pub fn ytdlp_installed() -> bool {
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join("yt-dlp").is_file()))
}

impl Track {
    /// A placeholder with only the id (filled by `Api::fill_stubs`).
    pub fn stub(id: Id) -> Track {
        serde_json::from_value(serde_json::json!({ "id": id })).expect("stub track")
    }

    pub fn is_stub(&self) -> bool {
        self.title.is_empty() && self.media.is_none()
    }

    /// The name to show as artist: publisher metadata first (labels), then uploader.
    pub fn artist(&self) -> &str {
        self.publisher_metadata
            .as_ref()
            .and_then(|m| m.artist.as_deref())
            .filter(|a| !a.trim().is_empty())
            .or(self.user.as_ref().map(|u| u.username.as_str()))
            .unwrap_or("")
    }

    /// Playable here: an open stream, or (fallback on) anything the daemon may find elsewhere.
    pub fn streamable(&self) -> bool {
        FALLBACK.load(std::sync::atomic::Ordering::Relaxed) || self.playability() == Playability::Playable
    }

    pub fn playability(&self) -> Playability {
        let ts = self.media.as_ref().map(|m| m.transcodings.as_slice()).unwrap_or(&[]);
        let open: Vec<_> = ts.iter().filter(|t| !is_drm(&t.format.protocol) && !t.preset.starts_with("abr")).collect();
        if open.iter().any(|t| !t.snipped) && self.policy.as_deref() != Some("SNIP") {
            Playability::Playable
        } else if !open.is_empty() {
            Playability::Preview
        } else if ts.iter().any(|t| is_drm(&t.format.protocol)) {
            Playability::Drm
        } else {
            Playability::Blocked
        }
    }

    /// Best non-DRM stream: full over preview, HLS AAC 160k > progressive > HLS AAC 96k > opus > mp3.
    pub fn best_transcoding(&self) -> Option<&Transcoding> {
        let ts = self.media.as_ref()?.transcodings.iter();
        ts.filter(|t| !is_drm(&t.format.protocol) && !t.preset.starts_with("abr"))
            .max_by_key(|t| {
                let p = &t.preset;
                let codec = if p.starts_with("aac_160") {
                    5
                } else if t.format.protocol == "progressive" {
                    4
                } else if p.starts_with("aac") {
                    3
                } else if p.starts_with("opus") {
                    2
                } else {
                    1
                };
                (!t.snipped as u8, codec)
            })
    }

    /// Artwork at a given size (SoundCloud size suffixes: t67x67, t300x300, t500x500...).
    pub fn artwork(&self, size: ArtSize) -> Option<String> {
        let url = self.artwork_url.as_deref().or(self.user.as_ref()?.avatar_url.as_deref())?;
        Some(art_url(url, size))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArtSize {
    S67,
    S120,
    S200,
    S300,
    S500,
}

pub fn art_url(url: &str, size: ArtSize) -> String {
    let s = match size {
        ArtSize::S67 => "t67x67",
        ArtSize::S120 => "t120x120",
        ArtSize::S200 => "t200x200",
        ArtSize::S300 => "t300x300",
        ArtSize::S500 => "t500x500",
    };
    match url.rfind('-') {
        Some(i) if url[i..].contains('.') => {
            let ext = &url[url.rfind('.').unwrap_or(url.len())..];
            format!("{}-{s}{ext}", &url[..i])
        }
        _ => url.to_string(),
    }
}

/// Small avatar URL, or None for SoundCloud's grey default avatar.
pub fn art_url_opt(url: Option<&str>) -> Option<String> {
    url.filter(|u| !u.is_empty() && !u.contains("default_avatar")).map(|u| art_url(u, ArtSize::S67))
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct Playlist {
    pub id: Id,
    #[serde(default)]
    pub title: String,
    pub artwork_url: Option<String>,
    #[serde(default)]
    pub permalink_url: String,
    #[serde(default)]
    pub track_count: u64,
    #[serde(default)]
    pub duration: u64,
    #[serde(default)]
    pub is_album: bool,
    pub likes_count: Option<u64>,
    pub user: Option<UserStub>,
    #[serde(default)]
    pub tracks: Vec<Track>,
}

/// A page of a `linked_partitioning` collection.
#[derive(Debug, Clone, Deserialize)]
pub struct Page<T> {
    pub collection: Vec<T>,
    pub next_href: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct TrackLike {
    pub created_at: Option<String>,
    pub track: Track,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlaylistLike {
    pub created_at: Option<String>,
    pub playlist: Option<Playlist>,
}

/// `/stream` item.
#[derive(Debug, Clone, Deserialize)]
pub struct StreamItem {
    #[serde(rename = "type")]
    pub kind: String,
    pub created_at: Option<String>,
    pub user: Option<UserStub>,
    pub track: Option<Track>,
    pub playlist: Option<Playlist>,
}

impl StreamItem {
    pub fn is_repost(&self) -> bool {
        self.kind.ends_with("-repost")
    }
}

/// `/me/library/all` item (playlists, albums, stations; liked or own).
#[derive(Debug, Clone, Deserialize)]
pub struct LibraryItem {
    #[serde(rename = "type")]
    pub kind: String,
    pub playlist: Option<Playlist>,
    pub system_playlist: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct QuerySuggestion {
    pub output: String,
    pub query: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StreamUrl {
    pub url: String,
}
