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

/// Fine bars kept per track; the picture is drawn from them at the exact on-screen width.
pub const FINE: usize = 256;

/// SoundCloud waveform samples → `FINE` levels in 0..=1, stretched to the track's own dynamic
/// range (raw samples sit near the top for most tracks, which reads as a flat wall).
pub fn bars(samples: &[f32]) -> Vec<f32> {
    if samples.is_empty() {
        return vec![0.3; FINE];
    }
    let peaks: Vec<f32> = (0..FINE)
        .map(|i| {
            let a = i * samples.len() / FINE;
            let b = ((i + 1) * samples.len() / FINE).max(a + 1).min(samples.len());
            samples[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect();
    let mut sorted = peaks.clone();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let lo = sorted[FINE / 10];
    let hi = sorted[FINE - 1].max(lo + 1.0);
    peaks.iter().map(|p| ((p - lo) / (hi - lo)).clamp(0.0, 1.0)).collect()
}

/// Bars white-on-transparent at exactly `w`×`h` physical pixels (the UI shows the image 1:1 and
/// colorizes it): whole-pixel bars and gaps, soft anti-aliased ends, centred on the row.
pub fn render_wave(fine: &[f32], w: u32, h: u32, scale: f32) -> Pixels {
    let w = w.max(8);
    let h = h.max(4);
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    let bar = ((2.0 * scale).round() as u32).max(1);
    let gap = ((2.0 * scale).round() as u32).max(1);
    let pitch = bar + gap;
    let n = ((w + gap) / pitch).max(1) as usize;
    let x_off = (w - (n as u32 * pitch - gap).min(w)) / 2;
    let fh = h as f32;
    for k in 0..n {
        let a = k * fine.len() / n;
        let b = ((k + 1) * fine.len() / n).max(a + 1).min(fine.len());
        let part = &fine[a..b];
        let mean = part.iter().sum::<f32>() / part.len() as f32;
        let max = part.iter().copied().fold(0.0, f32::max);
        // a little of the peak keeps transients visible; the power curve gives quiet parts room
        let v = (0.55 * max + 0.45 * mean).clamp(0.0, 1.0).powf(1.7);
        let bh = (fh * (0.12 + 0.88 * v)).max(2.0 * scale);
        let top = (fh - bh) / 2.0;
        let bot = top + bh;
        let x0 = x_off + k as u32 * pitch;
        for y in 0..h {
            let (y0, y1) = (y as f32, y as f32 + 1.0);
            let cover = (y1.min(bot) - y0.max(top)).clamp(0.0, 1.0);
            if cover <= 0.0 {
                continue;
            }
            let alpha = (cover * 255.0).round() as u8;
            for x in x0..(x0 + bar).min(w) {
                let o = ((y * w + x) * 4) as usize;
                rgba[o..o + 4].copy_from_slice(&[255, 255, 255, alpha]);
            }
        }
    }
    Pixels { rgba, w, h }
}

pub async fn wave(http: &reqwest_like::Client, url: &str) -> Option<Vec<f32>> {
    // SoundCloud gives …_m.png; the same path with .json has the samples.
    let json_url = if let Some(stem) = url.strip_suffix(".png") { format!("{stem}.json") } else { url.to_string() };
    let bytes = cached_bytes(http, "wave", &json_url).await?;
    #[derive(serde::Deserialize)]
    struct W {
        samples: Vec<f32>,
    }
    let w: W = serde_json::from_slice(&bytes).ok()?;
    Some(bars(&w.samples))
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
        let b = bars(&s);
        assert_eq!(b.len(), FINE);
        assert!(b.iter().all(|v| (0.0..=1.0).contains(v)));
        assert_eq!(bars(&[]).len(), FINE);
        for (w, scale) in [(301, 1.0), (560, 1.0), (450, 1.5)] {
            let p = render_wave(&b, w, 28, scale);
            assert_eq!(p.rgba.len(), (w * 28 * 4) as usize);
        }
    }
}
