//! Keeping the SoundCloud login alive. The web login is a JWT access token that expires 24 h after
//! it was issued, plus a refresh token (half a year). soundcloud.com trades the refresh token for a
//! new pair at secure.soundcloud.com/oauth/token; we do the same, so the login does not die a day
//! after the import.
//!
//! The pair is shared by the window and the daemon, and SoundCloud rotates the refresh token on
//! every use: renewals are serialized across processes with a lock file, and whoever comes second
//! finds the new pair in the keyring instead of spending the old refresh token again.

use crate::{Error, Result, Secret, bsc_import, keystore};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const TOKEN_URL: &str = "https://secure.soundcloud.com/oauth/token";
/// Renew this long before the access token runs out.
const MARGIN: u64 = 10 * 60;

/// A claim of the token's JWT payload (`exp`, `client_id`...), without verifying the signature
/// (we only need to know when to renew; SoundCloud checks the token).
fn claim(token: &str, name: &str) -> Option<serde_json::Value> {
    let payload = token.split('.').nth(1)?;
    let bytes = base64url(payload)?;
    let v: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
    v.get(name).cloned()
}

/// Decodes base64 / base64url (padding optional).
pub fn base64url(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes().take_while(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'-' | b'+' => 62,
            b'_' | b'/' => 63,
            _ => return None,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Unix time the access token expires, if it says (old-style `2-…` tokens do not).
pub fn expires_at(token: &Secret) -> Option<u64> {
    claim(token.expose(), "exp")?.as_u64()
}

/// The token runs out within the margin (or already has).
pub fn expiring(token: &Secret) -> bool {
    expires_at(token).is_some_and(|exp| exp <= now() + MARGIN)
}

#[derive(serde::Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
}

/// Trades a refresh token for a new pair (what soundcloud.com does when its token runs out).
async fn exchange(http: &reqwest::Client, access: &Secret, refresh: &Secret) -> Result<(Secret, Option<Secret>)> {
    let client_id = claim(access.expose(), "client_id").and_then(|v| v.as_str().map(String::from)).ok_or(Error::TokenRejected)?;
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("client_id", &client_id)
        .append_pair("grant_type", "refresh_token")
        .append_pair("refresh_token", refresh.expose())
        .finish();
    let resp = http
        .post(TOKEN_URL)
        .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded; charset=UTF-8")
        .body(form)
        .timeout(Duration::from_secs(15))
        .send()
        .await?;
    let status = resp.status();
    if !status.is_success() {
        tracing::warn!("login renewal: HTTP {status}");
        return Err(if status.is_client_error() { Error::TokenRejected } else { Error::Http(status.as_u16()) });
    }
    let t: TokenResponse = resp.json().await.map_err(|e| Error::Parse(format!("oauth/token: {e}")))?;
    Ok((Secret::new(t.access_token), t.refresh_token.map(Secret::new)))
}

/// Holds the cross-process lock while alive.
struct Lock(#[allow(dead_code)] std::fs::File);

async fn lock() -> Option<Lock> {
    let p = dirs::cache_dir()?.join("cirrus/auth.lock");
    let _ = std::fs::create_dir_all(p.parent()?);
    let f = std::fs::File::options().create(true).truncate(false).write(true).open(p).ok()?;
    // The other process renews in well under a second; never wait forever.
    for _ in 0..100 {
        match f.try_lock() {
            Ok(()) => return Some(Lock(f)),
            Err(std::fs::TryLockError::WouldBlock) => tokio::time::sleep(Duration::from_millis(100)).await,
            Err(_) => return None,
        }
    }
    None
}

/// A usable access token in place of `stale`: one the other process already renewed (keyring),
/// else a freshly renewed pair (stored in the keyring). Call with the in-process lock held.
pub async fn renew(http: &reqwest::Client, stale: &Secret) -> Result<Secret> {
    let _lock = lock().await;
    if let Ok(Some(t)) = keystore::load_token().await
        && t != *stale
        && !expiring(&t)
    {
        tracing::info!("login: using the token renewed by the other process");
        return Ok(t);
    }
    // The refresh token from the keyring; a login imported before renewal existed has none yet:
    // take BetterSoundCloud's (the pair it was imported with).
    let refresh = match keystore::load(keystore::KIND_REFRESH).await.ok().flatten() {
        Some(r) => r,
        None => {
            let db = bsc_import::default_cookie_db().ok_or(Error::TokenRejected)?;
            bsc_import::import_bsc_cookie(&db, "oauth_refresh_token").await.map_err(|_| Error::TokenRejected)?
        }
    };
    let (access, new_refresh) = exchange(http, stale, &refresh).await?;
    keystore::store_token(&access).await?;
    if let Some(r) = &new_refresh {
        keystore::store_refresh(r).await?;
    }
    tracing::info!("login renewed, valid until {:?}", expires_at(&access).map(|e| e.saturating_sub(now()) / 60).map(|m| format!("+{m} min")));
    Ok(access)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_jwt_claims() {
        // {"exp":1796524375,"client_id":"abc"}
        let t = Secret::new("eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjE3OTY1MjQzNzUsImNsaWVudF9pZCI6ImFiYyJ9.sig");
        assert_eq!(expires_at(&t), Some(1796524375));
        assert_eq!(claim(t.expose(), "client_id").and_then(|v| v.as_str().map(String::from)).as_deref(), Some("abc"));
        assert!(expiring(&Secret::new("eyJhbGciOiJSUzI1NiJ9.eyJleHAiOjEwMH0.sig")));
        assert!(!expiring(&Secret::new("2-123456-789-abcdef")));
    }
}
