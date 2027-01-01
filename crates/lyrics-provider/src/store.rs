//! 本地 SQLite 持久化存储：歌词缓存、按音频设备保存偏移值及听歌识别历史。

use std::path::Path;
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::lrc::Lyrics;
use crate::normalize::normalize_text;
use crate::TrackQuery;

const MISS_TTL_SECS: i64 = 60;
/// 同一首歌在 5 分钟内重复识别时不重复刷写听歌历史。
const HISTORY_DEDUP_WINDOW_SECS: i64 = 300;

/// 歌词缓存查询状态。
pub enum CacheLookup {
    Hit(Lyrics),
    KnownMiss,
    Unknown,
}

/// 单条听歌识别历史记录。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryItem {
    pub id: i64,
    pub track_key: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub cover_url: Option<String>,
    pub duration_secs: Option<f64>,
    pub source: String,
    pub recognized_at: i64,
}

/// 写入听歌历史的参数。
#[derive(Clone, Debug)]
pub struct NewHistoryEntry {
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub cover_url: Option<String>,
    pub duration_secs: Option<f64>,
    pub source: String,
}

/// 按音频设备保存的手动偏移记录。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceOffsetRecord {
    pub device_id: String,
    pub device_name: String,
    pub offset_ms: i64,
    pub updated_at: i64,
}

pub struct LocalStore {
    conn: Mutex<Connection>,
}

impl LocalStore {
    pub fn open(db_path: &Path) -> Result<Self, String> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("创建数据目录失败: {e}"))?;
        }
        let conn = Connection::open(db_path).map_err(|e| format!("打开 SQLite 数据库失败: {e}"))?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    pub fn open_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory().map_err(|e| format!("创建内存 SQLite 失败: {e}"))?;
        Self::init_schema(&conn)?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn init_schema(conn: &Connection) -> Result<(), String> {
        conn.execute_batch(
            r#"
            PRAGMA journal_mode = WAL;
            PRAGMA synchronous = NORMAL;

            CREATE TABLE IF NOT EXISTS lyrics_cache (
                track_key TEXT PRIMARY KEY,
                lyrics_json TEXT,
                saved_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS device_offsets (
                device_id TEXT PRIMARY KEY,
                device_name TEXT NOT NULL,
                offset_ms INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS recognition_history (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                track_key TEXT NOT NULL,
                title TEXT NOT NULL,
                artist TEXT NOT NULL,
                album TEXT,
                cover_url TEXT,
                duration_secs REAL,
                source TEXT NOT NULL,
                recognized_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_history_time ON recognition_history(recognized_at DESC);
            "#,
        )
        .map_err(|e| format!("初始化 SQLite 表结构失败: {e}"))
    }

    pub fn track_cache_key(query: &TrackQuery) -> String {
        let mut hasher = Sha256::new();
        hasher.update(b"v3|");
        hasher.update(normalize_text(&query.artist).as_bytes());
        hasher.update(b"|");
        hasher.update(normalize_text(&query.title).as_bytes());
        for tag in crate::extract_version_tags(&query.title) {
            hasher.update(b"|tag:");
            hasher.update(tag.as_bytes());
        }
        if let Some(album) = query.album.as_deref().map(str::trim).filter(|a| !a.is_empty()) {
            hasher.update(b"|album:");
            hasher.update(album.to_lowercase().as_bytes());
        }
        if let Some(d) = query.duration_secs {
            let bucket = (d / 4.0).round() as i64;
            hasher.update(format!("|{bucket}").as_bytes());
        }
        hasher
            .finalize()
            .iter()
            .take(16)
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    pub fn get_lyrics(&self, query: &TrackQuery) -> CacheLookup {
        self.get_recording(query, None)
    }

    fn recording_key(query: &TrackQuery, id: Option<u64>) -> String {
        id.map(|n| format!("netease:{n}")).unwrap_or_else(|| Self::track_cache_key(query))
    }

    pub(crate) fn get_recording(&self, query: &TrackQuery, id: Option<u64>) -> CacheLookup {
        let key = Self::recording_key(query, id);
        let Ok(conn) = self.conn.lock() else {
            return CacheLookup::Unknown;
        };
        let row: Option<(Option<String>, i64)> = conn
            .query_row(
                "SELECT lyrics_json, saved_at FROM lyrics_cache WHERE track_key = ?1",
                params![key],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .unwrap_or(None);

        let Some((json_opt, saved_at)) = row else {
            return CacheLookup::Unknown;
        };
        match json_opt {
            Some(raw) => serde_json::from_str::<Lyrics>(&raw).ok()
                .filter(|l| l.is_synced() || unix_now() - saved_at < MISS_TTL_SECS)
                .map(CacheLookup::Hit)
                .unwrap_or(CacheLookup::Unknown),
            None => {
                if unix_now() - saved_at < MISS_TTL_SECS {
                    CacheLookup::KnownMiss
                } else {
                    CacheLookup::Unknown
                }
            }
        }
    }

    // 逐行歌词继续立即显示，超过一天才在后台尝试更新一次。
    pub(crate) fn claim_timing_refresh(&self, query: &TrackQuery, id: Option<u64>) -> bool {
        let key = Self::recording_key(query, id);
        let now = unix_now();
        self.conn.lock().ok().is_some_and(|conn| {
            conn.execute(
                "UPDATE lyrics_cache SET saved_at = ?1 WHERE track_key = ?2 AND saved_at < ?3 AND lyrics_json IS NOT NULL",
                params![now, key, now - 86400],
            ).is_ok_and(|count| count == 1)
        })
    }

    pub fn put_lyrics(&self, query: &TrackQuery, lyrics: Option<&Lyrics>) {
        self.put_recording(query, None, lyrics)
    }

    pub(crate) fn put_recording(&self, query: &TrackQuery, id: Option<u64>, lyrics: Option<&Lyrics>) {
        let key = Self::recording_key(query, id);
        let json_opt = lyrics.and_then(|l| serde_json::to_string(l).ok());
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO lyrics_cache (track_key, lyrics_json, saved_at) VALUES (?1, ?2, ?3)",
                params![key, json_opt, unix_now()],
            );
        }
    }

    pub fn clear_lyrics_cache(&self) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute("DELETE FROM lyrics_cache", []);
        }
    }

    /// 读取指定音频输出设备保存的手动偏移（毫秒），无记录时返回 0。
    pub fn get_device_offset_ms(&self, device_id: &str) -> i64 {
        let Ok(conn) = self.conn.lock() else {
            return 0;
        };
        conn.query_row(
            "SELECT offset_ms FROM device_offsets WHERE device_id = ?1",
            params![device_id],
            |r| r.get::<_, i64>(0),
        )
        .optional()
        .unwrap_or(None)
        .unwrap_or(0)
    }

    /// 按音频设备持久化保存手动偏移（毫秒，限制在 ±5000ms）。
    pub fn set_device_offset_ms(&self, device_id: &str, device_name: &str, offset_ms: i64) {
        let clamped = offset_ms.clamp(-5000, 5000);
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute(
                "INSERT OR REPLACE INTO device_offsets (device_id, device_name, offset_ms, updated_at) VALUES (?1, ?2, ?3, ?4)",
                params![device_id, device_name, clamped, unix_now()],
            );
        }
    }

    pub fn list_device_offsets(&self) -> Vec<DeviceOffsetRecord> {
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT device_id, device_name, offset_ms, updated_at FROM device_offsets ORDER BY updated_at DESC",
        ) else {
            return Vec::new();
        };
        stmt.query_map([], |r| {
            Ok(DeviceOffsetRecord {
                device_id: r.get(0)?,
                device_name: r.get(1)?,
                offset_ms: r.get(2)?,
                updated_at: r.get(3)?,
            })
        })
        .ok()
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    /// 记录识别历史（若最近一条相同曲目在 5 分钟内则仅更新识别时间与封面）。
    pub fn record_history(&self, entry: &NewHistoryEntry) {
        let key = format!(
            "{}\n{}",
            normalize_text(&entry.artist),
            normalize_text(&entry.title)
        );
        let now = unix_now();
        let Ok(conn) = self.conn.lock() else {
            return;
        };
        let recent: Option<(i64, String, i64)> = conn
            .query_row(
                "SELECT id, track_key, recognized_at FROM recognition_history ORDER BY id DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .unwrap_or(None);

        if let Some((last_id, last_key, last_ts)) = recent {
            if last_key == key && (now - last_ts).abs() <= HISTORY_DEDUP_WINDOW_SECS {
                let _ = conn.execute(
                    "UPDATE recognition_history SET recognized_at = ?1, cover_url = COALESCE(?2, cover_url) WHERE id = ?3",
                    params![now, entry.cover_url, last_id],
                );
                return;
            }
        }

        let _ = conn.execute(
            "INSERT INTO recognition_history (track_key, title, artist, album, cover_url, duration_secs, source, recognized_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                key,
                entry.title,
                entry.artist,
                entry.album,
                entry.cover_url,
                entry.duration_secs,
                entry.source,
                now
            ],
        );
    }

    pub fn list_history(&self, limit: usize) -> Vec<HistoryItem> {
        let Ok(conn) = self.conn.lock() else {
            return Vec::new();
        };
        let Ok(mut stmt) = conn.prepare(
            "SELECT id, track_key, title, artist, album, cover_url, duration_secs, source, recognized_at
             FROM recognition_history
             ORDER BY recognized_at DESC, id DESC
             LIMIT ?1",
        ) else {
            return Vec::new();
        };
        stmt.query_map(params![limit as i64], |r| {
            Ok(HistoryItem {
                id: r.get(0)?,
                track_key: r.get(1)?,
                title: r.get(2)?,
                artist: r.get(3)?,
                album: r.get(4)?,
                cover_url: r.get(5)?,
                duration_secs: r.get(6)?,
                source: r.get(7)?,
                recognized_at: r.get(8)?,
            })
        })
        .ok()
        .map(|rows| rows.filter_map(Result::ok).collect())
        .unwrap_or_default()
    }

    pub fn delete_history_item(&self, id: i64) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute("DELETE FROM recognition_history WHERE id = ?1", params![id]);
        }
    }

    pub fn clear_history(&self) {
        if let Ok(conn) = self.conn.lock() {
            let _ = conn.execute("DELETE FROM recognition_history", []);
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lrc::parse_lrc;

    #[test]
    fn revision_checks_same_title_has_distinct_recordings() {
        let key = |s: &str, a: &str| LocalStore::track_cache_key(&TrackQuery {
            title: s.into(), artist: "歌手".into(), album: Some(a.into()), duration_secs: Some(230.),
        });
        assert_ne!(key("同名歌 (国语版)", "专辑"), key("同名歌 (粤语版)", "专辑"));
        assert_ne!(key("同名歌", "第一张"), key("同名歌", "第二张"));
    }

    #[test]
    fn cached_timing_refresh_is_throttled_per_recording() {
        let store = LocalStore::open_in_memory().unwrap();
        let q = TrackQuery { title: "清晨".into(), artist: "演唱者".into(), album: None, duration_secs: None };
        let lyrics = Lyrics { synced: parse_lrc("[00:02.00]海风"), ..Default::default() };
        store.put_recording(&q, Some(88), Some(&lyrics));
        assert!(!store.claim_timing_refresh(&q, Some(88)));
        store.conn.lock().unwrap().execute("UPDATE lyrics_cache SET saved_at = 1", []).unwrap();
        assert!(!store.claim_timing_refresh(&q, Some(99)));
        assert!(store.claim_timing_refresh(&q, Some(88)));
        assert!(!store.claim_timing_refresh(&q, Some(88)));
        assert!(matches!(store.get_recording(&q, Some(88)), CacheLookup::Hit(_)));
    }

    #[test]
    fn retries_when_only_plain_lyrics_were_cached() {
        let store = LocalStore::open_in_memory().unwrap();
        let q = TrackQuery {
            title: "I Do".into(), artist: "Eason Chan".into(), album: None, duration_secs: None,
        };
        store.put_lyrics(&q, Some(&Lyrics { plain: Some("text".into()), ..Default::default() }));
        assert!(matches!(store.get_lyrics(&q), CacheLookup::Hit(_)));
        store.conn.lock().unwrap().execute("UPDATE lyrics_cache SET saved_at = 0", []).unwrap();
        assert!(matches!(store.get_lyrics(&q), CacheLookup::Unknown));
    }

    #[test]
    fn sqlite_persists_lyrics_device_offsets_and_deduped_history() {
        let store = LocalStore::open_in_memory().unwrap();
        let q = TrackQuery {
            title: "七里香".into(),
            artist: "周杰伦".into(),
            album: None,
            duration_secs: Some(299.0),
        };
        assert!(matches!(store.get_lyrics(&q), CacheLookup::Unknown));

        let mut lyrics = Lyrics {
            synced: parse_lrc("[00:12.00]窗外的麻雀"),
            source: "netease".into(),
            duration_secs: Some(299.0),
            ..Default::default()
        };
        lyrics.recompute_flags();
        store.put_lyrics(&q, Some(&lyrics));
        assert!(matches!(store.get_lyrics(&q), CacheLookup::Hit(ref l) if l.synced.len() == 1));

        store.set_device_offset_ms("bt-01", "AirPods Pro", 240);
        assert_eq!(store.get_device_offset_ms("bt-01"), 240);
        assert_eq!(store.get_device_offset_ms("wired-01"), 0);

        let entry = NewHistoryEntry {
            title: "七里香".into(),
            artist: "周杰伦".into(),
            album: Some("七里香".into()),
            cover_url: None,
            duration_secs: Some(299.0),
            source: "shazam".into(),
        };
        store.record_history(&entry);
        store.record_history(&entry);
        let hist = store.list_history(20);
        assert_eq!(hist.len(), 1);
        assert_eq!(hist[0].title, "七里香");
        store.clear_history();
        assert!(store.list_history(20).is_empty());
    }
}
