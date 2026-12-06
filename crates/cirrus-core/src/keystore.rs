//! OAuth token in the Secret Service (gnome-keyring). Nothing is ever written to disk in clear.

use crate::{Error, Result, secret::Secret};
use secret_service::{EncryptionType, SecretService};
use std::collections::HashMap;

const ATTR_APP: &str = "application";
const APP: &str = "cirrus";
const ATTR_KIND: &str = "kind";
const KIND_TOKEN: &str = "soundcloud-oauth";
/// The refresh token that renews the login (see `auth`).
pub const KIND_REFRESH: &str = "soundcloud-refresh";

async fn service() -> Result<SecretService<'static>> {
    SecretService::connect(EncryptionType::Dh)
        .await
        .map_err(kr)
}

fn attrs(kind: &str) -> HashMap<&str, &str> {
    HashMap::from([(ATTR_APP, APP), (ATTR_KIND, kind)])
}

pub async fn load_token() -> Result<Option<Secret>> {
    load(KIND_TOKEN).await
}

/// One cirrus secret by kind (e.g. "soundcloud-oauth", "soundcloud-app").
pub async fn load(kind: &str) -> Result<Option<Secret>> {
    let ss = service().await?;
    let found = ss.search_items(attrs(kind)).await.map_err(kr)?;
    let Some(item) = found.unlocked.first().or(found.locked.first()) else {
        return Ok(None);
    };
    if item.is_locked().await.unwrap_or(false) {
        item.unlock().await.map_err(kr)?;
    }
    let s = item.get_secret().await.map_err(kr)?;
    Ok(Some(Secret::new(String::from_utf8_lossy(&s).into_owned())))
}

fn kr(e: secret_service::Error) -> Error {
    Error::Keyring(e.to_string())
}

pub async fn store_token(token: &Secret) -> Result<()> {
    store(KIND_TOKEN, "cirrus: SoundCloud token", token).await
}

/// Stores (replaces) one cirrus secret.
pub async fn store(kind: &str, label: &str, secret: &Secret) -> Result<()> {
    let ss = service().await?;
    let col = ss.get_default_collection().await.map_err(kr)?;
    if col.is_locked().await.unwrap_or(false) {
        col.unlock().await.map_err(kr)?;
    }
    col.create_item(
        label,
        attrs(kind),
        secret.expose().as_bytes(),
        true,
        "text/plain",
    )
    .await
    .map_err(kr)?;
    Ok(())
}

pub async fn store_refresh(token: &Secret) -> Result<()> {
    store(KIND_REFRESH, "cirrus: SoundCloud refresh token", token).await
}

/// Signs out: the access token and the refresh token that would renew it.
pub async fn delete_token() -> Result<()> {
    delete(KIND_REFRESH).await?;
    delete(KIND_TOKEN).await
}

pub async fn delete(kind: &str) -> Result<()> {
    let ss = service().await?;
    let found = ss.search_items(attrs(kind)).await.map_err(kr)?;
    for item in found.unlocked.iter().chain(found.locked.iter()) {
        item.delete().await.map_err(kr)?;
    }
    Ok(())
}

/// The "<App> Safe Storage" password Chromium/Electron keeps in the keyring (for cookie v11).
pub async fn chromium_safe_storage(application: &str) -> Result<Option<Secret>> {
    let ss = service().await?;
    let found = ss
        .search_items(HashMap::from([("application", application)]))
        .await
        .map_err(kr)?;
    let Some(item) = found.unlocked.first().or(found.locked.first()) else {
        return Ok(None);
    };
    if item.is_locked().await.unwrap_or(false) {
        item.unlock().await.map_err(kr)?;
    }
    let s = item.get_secret().await.map_err(kr)?;
    Ok(Some(Secret::new(String::from_utf8_lossy(&s).into_owned())))
}
