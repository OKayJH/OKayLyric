//! Shazam 声纹识别服务实现。
//!
//! 生成兼容 SongRec/Shazam 的频谱峰值指纹并调用公开发现接口，
//! 精准计算切片末尾偏移（含变速 `timeskew` 修正）并补查 Apple Music 总时长。

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use audio_capture::{AudioClip, SAMPLE_RATE};
use serde_json::{json, Value};

use crate::algorithm::SignatureGenerator;
use crate::types::{AlternativeOffset, RecognitionResult, Recognizer, RecognizerError, Track};
use crate::user_agent::USER_AGENTS;

const PROVIDER_ID: &str = "shazam";

pub struct ShazamRecognizer {
    http: reqwest::Client,
    endpoint: String,
}

impl Default for ShazamRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl ShazamRecognizer {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .http1_only()
            .build()
            .expect("构建识曲 HTTP 客户端");
        Self {
            http,
            endpoint: "https://amp.shazam.com/discovery/v5/en/US/android/-/tag".to_string(),
        }
    }

    async fn query_raw(&self, clip: &AudioClip) -> Result<(Value, f64, u64), RecognizerError> {
        let max_samples = 12 * SAMPLE_RATE as usize;
        let samples = &clip.samples[clip.samples.len().saturating_sub(max_samples)..];
        let sent_secs = samples.len() as f64 / SAMPLE_RATE as f64;

        let sig = SignatureGenerator::make_signature_from_buffer(samples);
        let uri = sig
            .encode_to_uri()
            .map_err(|e| RecognizerError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;

        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let body = json!({
            "geolocation": { "altitude": 300, "latitude": 31.23, "longitude": 121.47 },
            "signature": {
                "samplems": (samples.len() as u64 * 1000) / SAMPLE_RATE as u64,
                "timestamp": ts,
                "uri": uri,
            },
            "timestamp": ts,
            "timezone": "Asia/Shanghai",
        });

        let u1 = uuid::Uuid::new_v4();
        let u2 = uuid::Uuid::new_v4();
        let url = format!(
            "{}/{}/{}?sync=true&webv3=true&sampling=true&connected=&shazamapiversion=v3&sharehub=true&video=v3",
            self.endpoint,
            u1.hyphenated().to_string().to_uppercase(),
            u2.hyphenated()
        );
        let ua = USER_AGENTS[u1.as_bytes()[0] as usize % USER_AGENTS.len()];

        let started = Instant::now();
        let resp = self
            .http
            .post(url)
            .header("User-Agent", ua)
            .header("Content-Language", "zh-CN,zh;q=0.9,en-US;q=0.8")
            .json(&body)
            .send()
            .await
            .map_err(|e| RecognizerError::Network(e.to_string()))?;
        let rtt_ms = started.elapsed().as_millis() as u64;

        if resp.status().as_u16() == 429 {
            return Err(RecognizerError::RateLimited(PROVIDER_ID.into()));
        }
        if !resp.status().is_success() {
            return Err(RecognizerError::BadResponse(
                PROVIDER_ID.into(),
                format!("HTTP {}", resp.status()),
            ));
        }

        let val: Value = resp
            .json()
            .await
            .map_err(|e| RecognizerError::BadResponse(PROVIDER_ID.into(), e.to_string()))?;
        Ok((val, sent_secs, rtt_ms))
    }
}

#[async_trait]
impl Recognizer for ShazamRecognizer {
    fn id(&self) -> &'static str {
        PROVIDER_ID
    }

    async fn recognize(
        &self,
        clip: &AudioClip,
    ) -> Result<Option<RecognitionResult>, RecognizerError> {
        // 识曲命中后立即返回，不再串行阻塞等待外部时长查询，首帧出词提速 2~4 秒；
        // 总时长由多源歌词服务并发补齐并回填。
        let (val, sent_secs, rtt_ms) = self.query_raw(clip).await?;
        Ok(parse_shazam_response(&val, sent_secs, rtt_ms))
    }
}

/// 过滤频偏/速偏严重矛盾或末尾位置非法的低置信误匹配，保留正常版、曲首带前置静音切片与合理变速/降调版。
fn is_plausible_match(offset: f64, timeskew: f64, freqskew: f64, sent_secs: f64) -> bool {
    if !offset.is_finite() || !timeskew.is_finite() || !freqskew.is_finite() {
        return false;
    }
    let rate = if timeskew.abs() > 0.008 {
        1.0 + timeskew
    } else {
        1.0
    };
    if offset + sent_secs * rate < -2.0 {
        return false;
    }
    if timeskew.abs() > 0.16 || freqskew.abs() > 0.08 {
        return false;
    }
    // 真实变速/降调歌曲的频偏与速偏方向一致且幅度接近；随机误识常见二者符号相反或差值巨大
    if freqskew.abs() > 0.025
        && (timeskew * freqskew <= 0.0 || (timeskew - freqskew).abs() > 0.045)
    {
        return false;
    }
    true
}

/// 播放器保留原文时，复用经录音编号核实的译名来跟随原播放位置。
pub fn matches_localized_recording(track: &Track, artist: &str, title: &str) -> bool {
    if track.provider != PROVIDER_ID { return false; }
    let (a, t) = localized_recording(track.provider_track_id.as_deref(), artist.trim(), title.trim());
    t != title.trim() && (a, t) == (track.artist.as_str(), track.title.as_str())
}

// 同一录音在不同语言下的元数据。编号、原艺名和原曲名都吻合才使用中文名，
// 保留现场版、翻唱和其他录音各自的信息，不增加识曲请求。
fn localized_recording<'a>(key: Option<&str>, artist: &'a str, title: &'a str) -> (&'a str, &'a str) {
    match (key.unwrap_or_default(), artist, title) {
        ("434294253", "G.E.M.", "Tik Tok") => ("邓紫棋", "倒数"),
        ("46876930", "G.E.M.", "Where Did U Go") => ("邓紫棋", "Where Did U Go"),
        ("40055044", "Jay Chou", "Adorable Lady") => ("周杰伦", "可爱女人"),
        ("42134964", "Jay Chou", "All the Way North") => ("周杰伦", "一路向北 (Bonus Track)"),
        ("45314171", "Jay Chou", "Blue and White Porcelain") => ("周杰伦", "青花瓷"),
        ("40055053", "Jay Chou", "Counter-clockwise Clock") => ("周杰伦", "反方向的钟"),
        ("45791999", "Jay Chou", "Listen to Mom") => ("周杰伦", "听妈妈的话"),
        ("320354479", "Jay Chou", "Love Confession") => ("周杰伦", "告白气球"),
        ("42134967", "Jay Chou", "Maple Leaf") => ("周杰伦", "枫"),
        ("97541081", "Jay Chou", "Nocturne") => ("周杰伦", "夜曲"),
        ("40055035", "Jay Chou", "Peninsula Ironbox") => ("周杰伦", "半岛铁盒"),
        ("40550773", "Jay Chou", "Qi-Li-Xiang") => ("周杰伦", "七里香"),
        ("47127355", "Jay Chou", "Rice Field") => ("周杰伦", "稻香"),
        ("45215836", "Jay Chou", "Secret") => ("周杰伦", "不能说的秘密"),
        ("40055063", "Jay Chou", "Silence") => ("周杰伦", "安静"),
        ("40055056", "Jay Chou", "Simple Love") => ("周杰伦", "简单爱"),
        ("40543720", "Jay Chou", "Step Aside") => ("周杰伦", "搁浅"),
        ("40055024", "Jay Chou", "Sunny Day") => ("周杰伦", "晴天"),
        ("45314176", "Jay Chou", "The Longest Movie") => ("周杰伦", "最长的电影"),
        ("40390296", "Jay Chou", "Tornado") => ("周杰伦", "龙卷风"),
        _ => (artist, title),
    }
}

/// 将 Shazam 原始响应解析为统一识别结果：
/// Shazam 返回的 `offset` 对应切片开头，换算至切片末尾 `offset + sent_secs * rate`。
pub fn parse_shazam_response(
    v: &Value,
    sent_secs: f64,
    rtt_ms: u64,
) -> Option<RecognitionResult> {
    let matches = v.get("matches")?.as_array()?;
    let first = matches.iter().find(|m| {
        let Some(off) = m.get("offset").and_then(Value::as_f64) else {
            return false;
        };
        let ts = m.get("timeskew").and_then(Value::as_f64).unwrap_or(0.0);
        let fs = m
            .get("frequencyskew")
            .and_then(Value::as_f64)
            .unwrap_or(0.0);
        is_plausible_match(off, ts, fs, sent_secs)
    })?;
    let offset = first.get("offset")?.as_f64()?;
    let t = v.get("track")?;
    let title = t.get("title")?.as_str()?.trim();
    if title.is_empty() {
        return None;
    }
    let artist = t
        .get("subtitle")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let key = t.get("key").and_then(Value::as_str);
    let (artist, title) = localized_recording(key, artist, title);

    let read_meta = |name: &str| -> Option<String> {
        t.get("sections")?.as_array()?.iter().find_map(|section| {
            section.get("metadata")?.as_array()?.iter().find_map(|item| {
                if item.get("title")?.as_str()? == name {
                    item.get("text")?.as_str().map(str::to_string)
                } else {
                    None
                }
            })
        })
    };

    let skew = first.get("timeskew").and_then(Value::as_f64).unwrap_or(0.0);
    let rate = if skew.abs() > 0.008 { 1.0 + skew } else { 1.0 };

    let alternatives = matches
        .iter()
        .filter_map(|m| {
            let off = m.get("offset")?.as_f64()?;
            let s = m.get("timeskew").and_then(Value::as_f64).unwrap_or(0.0);
            let fs = m
                .get("frequencyskew")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            if !is_plausible_match(off, s, fs, sent_secs) {
                return None;
            }
            let r = if s.abs() > 0.008 { 1.0 + s } else { 1.0 };
            Some(AlternativeOffset {
                id: m.get("id")?.as_str()?.to_string(),
                offset_secs: off + sent_secs * r,
            })
        })
        .collect();

    Some(RecognitionResult {
        track: Track {
            title: title.to_owned(),
            artist: artist.to_owned(),
            album: read_meta("Album"),
            duration_secs: None,
            isrc: t.get("isrc").and_then(Value::as_str).map(str::to_string),
            cover_url: t
                .get("images")
                .and_then(|img| img.get("coverarthq").or_else(|| img.get("coverart")))
                .and_then(Value::as_str)
                .map(str::to_string),
            provider: PROVIDER_ID.to_string(),
            provider_track_id: key.map(str::to_string),
        },
        offset_secs: offset + sent_secs * rate,
        rate,
        alternatives,
        rtt_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signature_format::DecodedSignature;

    #[test]
    fn localizes_only_verified_shazam_recordings() {
        let mut item = json!({
            "matches": [{"id": "first", "offset": 21.3}, {"id":"second", "offset": 52.1}],
            "track": {"key": "434294253", "title": "Tik Tok", "subtitle": "G.E.M."}
        });
        let parse = |v: &Value| parse_shazam_response(v, 2.7, 220).unwrap();
        let hit = parse(&item);
        assert_eq!(hit.track.title, "倒数");
        assert_eq!(hit.track.artist, "邓紫棋");
        assert_eq!(hit.track.provider_track_id.as_deref(), Some("434294253"));
        assert_eq!(hit.alternatives.len(), 2);
        assert!((hit.offset_secs - 24.).abs() < 1e-6);
        item["track"]["title"] = json!("Tik Tok (Live)");
        assert_eq!(parse(&item).track.title, "Tik Tok (Live)");
        item["track"]["title"] = json!("Tik Tok");
        item["track"]["subtitle"] = json!("Other");
        assert_eq!(parse(&item).track.title, "Tik Tok");
        item["track"]["subtitle"] = json!("G.E.M.");
        item["track"]["key"] = json!("unknown");
        assert_eq!(parse(&item).track.title, "Tik Tok");
        item["track"] = json!({"key":"40055035", "title":"Peninsula Ironbox", "subtitle":"Jay Chou"});
        assert_eq!(parse(&item).track.title, "半岛铁盒");
    }

    #[test]
    fn parses_normal_and_slowed_shazam_matches() {
        let normal = json!({
            "matches": [{"id": "rec-1", "offset": 40.5, "timeskew": 0.0003}],
            "track": {
                "key": "k1",
                "title": "晴天",
                "subtitle": "周杰伦",
                "images": {"coverarthq": "https://img/a.jpg"},
                "sections": [{"metadata": [{"title": "Album", "text": "叶惠美"}]}]
            }
        });
        let hit = parse_shazam_response(&normal, 6.0, 185).unwrap();
        assert_eq!(hit.track.title, "晴天");
        assert_eq!(hit.track.artist, "周杰伦");
        assert_eq!(hit.track.album.as_deref(), Some("叶惠美"));
        assert!((hit.offset_secs - 46.5).abs() < 1e-9);
        assert_eq!(hit.rate, 1.0);
        assert_eq!(hit.rtt_ms, 185);

        let slowed = json!({
            "matches": [{"id": "rec-2", "offset": 60.0, "timeskew": -0.05, "frequencyskew": -0.048}],
            "track": {"key": "k2", "title": "Song", "subtitle": "Artist"}
        });
        let hit2 = parse_shazam_response(&slowed, 6.0, 220).unwrap();
        assert!((hit2.rate - 0.95).abs() < 1e-9);
        assert!((hit2.offset_secs - (60.0 + 6.0 * 0.95)).abs() < 1e-9);

        // 曲首带前置静音的长切片（offset 为负但切片末尾已进入歌曲正文）应正常保留
        let pre_roll = json!({
            "matches": [{"id": "rec-pre", "offset": -5.2, "timeskew": 0.0}],
            "track": {"key": "k4", "title": "Intro Song", "subtitle": "Singer"}
        });
        let hit_pre = parse_shazam_response(&pre_roll, 8.0, 140).unwrap();
        assert!((hit_pre.offset_secs - 2.8).abs() < 1e-9);

        // 频偏与速偏符号矛盾的伪匹配应被拦截过滤
        let bogus = json!({
            "matches": [{"id": "rec-bad", "offset": 12.0, "timeskew": -0.04, "frequencyskew": 0.05}],
            "track": {"key": "k3", "title": "Wrong Song", "subtitle": "Nobody"}
        });
        assert!(parse_shazam_response(&bogus, 3.0, 120).is_none());
    }

    #[test]
    fn chirp_signature_round_trips() {
        let samples: Vec<f32> = (0..128_000)
            .map(|i| (i as f32 * (0.02 + i as f32 * 1e-7)).sin() * 0.5)
            .collect();
        let sig = SignatureGenerator::make_signature_from_buffer(&samples);
        let uri = sig.encode_to_uri().unwrap();
        let back = DecodedSignature::decode_from_uri(&uri).unwrap();
        assert_eq!(back.number_samples, 128_000);
        let peak_total: usize = back
            .frequency_band_to_sound_peaks
            .iter()
            .map(Vec::len)
            .sum();
        assert!(peak_total > 0);
    }
}
