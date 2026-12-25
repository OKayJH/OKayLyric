//! 词组级繁体中文转标准简体中文模块（纯 Rust 实现，兼容 Windows / Android / iOS）。

use zhconv::{zhconv, Variant};

use crate::lrc::Lyrics;

/// 判断文本是否包含假名（用于识别日文原词，避免误改日文原歌词汉字）。
pub fn contains_japanese_kana(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{3040}'..='\u{309F}').contains(&c) || ('\u{30A0}'..='\u{30FF}').contains(&c))
}

/// 判断文本是否包含 CJK 汉字。
pub fn contains_hanzi(text: &str) -> bool {
    text.chars()
        .any(|c| ('\u{4E00}'..='\u{9FFF}').contains(&c) || ('\u{3400}'..='\u{4DBF}').contains(&c))
}

/// 将任意含繁体字的中文字符串转为规范简体中文（仅做简繁字形与词组转换，不改动歌词原有词汇如「西元前」）。
pub fn to_simplified_chinese(text: &str) -> String {
    if !contains_hanzi(text) {
        return text.to_string();
    }
    zhconv(text, Variant::ZhHans)
}

/// 判断整份歌词正文是否以日文为主（避免含零星日文词句的中文歌曲被误跳过简繁转换）。
pub fn is_japanese_lyrics(lyrics: &Lyrics) -> bool {
    let mut kana_count = 0usize;
    let mut hanzi_count = 0usize;
    let mut count_str = |s: &str| {
        for ch in s.chars() {
            if ('\u{3040}'..='\u{309F}').contains(&ch)
                || ('\u{30A0}'..='\u{30FF}').contains(&ch)
            {
                kana_count += 1;
            } else if ('\u{4E00}'..='\u{9FFF}').contains(&ch)
                || ('\u{3400}'..='\u{4DBF}').contains(&ch)
            {
                hanzi_count += 1;
            }
        }
    };
    for line in &lyrics.synced {
        count_str(&line.text);
    }
    if lyrics.synced.is_empty() {
        if let Some(plain) = &lyrics.plain {
            count_str(plain);
        }
    }
    kana_count >= 4 && kana_count * 10 >= hanzi_count
}

/// 统一将中文歌词正文及所有双语中文译文转换为规范简体中文。
/// 日文歌曲保留原词假名与日文汉字，仅将其译文转为简体中文。
pub fn normalize_lyrics_to_simplified(lyrics: &mut Lyrics) {
    let keep_original_jp = is_japanese_lyrics(lyrics);
    for line in &mut lyrics.synced {
        if !keep_original_jp {
            if contains_hanzi(&line.text) {
                line.text = to_simplified_chinese(&line.text);
            }
            if !line.words.is_empty() && line.words.iter().any(|w| contains_hanzi(&w.text)) {
                let joined: String = line.words.iter().map(|w| w.text.as_str()).collect();
                let simplified_joined = to_simplified_chinese(&joined);
                let orig_chars = joined.chars().count();
                let simp_chars: Vec<char> = simplified_joined.chars().collect();
                if simp_chars.len() == orig_chars {
                    // 按整句词组转换后按原词字数切回，确保逐字高亮与整行文案完全一致
                    let mut cursor = 0usize;
                    for word in &mut line.words {
                        let wlen = word.text.chars().count();
                        word.text = simp_chars[cursor..cursor + wlen].iter().collect();
                        cursor += wlen;
                    }
                } else {
                    for word in &mut line.words {
                        if contains_hanzi(&word.text) {
                            word.text = to_simplified_chinese(&word.text);
                        }
                    }
                }
            }
        }
        if let Some(ref mut trans) = line.translation {
            if contains_hanzi(trans) {
                *trans = to_simplified_chinese(trans);
            }
        }
    }
    if !keep_original_jp {
        if let Some(ref mut plain) = lyrics.plain {
            if contains_hanzi(plain) {
                *plain = to_simplified_chinese(plain);
            }
        }
    }
    lyrics.recompute_flags();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lrc::{LyricLine, LyricWord};

    #[test]
    fn converts_traditional_chinese_lyrics_and_translations_accurately() {
        assert_eq!(to_simplified_chinese("愛在西元前，記憶裡的風聲"), "爱在西元前，记忆里的风声");
        assert_eq!(to_simplified_chinese("頭髮與發現，乾燥的天氣"), "头发与发现，干燥的天气");
        assert_eq!(to_simplified_chinese("Don't worry 'bout nothing"), "Don't worry 'bout nothing");

        let mut lyrics = Lyrics {
            synced: vec![
                LyricLine {
                    time: 10.0,
                    end_time: Some(14.0),
                    text: "聽見下雨的聲音".to_string(),
                    translation: None,
                    words: vec![
                        LyricWord { start: 10.0, end: 11.0, text: "聽見".to_string() },
                        LyricWord { start: 11.0, end: 14.0, text: "下雨的聲音".to_string() },
                    ],
                },
                LyricLine {
                    time: 14.0,
                    end_time: Some(18.0),
                    text: "Breathe in deeply".to_string(),
                    translation: Some("深深地吸一口氣，別擔心".to_string()),
                    words: Vec::new(),
                },
            ],
            plain: Some("聽見下雨的聲音".to_string()),
            source: "netease".to_string(),
            ..Default::default()
        };

        normalize_lyrics_to_simplified(&mut lyrics);
        assert_eq!(lyrics.synced[0].text, "听见下雨的声音");
        assert_eq!(lyrics.synced[0].words[0].text, "听见");
        assert_eq!(lyrics.synced[0].words[1].text, "下雨的声音");
        assert_eq!(lyrics.synced[1].text, "Breathe in deeply");
        assert_eq!(
            lyrics.synced[1].translation.as_deref(),
            Some("深深地吸一口气，别担心")
        );
        assert_eq!(lyrics.plain.as_deref(), Some("听见下雨的声音"));
    }

    #[test]
    fn preserves_japanese_original_while_simplifying_chinese_translation() {
        let mut lyrics = Lyrics {
            synced: vec![LyricLine {
                time: 5.0,
                end_time: Some(9.0),
                text: "夢ならばどれほどよかったでしょう".to_string(),
                translation: Some("如果這是一場夢該有多好".to_string()),
                words: Vec::new(),
            }],
            source: "netease".to_string(),
            ..Default::default()
        };
        normalize_lyrics_to_simplified(&mut lyrics);
        assert_eq!(lyrics.synced[0].text, "夢ならばどれほどよかったでしょう");
        assert_eq!(
            lyrics.synced[0].translation.as_deref(),
            Some("如果这是一场梦该有多好")
        );
    }
}
