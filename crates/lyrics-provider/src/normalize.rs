//! 歌名/歌手清洗、全半角归一化、版本标签提取与时长硬校验。

/// 将全角字符转换为半角字符，统一中英文标点与空格。
pub fn to_halfwidth_str(src: &str) -> String {
    src.chars()
        .map(|c| match c {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '【' => '[',
            '】' => ']',
            '—' | '–' => '-',
            _ => c,
        })
        .collect()
}

/// 标准化比较键：全半角统一、去括号修饰、去除 feat./ft. 尾缀与标点、小写折叠空格。
pub fn normalize_text(src: &str) -> String {
    let half = to_halfwidth_str(src);
    let stripped = strip_feat_suffix(&strip_brackets(&half));
    let mut out = String::with_capacity(stripped.len());
    for c in stripped.chars() {
        if c.is_alphanumeric() {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 清洗用于外部歌词搜索的歌名：去掉括号修饰、feat 尾缀与常见 `- Remastered`/`- Live` 后缀。
pub fn clean_title(raw: &str) -> String {
    let half = to_halfwidth_str(raw);
    let no_brackets = strip_brackets(&half);
    let no_feat = strip_feat_suffix(&no_brackets);
    let base = strip_dash_qualifier(&no_feat).trim().to_string();
    if base.is_empty() {
        half.trim().to_string()
    } else {
        base
    }
}

/// 清洗歌手名并提取主歌手列表（兼容中英文顿号、逗号、斜杠、feat.、ft.、&）。
pub fn split_artists(raw: &str) -> Vec<String> {
    let half = to_halfwidth_str(raw);
    let lower = half.to_lowercase();
    let replaced = lower
        .replace(" feat. ", ",")
        .replace(" feat ", ",")
        .replace(" ft. ", ",")
        .replace(" ft ", ",")
        .replace(" featuring ", ",")
        .replace(" x ", ",")
        .replace(['、', '，', '&', '/', ';', '+'], ",");

    replaced
        .split(',')
        .map(normalize_text)
        .filter(|s| !s.is_empty())
        .collect()
}

/// 判断两个歌手署名是否存在共同主歌手。
pub fn artists_overlap(a: &str, b: &str) -> bool {
    let list_a = split_artists(a);
    let list_b = split_artists(b);
    if list_a.is_empty() || list_b.is_empty() {
        return false;
    }
    list_a.iter().any(|x| {
        list_b.iter().any(|y| {
            x == y
                || x.starts_with(&format!("{y} "))
                || y.starts_with(&format!("{x} "))
                || (x.chars().count() >= 2 && y.chars().count() >= 2 && (x.contains(y) || y.contains(x)))
        })
    })
}

/// 时长硬校验：双方均有总时长时，误差必须小于 `max_diff_secs`（默认 3.0 秒）。
pub fn duration_within(track_dur: Option<f64>, candidate_dur: Option<f64>, max_diff_secs: f64) -> bool {
    match (track_dur, candidate_dur) {
        (Some(a), Some(b)) => (a - b).abs() <= max_diff_secs,
        _ => true,
    }
}

const VERSION_KEYWORDS: &[&str] = &[
    "live",
    "unplugged",
    "acoustic",
    "remix",
    "lofi",
    "lo fi",
    "slowed",
    "reverb",
    "sped up",
    "speed up",
    "cover",
    "instrumental",
    "dj",
    "mashup",
    "karaoke",
    "现场",
    "伴奏",
    "翻唱",
    "纯音乐",
];

/// 提取歌名中包含的版本限定词（如 Live、Unplugged、Remix、现场、伴奏）。
pub fn extract_version_tags(title: &str) -> Vec<&'static str> {
    let half = to_halfwidth_str(title).to_lowercase();
    let padded = format!(
        " {} ",
        half.chars()
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    );
    VERSION_KEYWORDS
        .iter()
        .copied()
        .filter(|kw| {
            if kw.is_ascii() {
                padded.contains(&format!(" {kw} "))
            } else {
                half.contains(kw)
            }
        })
        .collect()
}

/// 判断候选歌词时间轴是否匹配当前曲目版本：
/// - 若已知双方时长，优先以 3 秒误差作为硬门槛；
/// - 否则校验版本限定词（如 Live / Remix / 伴奏）是否一致。
pub fn version_compatible(
    track_title: &str,
    track_duration: Option<f64>,
    candidate_title: &str,
    candidate_duration: Option<f64>,
) -> bool {
    if let (Some(a), Some(b)) = (track_duration, candidate_duration) {
        return (a - b).abs() <= 3.0;
    }
    let ours = extract_version_tags(track_title);
    let theirs = extract_version_tags(candidate_title);
    ours.iter().all(|w| theirs.contains(w)) && theirs.iter().all(|w| ours.contains(w))
}

fn strip_brackets(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut depth = 0i32;
    for c in src.chars() {
        match c {
            '(' | '[' | '「' | '『' => depth += 1,
            ')' | ']' | '」' | '』' => depth = (depth - 1).max(0),
            _ if depth == 0 => out.push(c),
            _ => {}
        }
    }
    out
}

fn strip_feat_suffix(src: &str) -> String {
    let lower = src.to_lowercase();
    for marker in [" feat. ", " feat ", " ft. ", " ft ", " featuring "] {
        if let Some(idx) = lower.find(marker) {
            return src[..idx].to_string();
        }
    }
    src.to_string()
}

fn strip_dash_qualifier(src: &str) -> String {
    if let Some((head, tail)) = src.split_once(" - ") {
        let tl = tail.to_lowercase();
        let is_qualifier = [
            "remaster",
            "live",
            "version",
            "edit",
            "single",
            "mono",
            "stereo",
            "official",
            "mv",
            "acoustic",
            "unplugged",
            "remix",
            "伴奏",
            "现场",
            "纯音乐",
            "影视",
        ]
        .iter()
        .any(|k| tl.contains(k));
        if is_qualifier && !head.trim().is_empty() {
            return head.to_string();
        }
    }
    src.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_redundant_tags_and_fullwidth_forms() {
        assert_eq!(clean_title("晴天（Live 现场版）"), "晴天");
        assert_eq!(clean_title("Heat Waves (Remastered 2021) feat. iann dior"), "Heat Waves");
        assert_eq!(clean_title("Ｓｏｎｇ　Ｎａｍｅ - Official Video"), "Song Name");
        assert_eq!(clean_title("稻香 [伴奏]"), "稻香");
    }

    #[test]
    fn checks_artist_overlap_and_duration_tolerance() {
        assert!(artists_overlap("周杰伦、费玉清", "周杰伦 / 费玉清"));
        assert!(artists_overlap("Daft Punk feat. Pharrell Williams", "Daft Punk, Pharrell Williams"));
        assert!(!artists_overlap("陈奕迅", "林俊杰"));

        assert!(duration_within(Some(240.0), Some(242.5), 3.0));
        assert!(!duration_within(Some(240.0), Some(248.0), 3.0));
        assert!(!version_compatible("稻香 (Live)", None, "稻香", None));
        assert!(version_compatible("稻香 (Live)", Some(223.0), "稻香", Some(224.2)));
    }
}
