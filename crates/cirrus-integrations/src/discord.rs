//! Discord Rich Presence over the local IPC socket (no SDK, no extra thread).
//! Same rules as BetterSoundCloud: activity type Listening, diff + ≥4 s between updates,
//! `pid` so Discord clears the card if we exit, reconnect with backoff when Discord starts later.

use cirrus_proto::{Status, TrackRef, unix_ms};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

pub const APP_ID: &str = "1578447383786946630";
/// Discord accepts 5 SET_ACTIVITY per 20 s; within that, updates go out at once.
const RATE_N: usize = 5;
const RATE_WINDOW: Duration = Duration::from_secs(20);
/// Reconnect backoff, s (a unix-socket connect costs nothing; Discord started later is found soon).
const RECONNECT: [u64; 4] = [2, 5, 10, 20];
/// A new track waits this long at most for its facts (avatar, plays, likes), so the card goes out
/// complete in one update instead of two (Discord allows 5 updates per 20 s).
const META_WAIT: Duration = Duration::from_millis(700);
/// Bursts of updates (play, then loaded, then audio) are merged over this window.
const COALESCE: Duration = Duration::from_millis(60);
/// A pause longer than this takes the card down (nobody is listening any more).
const PAUSE_KEEP: Duration = Duration::from_secs(10 * 60);
const TS_TOLERANCE_MS: i64 = 2500;

#[derive(Debug, Clone, PartialEq)]
pub struct NowPlaying {
    pub track: TrackRef,
    pub playing: bool,
    pub position_ms: u64,
    /// Place in the queue (index, length) and what the queue was started from.
    pub queue: Option<(usize, usize)>,
    pub context: String,
    /// Extra facts about the track, fetched once per track by the daemon.
    pub meta: Option<Meta>,
}

/// What SoundCloud knows about the track beyond the queue entry.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Meta {
    pub id: u64,
    pub artist_url: String,
    /// Artist avatar (500 px), empty for SoundCloud's grey default.
    pub avatar: String,
    pub plays: u64,
    pub likes: u64,
}

#[derive(Debug, Clone)]
pub enum Cmd {
    Enable(bool),
    ShowWhenPaused(bool),
    Update(Option<NowPlaying>),
    Meta(Meta),
}

/// Loading/buffering counts as playing (the card would otherwise flip to "paused" at every
/// track change).
pub fn now_playing(track: Option<&TrackRef>, s: &Status) -> Option<NowPlaying> {
    Some(NowPlaying {
        track: track?.clone(),
        playing: s.playing,
        position_ms: s.position_now(unix_ms()),
        queue: None,
        context: String::new(),
        meta: None,
    })
}

fn fit(s: &str) -> String {
    let t = s.trim();
    let mut out: String = t.chars().take(127).collect();
    if t.chars().count() > 127 {
        out.push('…');
    }
    while out.chars().count() < 2 {
        out.push('\u{200b}');
    }
    out
}

/// 1234 → "1.2k", 3_400_000 → "3.4M".
fn compact(n: u64) -> String {
    let f = |v: f64, u: &str| {
        let t = format!("{v:.1}");
        format!("{}{u}", t.strip_suffix(".0").unwrap_or(&t))
    };
    match n {
        0..1000 => n.to_string(),
        1000..1_000_000 => f(n as f64 / 1e3, "k"),
        _ => f(n as f64 / 1e6, "M"),
    }
}

fn label(s: &str) -> String {
    let mut out: String = s.chars().take(31).collect();
    if s.chars().count() > 31 {
        out.push('…');
    }
    out
}

/// The activity JSON, or None to clear.
///
/// Uses everything Discord's Listening card can show: clickable title (track page) and artist
/// (profile), the cover with the artist's avatar as the small badge, plays and likes
/// as the third line, "(3 of 12)" for the place in the queue, a progress
/// bar, and two buttons.
pub fn build_activity(np: Option<&NowPlaying>, show_paused: bool, lang: &str, now_ms: u64) -> Option<Value> {
    let np = np?;
    // Discord has no "paused" state and any timestamps make a running clock: a paused track is
    // shown without them (no bar), with "⏸ Paused · 1:12 / 2:48" leading the third line.
    if !np.playing && !show_paused {
        return None;
    }
    let ru = lang == "ru";
    let t = &np.track;
    let meta = np.meta.as_ref().filter(|m| m.id == t.id);
    let web = |u: &str| u.starts_with("https://").then(|| u.to_string());
    let track_url = web(&t.permalink_url);
    let artist_url = meta.and_then(|m| web(&m.artist_url));
    let mut a = json!({
        "type": 2,
        "status_display_type": 2,
        "details": fit(&t.title),
        "state": fit(&t.artist),
        "instance": false,
    });
    if let Some(u) = &track_url {
        a["details_url"] = json!(u);
    }
    if let Some(u) = &artist_url {
        a["state_url"] = json!(u);
    }

    // Card layout (Listening): title, artist, then `large_text` as a third line (it is also the
    // cover's tooltip). That line stays empty while playing; paused, it reads "⏸ Paused" alone.
    // Plays and likes are not repeated on the card: they are the tooltip of the artist's avatar
    // badge on the cover's corner ("Artist · ▶ 1.2M · ♥ 34k").
    let mut facts = vec![fit(&t.artist)];
    if let Some(m) = meta {
        if m.plays > 0 {
            facts.push(format!("▶ {}", compact(m.plays)));
        }
        if m.likes > 0 {
            facts.push(format!("♥ {}", compact(m.likes)));
        }
    }
    let facts = facts.join(" · ");
    let avatar = meta.map(|m| m.avatar.clone()).filter(|u| u.starts_with("https://"));
    let cover = if t.artwork.starts_with("https://") { Some(t.artwork.clone()) } else { avatar.clone() };
    if let Some(cover) = cover {
        let mut assets = json!({ "large_image": cover });
        if !np.playing {
            assets["large_text"] = json!(if ru { "⏸ На паузе" } else { "⏸ Paused" });
        }
        if let Some(u) = &track_url {
            assets["large_url"] = json!(u);
        }
        if let Some(av) = avatar.filter(|av| t.artwork.starts_with("https://") && *av != t.artwork) {
            assets["small_image"] = json!(av);
            assets["small_text"] = json!(fit(&facts));
            if let Some(u) = &artist_url {
                assets["small_url"] = json!(u);
            }
        }
        a["assets"] = assets;
    }
    let start = now_ms as i64 - np.position_ms as i64;
    if np.playing {
        a["timestamps"] = if t.duration_ms > 0 { json!({"start": start, "end": start + t.duration_ms as i64}) } else { json!({"start": start}) };
    }
    // "(3 of 12)" after the artist
    if let Some((i, n)) = np.queue.filter(|(_, n)| *n > 1) {
        a["party"] = json!({ "id": format!("cirrus-{}", t.id), "size": [i + 1, n] });
    }
    let mut buttons = vec![];
    if let Some(u) = &track_url {
        buttons.push(json!({ "label": if ru { "Слушать на SoundCloud" } else { "Listen on SoundCloud" }, "url": u }));
    }
    if let Some(u) = &artist_url {
        let l = if ru { format!("Ещё от {}", t.artist) } else { format!("More by {}", t.artist) };
        buttons.push(json!({ "label": label(&l), "url": u }));
    }
    if !buttons.is_empty() {
        a["buttons"] = json!(buttons);
    }
    Some(a)
}

/// Equal ignoring small timestamp drift.
pub fn same_activity(a: &Option<Value>, b: &Option<Value>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            let strip = |v: &Value| {
                let mut v = v.clone();
                v.as_object_mut().map(|o| o.remove("timestamps"));
                v
            };
            if strip(a) != strip(b) {
                return false;
            }
            let ts = |v: &Value, k: &str| v.get("timestamps").and_then(|t| t.get(k)).and_then(Value::as_i64);
            ["start", "end"].iter().all(|k| match (ts(a, k), ts(b, k)) {
                (Some(x), Some(y)) => (x - y).abs() <= TS_TOLERANCE_MS,
                (x, y) => x == y,
            })
        }
        _ => false,
    }
}

fn candidates() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = ["XDG_RUNTIME_DIR", "TMPDIR", "TMP", "TEMP"]
        .iter()
        .filter_map(|k| std::env::var_os(k).map(PathBuf::from))
        .collect();
    dirs.push("/tmp".into());
    dirs.dedup();
    let subs = ["", "app/com.discordapp.Discord", "app/dev.vencord.Vesktop", ".flatpak/dev.vencord.Vesktop/xdg-run", "snap.discord"];
    let mut out = Vec::new();
    for d in &dirs {
        for s in subs {
            for i in 0..10 {
                out.push(d.join(s).join(format!("discord-ipc-{i}")));
            }
        }
    }
    out
}

fn frame(op: u32, body: &Value) -> Vec<u8> {
    let j = body.to_string().into_bytes();
    let mut v = Vec::with_capacity(8 + j.len());
    v.extend_from_slice(&op.to_le_bytes());
    v.extend_from_slice(&(j.len() as u32).to_le_bytes());
    v.extend_from_slice(&j);
    v
}

async fn read_frame(s: &mut UnixStream) -> std::io::Result<(u32, Value)> {
    let mut h = [0u8; 8];
    s.read_exact(&mut h).await?;
    let op = u32::from_le_bytes(h[..4].try_into().unwrap());
    let n = u32::from_le_bytes(h[4..].try_into().unwrap()) as usize;
    if n > 1 << 20 {
        return Err(std::io::Error::other("frame too large"));
    }
    let mut b = vec![0u8; n];
    s.read_exact(&mut b).await?;
    Ok((op, serde_json::from_slice(&b).unwrap_or(Value::Null)))
}

async fn connect() -> Option<UnixStream> {
    for p in candidates() {
        if let Ok(mut s) = UnixStream::connect(&p).await {
            if s.write_all(&frame(0, &json!({"v": 1, "client_id": APP_ID}))).await.is_err() {
                continue;
            }
            match tokio::time::timeout(Duration::from_secs(10), read_frame(&mut s)).await {
                Ok(Ok((1, v))) if v.get("evt").and_then(Value::as_str) == Some("READY") => return Some(s),
                _ => continue,
            }
        }
    }
    None
}

fn set_activity(a: &Option<Value>, nonce: u64) -> Vec<u8> {
    let pid = std::process::id();
    let args = match a {
        Some(a) => json!({"pid": pid, "activity": a}),
        None => json!({"pid": pid}),
    };
    frame(1, &json!({"cmd": "SET_ACTIVITY", "args": args, "nonce": nonce.to_string()}))
}

/// Runs the presence task. Sleeps on its channel; touches the network only when something changed.
pub async fn run(mut rx: mpsc::UnboundedReceiver<Cmd>, lang: &'static str) {
    let mut enabled = false;
    let mut show_paused = true;
    let mut np: Option<NowPlaying> = None;
    // facts by track id: resolving sends them for tracks about to play (hover, next in queue)
    let mut metas: std::collections::HashMap<u64, Meta> = std::collections::HashMap::new();
    let mut last_track = 0u64;
    let mut hold: Option<(u64, tokio::time::Instant)> = None;
    // when the current pause began; past PAUSE_KEEP the card is cleared
    let mut paused_at: Option<tokio::time::Instant> = None;
    let mut np_at = unix_ms();
    let mut sock: Option<UnixStream> = None;
    let mut shown: Option<Value> = None;
    let mut sent: std::collections::VecDeque<tokio::time::Instant> = std::collections::VecDeque::new();
    let mut failures = 0usize;
    let mut retry_at: Option<tokio::time::Instant> = None;
    let mut send_at: Option<tokio::time::Instant> = None;
    let mut nonce = 0u64;
    let mut buf = [0u8; 4096];
    loop {
        let expire = paused_at.map(|p| p + PAUSE_KEEP).filter(|_| shown.is_some());
        let wake = [retry_at, send_at, expire].into_iter().flatten().min();
        tokio::select! {
            cmd = rx.recv() => {
                let Some(cmd) = cmd else { break };
                match cmd {
                    Cmd::Enable(on) => {
                        enabled = on;
                        if on && sock.is_none() { retry_at = Some(tokio::time::Instant::now()); }
                        if !on {
                            if let Some(s) = sock.as_mut() { let _ = s.write_all(&set_activity(&None, 0)).await; }
                            sock = None; shown = None; retry_at = None; send_at = None;
                        }
                    }
                    Cmd::ShowWhenPaused(p) => show_paused = p,
                    Cmd::Update(n) => {
                        np = n;
                        np_at = unix_ms();
                        let paused = np.as_ref().is_some_and(|n| !n.playing);
                        if !paused { paused_at = None; } else if paused_at.is_none() { paused_at = Some(tokio::time::Instant::now()); }
                    }
                    Cmd::Meta(m) => {
                        if metas.len() > 256 { metas.clear(); }
                        metas.insert(m.id, m);
                    }
                }
                if enabled && sock.is_some() {
                    let now = tokio::time::Instant::now();
                    while sent.front().is_some_and(|t| now.duration_since(*t) >= RATE_WINDOW) { sent.pop_front(); }
                    let id = np.as_ref().map(|n| n.track.id).unwrap_or(0);
                    // a new track without its facts yet: hold the card (once, at most META_WAIT)
                    // so it goes out whole in one update
                    if id != 0 && id != last_track && hold.is_none_or(|(h, _)| h != id) {
                        hold = Some((id, now + META_WAIT));
                    }
                    let mut at = now + COALESCE;
                    if let Some((h, until)) = hold && h == id && !metas.contains_key(&id) {
                        at = at.max(until);
                    }
                    if sent.len() >= RATE_N {
                        at = at.max(sent[0] + RATE_WINDOW);
                    }
                    send_at = Some(at);
                }
            }
            // Discord may send PING frames or close; drain so we notice a dead socket.
            r = async { match sock.as_mut() { Some(s) => s.read(&mut buf).await, None => std::future::pending().await } } => {
                if let Ok(n) = r && n > 8 {
                    // Rejected activities come back as an ERROR event: say why.
                    let body = String::from_utf8_lossy(&buf[8..n]);
                    if body.contains("\"evt\":\"ERROR\"") {
                        tracing::warn!("discord rejected the activity: {}", body.chars().take(300).collect::<String>());
                    }
                }
                if matches!(r, Ok(0) | Err(_)) {
                    sock = None; shown = None;
                    if enabled { retry_at = Some(tokio::time::Instant::now() + Duration::from_secs(RECONNECT[0])); }
                }
            }
            _ = async { match wake { Some(w) => tokio::time::sleep_until(w).await, None => std::future::pending().await } } => {
                let now = tokio::time::Instant::now();
                if retry_at.is_some_and(|r| r <= now) {
                    retry_at = None;
                    match connect().await {
                        Some(s) => { sock = Some(s); failures = 0; shown = None; send_at = Some(now); tracing::info!("discord: connected"); }
                        None => {
                            tracing::debug!("discord: not reachable, retrying");
                            let d = RECONNECT[failures.min(RECONNECT.len() - 1)];
                            failures += 1;
                            retry_at = Some(now + Duration::from_secs(d));
                        }
                    }
                }
                if expire.is_some_and(|e| e <= now) {
                    send_at = Some(now);
                }
                if send_at.is_some_and(|s| s <= now) {
                    send_at = None;
                    // Re-extrapolate the position to "now" so timestamps stay right.
                    let cur = np.clone().map(|mut n| {
                        if n.playing { n.position_ms += unix_ms().saturating_sub(np_at); }
                        n.meta = metas.get(&n.track.id).cloned();
                        n
                    });
                    last_track = cur.as_ref().map(|n| n.track.id).unwrap_or(0);
                    let long_pause = paused_at.is_some_and(|p| now.duration_since(p) >= PAUSE_KEEP);
                    let want = if long_pause { None } else { build_activity(cur.as_ref(), show_paused, lang, unix_ms()) };
                    if !same_activity(&want, &shown) && let Some(s) = sock.as_mut() {
                        nonce += 1;
                        if s.write_all(&set_activity(&want, nonce)).await.is_ok() {
                            tracing::debug!(
                                "discord: card sent ({})",
                                if want.is_some() { "track" } else { "cleared" }
                            );
                            shown = want;
                            sent.push_back(now);
                        } else {
                            sock = None; shown = None;
                            retry_at = Some(now + Duration::from_secs(RECONNECT[0]));
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn np(playing: bool) -> NowPlaying {
        NowPlaying {
            track: TrackRef {
                id: 1,
                title: "Night Drive".into(),
                artist: "Kaeru".into(),
                artwork: "https://i1.sndcdn.com/a-t500x500.jpg".into(),
                duration_ms: 200_000,
                permalink_url: "https://soundcloud.com/k/night".into(),
            },
            playing,
            position_ms: 10_000,
            queue: Some((2, 12)),
            context: "likes".into(),
            meta: Some(Meta {
                id: 1,
                artist_url: "https://soundcloud.com/k".into(),
                avatar: "https://i1.sndcdn.com/avatars-x-t500x500.jpg".into(),
                plays: 1_234_567,
                likes: 34_000,
            }),
        }
    }

    #[test]
    fn listening_activity() {
        let a = build_activity(Some(&np(true)), true, "ru", 1_000_000).unwrap();
        assert_eq!(a["type"], 2);
        assert_eq!(a["details"], "Night Drive");
        assert_eq!(a["state"], "Kaeru");
        assert_eq!(a["timestamps"]["start"], 990_000);
        assert_eq!(a["timestamps"]["end"], 1_190_000);
        assert_eq!(a["buttons"][0]["label"], "Слушать на SoundCloud");
        assert_eq!(a["buttons"][1]["label"], "Ещё от Kaeru");
        assert_eq!(a["state_url"], "https://soundcloud.com/k");
        assert_eq!(a["party"]["size"], json!([3, 12]));
        // playing: no third line; the numbers live in the avatar badge's tooltip
        assert!(a["assets"].get("large_text").is_none());
        assert_eq!(a["assets"]["small_text"], "Kaeru · ▶ 1.2M · ♥ 34k");
    }

    #[test]
    fn compact_numbers() {
        assert_eq!(compact(999), "999");
        assert_eq!(compact(1000), "1k");
        assert_eq!(compact(34_567), "34.6k");
        assert_eq!(compact(3_400_000), "3.4M");
    }

    #[test]
    fn paused_rules() {
        // Paused: no clock, the pause and the frozen position lead the third line.
        assert!(build_activity(Some(&np(false)), false, "en", 0).is_none());
        let a = build_activity(Some(&np(false)), true, "ru", 5_000_000).unwrap();
        assert!(a.get("timestamps").is_none());
        assert_eq!(a["assets"]["large_text"], "⏸ На паузе");
        assert_eq!(a["assets"]["small_text"], "Kaeru · ▶ 1.2M · ♥ 34k");
        assert_eq!(a["details"], "Night Drive");
    }

    #[test]
    fn diff_ignores_small_drift() {
        let a = build_activity(Some(&np(true)), true, "en", 1_000_000);
        let b = build_activity(Some(&np(true)), true, "en", 1_002_000);
        let c = build_activity(Some(&np(true)), true, "en", 1_010_000);
        assert!(same_activity(&a, &b));
        assert!(!same_activity(&a, &c));
        assert!(same_activity(&None, &None));
    }

    #[test]
    fn short_text_padded() {
        assert_eq!(fit("a").chars().count(), 2);
        assert_eq!(fit(&"x".repeat(300)).chars().count(), 128);
    }
}
