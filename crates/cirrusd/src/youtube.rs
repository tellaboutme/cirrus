//! Fallback for tracks SoundCloud only serves with DRM (or not at all here): the same recording on
//! YouTube, usually the artist's own upload. No decryption involved: YouTube serves these streams
//! openly.
//!
//! Fast path, all in-process (no Python, no JS engine): one search request, one player request as
//! a client that gets plain stream URLs, then the audio file is fetched in parallel 1 MiB ranges
//! (a single open-ended request is throttled to about playback speed) into a disk cache that mpv
//! plays locally. Replays come from disk. If YouTube changes something, yt-dlp (when installed) is
//! the slow path.
//!
//! Matching: search "artist title", keep results whose length is within ±3 s and whose title
//! contains the track title; prefer the artist's own channel. Found ids are cached on disk.

use cirrus_core::api::norm_title;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use tokio::process::Command;

const TOLERANCE_MS: i64 = 3000;

/// Clients that get stream URLs without signature or "n" challenges (as of 2026-12).
struct Client {
    name: &'static str,
    version: &'static str,
    ua: &'static str,
    extra: &'static [(&'static str, &'static str)],
}

const CLIENTS: [Client; 2] = [
    Client {
        name: "VISIONOS",
        version: "1.02",
        ua: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
        extra: &[("deviceMake", "Apple"), ("deviceModel", "RealityDevice17,1"), ("osName", "visionOS"), ("osVersion", "26.5.23O471")],
    },
    Client {
        name: "ANDROID_VR",
        version: "1.65.10",
        ua: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        extra: &[("deviceMake", "Oculus"), ("deviceModel", "Quest 3"), ("osName", "Android"), ("osVersion", "12L")],
    },
];
const WEB_VERSION: &str = "2.20260708.01.00";
const API: &str = "https://www.youtube.com/youtubei/v1";
const CHUNK: u64 = 512 << 10;
/// Bigger files (hour-long mixes) are streamed by mpv instead of fetched first.
const MAX_FETCH: u64 = 24 << 20;
const DISK_CAP: u64 = 400 << 20;

fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .read_timeout(Duration::from_secs(6))
            .connect_timeout(Duration::from_secs(5))
            .build()
            .unwrap_or_default()
    })
}

fn audio_dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("cirrus/yt"))
}

/// The anonymous visitor id YouTube wants with API calls (without it: "sign in to confirm you're
/// not a bot"). Fetched once (~0.1 s) and kept for 12 h, in memory and on disk.
async fn visitor() -> Option<String> {
    static V: Mutex<Option<(String, Instant)>> = Mutex::new(None);
    const TTL: Duration = Duration::from_secs(12 * 3600);
    if let Some((v, at)) = V.lock().ok()?.clone()
        && at.elapsed() < TTL
    {
        return Some(v);
    }
    let file = audio_dir()?.join("visitor");
    if let Ok(m) = std::fs::metadata(&file)
        && m.modified().ok()?.elapsed().ok()? < TTL
        && let Ok(v) = std::fs::read_to_string(&file)
        && !v.is_empty()
    {
        *V.lock().ok()? = Some((v.clone(), Instant::now()));
        return Some(v);
    }
    let body = http().get("https://www.youtube.com/sw.js_data").header("User-Agent", CLIENTS[0].ua).send().await.ok()?.text().await.ok()?;
    let v = visitor_from(&body)?;
    let _ = std::fs::create_dir_all(file.parent()?);
    let _ = std::fs::write(&file, &v);
    *V.lock().ok()? = Some((v.clone(), Instant::now()));
    Some(v)
}

/// The visitor id inside sw.js_data (`)]}'` + nested JSON arrays).
fn visitor_from(body: &str) -> Option<String> {
    fn walk(v: &Value) -> Option<String> {
        match v {
            Value::String(s) if (s.starts_with("Cg") || s.starts_with("Ck")) && s.len() > 20 && s.chars().all(|c| c.is_ascii_alphanumeric() || "_-%=".contains(c)) => Some(s.clone()),
            Value::Array(a) => a.iter().find_map(walk),
            _ => None,
        }
    }
    let v: Value = serde_json::from_str(&body[body.find('[')?..]).ok()?;
    walk(&v)
}

async fn innertube(endpoint: &str, client: &Client, visitor: &str, mut body: Value) -> Option<Value> {
    let mut c = json!({"clientName": client.name, "clientVersion": client.version, "hl": "en", "gl": "US", "visitorData": visitor});
    for (k, v) in client.extra {
        c[*k] = json!(v);
    }
    body["context"] = json!({ "client": c });
    let r = http()
        .post(format!("{API}/{endpoint}?prettyPrint=false"))
        .header("User-Agent", client.ua)
        .header("X-Goog-Visitor-Id", visitor)
        .header("Content-Type", "application/json")
        .body(body.to_string())
        .send()
        .await
        .ok()?;
    if !r.status().is_success() {
        tracing::warn!("youtube {endpoint}: HTTP {}", r.status());
        return None;
    }
    serde_json::from_slice(&r.bytes().await.ok()?).ok()
}

/// Search results as "duration\tchannel\ttitle\tid" lines (what `pick` reads).
async fn search(q: &str) -> Option<String> {
    let v = visitor().await?;
    let web = Client { name: "WEB", version: WEB_VERSION, ua: "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0", extra: &[] };
    // params: videos only
    let r = innertube("search", &web, &v, json!({"query": q, "params": "EgIQAQ%3D%3D"})).await?;
    Some(search_lines(&r))
}

fn search_lines(r: &Value) -> String {
    fn walk(v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(m) => {
                if let Some(vr) = m.get("videoRenderer") {
                    let text = |p: &str| vr.pointer(p).and_then(Value::as_str).unwrap_or("").replace('\t', " ");
                    let secs = text("/lengthText/simpleText").split(':').try_fold(0u64, |a, p| p.parse::<u64>().ok().map(|n| a * 60 + n));
                    let id = text("/videoId");
                    if let Some(secs) = secs.filter(|_| !id.is_empty()) {
                        out.push(format!("{secs}\t{}\t{}\t{id}", text("/ownerText/runs/0/text"), text("/title/runs/0/text")));
                    }
                } else {
                    m.values().for_each(|x| walk(x, out));
                }
            }
            Value::Array(a) => a.iter().for_each(|x| walk(x, out)),
            _ => {}
        }
    }
    let mut out = Vec::new();
    walk(r, &mut out);
    out.truncate(8);
    out.join("\n")
}

/// Best audio-only stream: URL, size, file extension.
async fn stream(id: &str) -> Option<(String, u64, &'static str)> {
    let v = visitor().await?;
    for c in &CLIENTS {
        let Some(r) = innertube("player", c, &v, json!({"videoId": id, "contentCheckOk": true, "racyCheckOk": true})).await else { continue };
        let status = r.pointer("/playabilityStatus/status").and_then(Value::as_str).unwrap_or("");
        if status != "OK" {
            tracing::info!("youtube {id}: {} says {status}", c.name);
            continue;
        }
        let formats = r.pointer("/streamingData/adaptiveFormats").and_then(Value::as_array).cloned().unwrap_or_default();
        let best = formats
            .iter()
            .filter(|f| f["mimeType"].as_str().is_some_and(|m| m.starts_with("audio/")) && f["url"].is_string())
            // opus 251 first, then the highest bitrate
            .max_by_key(|f| (f["itag"].as_u64() == Some(251), f["bitrate"].as_u64().unwrap_or(0)));
        if let Some(f) = best {
            let url = f["url"].as_str()?.to_string();
            let len = f["contentLength"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0);
            let ext = if f["mimeType"].as_str().is_some_and(|m| m.contains("webm")) { "webm" } else { "m4a" };
            return Some((url, len, ext));
        }
    }
    None
}

/// Media downloads: HTTP/1.1, so parallel ranges get their own connections (over one HTTP/2
/// connection they share its window and come no faster than one).
fn media_http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .http1_only()
            // A range that stops arriving is retried on a new connection after 3 s of silence
            // (one stalled range held the whole track start for up to 15 s).
            .read_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(15))
            .connect_timeout(Duration::from_secs(5))
            .pool_max_idle_per_host(8)
            .build()
            .unwrap_or_default()
    })
}

/// Fetches the whole file in parallel 512 KiB ranges (~0.4 s for a 3-minute track).
async fn fetch(url: &str, len: u64) -> Option<Vec<u8>> {
    let mut set = tokio::task::JoinSet::new();
    let mut start = 0;
    while start < len {
        let end = (start + CHUNK).min(len) - 1;
        let url = url.to_string();
        set.spawn(async move {
            for _ in 0..3 {
                if let Ok(r) = media_http().get(&url).header("Range", format!("bytes={start}-{end}")).send().await
                    && r.status().as_u16() == 206
                    && let Ok(b) = r.bytes().await
                    && b.len() as u64 == end - start + 1
                {
                    return Some((start, b));
                }
            }
            None
        });
        start = end + 1;
    }
    let mut buf = vec![0u8; len as usize];
    while let Some(r) = set.join_next().await {
        let (at, b) = r.ok()??;
        buf[at as usize..at as usize + b.len()].copy_from_slice(&b);
    }
    Some(buf)
}

/// Oldest audio files go first once the folder is over its cap.
fn prune_audio() {
    let Some(dir) = audio_dir() else { return };
    let Ok(rd) = std::fs::read_dir(&dir) else { return };
    let mut files: Vec<_> = rd.flatten().filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.metadata().ok()?.len(), e.path()))).collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.0);
    for (_, len, p) in files {
        if total <= DISK_CAP {
            break;
        }
        if p.extension().is_some() && std::fs::remove_file(&p).is_ok() {
            total -= len;
        }
    }
}

/// Local file (or, for very long uploads, a stream URL) for a YouTube video, without yt-dlp.
async fn own_audio(id: &str) -> Option<String> {
    let dir = audio_dir()?;
    for ext in ["webm", "m4a"] {
        let p = dir.join(format!("{id}.{ext}"));
        if p.exists() {
            // keep recently played files when pruning
            let _ = std::fs::File::options().append(true).open(&p).and_then(|f| f.set_modified(std::time::SystemTime::now()));
            return Some(p.to_string_lossy().into_owned());
        }
    }
    let t = Instant::now();
    let (url, len, ext) = stream(id).await?;
    tracing::debug!("youtube {id}: stream URL in {:?}", t.elapsed());
    if len == 0 || len > MAX_FETCH {
        return Some(url);
    }
    let data = fetch(&url, len).await?;
    let _ = std::fs::create_dir_all(&dir);
    let p = dir.join(format!("{id}.{ext}"));
    let tmp = dir.join(format!("{id}.part"));
    std::fs::write(&tmp, &data).ok()?;
    std::fs::rename(&tmp, &p).ok()?;
    tracing::info!("youtube {id}: {} KiB fetched in {:?}", len / 1024, t.elapsed());
    prune_audio();
    Some(p.to_string_lossy().into_owned())
}

fn cache_path() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("cirrus/youtube.json"))
}

fn load_cache() -> HashMap<u64, String> {
    cache_path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_cache(c: &HashMap<u64, String>) {
    if let Some(p) = cache_path() {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let _ = std::fs::write(p, serde_json::to_vec(c).unwrap_or_default());
    }
}

async fn ytdlp(args: &[&str]) -> Option<String> {
    let mut cmd = Command::new("yt-dlp");
    cmd.args(["--no-warnings", "--no-playlist", "--ignore-config"]).args(args).kill_on_drop(true);
    cmd.stdin(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    let out = tokio::time::timeout(Duration::from_secs(25), cmd.output()).await.ok()?.ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn words(s: &str) -> String {
    s.to_lowercase().chars().map(|c| if c.is_alphanumeric() { c } else { ' ' }).collect::<String>().split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Best matching search result: `lines` are "duration\tchannel\ttitle\tid".
pub fn pick(lines: &str, artist: &str, title: &str, duration_ms: u64) -> Option<String> {
    // norm_title drops spaces and punctuation: compare compact forms.
    let want = norm_title(title, artist);
    let compact = |s: &str| s.chars().filter(|c| !c.is_whitespace()).collect::<String>();
    let title_w = words(title);
    let artist_w = words(artist);
    let bad = ["slowed", "sped up", "speed up", "reverb", "nightcore", "1 hour", "1hour", "loop", "8d", "remix", "cover"];
    let mut best: Option<(i32, String)> = None;
    for l in lines.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        let [dur, channel, vtitle, id] = f[..] else { continue };
        let Ok(dur) = dur.parse::<f64>() else { continue };
        if duration_ms > 0 && ((dur * 1000.0) as i64 - duration_ms as i64).abs() > TOLERANCE_MS {
            continue;
        }
        let vt = words(vtitle);
        if want.is_empty() || !compact(&vt).contains(&want) {
            continue;
        }
        // whole words only ("loop" must not reject "loophole")
        let has = |hay: &str, w: &str| format!(" {hay} ").contains(&format!(" {w} "));
        if bad.iter().any(|b| has(&vt, b) && !has(&title_w, b)) {
            continue;
        }
        let ch = words(channel);
        let mut score = 0;
        if !artist_w.is_empty() && (ch == artist_w || ch == format!("{artist_w} topic")) {
            score += 10;
        } else if !artist_w.is_empty() && (ch.contains(&artist_w) || vt.contains(&artist_w)) {
            score += 4;
        }
        if vt.contains("official audio") || ch.ends_with("topic") {
            score += 2;
        }
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, id.to_string()));
        }
    }
    best.map(|(_, id)| id)
}

/// Finds (and remembers) the YouTube video for a track; run alongside other lookups so the search
/// is done by the time it is needed.
pub async fn prepare(sc_id: u64, artist: &str, title: &str, duration_ms: u64) {
    if !load_cache().contains_key(&sc_id) {
        let _ = video_id(sc_id, artist, title, duration_ms).await;
    }
}

async fn video_id(sc_id: u64, artist: &str, title: &str, duration_ms: u64) -> Option<String> {
    if let Some(id) = load_cache().get(&sc_id) {
        return Some(id.clone());
    }
    let q = format!("{artist} {}", words(title));
    let mut lines = search(&q).await.unwrap_or_default();
    if lines.is_empty() && cirrus_core::models::ytdlp_installed() {
        tracing::info!("youtube search: falling back to yt-dlp");
        lines = ytdlp(&["--flat-playlist", "--print", "%(duration)s\t%(channel)s\t%(title)s\t%(id)s", &format!("ytsearch6:{q}")]).await?;
    }
    let id = pick(&lines, artist, title, duration_ms)?;
    // re-read just before writing: another lookup may have saved meanwhile
    let mut cache = load_cache();
    cache.insert(sc_id, id.clone());
    save_cache(&cache);
    Some(id)
}

/// Something mpv can play for the YouTube upload of this track (a cached local file, mostly).
pub async fn audio_url(sc_id: u64, artist: &str, title: &str, duration_ms: u64) -> Option<String> {
    let t0 = Instant::now();
    let cached = load_cache().get(&sc_id).cloned();
    let id = match &cached {
        Some(id) => id.clone(),
        None => video_id(sc_id, artist, title, duration_ms).await?,
    };
    tracing::info!("track {sc_id}: YouTube source {id}");
    tracing::debug!("youtube {id}: searched (or cached) in {:?}", t0.elapsed());
    if let Some(p) = own_audio(&id).await {
        return Some(p);
    }
    if cirrus_core::models::ytdlp_installed() {
        tracing::info!("youtube {id}: falling back to yt-dlp");
        let url = ytdlp(&["-f", "bestaudio", "-g", &format!("https://www.youtube.com/watch?v={id}")]).await;
        if let Some(u) = url.as_deref().and_then(|u| u.lines().next()).filter(|u| u.starts_with("https://")) {
            return Some(u.to_string());
        }
    }
    // The remembered video is gone (or blocked): forget it, search again once.
    if cached.is_some() {
        let mut cache = load_cache();
        cache.remove(&sc_id);
        save_cache(&cache);
        return Box::pin(audio_url(sc_id, artist, title, duration_ms)).await;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_official_upload_with_same_length() {
        let lines = "84\tovertonight\tovertonight - coffin rock (Official Video)\taaa\n\
                     84\tovertonight club\tovertonight - coffin rock (lyric video)\tbbb\n\
                     3601\tsomeone\tcoffin rock 1 hour\tccc\n";
        assert_eq!(pick(lines, "overtonight", "coffin rock", 83_500).as_deref(), Some("aaa"));
    }

    #[test]
    fn reads_search_results_and_visitor() {
        let r = json!({"contents": {"x": [{"videoRenderer": {"videoId": "abc", "lengthText": {"simpleText": "2:06"},
            "ownerText": {"runs": [{"text": "overtonight"}]}, "title": {"runs": [{"text": "overtonight - twenty four (official audio)"}]}}},
            {"videoRenderer": {"videoId": "live", "ownerText": {"runs": [{"text": "x"}]}, "title": {"runs": [{"text": "y"}]}}}]}});
        let lines = search_lines(&r);
        assert_eq!(lines, "126\tovertonight\tovertonight - twenty four (official audio)\tabc");
        assert_eq!(pick(&lines, "overtonight", "twenty four", 125_200).as_deref(), Some("abc"));
        assert_eq!(visitor_from(")]}'\n[[\"x\",[\"CgtWMmFiY2RlZmdoaWprbG1ub3A%3D\"]]]").as_deref(), Some("CgtWMmFiY2RlZmdoaWprbG1ub3A%3D"));
    }

    #[test]
    fn whole_words_only() {
        let lines = "200\tovertonight\tovertonight - loophole\taaa\n";
        assert_eq!(pick(lines, "overtonight", "loophole", 200_000).as_deref(), Some("aaa"));
    }

    #[test]
    fn rejects_wrong_length_and_edits() {
        let lines = "120\tovertonight\tovertonight - coffin rock\taaa\n84\tx\tcoffin rock (slowed + reverb)\tbbb\n";
        assert_eq!(pick(lines, "overtonight", "coffin rock", 84_000), None);
    }
}
