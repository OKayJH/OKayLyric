//! 网易云音乐公开歌词检索源：补充华语曲库、双语翻译 (`tlyric`) 与逐字时间轴 (`yrc`)。

use std::time::Duration;

use async_trait::async_trait;
use serde::Deserialize;

use crate::lrc::{merge_translation, parse_lrc, parse_yrc, Lyrics};
use crate::normalize::{
    artists_overlap, clean_title, is_cross_script_artist_pair, normalize_text, title_matches,
    recording_compatible,
};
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

        let body: serde_json::Value = resp.json().await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        if matches!(body.get("code").and_then(|n| n.as_u64()), Some(405 | 429)) {
            return Err(LyricsError::RateLimited(PROVIDER_ID.into()));
        }
        let parsed: NeteaseSearchResponse = serde_json::from_value(body)
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        Ok(parsed.result.map(|r| r.songs).unwrap_or_default())
    }

    async fn lookup_artist(&self, name: &str) -> Result<Option<String>, LyricsError> {
        let response = self.http.get("https://music.163.com/api/search/get/web")
            .header("Referer", "https://music.163.com/")
            .query(&[("s", name), ("type", "100"), ("limit", "10"), ("offset", "0")])
            .send().await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|e| LyricsError::Network(e.without_url().to_string()))?
            .json::<serde_json::Value>().await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        Ok(verified_artist(name, &response))
    }

    async fn fetch_lyric_by_id(&self, song_id: u64) -> Result<NeteaseLyricResponse, LyricsError> {
        let id_str = song_id.to_string();
        let resp = self
            .http
            .get("https://music.163.com/api/song/lyric")
            .header("Referer", "https://music.163.com/")
            .query(&[
                ("id", id_str.as_str()),
                ("lv", "-1"),
                ("tv", "-1"),
                ("yv", "-1"),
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

// 跨语言艺名需由歌手目录中的完整别名证实，不采用同名搜索排名。
fn verified_artist(name: &str, response: &serde_json::Value) -> Option<String> {
    let target = normalize_text(name);
    let mut matches = response.get("result")?.get("artists")?.as_array()?.iter()
        .filter_map(|artist| {
            let canonical = artist.get("name")?.as_str()?;
            let aliases = artist.get("alias")?.as_array()?;
            (is_cross_script_artist_pair(name, canonical)
                && aliases.iter().filter_map(|v| v.as_str()).any(|v| normalize_text(v) == target))
                .then_some(canonical)
        });
    let first = matches.next()?;
    matches.all(|other| other == first).then(|| first.to_string())
}

/// 根据清洗后的歌名、歌手一致性、版本标签与时长误差对网易云候选曲目严格排序。
pub fn rank_netease_songs<'a>(
    query: &TrackQuery,
    songs: &'a [NeteaseSong],
) -> Vec<&'a NeteaseSong> {
    let language = crate::normalize::language(&query.title, query.album.as_deref());
    let target_title = normalize_text(&query.title);
    let mut scored: Vec<(&NeteaseSong, f64)> = Vec::new();

    for song in songs {
        if !title_matches(&query.title, &song.name) {
            continue;
        }
        let cand_title = normalize_text(&song.name);
        let title_exact = cand_title == target_title;

        let cand_artists = song
            .artists
            .iter()
            .map(|a| a.name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let cand_dur = (song.duration > 0).then_some(song.duration as f64 / 1000.0);

        if !recording_compatible(query, &song.name, song.album.as_ref().map(|a| a.name.as_str()), cand_dur) {
            continue;
        }

        let candidate_language = crate::normalize::language(&song.name, song.album.as_ref().map(|a| a.name.as_str()));
        let artist_ok = artists_overlap(&query.artist, &cand_artists);
        let cross_script = is_cross_script_artist_pair(&query.artist, &cand_artists);
        let dur_diff = match (query.duration_secs, cand_dur) {
            (Some(a), Some(b)) => Some((a - b).abs()),
            _ => None,
        };

        // 同语种必须歌手一致，防止命中不同歌手的同名/翻唱曲目；
        // 仅在跨语种（如英文艺名对中文名）且歌名精确匹配 + 时长误差 ≤ 2.5s 时放行。
        if !artist_ok {
            let allow_cross = cross_script && title_exact && dur_diff.is_some_and(|d| d <= 2.5);
            if !allow_cross {
                continue;
            }
        }
        if dur_diff.is_some_and(|d| d > 4.0) {
            continue;
        }

        let mut score = 0.0f64;
        if title_exact {
            score += 55.0;
        } else {
            score += 25.0;
        }
        if artist_ok {
            score += 40.0;
        } else {
            score += 15.0;
        }
        if let Some(diff) = dur_diff {
            if diff <= 3.0 {
                score += 40.0 - diff * 5.0;
            } else {
                score -= diff * 6.0;
            }
        }
        if language.is_some() && language == candidate_language { score += 20.; }
        if let (Some(qa), Some(ca)) = (&query.album, song.album.as_ref().map(|a| &a.name)) {
            if normalize_text(qa) == normalize_text(ca) {
                score += 12.0;
            }
        }

        scored.push((song, score));
    }

    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.into_iter().map(|(song, _)| song).collect()
}

/// 挑选最佳网易云曲目候选。
pub fn select_best_netease_song<'a>(
    query: &TrackQuery,
    songs: &'a [NeteaseSong],
) -> Option<&'a NeteaseSong> {
    rank_netease_songs(query, songs).into_iter().next()
}

fn parse_recording(lyric_resp: NeteaseLyricResponse, cand_dur: Option<f64>) -> Lyrics {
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

    let mut lyrics = Lyrics {
        synced: lines,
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
    lyrics
}

#[async_trait]
impl LyricsProvider for NeteaseProvider {
    fn id(&self) -> &'static str {
        PROVIDER_ID
    }

    async fn fetch_by_song_id(&self, song_id: u64, duration: Option<f64>) -> Result<Option<Lyrics>, LyricsError> {
        let data = self.fetch_lyric_by_id(song_id).await?;
        if data.nolyric { return Ok(None); }
        let lyrics = parse_recording(data, duration);
        Ok(lyrics.is_synced().then_some(lyrics))
    }

    async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
        let started = std::time::Instant::now();
        let mut lookup = query.clone();
        if !crate::zh::contains_japanese_kana(&lookup.title) {
            lookup.title = crate::to_simplified_chinese(&lookup.title);
        }
        let mut songs = self.search_songs(&lookup).await?;
        if rank_netease_songs(&lookup, &songs).is_empty() && (
            (songs.is_empty() && query.artist.is_ascii()) || songs.iter().any(|song| {
                title_matches(&lookup.title, &song.name)
                    && song.artists.iter().any(|a| is_cross_script_artist_pair(&query.artist, &a.name))
            })
        ) {
            let primary = query.artist.split([',', '&', '/', ';', '、']).next().unwrap_or("").trim();
            if let Some(name) = self.lookup_artist(primary).await? {
                lookup.artist = name;
                if rank_netease_songs(&lookup, &songs).is_empty() {
                    songs = self.search_songs(&lookup).await?;
                }
                log::info!("[LYR] 已核对跨语言艺名");
            }
        }
        let ranked = rank_netease_songs(&lookup, &songs);
        log::info!("[LYR] 网易云 搜索={} 匹配={}", songs.len(), ranked.len());
        let mut failure = None;
        let mut fallback_instrumental: Option<Lyrics> = None;
        let mut synced: Option<Lyrics> = None;
        let mut first_tags = Vec::new();

        // 依次尝试前 3 个高匹配候选，避免首条无歌词或版权空壳直接放弃
        for best in ranked.into_iter().take(3) {
            let cand_dur = (best.duration > 0).then_some(best.duration as f64 / 1000.0);
            if let Some(first) = synced.as_mut() {
                // 仅再查一个时长相近且版本标记相同的录音，保留首选版本的原文和翻译。
                if started.elapsed() > Duration::from_secs(4) { break; }
                if !cand_dur.zip(first.duration_secs).is_some_and(|(a,b)| (a-b).abs() <= 1.)
                    || first_tags != crate::extract_version_tags(&lookup.title)
                    || first_tags != crate::extract_version_tags(&best.name)
                {
                    continue;
                }
                if let Ok(Ok(Some(extra))) = tokio::time::timeout(
                    Duration::from_millis(300), self.fetch_by_song_id(best.id, cand_dur),
                ).await {
                    crate::service::fill_word_times(first, &extra);
                }
                break;
            }
            let lyric_resp = match self.fetch_lyric_by_id(best.id).await {
                Ok(response) => response,
                Err(e) => {
                    failure = Some(e);
                    continue;
                }
            };

            if lyric_resp.nolyric {
                if fallback_instrumental.is_none() {
                    fallback_instrumental = Some(Lyrics {
                        synced: Vec::new(),
                        plain: None,
                        instrumental: true,
                        has_word_timing: false,
                        has_translation: false,
                        duration_secs: cand_dur,
                        source: PROVIDER_ID.to_string(),
                    });
                }
                continue;
            }

            let lyrics = parse_recording(lyric_resp, cand_dur);
            if lyrics.is_synced() {
                if lyrics.has_word_timing { return Ok(Some(lyrics)); }
                first_tags = crate::extract_version_tags(&best.name);
                synced = Some(lyrics);
            }
        }

        if synced.is_some() { return Ok(synced); }
        if let Some(e) = failure {
            return Err(e);
        }
        Ok(fallback_instrumental)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_cross_script_alias_without_trusting_a_similar_name() {
        let mut result = serde_json::json!({"result":{"artists":[
            {"name":"陈奕迅","alias":["Eason Chan"]},
            {"name":"同名歌手","alias":["Eason Chan Band"]}
        ]}});
        assert_eq!(verified_artist("Eason Chan", &result).as_deref(), Some("陈奕迅"));
        assert!(verified_artist("Eason", &result).is_none());
        result["result"]["artists"][1]["alias"][0] = "Eason Chan".into();
        assert!(verified_artist("Eason Chan", &result).is_none());
    }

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
