//! 从专辑封面提取 3 个主色用于 Cadence 风格流光背景。

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoverPalette {
    pub colors: Vec<String>,
    pub light: bool,
}

pub async fn extract_from_url(http: &reqwest::Client, url: &str) -> Option<CoverPalette> {
    let bytes = http.get(url).send().await.ok()?.bytes().await.ok()?;
    tokio::task::spawn_blocking(move || extract_from_bytes(&bytes))
        .await
        .ok()?
}

pub fn extract_from_bytes(bytes: &[u8]) -> Option<CoverPalette> {
    let img = image::load_from_memory(bytes)
        .ok()?
        .thumbnail(32, 32)
        .to_rgb8();
    let pixels: Vec<[f32; 3]> = img
        .pixels()
        .map(|p| [p[0] as f32, p[1] as f32, p[2] as f32])
        .collect();
    if pixels.is_empty() {
        return None;
    }

    let mut centers: Vec<[f32; 3]> = (0..3)
        .map(|i| pixels[i * pixels.len() / 3])
        .collect();
    let mut assign = vec![0usize; pixels.len()];

    for _ in 0..10 {
        for (idx, px) in pixels.iter().enumerate() {
            assign[idx] = (0..3)
                .min_by(|&a, &b| sq_dist(px, &centers[a]).total_cmp(&sq_dist(px, &centers[b])))
                .unwrap_or(0);
        }
        for (k, center) in centers.iter_mut().enumerate() {
            let mut sum = [0.0f32; 3];
            let mut count = 0usize;
            for (px, &grp) in pixels.iter().zip(&assign) {
                if grp == k {
                    sum[0] += px[0];
                    sum[1] += px[1];
                    sum[2] += px[2];
                    count += 1;
                }
            }
            if count > 0 {
                let f = count as f32;
                *center = [sum[0] / f, sum[1] / f, sum[2] / f];
            }
        }
    }

    centers.sort_by(|a, b| chroma(b).total_cmp(&chroma(a)));
    let mean_lum = pixels
        .iter()
        .map(|p| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2])
        .sum::<f32>()
        / pixels.len() as f32;

    Some(CoverPalette {
        colors: centers
            .iter()
            .map(|c| format!("#{:02x}{:02x}{:02x}", c[0] as u8, c[1] as u8, c[2] as u8))
            .collect(),
        light: mean_lum > 170.0,
    })
}

fn sq_dist(a: &[f32; 3], b: &[f32; 3]) -> f32 {
    (a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)
}

fn chroma(c: &[f32; 3]) -> f32 {
    c[0].max(c[1]).max(c[2]) - c[0].min(c[1]).min(c[2])
}
