//! Writes (likes, reposts, follows, playlist edits) through SoundCloud's official public API.
//!
//! The web API (api-v2) sits behind an anti-bot layer that answers non-browser writes with a
//! captcha. The public API (api.soundcloud.com) is meant for third-party apps: the user registers
//! their own app at soundcloud.com/you/apps and signs in once in the browser (OAuth 2.1 + PKCE).
//! App credentials and tokens live only in the keyring.

use crate::{Error, Result, keystore, secret::Secret};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

const API: &str = "https://api.soundcloud.com";
const AUTHORIZE: &str = "https://secure.soundcloud.com/authorize";
const TOKEN: &str = "https://secure.soundcloud.com/oauth/token";
/// Must be entered exactly like this as the app's "Redirect URI".
pub const REDIRECT: &str = "http://127.0.0.1:17361/callback";
const KIND_APP: &str = "soundcloud-app";
const KIND_TOKEN: &str = "soundcloud-official";

#[derive(Serialize, Deserialize, Clone)]
struct Stored {
    client_id: String,
    client_secret: String,
}

#[derive(Serialize, Deserialize, Clone)]
struct Tokens {
    access: String,
    refresh: String,
    /// Unix seconds.
    expires_at: u64,
}

#[derive(Deserialize)]
struct TokenResp {
    access_token: String,
    #[serde(default)]
    refresh_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

pub struct Official {
    http: reqwest::Client,
    app: Stored,
    tokens: Mutex<Tokens>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn b64url(bytes: &[u8]) -> String {
    const A: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = String::new();
    for c in bytes.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        for i in 0..=c.len() {
            out.push(A[(n >> (18 - 6 * i) & 63) as usize] as char);
        }
    }
    out
}

fn random(n: usize) -> Vec<u8> {
    let mut v = vec![0u8; n];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut v);
    }
    v
}

fn http() -> reqwest::Client {
    reqwest::Client::builder().timeout(Duration::from_secs(20)).build().expect("http client")
}

fn enc(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}

async fn token_request(http: &reqwest::Client, form: &[(&str, &str)]) -> Result<Tokens> {
    let r = http.post(TOKEN).header("accept", "application/json; charset=utf-8").header("content-type", "application/x-www-form-urlencoded").body(url::form_urlencoded::Serializer::new(String::new()).extend_pairs(form).finish()).send().await?;
    let status = r.status();
    if !status.is_success() {
        let body = r.text().await.unwrap_or_default();
        tracing::warn!("official token: HTTP {status}: {}", body.chars().take(200).collect::<String>());
        return Err(if status.as_u16() == 401 || status.as_u16() == 400 { Error::TokenRejected } else { Error::Http(status.as_u16()) });
    }
    let t: TokenResp = r.json().await.map_err(|e| Error::Parse(e.to_string()))?;
    Ok(Tokens {
        access: t.access_token,
        refresh: t.refresh_token.unwrap_or_default(),
        expires_at: now() + t.expires_in.unwrap_or(3600).saturating_sub(60),
    })
}

/// One-time sign-in: opens the browser, waits for SoundCloud to redirect back, stores everything.
pub async fn login(client_id: &str, client_secret: &str) -> Result<()> {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:17361").await.map_err(|e| Error::Import(e.to_string()))?;
    let verifier = b64url(&random(48));
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    let state = b64url(&random(16));
    let url = format!(
        "{AUTHORIZE}?client_id={}&redirect_uri={}&response_type=code&code_challenge={challenge}&code_challenge_method=S256&state={state}",
        enc(client_id),
        enc(REDIRECT)
    );
    println!("Opening the browser to sign in to SoundCloud. If it does not open, visit:\n{url}");
    let _ = std::process::Command::new("xdg-open").arg(&url).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn();

    let code = loop {
        let (mut sock, _) = listener.accept().await.map_err(|e| Error::Import(e.to_string()))?;
        let mut buf = vec![0u8; 8192];
        let n = sock.read(&mut buf).await.unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        let path = req.split_whitespace().nth(1).unwrap_or("");
        let Ok(u) = url::Url::parse(&format!("http://127.0.0.1{path}")) else { continue };
        if u.path() != "/callback" {
            continue;
        }
        let q: std::collections::HashMap<_, _> = u.query_pairs().into_owned().collect();
        let ok = q.get("state").map(String::as_str) == Some(state.as_str()) && q.contains_key("code");
        let page = if ok { "cirrus is connected. You can close this tab." } else { "cirrus: sign-in failed. Try again." };
        let _ = sock
            .write_all(format!("HTTP/1.1 200 OK\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{page}", page.len()).as_bytes())
            .await;
        if ok {
            break q["code"].clone();
        }
        return Err(Error::Import(q.get("error_description").or(q.get("error")).cloned().unwrap_or_else(|| "sign-in failed".into())));
    };

    let http = http();
    let t = token_request(
        &http,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("redirect_uri", REDIRECT),
            ("code_verifier", &verifier),
            ("code", &code),
        ],
    )
    .await?;
    let app = Stored { client_id: client_id.into(), client_secret: client_secret.into() };
    keystore::store(KIND_APP, "cirrus: SoundCloud app", &Secret::new(serde_json::to_string(&app).unwrap_or_default())).await?;
    keystore::store(KIND_TOKEN, "cirrus: SoundCloud app token", &Secret::new(serde_json::to_string(&t).unwrap_or_default())).await?;
    Ok(())
}

pub async fn logout() -> Result<()> {
    keystore::delete(KIND_TOKEN).await?;
    keystore::delete(KIND_APP).await
}

impl Official {
    /// The stored connection, if the user has set one up.
    pub async fn load() -> Option<Official> {
        let app: Stored = serde_json::from_str(keystore::load(KIND_APP).await.ok()??.expose()).ok()?;
        let tokens: Tokens = serde_json::from_str(keystore::load(KIND_TOKEN).await.ok()??.expose()).ok()?;
        Some(Official { http: http(), app, tokens: Mutex::new(tokens) })
    }

    async fn access(&self) -> Result<String> {
        let mut t = self.tokens.lock().await;
        if now() >= t.expires_at && !t.refresh.is_empty() {
            let refresh = t.refresh.clone();
            let n = token_request(
                &self.http,
                &[
                    ("grant_type", "refresh_token"),
                    ("client_id", &self.app.client_id),
                    ("client_secret", &self.app.client_secret),
                    ("refresh_token", &refresh),
                ],
            )
            .await?;
            *t = Tokens { refresh: if n.refresh.is_empty() { refresh } else { n.refresh.clone() }, ..n };
            let _ = keystore::store(KIND_TOKEN, "cirrus: SoundCloud app token", &Secret::new(serde_json::to_string(&*t).unwrap_or_default())).await;
        }
        Ok(t.access.clone())
    }

    async fn send(&self, method: reqwest::Method, path: &str, body: Option<serde_json::Value>) -> Result<serde_json::Value> {
        for attempt in 0..2 {
            let token = self.access().await?;
            let mut rq = self.http.request(method.clone(), format!("{API}{path}")).header("authorization", format!("OAuth {token}")).header("accept", "application/json; charset=utf-8");
            rq = match &body {
                Some(b) => rq.json(b),
                None => rq.header("content-length", "0"),
            };
            let r = rq.send().await?;
            let status = r.status();
            if status.is_success() {
                let bytes = r.bytes().await?;
                return Ok(serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null));
            }
            let text = r.text().await.unwrap_or_default();
            tracing::warn!("official {method} {path}: HTTP {status}: {}", text.chars().take(200).collect::<String>());
            if status.as_u16() == 401 && attempt == 0 {
                // Expired early: force a refresh once.
                self.tokens.lock().await.expires_at = 0;
                continue;
            }
            return Err(match status.as_u16() {
                401 => Error::TokenRejected,
                404 => Error::NotFound,
                s => Error::Http(s),
            });
        }
        Err(Error::TokenRejected)
    }

    fn verb(on: bool, add: reqwest::Method) -> reqwest::Method {
        if on { add } else { reqwest::Method::DELETE }
    }

    pub async fn like_track(&self, id: u64, on: bool) -> Result<()> {
        self.send(Self::verb(on, reqwest::Method::POST), &format!("/likes/tracks/soundcloud:tracks:{id}"), None).await.map(|_| ())
    }

    pub async fn like_playlist(&self, id: u64, on: bool) -> Result<()> {
        self.send(Self::verb(on, reqwest::Method::POST), &format!("/likes/playlists/soundcloud:playlists:{id}"), None).await.map(|_| ())
    }

    pub async fn repost_track(&self, id: u64, on: bool) -> Result<()> {
        self.send(Self::verb(on, reqwest::Method::POST), &format!("/reposts/tracks/soundcloud:tracks:{id}"), None).await.map(|_| ())
    }

    pub async fn follow(&self, user: u64, on: bool) -> Result<()> {
        self.send(Self::verb(on, reqwest::Method::PUT), &format!("/me/followings/soundcloud:users:{user}"), None).await.map(|_| ())
    }

    pub async fn set_playlist_tracks(&self, playlist: u64, tracks: &[u64]) -> Result<()> {
        let t: Vec<_> = tracks.iter().map(|id| serde_json::json!({ "urn": format!("soundcloud:tracks:{id}") })).collect();
        let body = serde_json::json!({ "playlist": { "tracks": t } });
        self.send(reqwest::Method::PUT, &format!("/playlists/soundcloud:playlists:{playlist}"), Some(body)).await.map(|_| ())
    }

    /// Creates a private playlist; returns its numeric id.
    pub async fn create_playlist(&self, title: &str, tracks: &[u64]) -> Result<u64> {
        let t: Vec<_> = tracks.iter().map(|id| serde_json::json!({ "urn": format!("soundcloud:tracks:{id}") })).collect();
        let body = serde_json::json!({ "playlist": { "title": title, "sharing": "private", "tracks": t } });
        let v = self.send(reqwest::Method::POST, "/playlists", Some(body)).await?;
        v.get("id")
            .and_then(serde_json::Value::as_u64)
            .or_else(|| v.get("urn").and_then(|u| u.as_str()).and_then(|u| u.rsplit(':').next()).and_then(|n| n.parse().ok()))
            .ok_or_else(|| Error::Parse("no playlist id".into()))
    }

    /// A harmless read to check the connection works.
    pub async fn whoami(&self) -> Result<String> {
        let v = self.send(reqwest::Method::GET, "/me", None).await?;
        Ok(v.get("username").and_then(|u| u.as_str()).unwrap_or("?").to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64url_no_padding() {
        assert_eq!(b64url(b"f"), "Zg");
        assert_eq!(b64url(b"fo"), "Zm8");
        assert_eq!(b64url(b"foo"), "Zm9v");
        assert_eq!(b64url(&[0xfb, 0xff]), "-_8");
        // RFC 7636 appendix B
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(b64url(&Sha256::digest(v.as_bytes())), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
    }
}
