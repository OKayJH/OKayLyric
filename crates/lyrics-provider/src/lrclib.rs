//! LRCLIB 国际歌词源（开源免费免密钥），包含时长校验与多版本中位数共识选优。

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::lrc::{parse_lrc, Lyrics};
use crate::normalize::{
    artists_overlap, clean_title, is_cross_script_artist_pair, normalize_text, title_matches,
    version_compatible,
};
use crate::{LyricsError, LyricsProvider, TrackQuery};

const PROVIDER_ID: &str = "lrclib";

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LrclibRecord {
    pub track_name: String,
    pub artist_name: String,
    pub album_name: Option<String>,
    pub duration: Option<f64>,
    #[serde(default)]
    pub instrumental: bool,
    pub plain_lyrics: Option<String>,
    pub synced_lyrics: Option<String>,
}

pub struct LrclibProvider {
    http: reqwest::Client,
    endpoint: String,
}

impl LrclibProvider {
    pub fn new(endpoint: &str) -> Self {
        let http = reqwest::Client::builder()
            .user_agent("OKayLyric/0.1.0")
            .timeout(Duration::from_secs(6))
            .build()
            .expect("构建 LRCLIB HTTP 客户端");
        Self {
            http,
            endpoint: endpoint.trim_end_matches('/').to_string(),
        }
    }

    async fn query(&self, params: &[(&str, &str)]) -> Result<Vec<LrclibRecord>, LyricsError> {
        let resp = self
            .http
            .get(format!("{}/api/search", self.endpoint))
            .query(params)
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;

        if resp.status().as_u16() == 429 {
            return Err(LyricsError::RateLimited(PROVIDER_ID.into()));
        }
        if !resp.status().is_success() {
            return Err(LyricsError::BadResponse(
                PROVIDER_ID.into(),
                format!("HTTP {}", resp.status()),
            ));
        }

        resp.json::<Vec<LrclibRecord>>()
            .await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))
    }
}

#[async_trait]
impl LyricsProvider for LrclibProvider {
    fn id(&self) -> &'static str {
        PROVIDER_ID
    }

    async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
        let cleaned = clean_title(&query.title);
        let mut records = self.query(&[("track_name", cleaned.as_str())]).await?;
        if select_best_record(query, &records).is_none() {
            let lead_artist = query
                .artist
                .split([',', '&', '/', ';', '、'])
                .next()
                .unwrap_or("")
                .trim();
            let q = format!("{cleaned} {lead_artist}");
            if let Ok(extra) = self.query(&[("q", q.trim())]).await {
                records.extend(extra);
            }
        }

        Ok(select_best_record(query, &records).map(|rec| {
            let compatible = version_compatible(
                &query.title,
                query.duration_secs,
                &rec.track_name,
                rec.duration,
            );
            let synced = if compatible {
                rec.synced_lyrics
                    .as_deref()
                    .map(parse_lrc)
                    .unwrap_or_default()
            } else {
                log::info!(
                    "LRCLIB 候选时长或版本不匹配 ({} vs {:?})，降级为纯文本",
                    rec.track_name,
                    query.duration_secs
                );
                Vec::new()
            };
            let mut lyrics = Lyrics {
                synced,
                plain: rec.plain_lyrics.filter(|p| !p.trim().is_empty()),
                instrumental: rec.instrumental,
                has_word_timing: false,
                has_translation: false,
                duration_secs: rec.duration,
                source: PROVIDER_ID.to_string(),
            };
            lyrics.recompute_flags();
            lyrics
        }))
    }
}

/// 从多份 LRCLIB 上传中选择最可靠的一份：
/// 1. 过滤歌名与歌手一致（或时长误差 ≤ 2s）的候选；
/// 2. 优先保留带时间轴的同步版本；
/// 3. 按已知总时长（或上传中位时长）执行 ≤ 3.0s 时长硬校验；
/// 4. 3 份以上同步上传时按首 8 句时间差中位数共识（medoid）挑出最一致的版本。
pub fn select_best_record(query: &TrackQuery, records: &[LrclibRecord]) -> Option<LrclibRecord> {
    let target_title = normalize_text(&query.title);
    let cands: Vec<&LrclibRecord> = records
        .iter()
        .filter(|r| {
            if !title_matches(&query.title, &r.track_name) {
                return false;
            }
            if !version_compatible(&query.title, query.duration_secs, &r.track_name, r.duration) {
                return false;
            }
            let artist_ok = artists_overlap(&query.artist, &r.artist_name);
            let same_duration = matches!(
                (query.duration_secs, r.duration),
                (Some(a), Some(b)) if (a - b).abs() <= 2.5
            );
            let allow_cross = is_cross_script_artist_pair(&query.artist, &r.artist_name)
                && normalize_text(&r.track_name) == target_title
                && same_duration;
            artist_ok || allow_cross
        })
        .collect();

    if cands.is_empty() {
        return None;
    }

    let synced_cands: Vec<&LrclibRecord> = cands.iter().copied().filter(|r| has_synced(r)).collect();
    let mut pool = if synced_cands.is_empty() {
        cands
    } else {
        synced_cands
    };

    let ref_dur = query
        .duration_secs
        .or_else(|| median(pool.iter().filter_map(|r| r.duration).collect()));

    if let Some(d) = ref_dur {
        let within_3s: Vec<&LrclibRecord> = pool
            .iter()
            .copied()
            .filter(|r| r.duration.is_some_and(|x| (x - d).abs() <= 3.0))
            .collect();
        if !within_3s.is_empty() {
            pool = within_3s;
        }
    }

    let dur_err = |r: &LrclibRecord| match (ref_dur, r.duration) {
        (Some(a), Some(b)) => (a - b).abs(),
        _ => 0.0,
    };
    let album_bonus = |r: &LrclibRecord| match (&query.album, &r.album_name) {
        (Some(a), Some(b)) if normalize_text(a) == normalize_text(b) => 1.0,
        _ => 0.0,
    };

    if pool.len() >= 3 && has_synced(pool[0]) {
        let starts: Vec<Vec<f64>> = pool.iter().map(|r| first_sung_times(r)).collect();
        let score = |i: usize| -> f64 {
            let dist_sum: f64 = (0..pool.len())
                .filter(|&j| j != i)
                .map(|j| timing_distance(&starts[i], &starts[j]))
                .sum();
            dist_sum + dur_err(pool[i]) * 0.1 - album_bonus(pool[i]) * 0.05
        };
        let best_idx = (0..pool.len()).min_by(|&a, &b| score(a).total_cmp(&score(b)))?;
        return Some(pool[best_idx].clone());
    }

    pool.into_iter()
        .min_by(|a, b| (dur_err(a) - album_bonus(a)).total_cmp(&(dur_err(b) - album_bonus(b))))
        .cloned()
}

fn has_synced(r: &LrclibRecord) -> bool {
    r.synced_lyrics
        .as_deref()
        .is_some_and(|s| !s.trim().is_empty())
}

fn first_sung_times(r: &LrclibRecord) -> Vec<f64> {
    r.synced_lyrics
        .as_deref()
        .map(parse_lrc)
        .unwrap_or_default()
        .into_iter()
        .filter(|l| !l.text.trim().is_empty())
        .take(8)
        .map(|l| l.time)
        .collect()
}

fn timing_distance(a: &[f64], b: &[f64]) -> f64 {
    let diffs: Vec<f64> = a.iter().zip(b).map(|(x, y)| (x - y).abs()).collect();
    median(diffs).unwrap_or(10.0)
}

fn median(mut values: Vec<f64>) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    Some(values[values.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_rec(title: &str, artist: &str, dur: f64, first_time: f64) -> LrclibRecord {
        let synced = (0..6)
            .map(|i| format!("[00:{:05.2}]Line {i}", first_time + i as f64 * 4.0))
            .collect::<Vec<_>>()
            .join("\n");
        LrclibRecord {
            track_name: title.into(),
            artist_name: artist.into(),
            album_name: None,
            duration: Some(dur),
            instrumental: false,
            plain_lyrics: Some("Line 0".into()),
            synced_lyrics: Some(synced),
        }
    }

    #[test]
    fn picks_duration_matched_and_timing_consensus_record() {
        let q = TrackQuery {
            title: "Heat Waves (Remastered)".into(),
            artist: "Glass Animals".into(),
            album: None,
            duration_secs: Some(238.0),
        };
        let records = vec![
            mk_rec("Heat Waves", "Glass Animals", 290.0, 10.0),
            mk_rec("Heat Waves", "Glass Animals", 238.5, 16.0),
            mk_rec("Heat Waves", "Glass Animals", 238.2, 17.5),
            mk_rec("Heat Waves", "Glass Animals", 238.1, 17.5),
            mk_rec("Heat Waves", "Glass Animals", 238.4, 17.6),
        ];
        let picked = select_best_record(&q, &records).unwrap();
        assert!((picked.duration.unwrap() - 238.0).abs() <= 3.0);
        assert!(picked.synced_lyrics.unwrap().starts_with("[00:17."));
    }
}
