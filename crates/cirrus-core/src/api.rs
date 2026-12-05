//! Thin api-v2 client: client_id handling, OAuth, retries with backoff, pagination.

use crate::models::*;
use crate::{Error, Result, client_id, secret::Secret};
use reqwest::{StatusCode, header};
use serde::de::DeserializeOwned;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::{RwLock, Semaphore};

pub const API: &str = "https://api-v2.soundcloud.com";
const UA: &str = "Mozilla/5.0 (X11; Linux x86_64; rv:150.0) Gecko/20100101 Firefox/150.0";
const MAX_ATTEMPTS: u32 = 4;

#[derive(Clone)]
pub struct Api {
    http: reqwest::Client,
    client_id: Arc<RwLock<Option<String>>>,
    token: Arc<RwLock<Option<Secret>>>,
    limit: Arc<Semaphore>,
    /// Browser session for writes (anti-bot cookie + the browser's User-Agent), when available.
    web: Arc<RwLock<Option<WebSession>>>,
}

/// Adds or replaces `client_id` in a URL (`next_href` comes back without it).
pub fn with_client_id(url: &str, id: &str) -> String {
    let mut u = match url::Url::parse(url) {
        Ok(u) => u,
        Err(_) => return url.to_string(),
    };
    let pairs: Vec<(String, String)> = u
        .query_pairs()
        .filter(|(k, _)| k != "client_id")
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    u.query_pairs_mut().clear().extend_pairs(pairs).append_pair("client_id", id);
    u.into()
}

/// Delay before retry `attempt` (1-based): 1, 2, 4 s (+ up to 25 % jitter), or `Retry-After`.
pub fn backoff(attempt: u32, retry_after: Option<u64>, jitter: f64) -> Duration {
    if let Some(s) = retry_after {
        return Duration::from_secs(s.min(60));
    }
    let base = 1u64 << (attempt - 1).min(5);
    Duration::from_millis((base as f64 * 1000.0 * (1.0 + 0.25 * jitter.clamp(0.0, 1.0))) as u64)
}

fn jitter() -> f64 {
    let n = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    (n % 1000) as f64 / 1000.0
}

impl Default for Api {
    fn default() -> Self {
        Self::new()
    }
}

impl Api {
    pub fn new() -> Self {
        let mut h = header::HeaderMap::new();
        h.insert(header::ORIGIN, header::HeaderValue::from_static("https://soundcloud.com"));
        h.insert(header::REFERER, header::HeaderValue::from_static("https://soundcloud.com/"));
        let http = reqwest::Client::builder()
            .user_agent(UA)
            .default_headers(h)
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(30))
            .pool_max_idle_per_host(2)
            .build()
            .expect("http client");
        Self {
            http,
            client_id: Arc::new(RwLock::new(client_id::load_cached())),
            token: Arc::new(RwLock::new(None)),
            web: Arc::new(RwLock::new(None)),
            limit: Arc::new(Semaphore::new(4)),
        }
    }

    pub fn http(&self) -> &reqwest::Client {
        &self.http
    }

    pub async fn set_web_session(&self, w: Option<WebSession>) {
        *self.web.write().await = w;
    }

    pub async fn set_token(&self, token: Option<Secret>) {
        *self.token.write().await = token;
    }

    pub async fn has_token(&self) -> bool {
        self.token.read().await.is_some()
    }

    async fn client_id(&self, refresh: bool) -> Result<String> {
        if !refresh && let Some(id) = self.client_id.read().await.clone() {
            return Ok(id);
        }
        let id = client_id::scrape(&self.http).await?;
        *self.client_id.write().await = Some(id.clone());
        Ok(id)
    }

    /// GET JSON from an absolute api-v2 URL or a path. Handles client_id refresh, 429/5xx retries.
    pub async fn get<T: DeserializeOwned>(&self, path_or_url: &str) -> Result<T> {
        let url = if path_or_url.starts_with("https://") { path_or_url.to_string() } else { format!("{API}{path_or_url}") };
        let _permit = self.limit.acquire().await.map_err(|_| Error::Closed)?;
        let mut refreshed = false;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let id = self.client_id(false).await?;
            let mut rq = self.http.get(with_client_id(&url, &id));
            if let Some(t) = self.token.read().await.as_ref() {
                rq = rq.header(header::AUTHORIZATION, format!("OAuth {}", t.expose()));
            }
            let resp = match rq.send().await {
                Ok(r) => r,
                Err(e) if attempt < MAX_ATTEMPTS && (e.is_timeout() || e.is_connect()) => {
                    tokio::time::sleep(backoff(attempt, None, jitter())).await;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            let status = resp.status();
            if status.is_success() {
                let bytes = resp.bytes().await?;
                return serde_json::from_slice(&bytes).map_err(|e| Error::Parse(format!("{}: {e}", strip_query(&url))));
            }
            match status {
                StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN if !refreshed => {
                    // Most often a rotated client_id. Refresh once, then judge the token.
                    refreshed = true;
                    tracing::info!("api {status}: refreshing client_id");
                    self.client_id(true).await?;
                }
                StatusCode::UNAUTHORIZED => {
                    return Err(if self.has_token().await { Error::TokenRejected } else { Error::Http(status.as_u16()) });
                }
                StatusCode::TOO_MANY_REQUESTS | StatusCode::BAD_GATEWAY | StatusCode::SERVICE_UNAVAILABLE | StatusCode::GATEWAY_TIMEOUT | StatusCode::INTERNAL_SERVER_ERROR
                    if attempt < MAX_ATTEMPTS =>
                {
                    let ra = resp.headers().get(header::RETRY_AFTER).and_then(|v| v.to_str().ok()?.parse().ok());
                    tracing::info!("api {status}: retry {attempt}");
                    tokio::time::sleep(backoff(attempt, ra, jitter())).await;
                }
                s => return Err(if s == StatusCode::NOT_FOUND { Error::NotFound } else { Error::Http(s.as_u16()) }),
            }
        }
    }

    /// A write request (PUT/POST/DELETE). Never retried automatically except for a rotated client_id:
    /// writes happen only on the user's click and must not be duplicated.
    pub async fn write(&self, method: reqwest::Method, path: &str, body: Option<serde_json::Value>) -> Result<serde_json::Value> {
        self.write_url(method, &format!("{API}{path}"), body).await
    }

    pub async fn write_url(&self, method: reqwest::Method, url: &str, body: Option<serde_json::Value>) -> Result<serde_json::Value> {
        let path = url;
        let _permit = self.limit.acquire().await.map_err(|_| Error::Closed)?;
        for refresh in [false, true] {
            let id = self.client_id(refresh).await?;
            let mut rq = self.http.request(method.clone(), with_client_id(url, &id));
            if let Some(w) = self.web.read().await.as_ref() {
                rq = rq.header(header::USER_AGENT, w.user_agent.as_str()).header(header::COOKIE, format!("datadome={}", w.datadome.expose()));
            }
            if let Some(t) = self.token.read().await.as_ref() {
                rq = rq.header(header::AUTHORIZATION, format!("OAuth {}", t.expose()));
            }
            rq = match &body {
                Some(b) => rq.json(b),
                // An explicit empty body: without Content-Length some front ends answer 411.
                None => rq.header(header::CONTENT_LENGTH, "0").body(Vec::<u8>::new()),
            };
            let resp = rq.send().await?;
            let status = resp.status();
            if status.is_success() {
                let bytes = resp.bytes().await?;
                return Ok(serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null));
            }
            let text = resp.text().await.unwrap_or_default();
            tracing::warn!("{method} {path}: HTTP {status}: {}", text.chars().take(300).collect::<String>());
            if status == StatusCode::FORBIDDEN && !refresh {
                continue;
            }
            return Err(match status {
                StatusCode::UNAUTHORIZED => Error::TokenRejected,
                StatusCode::NOT_FOUND => Error::NotFound,
                s => Error::Http(s.as_u16()),
            });
        }
        Err(Error::Http(403))
    }

    /// Any GET as raw JSON (developer aid).
    pub async fn get_json(&self, path_or_url: &str) -> Result<serde_json::Value> {
        self.get(path_or_url).await
    }

    pub async fn page<T: DeserializeOwned>(&self, path_or_url: &str) -> Result<Page<T>> {
        self.get(path_or_url).await
    }

    // ---- endpoints ----

    pub async fn me(&self) -> Result<User> {
        self.get("/me").await
    }

    pub async fn resolve<T: DeserializeOwned>(&self, sc_url: &str) -> Result<T> {
        self.get(&format!("/resolve?url={}", enc(sc_url))).await
    }

    pub async fn user(&self, id: Id) -> Result<User> {
        self.get(&format!("/users/{id}")).await
    }

    pub async fn track_likes(&self, user: Id, limit: u32) -> Result<Page<TrackLike>> {
        self.page(&format!("/users/{user}/track_likes?limit={limit}&linked_partitioning=1")).await
    }

    pub async fn user_tracks(&self, user: Id, limit: u32) -> Result<Page<Track>> {
        self.page(&format!("/users/{user}/tracks?limit={limit}&linked_partitioning=1")).await
    }

    pub async fn user_playlists(&self, user: Id, limit: u32) -> Result<Page<Playlist>> {
        self.page(&format!("/users/{user}/playlists?limit={limit}&linked_partitioning=1")).await
    }

    pub async fn followings(&self, user: Id, limit: u32) -> Result<Page<User>> {
        self.page(&format!("/users/{user}/followings?limit={limit}&linked_partitioning=1")).await
    }

    /// The signed-in user's feed.
    pub async fn stream(&self, limit: u32) -> Result<Page<StreamItem>> {
        self.page(&format!("/stream?limit={limit}&linked_partitioning=1")).await
    }

    /// Own and liked playlists/albums/stations of the signed-in user.
    pub async fn library(&self, limit: u32) -> Result<Page<LibraryItem>> {
        self.page(&format!("/me/library/all?limit={limit}&linked_partitioning=1")).await
    }

    /// A playlist as stored (later tracks are `{id}` stubs): enough to edit its track list.
    pub async fn playlist_raw(&self, id: Id) -> Result<Playlist> {
        self.get(&format!("/playlists/{id}")).await
    }

    pub async fn playlist(&self, id: Id) -> Result<Playlist> {
        let mut p: Playlist = self.get(&format!("/playlists/{id}")).await?;
        self.fill_stubs(&mut p.tracks).await?;
        Ok(p)
    }

    /// Playlists return only the first few tracks in full; the rest are `{id}` stubs.
    pub async fn fill_stubs(&self, tracks: &mut [Track]) -> Result<()> {
        let ids: Vec<Id> = tracks.iter().filter(|t| t.is_stub()).map(|t| t.id).collect();
        for chunk in ids.chunks(50) {
            let list = chunk.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
            let full: Vec<Track> = self.get(&format!("/tracks?ids={list}")).await?;
            for f in full {
                if let Some(t) = tracks.iter_mut().find(|t| t.id == f.id) {
                    *t = f;
                }
            }
        }
        Ok(())
    }

    pub async fn track(&self, id: Id) -> Result<Track> {
        self.get(&format!("/tracks/{id}")).await
    }

    pub async fn search_tracks(&self, q: &str, limit: u32) -> Result<Page<Track>> {
        self.page(&format!("/search/tracks?q={}&limit={limit}&linked_partitioning=1", enc(q))).await
    }

    pub async fn search_users(&self, q: &str, limit: u32) -> Result<Page<User>> {
        self.page(&format!("/search/users?q={}&limit={limit}&linked_partitioning=1", enc(q))).await
    }

    pub async fn search_playlists(&self, q: &str, limit: u32) -> Result<Page<Playlist>> {
        self.page(&format!("/search/playlists?q={}&limit={limit}&linked_partitioning=1", enc(q))).await
    }

    pub async fn suggest(&self, q: &str) -> Result<Vec<QuerySuggestion>> {
        let p: Page<QuerySuggestion> = self.page(&format!("/search/queries?q={}&limit=8", enc(q))).await?;
        Ok(p.collection)
    }

    /// Another public upload of the same recording that plays without DRM (same normalized title,
    /// duration within 1.5 s). Widevine/FairPlay streams are never decrypted; this only finds a
    /// different, openly streamable upload, as a person searching SoundCloud would.
    pub async fn find_alternative(&self, t: &Track) -> Result<Option<Track>> {
        let q = format!("{} {}", t.artist(), t.title);
        let p = self.search_tracks(&q, 20).await?;
        Ok(p.collection.into_iter().find(|c| c.id != t.id && same_recording(t, c) && c.playability() == crate::models::Playability::Playable))
    }

    /// "Related tracks" station for autoplay when the queue ends.
    pub async fn station(&self, track: Id, limit: u32) -> Result<Page<Track>> {
        self.page(&format!("/stations/soundcloud:track-stations:{track}/tracks?limit={limit}&linked_partitioning=1")).await
    }

    /// Resolves the signed (≈2 h) media URL for a transcoding.
    pub async fn stream_url(&self, track: &Track, t: &Transcoding) -> Result<String> {
        let mut u = t.url.clone();
        if let Some(a) = &track.track_authorization {
            u.push(if u.contains('?') { '&' } else { '?' });
            u.push_str("track_authorization=");
            u.push_str(&enc(a));
        }
        let s: StreamUrl = self.get(&u).await?;
        Ok(s.url)
    }

    // ---- writes (only on the user's click) ----

    pub async fn like_track(&self, me: Id, track: Id, on: bool) -> Result<()> {
        let m = if on { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        self.write(m, &format!("/users/{me}/track_likes/{track}"), None).await.map(|_| ())
    }

    pub async fn like_playlist(&self, me: Id, playlist: Id, on: bool) -> Result<()> {
        let m = if on { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        self.write(m, &format!("/users/{me}/playlist_likes/{playlist}"), None).await.map(|_| ())
    }

    pub async fn repost_track(&self, track: Id, on: bool) -> Result<()> {
        let m = if on { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        self.write(m, &format!("/me/track_reposts/{track}"), None).await.map(|_| ())
    }

    pub async fn follow(&self, user: Id, on: bool) -> Result<()> {
        let m = if on { reqwest::Method::PUT } else { reqwest::Method::DELETE };
        self.write(m, &format!("/me/followings/{user}"), None).await.map(|_| ())
    }

    /// Replaces the track list of one of the user's playlists.
    pub async fn set_playlist_tracks(&self, playlist: Id, tracks: &[Id]) -> Result<()> {
        let body = serde_json::json!({ "playlist": { "tracks": tracks } });
        self.write(reqwest::Method::PUT, &format!("/playlists/{playlist}"), Some(body)).await.map(|_| ())
    }

    /// Creates a private playlist.
    pub async fn create_playlist(&self, title: &str, tracks: &[Id]) -> Result<Playlist> {
        let body = serde_json::json!({ "playlist": { "title": title, "sharing": "private", "tracks": tracks } });
        let v = self.write(reqwest::Method::POST, "/playlists", Some(body)).await?;
        serde_json::from_value(v).map_err(|e| Error::Parse(e.to_string()))
    }

    /// Ids of all liked tracks of the signed-in user (cheap, for heart states).
    pub async fn liked_track_ids(&self) -> Result<Vec<Id>> {
        let p: Page<Id> = self.page("/me/track_likes/ids?limit=5000&linked_partitioning=1").await?;
        self.all(p, 20000).await
    }

    pub async fn playlist_likes(&self, user: Id, limit: u32) -> Result<Page<PlaylistLike>> {
        self.page(&format!("/users/{user}/playlist_likes?limit={limit}&linked_partitioning=1")).await
    }

    /// Fetches every page of a collection (bounded by `max_items`).
    pub async fn all<T: DeserializeOwned>(&self, first: Page<T>, max_items: usize) -> Result<Vec<T>> {
        let mut out = first.collection;
        let mut next = first.next_href;
        while let Some(n) = next {
            if out.len() >= max_items {
                break;
            }
            let p: Page<T> = self.page(&n).await?;
            if p.collection.is_empty() {
                break;
            }
            out.extend(p.collection);
            next = p.next_href;
        }
        Ok(out)
    }
}

/// The user's own browser session (BetterSoundCloud): SoundCloud's anti-bot layer accepts writes
/// only with its `datadome` cookie, sent with the User-Agent of the browser that earned it.
#[derive(Clone)]
pub struct WebSession {
    pub datadome: Secret,
    pub user_agent: String,
}

/// Lowercase letters and digits only, without "(feat. …)", "[…]" and the artist prefix.
pub fn norm_title(title: &str, artist: &str) -> String {
    let mut t = title.to_lowercase();
    for (open, close) in [('(', ')'), ('[', ']')] {
        while let (Some(a), Some(b)) = (t.find(open), t.find(close)) {
            if b <= a {
                break;
            }
            let inner = &t[a + 1..b];
            if inner.contains("feat") || inner.contains("ft.") || inner.contains("prod") || inner.contains("official") {
                t.replace_range(a..=b, "");
            } else {
                break;
            }
        }
    }
    let a = artist.to_lowercase();
    if !a.is_empty()
        && let Some(rest) = t.strip_prefix(&a)
    {
        t = rest.to_string();
    }
    t.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn same_recording(a: &Track, b: &Track) -> bool {
    let (da, db) = (a.full_duration.unwrap_or(a.duration), b.full_duration.unwrap_or(b.duration));
    let na = norm_title(&a.title, a.artist());
    let nb = norm_title(&b.title, b.artist());
    !na.is_empty() && na == nb && da.abs_diff(db) <= 1500
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

fn strip_query(u: &str) -> &str {
    u.split('?').next().unwrap_or(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn next_href_gets_client_id() {
        let n = "https://api-v2.soundcloud.com/users/1/track_likes?offset=2026-08-21T17%3A25%3A02.1Z&limit=20";
        let u = with_client_id(n, "ID");
        assert!(u.ends_with("&client_id=ID"));
        assert!(u.contains("offset=2026-08-21T17%3A25%3A02.1Z"));
        let u2 = with_client_id(&u, "NEW");
        assert!(u2.ends_with("client_id=NEW") && !u2.contains("client_id=ID"));
    }

    #[test]
    fn backoff_grows_and_respects_retry_after() {
        assert_eq!(backoff(1, None, 0.0), Duration::from_secs(1));
        assert_eq!(backoff(3, None, 0.0), Duration::from_secs(4));
        assert_eq!(backoff(2, None, 1.0), Duration::from_millis(2500));
        assert_eq!(backoff(1, Some(7), 0.5), Duration::from_secs(7));
        assert_eq!(backoff(1, Some(999), 0.0), Duration::from_secs(60));
    }
}

#[cfg(test)]
mod alt_tests {
    use super::norm_title;

    #[test]
    fn titles_normalize() {
        assert_eq!(norm_title("4ever girl", "overtonight"), norm_title("4 ever girl", ""));
        assert_eq!(norm_title("not enough (feat. redize)", "kaysnoto"), "notenough");
        assert_eq!(norm_title("Kaysnoto - not enough", "kaysnoto"), "notenough");
        assert_ne!(norm_title("not enough (sped up)", ""), "notenough");
    }
}
