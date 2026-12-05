//! ~/.config/cirrus/settings.toml

use cirrus_proto::Settings;
use std::path::PathBuf;

pub fn path() -> Option<PathBuf> {
    Some(dirs::config_dir()?.join("cirrus/settings.toml"))
}

pub fn load() -> Settings {
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .and_then(|s| toml::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save(s: &Settings) -> std::io::Result<()> {
    let p = path().ok_or_else(|| std::io::Error::other("no config dir"))?;
    std::fs::create_dir_all(p.parent().unwrap_or(&p))?;
    let body = toml::to_string_pretty(s).map_err(std::io::Error::other)?;
    let tmp = p.with_extension("tmp");
    std::fs::write(&tmp, body)?;
    std::fs::rename(tmp, p)
}

#[cfg(test)]
mod tests {
    #[test]
    fn partial_file_keeps_defaults() {
        let s: cirrus_proto::Settings = toml::from_str("discord = false").unwrap();
        assert!(!s.discord);
        assert!(s.autoplay);
        assert_eq!(s.cache_limit_mb, 300);
    }
}
