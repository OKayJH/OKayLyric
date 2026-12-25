//! 标准 LRC、增强逐字 LRC、网易云 YRC 逐字与双语翻译解析器。

use serde::{Deserialize, Serialize};

/// 逐字卡拉 OK 时间片段。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricWord {
    /// 单字/词开始时间（秒）。
    pub start: f64,
    /// 单字/词结束时间（秒）。
    pub end: f64,
    pub text: String,
}

/// 单行歌词结构（同时支持逐行、逐字与双语翻译）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricLine {
    /// 行起始时间（秒）。
    pub time: f64,
    /// 行结束时间（秒，来自 YRC 或下一行推导）。
    pub end_time: Option<f64>,
    pub text: String,
    /// 同步双语翻译文本（可选）。
    pub translation: Option<String>,
    /// 逐字时间轴列表；为空时界面平滑降级为逐行高亮。
    #[serde(default)]
    pub words: Vec<LyricWord>,
}

/// 完整歌词文档。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Lyrics {
    pub synced: Vec<LyricLine>,
    pub plain: Option<String>,
    pub instrumental: bool,
    pub has_word_timing: bool,
    pub has_translation: bool,
    pub duration_secs: Option<f64>,
    pub source: String,
}

impl Lyrics {
    pub fn is_synced(&self) -> bool {
        !self.synced.is_empty()
    }

    pub fn drop_timings(&mut self) {
        if self.plain.is_none() && self.is_synced() {
            self.plain = Some(
                self.synced
                    .iter()
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        self.synced.clear();
        self.has_word_timing = false;
    }

    /// 二分查找定位 `pos` 秒对应的当前歌词行下标。
    pub fn line_at(&self, pos: f64) -> Option<usize> {
        line_at(&self.synced, pos)
    }

    pub fn recompute_flags(&mut self) {
        self.has_word_timing = self.synced.iter().any(|l| !l.words.is_empty());
        self.has_translation = self
            .synced
            .iter()
            .any(|l| l.translation.as_deref().is_some_and(|t| !t.trim().is_empty()));
    }
}

/// 二分查找定位当前播放秒数 `pos` 对应的歌词行下标。
pub fn line_at(lines: &[LyricLine], pos: f64) -> Option<usize> {
    if lines.is_empty() {
        return None;
    }
    let idx = lines.partition_point(|l| l.time <= pos);
    idx.checked_sub(1)
}

/// 计算逐字歌词中当前播放时间 `pos` 对应的整行高亮比例 [0.0, 1.0]。
pub fn line_word_progress(line: &LyricLine, pos: f64) -> f64 {
    if line.words.is_empty() {
        return if pos >= line.time { 1.0 } else { 0.0 };
    }
    let total_chars: usize = line.words.iter().map(|w| w.text.chars().count()).sum();
    if total_chars == 0 {
        return 0.0;
    }
    let mut done = 0.0f64;
    for w in &line.words {
        let len = w.text.chars().count() as f64;
        if pos >= w.end {
            done += len;
        } else if pos > w.start {
            let span = (w.end - w.start).max(0.01);
            done += len * ((pos - w.start) / span).clamp(0.0, 1.0);
            break;
        } else {
            break;
        }
    }
    (done / total_chars as f64).clamp(0.0, 1.0)
}

/// 解析标准 LRC 与增强逐字 LRC：
/// 支持 `[mm:ss]`、`[mm:ss.xx]`、`[mm:ss.xxx]`、`[mm:ss:xx]`、单行多时间戳展开、
/// 乱序自动排序、`[offset:±ms]` 全局偏移、同时间戳双语自动合并与 `<mm:ss.xx>` 逐字标签。
pub fn parse_lrc(src: &str) -> Vec<LyricLine> {
    let mut global_offset = 0.0f64;
    let mut raw_entries: Vec<(f64, String, Vec<LyricWord>, usize)> = Vec::new();
    let mut seq = 0usize;

    for raw_line in src.lines() {
        let mut rest = raw_line.trim_start_matches('\u{feff}').trim();
        if rest.is_empty() {
            continue;
        }
        let mut timestamps = Vec::new();
        while let Some(after_open) = rest.strip_prefix('[') {
            let Some(close_idx) = after_open.find(']') else {
                break;
            };
            let tag = &after_open[..close_idx];
            if let Some(t) = parse_timestamp(tag) {
                timestamps.push(t);
            } else if let Some(val) = tag
                .strip_prefix("offset:")
                .or_else(|| tag.strip_prefix("OFFSET:"))
            {
                if let Ok(ms) = val.trim().parse::<f64>() {
                    global_offset = ms / 1000.0;
                }
            }
            rest = after_open[close_idx + 1..].trim_start();
        }
        if timestamps.is_empty() {
            continue;
        }

        let (plain_text, words) = parse_enhanced_words(rest);
        for t in timestamps {
            raw_entries.push((t, plain_text.clone(), words.clone(), seq));
            seq += 1;
        }
    }

    for entry in &mut raw_entries {
        entry.0 = (entry.0 - global_offset).max(0.0);
        for w in &mut entry.2 {
            w.start = (w.start - global_offset).max(0.0);
            w.end = (w.end - global_offset).max(w.start);
        }
    }

    raw_entries.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.3.cmp(&b.3)));

    // 合并完全相同时间戳的相邻双语行（仅当两行均非空且原行尚未有翻译）
    let mut out: Vec<LyricLine> = Vec::with_capacity(raw_entries.len());
    for (time, text, words, _) in raw_entries {
        let merged = if let Some(prev) = out.last_mut() {
            if (prev.time - time).abs() < 0.005
                && !prev.text.is_empty()
                && !text.is_empty()
                && prev.translation.is_none()
                && prev.text != text
            {
                prev.translation = Some(text.clone());
                true
            } else {
                false
            }
        } else {
            false
        };
        if !merged {
            out.push(LyricLine {
                time,
                end_time: None,
                text,
                translation: None,
                words,
            });
        }
    }

    fill_line_and_word_ends(&mut out);
    out
}

/// 解析网易云逐字 YRC 格式：`[startMs,durMs](wordStartMs,wordDurMs,0)字...`。
pub fn parse_yrc(src: &str) -> Vec<LyricLine> {
    let mut out = Vec::new();
    for raw in src.lines() {
        let line = raw.trim_start_matches('\u{feff}').trim();
        if !line.starts_with('[') {
            continue;
        }
        let Some(close) = line.find(']') else {
            continue;
        };
        let header = &line[1..close];
        let Some((start_s, dur_s)) = header.split_once(',') else {
            continue;
        };
        let Ok(line_start_ms) = start_s.trim().parse::<f64>() else {
            continue;
        };
        let Ok(line_dur_ms) = dur_s.trim().parse::<f64>() else {
            continue;
        };

        let body = &line[close + 1..];
        let mut words = Vec::new();
        let mut full_text = String::new();
        let mut cursor = body;

        while let Some(open_p) = cursor.find('(') {
            let after_open = &cursor[open_p + 1..];
            let Some(close_p) = after_open.find(')') else {
                break;
            };
            let meta = &after_open[..close_p];
            let rest = &after_open[close_p + 1..];
            let next_open = rest.find('(').unwrap_or(rest.len());
            let word_text = &rest[..next_open];
            cursor = &rest[next_open..];

            let parts: Vec<&str> = meta.split(',').collect();
            if parts.len() >= 2 {
                if let (Ok(ws), Ok(wd)) = (parts[0].trim().parse::<f64>(), parts[1].trim().parse::<f64>()) {
                    let start = (ws / 1000.0).max(0.0);
                    let end = ((ws + wd.max(10.0)) / 1000.0).max(start);
                    full_text.push_str(word_text);
                    if !word_text.is_empty() {
                        words.push(LyricWord {
                            start,
                            end,
                            text: word_text.to_string(),
                        });
                    }
                }
            }
        }

        let trimmed = full_text.trim().to_string();
        let start = (line_start_ms / 1000.0).max(0.0);
        let end = ((line_start_ms + line_dur_ms.max(0.0)) / 1000.0).max(start);
        out.push(LyricLine {
            time: start,
            end_time: Some(end),
            text: trimmed,
            translation: None,
            words,
        });
    }
    out.sort_by(|a, b| a.time.total_cmp(&b.time));
    out
}

/// 将独立的双语翻译 LRC 按时间戳（±650ms 最近邻优先未译行）合并进主歌词行，并自动复用同曲重复句译文。
pub fn merge_translation(main_lines: &mut [LyricLine], translation_lrc: &str) {
    let trans_lines = parse_lrc(translation_lrc);
    if trans_lines.is_empty() || main_lines.is_empty() {
        return;
    }
    for t_line in trans_lines {
        let text = t_line.text.trim();
        if text.is_empty() || text.starts_with("//") {
            continue;
        }
        // 放宽至 0.65 秒容差并优先匹配尚未有译文的最近主歌词行，兼容逐字 YRC 与翻译 LRC 轻微错拍
        let mut best_idx: Option<usize> = None;
        let mut best_score = f64::INFINITY;
        for (idx, m_line) in main_lines.iter().enumerate() {
            if m_line.text.trim().is_empty() {
                continue;
            }
            let diff = (m_line.time - t_line.time).abs();
            if diff <= 0.65 {
                let occupied_penalty = if m_line.translation.is_some() { 0.35 } else { 0.0 };
                let score = diff + occupied_penalty;
                if score < best_score {
                    best_score = score;
                    best_idx = Some(idx);
                }
            }
        }
        if let Some(idx) = best_idx {
            if main_lines[idx].text.trim() != text {
                main_lines[idx].translation = Some(text.to_string());
            }
        }
    }
    propagate_repeated_line_translations(main_lines);
}

/// 将同首歌中已有译文的歌词行复用到完全相同的重复副歌/重句上，消除同句部分有译部分空白。
pub fn propagate_repeated_line_translations(lines: &mut [LyricLine]) -> bool {
    let mut known: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for line in lines.iter() {
        let key = normalize_merge_key(&line.text);
        if key.is_empty() {
            continue;
        }
        if let Some(tr) = line.translation.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            known.entry(key).or_insert_with(|| tr.to_string());
        }
    }
    if known.is_empty() {
        return false;
    }
    let mut changed = false;
    for line in lines.iter_mut() {
        if line
            .translation
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
        {
            continue;
        }
        let key = normalize_merge_key(&line.text);
        if let Some(tr) = known.get(&key) {
            line.translation = Some(tr.clone());
            changed = true;
        }
    }
    changed
}

/// 当其他歌词源（如 LRCLIB/酷狗）胜出为主歌词但缺少译文时，从带译文的候选歌词（如网易云）按时间戳与正文借用译文。
pub fn merge_translations_from_donor(target: &mut [LyricLine], donor: &[LyricLine]) -> bool {
    if target.is_empty() || donor.is_empty() {
        return false;
    }
    let mut text_map: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for d in donor {
        let key = normalize_merge_key(&d.text);
        if let Some(tr) = d.translation.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            if !key.is_empty() {
                text_map.entry(key).or_insert_with(|| tr.to_string());
            }
        }
    }

    let mut changed = false;
    for t in target.iter_mut() {
        if t.text.trim().is_empty()
            || t.translation
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
        {
            continue;
        }
        let t_key = normalize_merge_key(&t.text);
        if let Some(tr) = text_map.get(&t_key) {
            if t.text.trim() != tr {
                t.translation = Some(tr.clone());
                changed = true;
                continue;
            }
        }
        let mut best_tr: Option<&str> = None;
        let mut best_diff = 0.75f64;
        for d in donor {
            let Some(tr) = d.translation.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
                continue;
            };
            let diff = (t.time - d.time).abs();
            if diff <= best_diff {
                best_diff = diff;
                best_tr = Some(tr);
            }
        }
        if let Some(tr) = best_tr {
            if t.text.trim() != tr {
                t.translation = Some(tr.to_string());
                changed = true;
            }
        }
    }
    if propagate_repeated_line_translations(target) {
        changed = true;
    }
    changed
}

fn normalize_merge_key(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn fill_line_and_word_ends(lines: &mut [LyricLine]) {
    for i in 0..lines.len() {
        let next_time = lines.get(i + 1).map(|l| l.time);
        if lines[i].end_time.is_none() {
            lines[i].end_time = next_time.or(Some(lines[i].time + 5.0));
        }
        let line_end = lines[i].end_time.unwrap_or(lines[i].time + 5.0);
        let word_count = lines[i].words.len();
        for w_idx in 0..word_count {
            let end_val = if w_idx + 1 < word_count {
                lines[i].words[w_idx + 1].start
            } else {
                line_end.max(lines[i].words[w_idx].start + 0.2)
            };
            lines[i].words[w_idx].end = end_val.max(lines[i].words[w_idx].start);
        }
    }
}

/// 解析 `<mm:ss.xx>` 增强型逐字标签；如无逐字标签则返回纯文本与空 `words`。
fn parse_enhanced_words(src: &str) -> (String, Vec<LyricWord>) {
    let mut plain = String::with_capacity(src.len());
    let mut words: Vec<LyricWord> = Vec::new();
    let mut current_start: Option<f64> = None;
    let mut current_chunk = String::new();
    let mut i = 0usize;
    let bytes = src.as_bytes();

    while i < bytes.len() {
        if bytes[i] == b'<' {
            if let Some(rel_close) = src[i + 1..].find('>') {
                let tag = &src[i + 1..i + 1 + rel_close];
                if let Some(ts) = parse_timestamp(tag) {
                    if let Some(prev_start) = current_start {
                        if !current_chunk.is_empty() {
                            words.push(LyricWord {
                                start: prev_start,
                                end: ts.max(prev_start),
                                text: std::mem::take(&mut current_chunk),
                            });
                        }
                    } else if !current_chunk.is_empty() {
                        current_chunk.clear();
                    }
                    current_start = Some(ts);
                    i += rel_close + 2;
                    continue;
                }
            }
        }
        let ch = src[i..].chars().next().unwrap();
        plain.push(ch);
        if current_start.is_some() {
            current_chunk.push(ch);
        }
        i += ch.len_utf8();
    }

    if let Some(prev_start) = current_start {
        if !current_chunk.is_empty() {
            words.push(LyricWord {
                start: prev_start,
                end: prev_start + 0.35,
                text: current_chunk,
            });
        }
    }

    (plain.trim().to_string(), words)
}

pub fn parse_timestamp(tag: &str) -> Option<f64> {
    let (m_str, rest) = tag.split_once(':')?;
    let minutes: u32 = m_str.trim().parse().ok()?;
    let (s_str, frac_str) = match rest.find(['.', ':']) {
        Some(idx) => (&rest[..idx], Some(&rest[idx + 1..])),
        None => (rest, None),
    };
    if s_str.is_empty() || !s_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let secs: u32 = s_str.parse().ok()?;
    let frac = match frac_str {
        Some(f) if !f.is_empty() && f.chars().all(|c| c.is_ascii_digit()) => {
            f.parse::<f64>().ok()? / 10f64.powi(f.len() as i32)
        }
        Some(_) => return None,
        None => 0.0,
    };
    Some(minutes as f64 * 60.0 + secs as f64 + frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_multi_tag_unsorted_millisecond_empty_and_offset_lrc() {
        let raw = "\u{feff}[ti:Test]\n[offset:+250]\n[00:30.00][00:10.500]Chorus line\n[00:20.15]Verse line\n[00:25:50]\n[01:02.125]Outro";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 5);
        assert!((lines[0].time - 10.25).abs() < 1e-6);
        assert_eq!(lines[0].text, "Chorus line");
        assert!((lines[1].time - 19.90).abs() < 1e-6);
        assert_eq!(lines[1].text, "Verse line");
        assert_eq!(lines[2].text, "");
        assert!((lines[2].time - 25.25).abs() < 1e-6);
        assert!((lines[3].time - 29.75).abs() < 1e-6);
        assert_eq!(lines[3].text, "Chorus line");
        assert!((lines[4].time - 61.875).abs() < 1e-6);

        assert_eq!(line_at(&lines, 5.0), None);
        assert_eq!(line_at(&lines, 10.25), Some(0));
        assert_eq!(line_at(&lines, 24.0), Some(1));
        assert_eq!(line_at(&lines, 99.0), Some(4));
    }

    #[test]
    fn parses_enhanced_word_lrc_and_yrc_with_bilingual_merge() {
        let elrc = "[00:01.00]<00:01.00>Hel<00:01.40>lo <00:01.80>world\n[00:01.00]你好世界\n[00:03.00]Next";
        let lines = parse_lrc(elrc);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].text, "Hello world");
        assert_eq!(lines[0].translation.as_deref(), Some("你好世界"));
        assert_eq!(lines[0].words.len(), 3);
        let prog = line_word_progress(&lines[0], 1.6);
        assert!(prog > 0.3 && prog < 0.7);

        let yrc = "[12000,3000](12000,1000,0)晴(13000,1000,0)天(14000,1000,0)啊";
        let mut y_lines = parse_yrc(yrc);
        assert_eq!(y_lines.len(), 1);
        assert_eq!(y_lines[0].text, "晴天啊");
        assert_eq!(y_lines[0].words.len(), 3);
        merge_translation(&mut y_lines, "[00:12.05]Sunny Day");
        assert_eq!(y_lines[0].translation.as_deref(), Some("Sunny Day"));
    }
}
