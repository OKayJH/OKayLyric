//! 多源并发歌词服务（LRCLIB + 网易云中文源）与超时平滑降级策略。

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use crate::kugou::KugouProvider;
use crate::lrc::Lyrics;
use crate::lrclib::LrclibProvider;
use crate::netease::NeteaseProvider;
use crate::store::{CacheLookup, LocalStore};
use crate::{LyricsError, LyricsProvider, TrackQuery};

/// 多源歌词调度器，支持三源并发拉取（LRCLIB + 网易云 + 酷狗）、中文源开关、择优评分与本地缓存。
pub struct MultiSourceLyricsService {
    lrclib: Arc<dyn LyricsProvider>,
    netease: Arc<dyn LyricsProvider>,
    kugou: Option<Arc<dyn LyricsProvider>>,
    store: Option<Arc<LocalStore>>,
    chinese_source_enabled: Arc<AtomicBool>,
    per_source_timeout: Duration,
}

impl MultiSourceLyricsService {
    pub fn new(store: Option<Arc<LocalStore>>, chinese_source_enabled: bool) -> Self {
        Self {
            lrclib: Arc::new(LrclibProvider::new("https://lrclib.net")),
            netease: Arc::new(NeteaseProvider::new()),
            kugou: Some(Arc::new(KugouProvider::new())),
            store,
            chinese_source_enabled: Arc::new(AtomicBool::new(chinese_source_enabled)),
            per_source_timeout: Duration::from_secs(5),
        }
    }

    pub fn with_providers(
        lrclib: Arc<dyn LyricsProvider>,
        netease: Arc<dyn LyricsProvider>,
        store: Option<Arc<LocalStore>>,
        chinese_source_enabled: bool,
    ) -> Self {
        Self {
            lrclib,
            netease,
            kugou: None,
            store,
            chinese_source_enabled: Arc::new(AtomicBool::new(chinese_source_enabled)),
            per_source_timeout: Duration::from_secs(5),
        }
    }

    pub fn with_three_providers(
        lrclib: Arc<dyn LyricsProvider>,
        netease: Arc<dyn LyricsProvider>,
        kugou: Arc<dyn LyricsProvider>,
        store: Option<Arc<LocalStore>>,
        chinese_source_enabled: bool,
    ) -> Self {
        Self {
            lrclib,
            netease,
            kugou: Some(kugou),
            store,
            chinese_source_enabled: Arc::new(AtomicBool::new(chinese_source_enabled)),
            per_source_timeout: Duration::from_secs(5),
        }
    }

    pub fn set_chinese_source_enabled(&self, enabled: bool) {
        self.chinese_source_enabled.store(enabled, Ordering::Relaxed);
    }

    pub fn is_chinese_source_enabled(&self) -> bool {
        self.chinese_source_enabled.load(Ordering::Relaxed)
    }

    pub fn store(&self) -> Option<Arc<LocalStore>> {
        self.store.clone()
    }

    /// 优先查 SQLite 缓存；未命中时并发请求 LRCLIB 与网易云（若已启用），
    /// 并结合时长匹配度、逐字/双语完整度择优返回。
    pub async fn get(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
        if let Some(store) = &self.store {
            match store.get_lyrics(query) {
                CacheLookup::Hit(cached) => return Ok(Some(cached)),
                CacheLookup::KnownMiss => return Ok(None),
                CacheLookup::Unknown => {}
            }
        }

        let use_cn = self.is_chinese_source_enabled();
        let timeout_dur = self.per_source_timeout;

        let (lrc_res, ne_res, kg_res) = if use_cn {
            let f1 = async {
                match tokio::time::timeout(timeout_dur, self.lrclib.fetch(query)).await {
                    Ok(res) => res,
                    Err(_) => Err(LyricsError::Network("LRCLIB 请求超时".into())),
                }
            };
            let f2 = async {
                match tokio::time::timeout(timeout_dur, self.netease.fetch(query)).await {
                    Ok(res) => res,
                    Err(_) => Err(LyricsError::Network("网易云歌词源请求超时".into())),
                }
            };
            let f3 = async {
                let Some(kg) = &self.kugou else {
                    return None;
                };
                Some(match tokio::time::timeout(timeout_dur, kg.fetch(query)).await {
                    Ok(res) => res,
                    Err(_) => Err(LyricsError::Network("酷狗歌词源请求超时".into())),
                })
            };
            let (a, b, c) = tokio::join!(f1, f2, f3);
            (a, Some(b), c)
        } else {
            let res = match tokio::time::timeout(timeout_dur, self.lrclib.fetch(query)).await {
                Ok(r) => r,
                Err(_) => Err(LyricsError::Network("LRCLIB 请求超时".into())),
            };
            (res, None, None)
        };

        let mut candidates: Vec<Lyrics> = Vec::new();
        let mut last_err: Option<LyricsError> = None;

        match lrc_res {
            Ok(Some(l)) => candidates.push(l),
            Ok(None) => {}
            Err(e) => {
                log::warn!("LRCLIB 拉取失败: {e}");
                last_err = Some(e);
            }
        }
        if let Some(res) = ne_res {
            match res {
                Ok(Some(l)) => candidates.push(l),
                Ok(None) => {}
                Err(e) => {
                    log::warn!("网易云歌词源拉取失败（已自动降级）: {e}");
                    if last_err.is_none() {
                        last_err = Some(e);
                    }
                }
            }
        }
        if let Some(res) = kg_res {
            match res {
                Ok(Some(l)) => candidates.push(l),
                Ok(None) => {}
                Err(e) => {
                    log::warn!("酷狗歌词源拉取失败（已自动降级）: {e}");
                    if last_err.is_none() {
                        last_err = Some(e);
                    }
                }
            }
        }

        let chosen = pick_best_lyrics(query, candidates);
        if let Some(mut lyrics) = chosen {
            if let (Some(a), Some(b)) = (query.duration_secs, lyrics.duration_secs) {
                if (a - b).abs() > 3.5 && lyrics.is_synced() {
                    lyrics.drop_timings();
                }
            }
            lyrics.recompute_flags();
            if let Some(store) = &self.store {
                store.put_lyrics(query, Some(&lyrics));
            }
            return Ok(Some(lyrics));
        }

        if let Some(err) = last_err {
            return Err(err);
        }

        if let Some(store) = &self.store {
            store.put_lyrics(query, None);
        }
        Ok(None)
    }
}

fn contains_cjk(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3040}'..='\u{30FF}').contains(&c))
}

fn score_lyrics(query: &TrackQuery, lyrics: &Lyrics) -> f64 {
    let mut score = 0.0;
    if lyrics.is_synced() {
        score += 100.0;
    } else if lyrics.plain.is_some() {
        score += 20.0;
    }
    if lyrics.has_word_timing {
        score += 25.0;
    }
    if lyrics.has_translation {
        score += 18.0;
    }
    if let (Some(a), Some(b)) = (query.duration_secs, lyrics.duration_secs) {
        let diff = (a - b).abs();
        if diff <= 3.0 {
            score += 30.0 - diff * 5.0;
        } else {
            score -= 60.0;
        }
    }
    let cjk = contains_cjk(&query.title) || contains_cjk(&query.artist);
    if cjk && (lyrics.source == "netease" || lyrics.source == "kugou") {
        score += 14.0;
    } else if !cjk && lyrics.source == "lrclib" {
        score += 10.0;
    }
    score
}

fn pick_best_lyrics(query: &TrackQuery, candidates: Vec<Lyrics>) -> Option<Lyrics> {
    candidates
        .into_iter()
        .max_by(|a, b| score_lyrics(query, a).total_cmp(&score_lyrics(query, b)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lrc::parse_lrc;
    use async_trait::async_trait;

    struct StubProvider {
        id: &'static str,
        result: Result<Option<Lyrics>, LyricsError>,
    }

    #[async_trait]
    impl LyricsProvider for StubProvider {
        fn id(&self) -> &'static str {
            self.id
        }
        async fn fetch(&self, query: &TrackQuery) -> Result<Option<Lyrics>, LyricsError> {
            let _ = query;
            self.result.clone()
        }
    }

    #[tokio::test]
    async fn falls_back_gracefully_and_prefers_bilingual_chinese_synced() {
        let mut ne_lyrics = Lyrics {
            synced: parse_lrc("[00:10.00]Hello\n[00:10.00]你好"),
            duration_secs: Some(210.0),
            source: "netease".into(),
            ..Default::default()
        };
        ne_lyrics.recompute_flags();

        let service = MultiSourceLyricsService::with_providers(
            Arc::new(StubProvider {
                id: "lrclib",
                result: Err(LyricsError::Network("timeout".into())),
            }),
            Arc::new(StubProvider {
                id: "netease",
                result: Ok(Some(ne_lyrics)),
            }),
            Some(Arc::new(LocalStore::open_in_memory().unwrap())),
            true,
        );

        let q = TrackQuery {
            title: "Hello".into(),
            artist: "Adele".into(),
            album: None,
            duration_secs: Some(210.5),
        };
        let hit = service.get(&q).await.unwrap().unwrap();
        assert_eq!(hit.source, "netease");
        assert!(hit.has_translation);
    }
}
