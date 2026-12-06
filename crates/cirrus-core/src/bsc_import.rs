//! One-time import of the SoundCloud login from BetterSoundCloud (Electron/Chromium cookie store).
//!
//! Chromium on Linux: `encrypted_value` = b"v10"|b"v11" + AES-128-CBC(key, iv = 16 × b' ', PKCS#7).
//! key = PBKDF2-HMAC-SHA1(password, b"saltysalt", 1 iteration, 16 bytes);
//! password = "peanuts" for v10, the "<App> Safe Storage" keyring secret for v11.
//! Since cookie DB meta version 24 the plaintext starts with SHA-256(host_key) (32 bytes).

use crate::{Error, Result, secret::Secret};
use aes::cipher::{BlockModeDecrypt, KeyIvInit, block_padding::Pkcs7};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

type Aes128CbcDec = cbc::Decryptor<aes::Aes128>;

pub fn default_cookie_db() -> Option<PathBuf> {
    let p = dirs::config_dir()?.join("BetterSoundCloud/Cookies");
    p.exists().then_some(p)
}

pub struct RawCookie {
    pub host: String,
    pub encrypted: Vec<u8>,
    pub plain: String,
    pub db_version: i64,
}

/// Reads the `oauth_token` cookie row without decrypting it. Opens the DB immutable (no lock, no writes).
pub fn read_oauth_cookie(db: &Path) -> Result<Option<RawCookie>> {
    read_cookie(db, "oauth_token")
}

/// Reads one soundcloud.com cookie row (newest) without decrypting it.
pub fn read_cookie(db: &Path, name: &str) -> Result<Option<RawCookie>> {
    let uri = format!("file:{}?immutable=1", db.display());
    let flags = rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI;
    let conn = rusqlite::Connection::open_with_flags(uri, flags).map_err(|e| Error::Import(e.to_string()))?;
    let db_version: i64 = conn
        .query_row("SELECT value FROM meta WHERE key = 'version'", [], |r| {
            r.get::<_, String>(0)
        })
        .map_err(|e| Error::Import(e.to_string()))?
        .parse()
        .unwrap_or(0);
    let mut st = conn
        .prepare(
            "SELECT host_key, value, encrypted_value FROM cookies \
             WHERE name = ?1 AND host_key LIKE '%soundcloud.com' \
             ORDER BY expires_utc DESC LIMIT 1",
        )
        .map_err(|e| Error::Import(e.to_string()))?;
    let mut rows = st.query([name]).map_err(|e| Error::Import(e.to_string()))?;
    let Some(row) = rows.next().map_err(|e| Error::Import(e.to_string()))? else {
        return Ok(None);
    };
    Ok(Some(RawCookie {
        host: row.get(0).map_err(|e| Error::Import(e.to_string()))?,
        plain: row.get(1).map_err(|e| Error::Import(e.to_string()))?,
        encrypted: row.get(2).map_err(|e| Error::Import(e.to_string()))?,
        db_version,
    }))
}

pub fn derive_key(password: &[u8]) -> [u8; 16] {
    let mut key = [0u8; 16];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(password, b"saltysalt", 1, &mut key);
    key
}

/// Decrypts one Chromium cookie value. `v11_password` is the keyring secret (for v11 values).
pub fn decrypt_value(
    encrypted: &[u8],
    host: &str,
    db_version: i64,
    v11_password: Option<&Secret>,
) -> Result<Secret> {
    let (prefix, body) = encrypted.split_at(3.min(encrypted.len()));
    let password: &[u8] = match prefix {
        b"v10" => b"peanuts",
        b"v11" => v11_password
            .map(|p| p.expose().as_bytes())
            .ok_or_else(|| Error::Import("v11 cookie, but no Safe Storage password in keyring".into()))?,
        _ => return Err(Error::Import("unknown cookie encryption".into())),
    };
    let key = derive_key(password);
    let mut buf = body.to_vec();
    let plain = Aes128CbcDec::new(&key.into(), &[b' '; 16].into())
        .decrypt_padded::<Pkcs7>(&mut buf)
        .map_err(|_| Error::Import("cookie decryption failed (wrong key?)".into()))?;
    let plain = if db_version >= 24 && plain.len() >= 32 && plain[..32] == Sha256::digest(host.as_bytes())[..] {
        &plain[32..]
    } else {
        plain
    };
    let s = std::str::from_utf8(plain).map_err(|_| Error::Import("cookie is not UTF-8".into()))?;
    Ok(Secret::new(s.trim()))
}

/// Full import: read the cookie, get the Safe Storage password from the keyring, decrypt.
pub async fn import_bsc_token(db: &Path) -> Result<Secret> {
    import_bsc_cookie(db, "oauth_token").await
}

/// The login and the refresh token that renews it (absent in old cookie stores).
pub async fn import_bsc_login(db: &Path) -> Result<(Secret, Option<Secret>)> {
    let access = import_bsc_cookie(db, "oauth_token").await?;
    let refresh = import_bsc_cookie(db, "oauth_refresh_token").await.ok();
    Ok((access, refresh))
}

/// Decrypted value of one BetterSoundCloud soundcloud.com cookie.
pub async fn import_bsc_cookie(db: &Path, name: &str) -> Result<Secret> {
    let c = read_cookie(db, name)?.ok_or_else(|| Error::Import(format!("no {name} cookie in BetterSoundCloud")))?;
    if c.encrypted.is_empty() {
        return Ok(Secret::new(c.plain));
    }
    let pw = if c.encrypted.starts_with(b"v11") {
        crate::keystore::chromium_safe_storage("BetterSoundCloud").await?
    } else {
        None
    };
    decrypt_value(&c.encrypted, &c.host, c.db_version, pw.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use aes::cipher::{BlockModeEncrypt, KeyIvInit};

    fn encrypt(prefix: &[u8], password: &[u8], plain: &[u8]) -> Vec<u8> {
        let key = derive_key(password);
        let enc = cbc::Encryptor::<aes::Aes128>::new(&key.into(), &[b' '; 16].into());
        let mut out = prefix.to_vec();
        out.extend(enc.encrypt_padded_vec::<Pkcs7>(plain));
        out
    }

    #[test]
    fn v10_peanuts_roundtrip() {
        let e = encrypt(b"v10", b"peanuts", b"2-000000-1-abcdef");
        let s = decrypt_value(&e, "soundcloud.com", 0, None).unwrap();
        assert_eq!(s.expose(), "2-000000-1-abcdef");
    }

    #[test]
    fn v11_with_host_hash_prefix() {
        let host = ".soundcloud.com";
        let mut plain = Sha256::digest(host.as_bytes()).to_vec();
        plain.extend_from_slice(b"tok-xyz");
        let pw = Secret::new("s3cret");
        let e = encrypt(b"v11", b"s3cret", &plain);
        assert_eq!(decrypt_value(&e, host, 24, Some(&pw)).unwrap().expose(), "tok-xyz");
        assert!(decrypt_value(&e, host, 24, None).is_err());
        assert!(decrypt_value(&e, host, 24, Some(&Secret::new("wrong"))).is_err());
    }
}
