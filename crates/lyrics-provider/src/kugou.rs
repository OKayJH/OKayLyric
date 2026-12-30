//! 酷狗公开时间轴歌词源：补齐华语主流正版曲库（含腾讯系曲库与英文艺名跨语种检索）。
//!
//! 流程：
//! 1. 通过曲目检索接口查出精确匹配的原唱歌曲哈希与时长（支持英文艺名如 `Jay Chou` 自动映射 `周杰伦`）；
//! 2. 携带歌曲哈希与毫秒时长检索时间轴歌词候选并按评分与时长一致度择优；
//! 3. 下载 Base64 编码的标准 LRC 并解析为逐行同步歌词。

use std::time::Duration;

use async_trait::async_trait;
use base64::engine::general_purpose::STANDARD as BASE64_STD;
use base64::Engine;
use serde::Deserialize;

use crate::lrc::{parse_lrc, Lyrics};
use crate::normalize::{
    artists_overlap, clean_title, is_cross_script_artist_pair, normalize_text, title_matches,
    recording_compatible,
};
use crate::{LyricsError, LyricsProvider, TrackQuery};

const PROVIDER_ID: &str = "kugou";

#[derive(Debug, Clone, Deserialize)]
struct KugouSongSearchResp {
    data: Option<KugouSongSearchData>,
}

#[derive(Debug, Clone, Deserialize)]
struct KugouSongSearchData {
    #[serde(default)]
    info: Vec<KugouSong>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KugouSong {
    #[serde(default)]
    pub songname: String,
    #[serde(default)]
    pub singername: String,
    #[serde(default)]
    pub album_name: String,
    #[serde(default)]
    pub duration: u64,
    #[serde(default)]
    pub hash: String,
}

#[derive(Debug, Clone, Deserialize)]
struct KugouLyricSearchResp {
    #[serde(default)]
    candidates: Vec<KugouLyricCandidate>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KugouLyricCandidate {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub accesskey: String,
    #[serde(default)]
    pub song: String,
    #[serde(default)]
    pub singer: String,
    #[serde(default)]
    pub duration: u64,
    #[serde(default)]
    pub score: i32,
}

#[derive(Debug, Clone, Deserialize)]
struct KugouLyricDownloadResp {
    #[serde(default)]
    content: String,
}

pub struct KugouProvider {
    http: reqwest::Client,
}

impl Default for KugouProvider {
    fn default() -> Self {
        Self::new()
    }
}

impl KugouProvider {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/128.0.0.0 Safari/537.36")
            .timeout(Duration::from_secs(5))
            .build()
            .expect("构建酷狗歌词 HTTP 客户端");
        Self { http }
    }

    async fn search_songs(&self, query: &TrackQuery) -> Result<Vec<KugouSong>, LyricsError> {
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
            .get("http://mobilecdn.kugou.com/api/v3/search/song")
            .query(&[
                ("format", "json"),
                ("keyword", keyword.as_str()),
                ("page", "1"),
                ("pagesize", "8"),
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

        let parsed: KugouSongSearchResp = resp
            .json()
            .await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        Ok(parsed.data.map(|d| d.info).unwrap_or_default())
    }

    async fn search_lyrics_for_song(
        &self,
        song: &KugouSong,
    ) -> Result<Vec<KugouLyricCandidate>, LyricsError> {
        let kw = format!("{} - {}", song.singername.trim(), clean_title(&song.songname));
        let dur_ms = (song.duration.saturating_mul(1000)).to_string();
        let resp = self
            .http
            .get("http://lyrics.kugou.com/search")
            .query(&[
                ("ver", "1"),
                ("man", "yes"),
                ("client", "pc"),
                ("keyword", kw.as_str()),
                ("duration", dur_ms.as_str()),
                ("hash", song.hash.as_str()),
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
        let parsed: KugouLyricSearchResp = resp
            .json()
            .await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        Ok(parsed.candidates)
    }

    async fn download_lrc(&self, cand: &KugouLyricCandidate) -> Result<Option<String>, LyricsError> {
        let resp = self
            .http
            .get("http://lyrics.kugou.com/download")
            .query(&[
                ("ver", "1"),
                ("client", "pc"),
                ("id", cand.id.as_str()),
                ("accesskey", cand.accesskey.as_str()),
                ("fmt", "lrc"),
                ("charset", "utf8"),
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
        let dl: KugouLyricDownloadResp = resp
            .json()
            .await
            .map_err(|e| LyricsError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        Ok(decode_kugou_lrc_base64(&dl.content))
    }
}

/// 解码酷狗返回的 Base64 LRC 内容（自动剥离 UTF-8 BOM）。
pub fn decode_kugou_lrc_base64(encoded: &str) -> Option<String> {
    let cleaned: String = encoded.chars().filter(|c| !c.is_whitespace()).collect();
    if cleaned.is_empty() {
        return None;
    }
    let bytes = BASE64_STD.decode(cleaned).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// 对酷狗曲目搜索结果执行严格排序过滤：
/// 1. 严格歌名匹配 + 版本标签一致（自动剔除翻唱、钢琴版、童声版与非对应 Live）；
/// 2. 同语种要求歌手重叠；跨语种（如 Shazam 英文艺名对酷狗中文歌手）在歌名精确匹配且时长吻合（或位居搜索前两位）时放行。
pub fn rank_kugou_songs<'a>(query: &TrackQuery, songs: &'a [KugouSong]) -> Vec<&'a KugouSong> {
    let language = crate::normalize::language(&query.title, query.album.as_deref());
    let target_title = normalize_text(&query.title);
    let mut scored: Vec<(&KugouSong, f64)> = Vec::new();

    for (rank_idx, song) in songs.iter().enumerate() {
        if song.hash.trim().is_empty() || !title_matches(&query.title, &song.songname) {
            continue;
        }
        let cand_dur = (song.duration > 0).then_some(song.duration as f64);
        if !recording_compatible(query, &song.songname, Some(&song.album_name), cand_dur) {
            continue;
        }

        let candidate_language = crate::normalize::language(&song.songname, Some(&song.album_name));
        let artist_ok = artists_overlap(&query.artist, &song.singername);
        let cross_script = is_cross_script_artist_pair(&query.artist, &song.singername);
        let title_exact = normalize_text(&song.songname) == target_title;
        let dur_diff = match (query.duration_secs, cand_dur) {
            (Some(a), Some(b)) => Some((a - b).abs()),
            _ => None,
        };

        if !artist_ok {
            let allow_cross = cross_script
                && title_exact
                && (dur_diff.is_some_and(|d| d <= 3.0) || (query.duration_secs.is_none() && rank_idx < 2));
            if !allow_cross {
                continue;
            }
        }

        let mut score = 0.0f64;
        if title_exact {
            score += 55.0;
        } else {
            score += 30.0;
        }
        if artist_ok {
            score += 40.0;
        } else {
            // 跨语种命中时优先取搜索引擎最靠前的原唱曲目
            score += 22.0 - (rank_idx as f64) * 6.0;
        }
        if let Some(diff) = dur_diff {
            if diff <= 3.5 {
                score += 35.0 - diff * 5.0;
            } else {
                continue;
            }
        }
        if language.is_some() && language == candidate_language { score += 20.; }
        if let (Some(qa), ca) = (&query.album, song.album_name.as_str()) {
            if !ca.is_empty() && normalize_text(qa) == normalize_text(ca) {
                score += 12.0;
            }
        }
        scored.push((song, score));
    }

    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.into_iter().map(|(s, _)| s).collect()
}

fn select_best_lyric_candidate<'a>(
    query: &TrackQuery,
    song: &KugouSong,
    cands: &'a [KugouLyricCandidate],
) -> Option<&'a KugouLyricCandidate> {
    let target_ms = song.duration.saturating_mul(1000) as f64;
    let expected = crate::normalize::language(&query.title, query.album.as_deref())
        .or_else(|| crate::normalize::language(&song.songname, Some(&song.album_name)));
    cands
        .iter()
        .filter(|c| !c.id.is_empty() && !c.accesskey.is_empty())
        .filter(|c| c.singer.trim().is_empty() || [&query.artist, &song.singername].iter()
            .all(|name| name.trim().is_empty() || artists_overlap(name, &c.singer)
                || is_cross_script_artist_pair(name, &c.singer)))
        .filter(|c| {
            if c.song.trim().is_empty() { return true; }
            let tagged = crate::normalize::language(&c.song,None);
            title_matches(&song.songname,&c.song)
                && !expected.zip(tagged).is_some_and(|(a,b)| a != b)
                && crate::version_compatible(&song.songname, (song.duration>0).then_some(song.duration as f64),
                    &c.song, (c.duration>0).then_some(c.duration as f64/1000.))
        })
        .filter(|c| {
            if target_ms <= 0.0 || c.duration == 0 {
                true
            } else {
                ((c.duration as f64) - target_ms).abs() <= 4000.0
            }
        })
        .max_by(|a, b| {
            let dur_pen = |c: &KugouLyricCandidate| -> f64 {
                if target_ms > 0.0 && c.duration > 0 {
                    ((c.duration as f64) - target_ms).abs() / 1000.0 * 4.0
                } else {
                    0.0
                }
            };
            let sa = a.score as f64 - dur_pen(a);
            let sb = b.score as f64 - dur_pen(b);
            sa.total_cmp(&sb)
        })
}

#[async_trait]
impl LyricsProvider for KugouProvider {
    fn id(&self) -> &'static str {
        PROVIDER_ID
    }

    async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
        let songs = self.search_songs(query).await?;
        let ranked = rank_kugou_songs(query, &songs);
        for song in ranked.into_iter().take(2) {
            let Ok(cands) = self.search_lyrics_for_song(song).await else {
                continue;
            };
            let Some(best_cand) = select_best_lyric_candidate(query, song, &cands) else {
                continue;
            };
            let Ok(Some(raw_lrc)) = self.download_lrc(best_cand).await else {
                continue;
            };
            let lines = parse_lrc(&raw_lrc);
            if lines.is_empty() {
                continue;
            }
            let cand_dur = if song.duration > 0 {
                Some(song.duration as f64)
            } else if best_cand.duration > 0 {
                Some(best_cand.duration as f64 / 1000.0)
            } else {
                None
            };
            let plain = lines
                .iter()
                .map(|l| l.text.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let mut lyrics = Lyrics {
                synced: lines,
                plain: (!plain.trim().is_empty()).then_some(plain),
                instrumental: false,
                has_word_timing: false,
                has_translation: false,
                duration_secs: cand_dur,
                source: PROVIDER_ID.to_string(),
            };
            lyrics.recompute_flags();
            if lyrics.is_synced() {
                return Ok(Some(lyrics));
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lyric_score_does_not_override_known_language_or_artist() {
        let song = KugouSong {songname:"歌曲".into(), singername:"歌手甲".into(),
            album_name:"专辑（国语版）".into(), duration:200, hash:"sample".into()};
        let row = |title: &str, singer:&str, score:i32| KugouLyricCandidate {
            id:score.to_string(), accesskey:"key".into(), song:title.into(), singer:singer.into(),
            score, duration:200000
        };
        let candidates = [row("歌曲（粤语版）","歌手甲",99),row("歌曲","歌手乙",98),row("","",1)];
        let query = TrackQuery { title:song.songname.clone(), artist:song.singername.clone(),
            album:None, duration_secs:Some(200.) };
        assert_eq!(select_best_lyric_candidate(&query,&song,&candidates).unwrap().score,1);
        let explicit = TrackQuery { album:Some(song.album_name.clone()), ..query };
        let untagged = KugouSong { album_name:String::new(), ..song };
        assert_eq!(select_best_lyric_candidate(&explicit,&untagged,&candidates).unwrap().score,1);
        let original = TrackQuery { artist:"Singer One".into(), ..explicit };
        let lyrics = [row("歌曲","Another Artist",99),row("歌曲","Singer One",5)];
        assert_eq!(select_best_lyric_candidate(&original,&untagged,&lyrics).unwrap().score,5);
    }

    #[test]
    fn matches_cross_script_english_artist_and_rejects_piano_and_live() {
        let q = TrackQuery {
            title: "晴天".into(),
            artist: "Jay Chou".into(),
            album: None,
            duration_secs: None,
        };
        let songs = vec![
            KugouSong {
                songname: "晴天".into(),
                singername: "周杰伦".into(),
                album_name: "叶惠美".into(),
                duration: 269,
                hash: "abc123".into(),
            },
            KugouSong {
                songname: "晴天 (钢琴版)".into(),
                singername: "周杰伦".into(),
                album_name: String::new(),
                duration: 269,
                hash: "piano999".into(),
            },
            KugouSong {
                songname: "晴天 (Live)".into(),
                singername: "周杰伦".into(),
                album_name: String::new(),
                duration: 299,
                hash: "live888".into(),
            },
        ];
        let ranked = rank_kugou_songs(&q, &songs);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].hash, "abc123");
    }

    #[test]
    fn decodes_base64_lrc_with_bom() {
        let raw = "\u{feff}[00:08.00]故事的小黄花\n[00:12.40]从出生那年就飘着";
        let encoded = BASE64_STD.encode(raw.as_bytes());
        let decoded = decode_kugou_lrc_base64(&encoded).unwrap();
        let parsed = parse_lrc(&decoded);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].text, "故事的小黄花");
    }
}
