//! 手动联网验证。读取本地的 16 kHz 单声道 f32le 片段，音频不随程序分发。
use audio_capture::{AudioClip, SAMPLE_RATE};
use recognizer::{Dispatcher, NeteaseRecognizer, RecognizerChain, Route, ShazamRecognizer};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[tokio::test]
#[ignore = "显式指定 OKAY_AUDIO_CASES 后联网验证"]
async fn audio_comparison() {
    let path = std::path::PathBuf::from(std::env::var_os("OKAY_AUDIO_CASES").unwrap());
    let root = path.parent().unwrap();
    let sources = Dispatcher::new(RecognizerChain {
        recognizers: vec![
            Arc::new(ShazamRecognizer::new()),
            Arc::new(NeteaseRecognizer::default()),
        ],
    });
    let route = match std::env::var("OKAY_PROVIDER").unwrap().as_str() {
        "shazam" => Route::Primary,
        "netease" => Route::Netease,
        "both" => Route::Both,
        name => panic!("未指定识曲来源 {name}"),
    };
    let mut last = None;
    // 每行依次为文件名、起始秒、实音秒数、录音的已知原点秒数（未知时写 ?）。
    for row in std::fs::read_to_string(&path)
        .unwrap()
        .lines()
        .filter(|s| !s.is_empty())
    {
        let f: Vec<_> = row.split_whitespace().collect();
        let start: f64 = f[1].parse().unwrap();
        let secs: f64 = f[2].parse().unwrap();
        let offset = (start * SAMPLE_RATE as f64).round() as usize * 4;
        let length = (secs * SAMPLE_RATE as f64).round() as usize * 4;
        let bytes = std::fs::read(root.join(f[0])).unwrap();
        let samples = bytes[offset..offset + length]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        if let Some(t) = last {
            tokio::time::sleep_until(t).await;
        }
        last = Some(
            tokio::time::Instant::now()
                + Duration::from_millis(if route == Route::Both { 31000 } else { 5100 }),
        );
        let end = Instant::now();
        let mut clip = AudioClip {
            samples,
            start: end - Duration::from_secs_f64(secs),
            end,
            device_id: "test".into(),
            is_microphone: true,
        }
        .normalized();
        let pad = if f.get(4) == Some(&"pad4") {
            clip.samples.resize(64000, 0.);
            4. - secs
        } else {
            0.
        };
        let began = Instant::now();
        assert_eq!(
            sources.available(route, true, Instant::now()),
            Some(route),
            "遇到冷却，停止联网验证"
        );
        let (result, disputed) = sources.recognize(route, &clip).await;
        let provider = result
            .as_ref()
            .ok()
            .and_then(Option::as_ref)
            .map(|h| h.track.provider.clone())
            .unwrap_or_else(|| format!("{route:?}"));
        let elapsed = began.elapsed().as_secs_f64() * 1000.0;
        let output = match result {
            Ok(Some(mut hit)) => {
                hit.offset_secs -= pad;
                let err = f[3]
                    .parse::<f64>()
                    .ok()
                    .map(|base| hit.offset_secs - base - start - secs);
                format!(
                    "hit\t{}\t{}\t{}\t{}\t{:.3}\t{:.3}\t{:?}",
                    hit.track.title,
                    hit.track.artist,
                    hit.track.provider_track_id.as_deref().unwrap_or(""),
                    hit.rtt_ms,
                    hit.offset_secs,
                    hit.rate,
                    err
                )
            }
            Ok(None) => "miss".to_string(),
            Err(recognizer::RecognizerError::RateLimited(e)) => panic!("服务限制请求 {e}"),
            Err(e) => format!("error\t{e}"),
        };
        println!("CASE\t{provider}\t{row}\t{elapsed:.1}\t{output}\t{disputed}");
        assert!(!output.starts_with("error"));
    }
}
