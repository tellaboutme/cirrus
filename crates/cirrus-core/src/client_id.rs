//! The public web `client_id`, scraped from soundcloud.com's JS bundles (as yt-dlp and NewPipe do),
//! cached on disk and refreshed when the API answers 401/403.

use crate::{Error, Result};
use std::path::PathBuf;

/// `<script ... src="https://a-v2.sndcdn.com/assets/....js">` URLs, last first (the id lives in a late bundle).
pub fn script_urls(html: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(i) = rest.find("<script") {
        rest = &rest[i + 7..];
        let end = rest.find('>').unwrap_or(rest.len());
        let tag = &rest[..end];
        if let Some(s) = tag.find("src=\"") {
            let v = &tag[s + 5..];
            if let Some(e) = v.find('"') {
                out.push(v[..e].to_string());
            }
        }
    }
    out.reverse();
    out
}

/// Finds `client_id:"<32 alnum>"` (with optional spaces) in a JS bundle.
pub fn find_client_id(js: &str) -> Option<String> {
    let mut rest = js;
    while let Some(i) = rest.find("client_id") {
        rest = &rest[i + 9..];
        let t = rest.trim_start();
        let Some(t) = t.strip_prefix(':') else { continue };
        let t = t.trim_start();
        let Some(t) = t.strip_prefix('"') else { continue };
        let id: String = t.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        if id.len() == 32 && t[32..].starts_with('"') {
            return Some(id);
        }
    }
    None
}

pub fn cache_path() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("cirrus/client_id"))
}

pub fn load_cached() -> Option<String> {
    let s = std::fs::read_to_string(cache_path()?).ok()?;
    let s = s.trim();
    (s.len() == 32 && s.chars().all(|c| c.is_ascii_alphanumeric())).then(|| s.to_string())
}

pub fn store_cached(id: &str) {
    if let Some(p) = cache_path() {
        let _ = std::fs::create_dir_all(p.parent().unwrap_or(&p));
        let _ = std::fs::write(p, id);
    }
}

pub async fn scrape(http: &reqwest::Client) -> Result<String> {
    let html = http.get("https://soundcloud.com/").send().await?.error_for_status()?.text().await?;
    for src in script_urls(&html).into_iter().filter(|s| s.starts_with("https://")) {
        let Ok(resp) = http.get(&src).send().await else { continue };
        let Ok(js) = resp.text().await else { continue };
        if let Some(id) = find_client_id(&js) {
            store_cached(&id);
            return Ok(id);
        }
    }
    Err(Error::ClientId)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_id_in_bundle() {
        let js = r#"x={a:1},client_id:"short",y={client_id: "AbCdEfGhIjKlMnOpQrStUvWxYz012345",env:"production"}"#;
        assert_eq!(find_client_id(js).as_deref(), Some("AbCdEfGhIjKlMnOpQrStUvWxYz012345"));
        assert_eq!(find_client_id("client_id:\"AbCdEfGhIjKlMnOpQrStUvWxYz0123456\""), None);
    }

    #[test]
    fn scripts_last_first() {
        let html = r#"<script crossorigin src="https://a/1.js"></script><script>inline</script><script src="https://a/2.js">"#;
        assert_eq!(script_urls(html), vec!["https://a/2.js", "https://a/1.js"]);
    }
}
