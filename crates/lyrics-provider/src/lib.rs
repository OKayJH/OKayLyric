//! 多源时间轴歌词与本地 SQLite 缓存/历史模块。

pub mod kugou;
pub mod lrc;
pub mod lrclib;
pub mod netease;
pub mod normalize;
pub mod service;
pub mod store;

use async_trait::async_trait;

pub use kugou::{decode_kugou_lrc_base64, rank_kugou_songs, KugouProvider, KugouSong};
pub use lrc::{line_at, line_word_progress, merge_translation, parse_lrc, parse_yrc, LyricLine, LyricWord, Lyrics};
pub use lrclib::{select_best_record, LrclibProvider, LrclibRecord};
pub use netease::{rank_netease_songs, select_best_netease_song, NeteaseProvider, NeteaseSong};
pub use normalize::{
    artists_overlap, clean_title, duration_within, extract_version_tags, has_cjk,
    is_cross_script_artist_pair, normalize_text, split_artists, title_matches, to_halfwidth_str,
    version_compatible,
};
pub use service::MultiSourceLyricsService;
pub use store::{CacheLookup, DeviceOffsetRecord, HistoryItem, LocalStore, NewHistoryEntry};

#[derive(Clone, Debug)]
pub struct TrackQuery {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub duration_secs: Option<f64>,
}

#[derive(Debug, Clone, thiserror::Error)]
pub enum LyricsError {
    #[error("网络请求异常: {0}")]
    Network(String),
    #[error("歌词服务频率受限 ({0})")]
    RateLimited(String),
    #[error("歌词服务响应异常 ({0}): {1}")]
    BadResponse(String, String),
}

#[async_trait]
pub trait LyricsProvider: Send + Sync {
    fn id(&self) -> &'static str;
    async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError>;
}
