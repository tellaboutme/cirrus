//! Fallback for tracks SoundCloud only serves with DRM (or not at all here): the same recording on
//! YouTube, usually the artist's own upload, played as an audio stream through yt-dlp + mpv.
//! No decryption involved: YouTube serves these streams openly.
//!
//! Matching: search "artist title", keep results whose length is within ±3 s and whose title
//! contains the track title; prefer the artist's own channel. Found ids are cached on disk.

use cirrus_core::api::norm_title;
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;
use tokio::process::Command;

const TOLERANCE_MS: i64 = 3000;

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

/// Audio stream URL of the YouTube upload of this track, if one is found.
pub async fn audio_url(sc_id: u64, artist: &str, title: &str, duration_ms: u64) -> Option<String> {
    let cached = load_cache().get(&sc_id).cloned();
    let id = match &cached {
        Some(id) => id.clone(),
        None => {
            let q = format!("ytsearch6:{artist} {}", words(title));
            let lines = ytdlp(&["--flat-playlist", "--print", "%(duration)s\t%(channel)s\t%(title)s\t%(id)s", &q]).await?;
            let id = pick(&lines, artist, title, duration_ms)?;
            // re-read just before writing: another lookup may have saved meanwhile
            let mut cache = load_cache();
            cache.insert(sc_id, id.clone());
            save_cache(&cache);
            id
        }
    };
    tracing::info!("track {sc_id}: YouTube source {id}");
    let url = ytdlp(&["-f", "bestaudio", "-g", &format!("https://www.youtube.com/watch?v={id}")]).await;
    match url.as_deref().and_then(|u| u.lines().next()).filter(|u| u.starts_with("https://")) {
        Some(u) => Some(u.to_string()),
        None => {
            // The remembered video is gone (or blocked): forget it, search again once.
            if cached.is_some() {
                let mut cache = load_cache();
                cache.remove(&sc_id);
                save_cache(&cache);
                return Box::pin(audio_url(sc_id, artist, title, duration_ms)).await;
            }
            None
        }
    }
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
