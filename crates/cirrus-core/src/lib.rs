//! cirrus-core: SoundCloud api-v2 client, models, login (keyring, BetterSoundCloud import).

pub mod api;
pub mod bsc_import;
pub mod client_id;
pub mod keystore;
pub mod models;
pub mod secret;

pub use api::Api;
pub use secret::Secret;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("network: {0}")]
    Net(String),
    #[error("HTTP {0}")]
    Http(u16),
    #[error("not found")]
    NotFound,
    #[error("SoundCloud rejected the login token: sign in again")]
    TokenRejected,
    #[error("could not find SoundCloud's client_id")]
    ClientId,
    #[error("unexpected API response: {0}")]
    Parse(String),
    #[error("keyring: {0}")]
    Keyring(String),
    #[error("import: {0}")]
    Import(String),
    #[error("shutting down")]
    Closed,
}

impl From<reqwest::Error> for Error {
    fn from(e: reqwest::Error) -> Self {
        // reqwest errors carry the URL, which carries client_id but never the token (that is a header).
        Error::Net(e.without_url().to_string())
    }
}

pub type Result<T> = std::result::Result<T, Error>;
