use crate::{afp::Afp, RecognitionResult, Recognizer, RecognizerError, Track};
use async_trait::async_trait;
use audio_capture::AudioClip;
use serde_json::Value;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};
use tokio::sync::Mutex;
const ID: &str = "netease";
const URL: &str = "https://interface.music.163.com/api/music/audio/match";

#[derive(Default)]
pub struct NeteaseRecognizer {
    processor: Arc<Mutex<Option<Afp>>>,
    http: OnceLock<reqwest::Client>,
    retry_seconds: std::sync::atomic::AtomicU64,
}

fn response_error(why: impl ToString) -> RecognizerError {
    RecognizerError::BadResponse(ID.into(), why.to_string())
}

// 以输出采样点为中心做对称低通，片段边界外补零，不改变真实时间原点。
fn decimate(input: &[f32]) -> Vec<f32> {
    const R: usize = 23;
    static TAPS: OnceLock<[f32; 2 * R + 1]> = OnceLock::new();
    let taps = TAPS.get_or_init(|| {
        let mut taps = std::array::from_fn(|i| {
            let x = i as f64 - R as f64;
            if x == 0. {
                return 0.45;
            }
            let phase = std::f64::consts::PI * x;
            ((phase * 0.45).sin() / phase * (0.54 + 0.46 * (phase / R as f64).cos())) as f32
        });
        let norm: f32 = taps.iter().sum();
        for x in &mut taps {
            *x /= norm;
        }
        taps
    });
    let mut padded = vec![0.; input.len() + R * 2];
    padded[R..R + input.len()].copy_from_slice(input);
    padded
        .windows(taps.len())
        .step_by(2)
        .map(|s| s.iter().zip(taps).map(|(x, k)| x * k).sum())
        .collect()
}

fn bucket(secs: f64) -> u8 {
    [2u8, 3, 4, 6]
        .into_iter()
        .min_by(|&a, &b| (secs - a as f64).abs().total_cmp(&(secs - b as f64).abs()))
        .unwrap()
}

impl NeteaseRecognizer {
    async fn query(&self, clip: &AudioClip) -> Result<Option<(Value, f64, u64)>, RecognizerError> {
        // 只保留最近六秒。实测 2.65 秒可用三秒档，避免填充改变首尾峰值分布。
        let samples = &clip.samples[clip.samples.len().saturating_sub(96000)..];
        let secs = samples.len() as f64 / 16000.;
        if secs < 1.5 {
            return Ok(None);
        }
        let duration = bucket(secs);
        let mut processor = self
            .processor
            .clone()
            .try_lock_owned()
            .map_err(|_| response_error("上一次声纹计算仍在结束"))?;
        let input = samples.to_owned();
        let began = Instant::now();
        let encoded = tokio::task::spawn_blocking(move || {
            let pcm = decimate(&input);
            processor.get_or_insert_with(Afp::default).encode(&pcm)
        })
        .await
        .map_err(response_error)?
        .map_err(response_error)?;
        let Some(encoded) = encoded else {
            return Ok(None);
        };
        let cpu_ms = began.elapsed().as_secs_f64() * 1000.;
        let client = self.http.get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(3))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("创建识曲客户端")
        });
        let start = Instant::now();
        let result = client
            .post(URL)
            .form(&[
                ("sessionId", uuid::Uuid::new_v4().to_string()),
                ("algorithmCode", "shazam_v2".to_owned()),
                ("duration", duration.to_string()),
                ("rawdata", encoded),
                ("times", "2".to_owned()),
                ("decrypt", "1".to_owned()),
            ])
            .send()
            .await
            .map_err(|e| RecognizerError::Network(e.without_url().to_string()))?;
        let wait = result
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or_default();
        self.retry_seconds
            .store(wait, std::sync::atomic::Ordering::Relaxed);
        if result.status().as_u16() == 429 {
            return Err(RecognizerError::RateLimited(ID.into()));
        }
        if !result.status().is_success() {
            return Err(response_error(result.status()));
        }
        let v: Value = result.json().await.map_err(response_error)?;
        let ms = start.elapsed().as_millis() as u64;
        log::info!("[REC] netease audio={secs:.3} bucket={duration} cpu={cpu_ms:.1}ms rtt={ms}ms");
        Ok(Some((v, secs, ms)))
    }
}

fn parse(v: &Value, secs: f64, ms: u64) -> Result<Option<RecognitionResult>, RecognizerError> {
    match v["code"].as_i64() {
        Some(200) => {}
        Some(429) => return Err(RecognizerError::RateLimited(ID.to_string())),
        code => return Err(response_error(format!("响应状态 {code:?}"))),
    }
    let Some(rows) = v["data"]["result"].as_array() else {
        if v["data"].is_null() || v["data"]["type"] == 0 {
            return Ok(None);
        }
        return Err(response_error("识曲结果格式异常"));
    };
    Ok(rows.iter().find_map(|entry| {
        let song = &entry["song"];
        let title = song["name"].as_str()?.trim();
        let id = song["id"].as_u64()?;
        let artist = song["artists"]
            .as_array()?
            .iter()
            .filter_map(|a| a["name"].as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" / ");
        let duration = song["duration"].as_f64()? / 1000.;
        // 实测 startTime 单位为毫秒，指向音频起点。时钟从实际采集末尾起算，网络耗时不重复累加。
        let offset = entry["startTime"].as_f64()? / 1000. + secs;
        if title.is_empty()
            || artist.is_empty()
            || id == 0
            || duration <= 0.
            || offset < 0.
            || offset > duration + 1.
        {
            return None;
        }
        Some(RecognitionResult {
            track: Track {
                provider: ID.to_owned(),
                provider_track_id: Some(id.to_string()),
                title: title.into(),
                artist,
                duration_secs: Some(duration),
                album: song["album"]["name"].as_str().map(str::to_owned),
                isrc: None,
                cover_url: song["album"]["picUrl"]
                    .as_str()
                    .filter(|u| u.starts_with("https://"))
                    .map(str::to_owned),
            },
            rate: 1.,
            offset_secs: offset,
            alternatives: Vec::new(),
            rtt_ms: ms,
        })
    }))
}
#[async_trait]
impl Recognizer for NeteaseRecognizer {
    fn id(&self) -> &'static str {
        ID
    }
    fn retry_after(&self) -> Option<Duration> {
        let secs = self
            .retry_seconds
            .swap(0, std::sync::atomic::Ordering::Relaxed);
        (secs > 0).then(|| Duration::from_secs(secs))
    }
    async fn recognize(
        &self,
        clip: &AudioClip,
    ) -> Result<Option<RecognitionResult>, RecognizerError> {
        match self.query(clip).await? {
            Some((v, d, ms)) => parse(&v, d, ms),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn offset_tracks_recording_start_not_delivery() {
        let mut v = json!({"code":200,"data":{"type":1,"result":[{"startTime":120020,"song":{
            "id":3447077863u64,"name":"时过境迁","artists":[{"name":"苏艺馨Chency"}],"duration":236818,"album":{"name":"时过境迁"}
        }}]}});
        let hit = parse(&v, 2.65, 750).unwrap().unwrap();
        assert!((hit.offset_secs - 122.67).abs() < 1e-6);
        assert_eq!(hit.track.provider_track_id.as_deref(), Some("3447077863"));
        assert_eq!(hit.rate, 1.0);
        v["data"]["result"][0]["startTime"] = json!(600000);
        assert!(parse(&v, 2.65, 100).unwrap().is_none());
        v["data"]["result"][0]["startTime"] = Value::Null;
        assert!(parse(&v, 2.65, 100).unwrap().is_none());
        assert!(parse(&json!({"code":429}), 2.65, 150).is_err());
    }
    #[test]
    fn rate_conversion_preserves_pitch_and_duration() {
        let response = |f: f32| {
            let samples: Vec<_> = (0..42400)
                .map(|i| (i as f32 * std::f32::consts::TAU * f / 16000.).sin())
                .collect();
            let out = decimate(&samples);
            assert_eq!(out.len(), 21200);
            audio_capture::rms(&out)
        };
        assert!(response(1000.) > 0.69);
        assert!(response(6000.) < 0.01);
        assert_eq!([2.65, 4.5, 5.5, 6.].map(bucket), [3, 4, 6, 6]);
    }

    #[test]
    #[ignore = "手动运行本地音频计算耗时测试"]
    fn measure_local_cost() {
        let bytes = std::fs::read(std::env::var_os("OKAY_PCM").unwrap()).unwrap();
        let floats: Vec<_> = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|s| f32::from_le_bytes(*s))
            .collect();
        let mut afp = Afp::default();
        for len in [42400, 72000, 96000] {
            let mut times = [vec![], vec![]];
            let mut sizes = [vec![], vec![]];
            for i in 0..65 {
                let start = i * 32000;
                let src = &floats[start..start + len];
                for engine in [i % 2, 1 - i % 2] {
                    let began = Instant::now();
                    let data = if engine == 0 {
                        crate::SignatureGenerator::make_signature_from_buffer(src)
                            .encode_to_uri()
                            .unwrap()
                    } else {
                        afp.encode(&decimate(src)).unwrap().unwrap()
                    };
                    if i > 0 {
                        times[engine].push(began.elapsed().as_micros());
                        sizes[engine].push(data.len());
                    }
                }
            }
            for i in 0..2 {
                times[i].sort_unstable();
                sizes[i].sort_unstable();
                println!(
                    "COST engine={i} samples={len} n=64 median_us={} p95_us={} bytes={}",
                    times[i][31], times[i][60], sizes[i][31]
                );
            }
        }
    }
}
