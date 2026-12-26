//! 识曲模块核心领域类型与抽象接口。

use std::sync::Arc;

use async_trait::async_trait;
use audio_capture::AudioClip;
use serde::{Deserialize, Serialize};

/// 识别到的曲目信息。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<f64>,
    pub isrc: Option<String>,
    pub cover_url: Option<String>,
    pub provider: String,
    pub provider_track_id: Option<String>,
}

impl Track {
    /// 跨来源稳定的曲目唯一键（基于标准化歌手与歌名）。
    pub fn identity(&self) -> String {
        format!("{}\n{}", normalize_basic(&self.artist), normalize_basic(&self.title))
    }

    pub fn netease_id(&self) -> Option<u64> {
        if self.provider != "netease" { return None; }
        self.provider_track_id.as_deref()?.parse().ok().filter(|id| *id != 0)
    }

    pub fn same_song(&self, other: &Track) -> bool {
        if let (Some(a), Some(b)) = (self.netease_id(), other.netease_id()) {
            return a == b;
        }
        if let (Some(a), Some(b)) = (&self.isrc, &other.isrc) {
            if !a.is_empty() && a.eq_ignore_ascii_case(b) {
                return true;
            }
        }
        self.identity() == other.identity()
    }
}

/// 同一音频片段命中不同唱片版本时的候选时间偏移。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlternativeOffset {
    pub id: String,
    /// 该版本在提交切片末尾时刻对应的歌曲秒数。
    pub offset_secs: f64,
}

/// 单次识曲命中结果。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecognitionResult {
    pub track: Track,
    /// 切片末尾时刻对应的歌曲位置（秒）。
    pub offset_secs: f64,
    /// 播放语速倍率（正常为 1.0，变速版如 0.96）。
    pub rate: f64,
    /// 命中的所有版本及其末尾偏移，防止重检时在专辑版与精选集之间跳轴。
    pub alternatives: Vec<AlternativeOffset>,
    /// 本次识曲接口往返耗时（毫秒）。
    pub rtt_ms: u64,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum RecognizerError {
    #[error("网络请求异常: {0}")]
    Network(String),
    #[error("识曲服务触发频率限制 ({0})")]
    RateLimited(String),
    #[error("识曲服务响应异常 ({0}): {1}")]
    BadResponse(String, String),
}

#[async_trait]
pub trait Recognizer: Send + Sync {
    fn id(&self) -> &'static str;
    fn retry_after(&self) -> Option<std::time::Duration> { None }
    async fn recognize(&self, clip: &AudioClip) -> Result<Option<RecognitionResult>, RecognizerError>;
}

pub struct RecognizerChain {
    pub recognizers: Vec<Arc<dyn Recognizer>>,
}

impl RecognizerChain {
    pub fn empty() -> Self {
        Self {
            recognizers: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.recognizers.is_empty()
    }

    pub async fn recognize(
        &self,
        clip: &AudioClip,
    ) -> Result<Option<RecognitionResult>, RecognizerError> {
        let mut last_err = None;
        for recognizer in &self.recognizers {
            match recognizer.recognize(clip).await {
                Ok(Some(hit)) => return Ok(Some(hit)),
                Ok(None) => continue,
                Err(err) => {
                    log::warn!("识曲提供方 {} 失败: {err}", recognizer.id());
                    last_err = Some(err);
                }
            }
        }
        match last_err {
            Some(err) => Err(err),
            None => Ok(None),
        }
    }
}

/// 基础字符串清洗：全角转半角、去除括号附加修饰、小写化并折叠空白。
pub fn normalize_basic(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut depth = 0i32;
    for raw_c in src.chars() {
        let c = to_halfwidth(raw_c);
        match c {
            '(' | '[' | '【' | '「' => depth += 1,
            ')' | ']' | '】' | '」' => depth = (depth - 1).max(0),
            _ if depth > 0 => {}
            ch if ch.is_alphanumeric() => {
                for lc in ch.to_lowercase() {
                    out.push(lc);
                }
            }
            _ => out.push(' '),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn to_halfwidth(c: char) -> char {
    match c {
        '\u{3000}' => ' ',
        '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
        _ => c,
    }
}
