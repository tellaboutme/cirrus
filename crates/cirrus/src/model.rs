//! Plain data the net thread hands to the UI thread (Send, no Slint types) + formatting helpers.

use cirrus_core::models::{ArtSize, Playability, Playlist, Track, User, art_url};
use cirrus_core::track_ref;
use cirrus_proto::TrackRef;

#[derive(Clone, PartialEq, Debug)]
pub enum Page {
    Feed,
    Likes,
    Library,
    User(u64),
    Playlist(u64),
    Search(String),
    Settings,
    Queue,
}

impl Page {
    pub fn index(&self) -> i32 {
        match self {
            Page::Feed => 0,
            Page::Likes => 1,
            Page::Library => 2,
            Page::User(_) => 3,
            Page::Playlist(_) => 4,
            Page::Search(_) => 5,
            Page::Settings => 6,
            Page::Queue => 7,
        }
    }
}

/// A track row.
#[derive(Clone, Debug)]
pub struct Item {
    /// What is shown.
    pub track: TrackRef,
    /// What is played: the track itself, another open upload of it, or nothing (unavailable).
    pub play: Option<TrackRef>,
    pub likes: Option<u64>,
    pub art_url: String,
    pub wave_url: String,
    pub user_id: u64,
}

impl Item {
    pub fn playable(&self) -> bool {
        self.play.is_some()
    }
}

/// SoundCloud's grey default avatar is worse than our own placeholder.
pub fn real_art(url: Option<&str>) -> Option<&str> {
    url.filter(|u| !u.is_empty() && !u.contains("default_avatar"))
}

pub fn item(t: &Track) -> Item {
    let art = real_art(t.artwork_url.as_deref()).or(real_art(t.user.as_ref().and_then(|u| u.avatar_url.as_deref())));
    Item {
        track: track_ref(t),
        play: (t.playability() == Playability::Playable).then(|| track_ref(t)),
        likes: t.likes_count,
        art_url: art.map(|u| art_url(u, ArtSize::S120)).unwrap_or_default(),
        wave_url: t.waveform_url.clone().unwrap_or_default(),
        user_id: t.user.as_ref().map(|u| u.id).unwrap_or(0),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CardKind {
    Playlist,
    User,
}

#[derive(Clone, Debug)]
pub struct CardItem {
    pub kind: CardKind,
    pub id: u64,
    pub title: String,
    pub sub: String,
    pub art_url: String,
    pub url: String,
    /// Playlist owned by the signed-in user.
    pub own: bool,
}

impl CardItem {
    pub fn key(&self) -> String {
        match self.kind {
            CardKind::Playlist => format!("p{}", self.id),
            CardKind::User => format!("u{}", self.id),
        }
    }
}

pub fn playlist_card(p: &Playlist, me: u64, lang: &str) -> CardItem {
    let owner = p.user.as_ref();
    let art = real_art(p.artwork_url.as_deref())
        .or_else(|| p.tracks.iter().find_map(|t| real_art(t.artwork_url.as_deref())))
        .or(real_art(owner.and_then(|u| u.avatar_url.as_deref())));
    let name = owner.map(|u| u.username.as_str()).unwrap_or("");
    CardItem {
        kind: CardKind::Playlist,
        id: p.id,
        title: p.title.clone(),
        sub: if p.is_album { format!("{} · {name}", tr(lang, "Album", "Альбом")) } else { name.to_string() },
        art_url: art.map(|u| art_url(u, ArtSize::S300)).unwrap_or_default(),
        url: p.permalink_url.clone(),
        own: owner.is_some_and(|u| u.id == me),
    }
}

pub fn user_card(u: &User, lang: &str) -> CardItem {
    CardItem {
        kind: CardKind::User,
        id: u.id,
        title: u.username.clone(),
        sub: u.followers_count.map(|n| followers(lang, n)).unwrap_or_default(),
        art_url: real_art(u.avatar_url.as_deref()).map(|a| art_url(a, ArtSize::S300)).unwrap_or_default(),
        url: u.permalink_url.clone(),
        own: false,
    }
}

pub fn tr<'a>(lang: &str, en: &'a str, ru: &'a str) -> &'a str {
    if lang == "ru" { ru } else { en }
}

pub fn followers(lang: &str, n: u64) -> String {
    if lang == "ru" {
        let w = ru_word(n, "подписчик", "подписчика", "подписчиков");
        format!("{} {w}", fmt_count(n))
    } else {
        format!("{} follower{}", fmt_count(n), if n == 1 { "" } else { "s" })
    }
}

pub fn tracks_count(lang: &str, n: u64) -> String {
    if lang == "ru" {
        format!("{n} {}", ru_word(n, "трек", "трека", "треков"))
    } else {
        format!("{n} track{}", if n == 1 { "" } else { "s" })
    }
}

/// Russian plural word: one / few / many.
pub fn ru_word<'a>(n: u64, one: &'a str, few: &'a str, many: &'a str) -> &'a str {
    let (m10, m100) = (n % 10, n % 100);
    if m10 == 1 && m100 != 11 {
        one
    } else if (2..=4).contains(&m10) && !(12..=14).contains(&m100) {
        few
    } else {
        many
    }
}

pub fn fmt_dur(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

pub fn fmt_count(n: u64) -> String {
    match n {
        0..1000 => n.to_string(),
        1000..10_000 => format!("{:.1}k", n as f64 / 1000.0).replace(".0k", "k"),
        10_000..1_000_000 => format!("{}k", n / 1000),
        _ => format!("{:.1}M", n as f64 / 1e6).replace(".0M", "M"),
    }
}

/// Placeholder gradient for artwork-less items: muted violet-blue-rose hues, stable per id.
pub fn tint(id: u64) -> ([u8; 3], [u8; 3]) {
    let h = 225.0 + (id.wrapping_mul(2_654_435_761) % 110) as f32;
    (hsl(h, 0.20, 0.17), hsl(h + 30.0, 0.26, 0.30))
}

fn hsl(h: f32, s: f32, l: f32) -> [u8; 3] {
    let h = (h % 360.0) / 60.0;
    let c = (1.0 - (2.0 * l - 1.0).abs()) * s;
    let x = c * (1.0 - (h % 2.0 - 1.0).abs());
    let (r, g, b) = match h as u32 {
        0 => (c, x, 0.0),
        1 => (x, c, 0.0),
        2 => (0.0, c, x),
        3 => (0.0, x, c),
        4 => (x, 0.0, c),
        _ => (c, 0.0, x),
    };
    let m = l - c / 2.0;
    [((r + m) * 255.0) as u8, ((g + m) * 255.0) as u8, ((b + m) * 255.0) as u8]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plurals_and_counts() {
        assert_eq!(tracks_count("ru", 1), "1 трек");
        assert_eq!(tracks_count("ru", 3), "3 трека");
        assert_eq!(tracks_count("ru", 11), "11 треков");
        assert_eq!(tracks_count("ru", 22), "22 трека");
        assert_eq!(tracks_count("en", 1), "1 track");
        assert_eq!(fmt_count(842), "842");
        assert_eq!(fmt_count(3100), "3.1k");
        assert_eq!(fmt_count(12_400), "12k");
        assert_eq!(fmt_count(2_000_000), "2M");
        assert_eq!(fmt_dur(221_000), "3:41");
        assert_eq!(followers("ru", 21), "21 подписчик");
    }

    #[test]
    fn tints_are_dark_and_stable() {
        let (a, b) = tint(42);
        assert_eq!((a, b), tint(42));
        assert!(a.iter().all(|c| *c < 90) && b.iter().all(|c| *c < 130));
        assert!(real_art(Some("https://a1.sndcdn.com/images/default_avatar_large.png")).is_none());
    }
}
