//! 网易云音乐公开歌词检索源：补充华语曲库、双语翻译 (`tlyric`) 与逐字时间轴 (`yrc`)。

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::lrc::{merge_translation, parse_lrc, parse_yrc, Lyrics};
use crate::normalize::{artists_overlap, clean_title, normalize_text, version_compatible};
use crate::{LyricsError, LyricsProvider, TrackQuery};

const PROVIDER_ID: &str = "netease";

#[derive(Debug, Clone, Deserialize)]
pub struct NeteaseSearchResponse {
    pub result: Option<NeteaseSearchResult>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NeteaseSearchResult {
    #[serde(default)]
    pub songs: Vec<NeteaseSong>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NeteaseSong {
    pub id: u64,
    pub name: String,
    #[serde(default)]
    pub artists: Vec<NeteaseArtist>,
    pub album: Option<NeteaseAlbum>,
    /// 歌曲时长（毫秒）。
    #[serde(default)]
    pub duration: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NeteaseArtist {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NeteaseAlbum {
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
struct NeteaseLyricResponse {
    pub lrc: Option<NeteaseLyricField>,
    pub tlyric: Option<NeteaseLyricField>,
    pub yrc: Option<NeteaseLyricField>,
    #[serde(default)]
    pub nolyric: bool,
}

#[derive(Debug, Clone, Deserialize)]
struct NeteaseLyricField {
    pub lyric: Option<String>,
}

pub struct NeteaseProvider {
    http: reqwest::Client,
}

impl Default for NeteaseProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl NeteaseProvider {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36")
            .timeout(Duration::from_secs(5))
            .build()
            .expect("构建网易云歌词 HTTP 客户端");
        Self { http }
    }

    async fn search_songs(&self, query: &TrackQuery) -> Result<Vec<NeteaseSong>, LyricsError> {
        let cleaned_title = clean_title(&query.title);
        let main_artist = query
            .artist
            .split([',', '&', '/', ';', '、'])
            .next()
            .unwrap_or("")
            .trim();
        let keyword = if main_artist.is_empty() {
            cleaned_title
        } else {
            format!("{cleaned_title} {main_artist}")
        };

        let resp = self
            .http
            .get("https://music.163.com/api/search/get/web")
            .header("Referer", "https://music.163.com/")
            .query(&[
                ("s", keyword.as_str()),
                ("type", "1"),
                ("limit", "10"),
                ("offset", "0"),
            ])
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

        let parsed: NeteaseSearchResponse = resp
            .json()
            .await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        Ok(parsed.result.map(|r| r.songs).unwrap_or_default())
    }

    async fn fetch_lyric_by_id(&self, song_id: u64) -> Result<NeteaseLyricResponse, LyricsError> {
        let id_str = song_id.to_string();
        let resp = self
            .http
            .get("https://music.163.com/api/song/lyric")
            .header("Referer", "https://music.163.com/")
            .query(&[
                ("id", id_str.as_str()),
                ("lv", "1"),
                ("tv", "1"),
                ("yv", "1"),
            ])
            .send()
            .await
            .map_err(|e| LyricsError::Network(e.to_string()))?;

        if !resp.status().is_success() {
            return Err(LyricsError::BadResponse(
                PROVIDER_ID.into(),
                format!("HTTP {}", resp.status()),
            ));
        }

        resp.json::<NeteaseLyricResponse>()
            .await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))
    }
}

/// 根据清洗后的歌名、歌手重叠与时长误差（< 3s 强优先）挑选最佳网易云曲目候选。
pub fn select_best_netease_song<'a>(
    query: &TrackQuery,
    songs: &'a [NeteaseSong],
) -> Option<&'a NeteaseSong> {
    let target_title = normalize_text(&query.title);
    let mut scored: Vec<(&NeteaseSong, f64)> = Vec::new();

    for song in songs {
        let cand_title = normalize_text(&song.name);
        if cand_title.is_empty() || target_title.is_empty() {
            continue;
        }
        let title_exact = cand_title == target_title;
        let title_prefix =
            cand_title.starts_with(&target_title) || target_title.starts_with(&cand_title);
        if !title_exact && !title_prefix {
            continue;
        }

        let cand_artists = song
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let cand_dur = (song.duration > 0).then_some(song.duration as f64 / 1000.0);

        let artist_ok = artists_overlap(&query.artist, &cand_artists);
        let dur_diff = match (query.duration_secs, cand_dur) {
            (Some(a), Some(b)) => Some((a - b).abs()),
            _ => None,
        };
        let dur_exact = dur_diff.is_some_and(|d| d <= 3.0);

        // 歌手不匹配且时长未严格命中时跳过
        if !artist_ok && !dur_exact {
            continue;
        }
        // 若已知目标时长但候选差值超过 8 秒，直接拒绝 Live / 混剪错配
        if dur_diff.is_some_and(|d| d > 8.0) {
            continue;
        }

        let mut score = 0.0f64;
        if title_exact {
            score += 50.0;
        } else {
            score += 25.0;
        }
        if artist_ok {
            score += 35.0;
        }
        if let Some(diff) = dur_diff {
            if diff <= 3.0 {
                score += 40.0 - diff * 5.0;
            } else {
                score -= diff * 6.0;
            }
        }
        if let (Some(qa), Some(ca)) = (&query.album, song.album.as_ref().map(|a| &a.name)) {
            if normalize_text(qa) == normalize_text(ca) {
                score += 10.0;
            }
        }
        if !version_compatible(&query.title, query.duration_secs, &song.name, cand_dur) {
            score -= 30.0;
        }

        scored.push((song, score));
    }

    scored
        .into_iter()
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(song, _)| song)
}

#[async_trait]
impl LyricsProvider for NeteaseProvider {
    fn id(&self) -> &'static str {
        PROVIDER_ID
    }

    async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
        let songs = self.search_songs(query).await?;
        let Some(best) = select_best_netease_song(query, &songs) else {
            return Ok(None);
        };
        let cand_dur = (best.duration > 0).then_some(best.duration as f64 / 1000.0);
        let lyric_resp = self.fetch_lyric_by_id(best.id).await?;

        if lyric_resp.nolyric {
            return Ok(Some(Lyrics {
                synced: Vec::new(),
                plain: None,
                instrumental: true,
                has_word_timing: false,
                has_translation: false,
                duration_secs: cand_dur,
                source: PROVIDER_ID.to_string(),
            }));
        }

        let yrc_text = lyric_resp
            .yrc
            .and_then(|f| f.lyric)
            .filter(|s| !s.trim().is_empty());
        let lrc_text = lyric_resp
            .lrc
            .and_then(|f| f.lyric)
            .filter(|s| !s.trim().is_empty());
        let tlyric_text = lyric_resp
            .tlyric
            .and_then(|f| f.lyric)
            .filter(|s| !s.trim().is_empty());

        let mut lines = if let Some(ref yrc) = yrc_text {
            let parsed = parse_yrc(yrc);
            if !parsed.is_empty() {
                parsed
            } else {
                lrc_text.as_deref().map(parse_lrc).unwrap_or_default()
            }
        } else {
            lrc_text.as_deref().map(parse_lrc).unwrap_or_default()
        };

        if let Some(ref tl) = tlyric_text {
            merge_translation(&mut lines, tl);
        }

        let compatible = version_compatible(&query.title, query.duration_secs, &best.name, cand_dur);
        let mut lyrics = Lyrics {
            synced: if compatible { lines } else { Vec::new() },
            plain: lrc_text.map(|raw| {
                parse_lrc(&raw)
                    .into_iter()
                    .map(|l| l.text)
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
            instrumental: false,
            has_word_timing: false,
            has_translation: false,
            duration_secs: cand_dur,
            source: PROVIDER_ID.to_string(),
        };
        lyrics.recompute_flags();

        if !lyrics.is_synced() && lyrics.plain.as_deref().is_none_or(|p| p.trim().is_empty()) {
            return Ok(None);
        }
        Ok(Some(lyrics))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_studio_version_over_live_by_duration() {
        let q = TrackQuery {
            title: "晴天".into(),
            artist: "周杰伦".into(),
            album: Some("叶惠美".into()),
            duration_secs: Some(269.0),
        };
        let songs = vec![
            NeteaseSong {
                id: 1,
                name: "晴天 (Live)".into(),
                artists: vec![NeteaseArtist { name: "周杰伦".into() }],
                album: Some(NeteaseAlbum { name: "演唱会".into() }),
                duration: 315_000,
            },
            NeteaseSong {
                id: 2,
                name: "晴天".into(),
                artists: vec![NeteaseArtist { name: "周杰伦".into() }],
                album: Some(NeteaseAlbum { name: "叶惠美".into() }),
                duration: 269_800,
            },
        ];
        let best = select_best_netease_song(&q, &songs).unwrap();
        assert_eq!(best.id, 2);
    }
}
