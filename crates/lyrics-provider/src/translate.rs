//! 外语歌词全句简体中文自动补全翻译模块。
//!
//! 优先直连微软必应国内翻译接口（支持上下文批量神经网络翻译，国内免代理直达且直接返回简体中文），
//! 并内置后备翻译源；所有译文均经过规范简体中文转换并随歌词持久化缓存至本地 SQLite。

use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::Deserialize;

use crate::lrc::{propagate_repeated_line_translations, Lyrics};
use crate::zh::{contains_japanese_kana, to_simplified_chinese};

const BING_SESSION_TTL: Duration = Duration::from_secs(18 * 60);
const MAX_BATCH_LINES: usize = 24;
const MAX_BATCH_CHARS: usize = 1600;

/// 批量外语译中抽象接口（便于离线单元测试与多源切换）。
#[async_trait]
pub trait LyricsTranslator: Send + Sync {
    async fn translate_batch(&self, lines: &[String]) -> Result<Vec<String>, String>;
}

#[derive(Clone)]
struct BingSession {
    ig: String,
    iid: String,
    key: String,
    token: String,
    cookies: String,
    fetched_at: Instant,
    seq: u32,
}

#[derive(Deserialize)]
struct BingTranslateItem {
    #[serde(default)]
    translations: Vec<BingTranslationText>,
}

#[derive(Deserialize)]
struct BingTranslationText {
    #[serde(default)]
    text: String,
}

#[derive(Deserialize)]
struct MyMemoryResponse {
    #[serde(rename = "responseData")]
    response_data: Option<MyMemoryData>,
}

#[derive(Deserialize)]
struct MyMemoryData {
    #[serde(rename = "translatedText", default)]
    translated_text: String,
}

/// 跨端在线批量歌词翻译器：Bing CN 主源（免代理、上下文准确）+ 多源自动切换。
pub struct OnlineLyricsTranslator {
    http: reqwest::Client,
    bing_session: Mutex<Option<BingSession>>,
}

impl Default for OnlineLyricsTranslator {
    fn default() -> Self {
        Self::new()
    }
}

impl OnlineLyricsTranslator {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(8))
            .build()
            .expect("构建翻译 HTTP 客户端");
        Self {
            http,
            bing_session: Mutex::new(None),
        }
    }

    async fn acquire_bing_session(&self, force_refresh: bool) -> Result<BingSession, String> {
        if !force_refresh {
            if let Ok(mut guard) = self.bing_session.lock() {
                if let Some(sess) = guard.as_mut() {
                    if sess.fetched_at.elapsed() < BING_SESSION_TTL {
                        sess.seq = sess.seq.saturating_add(1);
                        return Ok(sess.clone());
                    }
                }
            }
        }

        let resp = self
            .http
            .get("https://cn.bing.com/translator")
            .header("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
            .send()
            .await
            .map_err(|e| format!("获取必应翻译会话失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("必应翻译会话状态异常: HTTP {}", resp.status()));
        }

        let cookies = resp
            .headers()
            .get_all(reqwest::header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .filter_map(|raw| raw.split(';').next())
            .map(str::trim)
            .filter(|pair| !pair.is_empty())
            .collect::<Vec<_>>()
            .join("; ");

        let html = resp
            .text()
            .await
            .map_err(|e| format!("读取必应翻译页面失败: {e}"))?;
        let ig = extract_between(&html, "IG:\"", "\"")
            .ok_or_else(|| "未能解析必应翻译 IG 标识".to_string())?;
        let iid = extract_between(&html, "data-iid=\"", "\"")
            .unwrap_or_else(|| "translator.5023".to_string());
        let (key, token) = extract_bing_abuse_params(&html)
            .ok_or_else(|| "未能解析必应翻译令牌".to_string())?;

        let sess = BingSession {
            ig,
            iid,
            key,
            token,
            cookies,
            fetched_at: Instant::now(),
            seq: 1,
        };
        if let Ok(mut guard) = self.bing_session.lock() {
            *guard = Some(sess.clone());
        }
        Ok(sess)
    }

    async fn translate_via_bing(&self, lines: &[String]) -> Result<Vec<String>, String> {
        let mut last_err = String::new();
        for attempt in 0..2 {
            let sess = self.acquire_bing_session(attempt > 0).await?;
            match self.call_bing_once(&sess, lines).await {
                Ok(out) => return Ok(out),
                Err(err) => {
                    last_err = err;
                }
            }
        }
        Err(last_err)
    }

    async fn call_bing_once(
        &self,
        sess: &BingSession,
        lines: &[String],
    ) -> Result<Vec<String>, String> {
        let joined = lines.join("\n");
        let url = format!(
            "https://cn.bing.com/ttranslatev3?isVertical=1&IG={}&IID={}.{}",
            sess.ig, sess.iid, sess.seq
        );
        let mut req = self
            .http
            .post(&url)
            .header("Referer", "https://cn.bing.com/translator")
            .header("Origin", "https://cn.bing.com")
            .form(&[
                ("fromLang", "auto-detect"),
                ("text", joined.as_str()),
                ("to", "zh-Hans"),
                ("token", sess.token.as_str()),
                ("key", sess.key.as_str()),
            ]);
        if !sess.cookies.is_empty() {
            req = req.header(reqwest::header::COOKIE, &sess.cookies);
        }

        let resp = req
            .send()
            .await
            .map_err(|e| format!("必应翻译请求失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("必应翻译响应异常: HTTP {}", resp.status()));
        }
        let body = resp
            .text()
            .await
            .map_err(|e| format!("读取必应翻译正文失败: {e}"))?;
        let parsed: Vec<BingTranslateItem> = serde_json::from_str(&body)
            .map_err(|e| format!("解析必应翻译结果失败: {e}"))?;
        let translated = parsed
            .first()
            .and_then(|item| item.translations.first())
            .map(|t| t.text.as_str())
            .ok_or_else(|| "必应翻译返回为空".to_string())?;

        let split: Vec<String> = translated
            .lines()
            .map(|s| to_simplified_chinese(s.trim()))
            .collect();
        if split.len() == lines.len() {
            return Ok(split);
        }

        // 若多行拼接被模型合并或拆分了换行，改用带行号标记重试一次以确保严格逐行对应
        let tagged = lines
            .iter()
            .enumerate()
            .map(|(i, s)| format!("[L{i}] {s}"))
            .collect::<Vec<_>>()
            .join("\n");
        let mut req2 = self
            .http
            .post(&url)
            .header("Referer", "https://cn.bing.com/translator")
            .header("Origin", "https://cn.bing.com")
            .form(&[
                ("fromLang", "auto-detect"),
                ("text", tagged.as_str()),
                ("to", "zh-Hans"),
                ("token", sess.token.as_str()),
                ("key", sess.key.as_str()),
            ]);
        if !sess.cookies.is_empty() {
            req2 = req2.header(reqwest::header::COOKIE, &sess.cookies);
        }
        let resp2 = req2
            .send()
            .await
            .map_err(|e| format!("必应标记重试失败: {e}"))?;
        if !resp2.status().is_success() {
            return Err(format!("必应标记重试异常: HTTP {}", resp2.status()));
        }
        let parsed2: Vec<BingTranslateItem> = resp2
            .json()
            .await
            .map_err(|e| format!("解析必应标记结果失败: {e}"))?;
        let translated2 = parsed2
            .first()
            .and_then(|item| item.translations.first())
            .map(|t| t.text.as_str())
            .unwrap_or("");
        parse_tagged_lines(translated2, lines.len())
            .ok_or_else(|| "必应翻译行数未能逐句对应".to_string())
    }

    async fn translate_via_clients5(&self, lines: &[String]) -> Result<Vec<String>, String> {
        let joined = lines.join("\n");
        let resp = self
            .http
            .get("https://clients5.google.com/translate_a/t")
            .query(&[
                ("client", "dict-chrome-ex"),
                ("sl", "auto"),
                ("tl", "zh-CN"),
                ("q", joined.as_str()),
            ])
            .send()
            .await
            .map_err(|e| format!("备用翻译请求失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("备用翻译返回异常: HTTP {}", resp.status()));
        }
        let val: serde_json::Value = resp
            .json()
            .await
            .map_err(|e| format!("解析备用翻译失败: {e}"))?;
        let text = extract_clients5_text(&val).ok_or_else(|| "备用翻译返回空内容".to_string())?;
        let split: Vec<String> = text
            .lines()
            .map(|s| to_simplified_chinese(s.trim()))
            .collect();
        if split.len() == lines.len() {
            Ok(split)
        } else {
            Err("备用翻译行数不一致".to_string())
        }
    }

    async fn translate_single_mymemory(&self, line: &str) -> Result<String, String> {
        let resp = self
            .http
            .get("https://api.mymemory.translated.net/get")
            .query(&[("q", line), ("langpair", "en|zh-CN")])
            .send()
            .await
            .map_err(|e| format!("MyMemory 请求失败: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("MyMemory 状态异常: HTTP {}", resp.status()));
        }
        let parsed: MyMemoryResponse = resp
            .json()
            .await
            .map_err(|e| format!("解析 MyMemory 失败: {e}"))?;
        let text = parsed
            .response_data
            .map(|d| to_simplified_chinese(d.translated_text.trim()))
            .unwrap_or_default();
        if text.is_empty() {
            Err("MyMemory 返回为空".to_string())
        } else {
            Ok(text)
        }
    }
}

#[async_trait]
impl LyricsTranslator for OnlineLyricsTranslator {
    async fn translate_batch(&self, lines: &[String]) -> Result<Vec<String>, String> {
        if lines.is_empty() {
            return Ok(Vec::new());
        }
        if let Ok(out) = self.translate_via_bing(lines).await {
            return Ok(out);
        }
        if let Ok(out) = self.translate_via_clients5(lines).await {
            return Ok(out);
        }
        if lines.len() <= 8 {
            let mut out = Vec::with_capacity(lines.len());
            for line in lines {
                out.push(self.translate_single_mymemory(line).await?);
            }
            return Ok(out);
        }
        Err("在线翻译服务暂时不可达".to_string())
    }
}

/// 判断整份同步歌词是否属于非中文外语歌曲且存在缺失译文的歌词行。
pub fn needs_foreign_translation(lyrics: &Lyrics) -> bool {
    if lyrics.synced.is_empty() || lyrics.instrumental {
        return false;
    }
    if is_predominantly_chinese_lyrics(lyrics) {
        return false;
    }
    lyrics.synced.iter().any(|l| {
        l.translation
            .as_deref()
            .is_none_or(|t| t.trim().is_empty())
            && is_translatable_foreign_line(&l.text)
    })
}

/// 为外语歌词补全全部缺失的简体中文译文（先复用同歌重复句，再按上下文分批翻译剩余缺失句）。
pub async fn fill_missing_translations(
    lyrics: &mut Lyrics,
    translator: &dyn LyricsTranslator,
) -> bool {
    if lyrics.synced.is_empty() || lyrics.instrumental {
        return false;
    }
    if is_predominantly_chinese_lyrics(lyrics) {
        return false;
    }

    let mut changed = propagate_repeated_line_translations(&mut lyrics.synced);

    // 收集全部仍缺译文的唯一外语行（保持原曲顺序以提供准确语境）
    let mut seen: HashSet<String> = HashSet::new();
    let mut unique_lines: Vec<String> = Vec::new();
    for line in &lyrics.synced {
        if line
            .translation
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
        {
            continue;
        }
        if !is_translatable_foreign_line(&line.text) {
            continue;
        }
        let key = normalize_line_key(&line.text);
        if seen.insert(key) {
            unique_lines.push(line.text.trim().to_string());
        }
    }

    if unique_lines.is_empty() {
        if changed {
            lyrics.recompute_flags();
        }
        return changed;
    }

    let mut translated_map: HashMap<String, String> = HashMap::new();
    let batches = split_batches(&unique_lines, MAX_BATCH_LINES, MAX_BATCH_CHARS);
    for batch in batches {
        match translator.translate_batch(&batch).await {
            Ok(results) if results.len() == batch.len() => {
                for (src, dst) in batch.iter().zip(results) {
                    let clean = to_simplified_chinese(dst.trim());
                    if !clean.is_empty() && clean != src.trim() {
                        translated_map.insert(normalize_line_key(src), clean);
                    }
                }
            }
            Ok(_) => {
                log::warn!("外语歌词批量翻译行数不匹配，已跳过本批");
            }
            Err(err) => {
                log::warn!("外语歌词自动补全翻译失败: {err}");
            }
        }
    }

    if !translated_map.is_empty() {
        for line in &mut lyrics.synced {
            if line
                .translation
                .as_deref()
                .is_some_and(|t| !t.trim().is_empty())
            {
                continue;
            }
            let key = normalize_line_key(&line.text);
            if let Some(tr) = translated_map.get(&key) {
                line.translation = Some(tr.clone());
                changed = true;
            }
        }
    }

    if changed {
        lyrics.recompute_flags();
    }
    changed
}

fn is_predominantly_chinese_lyrics(lyrics: &Lyrics) -> bool {
    let mut total_lyric_lines = 0usize;
    let mut chinese_lines = 0usize;
    let mut has_foreign_script = false;

    for line in &lyrics.synced {
        let trimmed = line.text.trim();
        if trimmed.is_empty() || is_credit_metadata_line(trimmed) {
            continue;
        }
        total_lyric_lines += 1;
        let has_kana = contains_japanese_kana(trimmed);
        let has_hangul = trimmed
            .chars()
            .any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c));
        if has_kana || has_hangul {
            has_foreign_script = true;
            continue;
        }
        let hanzi_count = trimmed
            .chars()
            .filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c))
            .count();
        let alpha_count = trimmed.chars().filter(|c| c.is_ascii_alphabetic()).count();
        if hanzi_count > 0 && hanzi_count * 2 >= alpha_count {
            chinese_lines += 1;
        }
    }

    if total_lyric_lines == 0 {
        return true;
    }
    if has_foreign_script {
        return false;
    }
    chinese_lines * 100 >= total_lyric_lines * 45
}

fn is_translatable_foreign_line(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_credit_metadata_line(trimmed) {
        return false;
    }
    let has_kana_or_hangul = contains_japanese_kana(trimmed)
        || trimmed
            .chars()
            .any(|c| ('\u{AC00}'..='\u{D7AF}').contains(&c));
    if has_kana_or_hangul {
        return true;
    }
    let alpha_count = trimmed
        .chars()
        .filter(|c| c.is_alphabetic() && !('\u{4E00}'..='\u{9FFF}').contains(c))
        .count();
    let hanzi_count = trimmed
        .chars()
        .filter(|c| ('\u{4E00}'..='\u{9FFF}').contains(c))
        .count();
    // 纯中文单句不翻译，至少含 2 个外文字母才翻译
    alpha_count >= 2 && hanzi_count == 0
}

fn is_credit_metadata_line(trimmed: &str) -> bool {
    let lower = trimmed.to_lowercase();
    const PREFIXES: &[&str] = &[
        "作词", "作曲", "编曲", "制作人", "混音", "母带", "录音", "监制", "出品",
        "词：", "曲：", "词:", "曲:", "lyricist", "composer", "arranger", "producer",
        "written by", "produced by", "mixed by",
    ];
    if PREFIXES.iter().any(|p| lower.starts_with(p)) {
        return true;
    }
    trimmed == "纯音乐，请欣赏" || lower == "instrumental" || trimmed.starts_with("♪")
}

pub(crate) fn normalize_line_key(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn split_batches(lines: &[String], max_lines: usize, max_chars: usize) -> Vec<Vec<String>> {
    let mut batches = Vec::new();
    let mut cur = Vec::new();
    let mut cur_chars = 0usize;
    for line in lines {
        let len = line.chars().count() + 1;
        if !cur.is_empty() && (cur.len() >= max_lines || cur_chars + len > max_chars) {
            batches.push(std::mem::take(&mut cur));
            cur_chars = 0;
        }
        cur.push(line.clone());
        cur_chars += len;
    }
    if !cur.is_empty() {
        batches.push(cur);
    }
    batches
}

fn extract_between(src: &str, start_pat: &str, end_pat: &str) -> Option<String> {
    let start = src.find(start_pat)? + start_pat.len();
    let rest = &src[start..];
    let end = rest.find(end_pat)?;
    Some(rest[..end].to_string())
}

fn extract_bing_abuse_params(html: &str) -> Option<(String, String)> {
    let marker = "params_AbusePreventionHelper";
    let pos = html.find(marker)?;
    let rest = &html[pos..];
    let lb = rest.find('[')?;
    let rb = rest[lb..].find(']')?;
    let inside = &rest[lb + 1..lb + rb];
    let mut parts = inside.split(',');
    let key = parts.next()?.trim().trim_matches('"').to_string();
    let token = parts.next()?.trim().trim_matches('"').to_string();
    if key.is_empty() || token.is_empty() {
        return None;
    }
    Some((key, token))
}

fn parse_tagged_lines(raw: &str, expected: usize) -> Option<Vec<String>> {
    let mut out = vec![String::new(); expected];
    let mut filled = 0usize;
    for line in raw.lines() {
        let trimmed = line.trim();
        let Some(after_open) = trimmed.strip_prefix("[L") else {
            continue;
        };
        let Some((num_str, rest)) = after_open.split_once(']') else {
            continue;
        };
        let Ok(idx) = num_str.trim().parse::<usize>() else {
            continue;
        };
        if idx < expected && out[idx].is_empty() {
            out[idx] = to_simplified_chinese(rest.trim());
            filled += 1;
        }
    }
    if filled == expected {
        Some(out)
    } else {
        None
    }
}

fn extract_clients5_text(val: &serde_json::Value) -> Option<String> {
    if let Some(arr) = val.as_array() {
        if let Some(first_str) = arr.first().and_then(|v| v.as_str()) {
            return Some(first_str.to_string());
        }
        if let Some(nested) = arr.first().and_then(|v| v.as_array()) {
            if let Some(s) = nested.first().and_then(|v| v.as_str()) {
                return Some(s.to_string());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lrc::parse_lrc;

    struct StubTranslator {
        dict: HashMap<String, String>,
    }

    #[async_trait]
    impl LyricsTranslator for StubTranslator {
        async fn translate_batch(&self, lines: &[String]) -> Result<Vec<String>, String> {
            Ok(lines
                .iter()
                .map(|l| {
                    self.dict
                        .get(l.as_str())
                        .cloned()
                        .unwrap_or_else(|| format!("译:{l}"))
                })
                .collect())
        }
    }

    #[tokio::test]
    async fn fills_all_missing_english_lines_and_reuses_repeated_chorus_in_simplified() {
        let mut lyrics = Lyrics {
            synced: parse_lrc(
                "[00:05.00]Don't worry 'bout nothing\n[00:05.00]別擔心任何事\n[00:10.00]Go on, go on, breathe in\n[00:15.00]Don't worry 'bout nothing\n[00:20.00]You are stronger than you know",
            ),
            source: "netease".to_string(),
            ..Default::default()
        };
        // 先转简体
        crate::zh::normalize_lyrics_to_simplified(&mut lyrics);

        let mut dict = HashMap::new();
        dict.insert(
            "Go on, go on, breathe in".to_string(),
            "繼續吧，深呼吸".to_string(),
        );
        dict.insert(
            "You are stronger than you know".to_string(),
            "你比自己想像的更堅強".to_string(),
        );
        let tr = StubTranslator { dict };

        let changed = fill_missing_translations(&mut lyrics, &tr).await;
        assert!(changed);
        assert!(lyrics.has_translation);
        assert_eq!(lyrics.synced[0].translation.as_deref(), Some("别担心任何事"));
        assert_eq!(lyrics.synced[1].translation.as_deref(), Some("继续吧，深呼吸"));
        assert_eq!(lyrics.synced[2].translation.as_deref(), Some("别担心任何事"));
        assert_eq!(
            lyrics.synced[3].translation.as_deref(),
            Some("你比自己想像的更坚强")
        );
    }

    #[tokio::test]
    async fn skips_auto_translation_for_chinese_songs() {
        let mut lyrics = Lyrics {
            synced: parse_lrc("[00:08.00]故事的小黄花\n[00:12.00]从出生那年就飘着"),
            source: "netease".to_string(),
            ..Default::default()
        };
        let tr = StubTranslator {
            dict: HashMap::new(),
        };
        let changed = fill_missing_translations(&mut lyrics, &tr).await;
        assert!(!changed);
        assert!(!lyrics.has_translation);
    }

    #[test]
    fn parses_bing_params_and_tagged_lines() {
        let sample = r#"var params_AbusePreventionHelper = [1798204986509,"AbCdEf123456",3600000];"#;
        let (k, t) = extract_bing_abuse_params(sample).unwrap();
        assert_eq!(k, "1798204986509");
        assert_eq!(t, "AbCdEf123456");

        let parsed = parse_tagged_lines("[L0] 第一句\n[L1] 第二句", 2).unwrap();
        assert_eq!(parsed, vec!["第一句".to_string(), "第二句".to_string()]);
    }
}
