//! Cover art and waveforms: disk cache (bounded) + decode/resize off the UI thread.

use std::hash::{Hash, Hasher};
use std::path::PathBuf;

fn cache_dir(kind: &str) -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("cirrus").join(kind))
}

fn key(url: &str) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    url.hash(&mut h);
    format!("{:016x}", h.finish())
}

async fn cached_bytes(http: &reqwest_like::Client, kind: &str, url: &str) -> Option<Vec<u8>> {
    let path = cache_dir(kind).map(|d| d.join(key(url)));
    if let Some(p) = &path
        && let Ok(b) = tokio::fs::read(p).await
    {
        return Some(b);
    }
    let b = http.get_bytes(url).await?;
    if let Some(p) = &path {
        let _ = tokio::fs::create_dir_all(p.parent()?).await;
        let _ = tokio::fs::write(p, &b).await;
    }
    Some(b)
}

/// RGBA pixels of a square cover, `size`×`size`.
pub struct Pixels {
    pub rgba: Vec<u8>,
    pub w: u32,
    pub h: u32,
}

/// `size` 0 = a profile banner: 1800 px wide, aspect kept.
pub async fn cover(http: &reqwest_like::Client, url: &str, size: u32) -> Option<Pixels> {
    let bytes = cached_bytes(http, "art", url).await?;
    tokio::task::spawn_blocking(move || {
        let img = image::load_from_memory(&bytes).ok()?;
        let img = if size == 0 {
            let w = img.width().min(1800);
            img.resize(w, w * img.height() / img.width().max(1), image::imageops::FilterType::Triangle).to_rgba8()
        } else {
            img.resize_to_fill(size, size, image::imageops::FilterType::Triangle).to_rgba8()
        };
        Some(Pixels { w: img.width(), h: img.height(), rgba: img.into_raw() })
    })
    .await
    .ok()?
}

pub const WAVE_W: u32 = 220;
pub const WAVE_H: u32 = 28;
pub const BARS: usize = 48;

/// Downsamples SoundCloud waveform samples to `BARS` bars (0..=1), stretched to the track's own
/// dynamic range so quiet and loud parts are visible (raw samples sit near the top for most tracks).
pub fn bars(samples: &[f32], _max: f32) -> Vec<f32> {
    if samples.is_empty() {
        return vec![0.2; BARS];
    }
    let peaks: Vec<f32> = (0..BARS)
        .map(|i| {
            let a = i * samples.len() / BARS;
            let b = ((i + 1) * samples.len() / BARS).max(a + 1).min(samples.len());
            samples[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect();
    let mut sorted = peaks.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let lo = sorted[BARS / 20];
    let hi = sorted[BARS - 1].max(lo + 1.0);
    peaks.iter().map(|p| (0.15 + 0.85 * ((p - lo) / (hi - lo)).clamp(0.0, 1.0)).clamp(0.08, 1.0)).collect()
}

/// Bars rendered white-on-transparent (the UI colorizes them).
pub fn render_wave(bars: &[f32]) -> Pixels {
    let (w, h) = (WAVE_W, WAVE_H);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let step = w as f32 / bars.len() as f32;
    let bar_w = 3u32;
    for (i, v) in bars.iter().enumerate() {
        let bh = ((v * h as f32).round() as u32).clamp(2, h);
        let x0 = (i as f32 * step) as u32;
        let y0 = (h - bh) / 2;
        for x in x0..(x0 + bar_w).min(w) {
            for y in y0..y0 + bh {
                let o = ((y * w + x) * 4) as usize;
                rgba[o..o + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
    }
    Pixels { rgba, w, h }
}

pub async fn wave(http: &reqwest_like::Client, url: &str) -> Option<Pixels> {
    // SoundCloud gives …_m.png; the same path with .json has the samples.
    let json_url = if let Some(stem) = url.strip_suffix(".png") { format!("{stem}.json") } else { url.to_string() };
    let bytes = cached_bytes(http, "wave", &json_url).await?;
    #[derive(serde::Deserialize)]
    struct W {
        samples: Vec<f32>,
        height: Option<f32>,
    }
    let w: W = serde_json::from_slice(&bytes).ok()?;
    let max = w.height.unwrap_or_else(|| w.samples.iter().copied().fold(1.0, f32::max));
    Some(render_wave(&bars(&w.samples, max)))
}

/// Keeps the on-disk cache under `limit_mb` (oldest files first). Run once at startup.
pub fn prune(limit_mb: u64) {
    let Some(root) = dirs::cache_dir().map(|d| d.join("cirrus")) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    for kind in ["art", "wave"] {
        let Ok(rd) = std::fs::read_dir(root.join(kind)) else { continue };
        for e in rd.flatten() {
            if let Ok(m) = e.metadata() {
                files.push((m.modified().unwrap_or(std::time::UNIX_EPOCH), m.len(), e.path()));
            }
        }
    }
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    let limit = limit_mb * 1024 * 1024;
    if total <= limit {
        return;
    }
    files.sort_by_key(|f| f.0);
    for (_, len, p) in files {
        if total <= limit * 9 / 10 {
            break;
        }
        if std::fs::remove_file(p).is_ok() {
            total -= len;
        }
    }
}

/// Minimal HTTP for CDN files, reusing cirrus-core's client.
pub mod reqwest_like {
    #[derive(Clone)]
    pub struct Client(pub cirrus_core::Api);
    impl Client {
        pub async fn get_bytes(&self, url: &str) -> Option<Vec<u8>> {
            let r = self.0.http().get(url).send().await.ok()?.error_for_status().ok()?;
            Some(r.bytes().await.ok()?.to_vec())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bars_shape() {
        let s: Vec<f32> = (0..1800).map(|i| (i % 140) as f32).collect();
        let b = bars(&s, 140.0);
        assert_eq!(b.len(), BARS);
        assert!(b.iter().all(|v| (0.08..=1.0).contains(v)));
        assert_eq!(bars(&[], 1.0).len(), BARS);
        let p = render_wave(&b);
        assert_eq!(p.rgba.len(), (WAVE_W * WAVE_H * 4) as usize);
    }
}
