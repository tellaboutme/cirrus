//! Parsing api-v2 responses saved in tests/fixtures (no network).

use cirrus_core::models::*;

fn load<T: serde::de::DeserializeOwned>(name: &str) -> T {
    let p = format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(&p).unwrap()).unwrap_or_else(|e| panic!("{name}: {e}"))
}

#[test]
fn user() {
    let u: User = load("user.json");
    assert_eq!(u.permalink, "rmmqq231");
    assert!(u.avatar_url.is_some());
}

#[test]
fn track_likes_and_playability() {
    let p: Page<TrackLike> = load("track_likes.json");
    assert_eq!(p.collection.len(), 6);
    assert!(p.next_href.as_deref().unwrap().contains("track_likes?offset="));
    let kinds: Vec<_> = p.collection.iter().map(|l| l.track.playability()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == Playability::Drm).count(), 2, "{kinds:?}");
    assert!(kinds.iter().filter(|k| **k == Playability::Playable).count() >= 3);
    let t = &p.collection[0].track;
    let best = t.best_transcoding().unwrap();
    assert_eq!(best.preset, "aac_160k");
    assert!(!t.artist().is_empty());
    let drm = p.collection.iter().find(|l| l.track.playability() == Playability::Drm).unwrap();
    assert!(drm.track.best_transcoding().is_none());
}

#[test]
fn search_and_suggest() {
    let t: Page<Track> = load("search_tracks.json");
    assert!(!t.collection.is_empty());
    let u: Page<User> = load("search_users.json");
    assert!(!u.collection.is_empty());
    let pl: Page<Playlist> = load("search_playlists.json");
    let p = &pl.collection[0];
    assert!(p.track_count as usize >= p.tracks.len());
    assert!(p.tracks.iter().any(|t| t.is_stub()), "playlists embed stub tracks");
    let q: Page<QuerySuggestion> = load("search_queries.json");
    assert!(q.collection.iter().all(|s| !s.query.is_empty()));
}

#[test]
fn station_and_followings() {
    let s: Page<Track> = load("station.json");
    assert!(!s.collection.is_empty());
    let f: Page<User> = load("followings.json");
    assert!(!f.collection.is_empty());
}

#[test]
fn artwork_sizes() {
    let u = "https://i1.sndcdn.com/artworks-000123-abcd-large.jpg";
    assert_eq!(art_url(u, ArtSize::S300), "https://i1.sndcdn.com/artworks-000123-abcd-t300x300.jpg");
    assert_eq!(art_url("https://x/y.png", ArtSize::S67), "https://x/y.png");
}
