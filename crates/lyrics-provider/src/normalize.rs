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

/// 常见繁简音乐高频字归一化，减少港台繁体歌名/歌手名与简体歌词库失配。
fn simplify_common_cjk(c: char) -> char {
    match c {
        '愛' => '爱', '夢' => '梦', '風' => '风', '聽' => '听', '說' => '说',
        '時' => '时', '間' => '间', '紅' => '红', '藍' => '蓝', '歲' => '岁',
        '開' => '开', '關' => '关', '飛' => '飞', '雲' => '云', '誰' => '谁',
        '為' => '为', '對' => '对', '錯' => '错', '過' => '过', '來' => '来',
        '後' => '后', '裡' | '裏' => '里', '個' => '个', '這' => '这', '還' => '还',
        '讓' => '让', '從' => '从', '點' => '点', '燈' => '灯', '聲' => '声',
        '響' => '响', '傷' => '伤', '歡' => '欢', '樂' => '乐', '離' => '离',
        '別' => '别', '戀' => '恋', '憶' => '忆', '淚' => '泪', '願' => '愿',
        '終' => '终', '無' => '无', '盡' => '尽', '難' => '难', '書' => '书',
        '粵' => '粤', '東' => '东',
        '畫' => '画', '詩' => '诗', '國' => '国', '華' => '华', '語' => '语',
        '見' => '见', '親' => '亲', '寶' => '宝', '貝' => '贝', '氣' => '气',
        '電' => '电', '車' => '车', '門' => '门', '陽' => '阳', '陰' => '阴',
        '萬' => '万', '與' => '与', '長' => '长', '張' => '张', '陳' => '陈',
        '鄧' => '邓', '謝' => '谢', '劉' => '刘', '黃' => '黄', '楊' => '杨',
        '趙' => '赵', '許' => '许', '孫' => '孙', '蘇' => '苏', '葉' => '叶',
        '羅' => '罗', '傑' => '杰', '倫' => '伦', '輝' => '辉', '學' => '学',
        '榮' => '荣', '麗' => '丽', '鳳' => '凤', '龍' => '龙', '鳥' => '鸟',
        '魚' => '鱼', '馬' => '马', '島' => '岛', '灣' => '湾', '邊' => '边',
        '遠' => '远', '運' => '运', '動' => '动', '轉' => '转', '輕' => '轻',
        '靜' => '静', '獨' => '独', '擁' => '拥', '執' => '执', '殘' => '残',
        '煙' => '烟', '燒' => '烧', '溫' => '温', '滿' => '满', '濃' => '浓',
        '淺' => '浅', '滄' => '沧', '濤' => '涛', '潔' => '洁', '滅' => '灭',
        '靈' => '灵', '齊' => '齐', '顏' => '颜', '題' => '题', '類' => '类',
        '顧' => '顾', '顯' => '显', '飄' => '飘', '飲' => '饮', '飯' => '饭',
        '館' => '馆', '餘' => '余', '驅' => '驱', '驕' => '骄', '驗' => '验',
        '驚' => '惊', '體' => '体', '髮' | '發' => '发', '鬧' => '闹', '鬱' => '郁',
        '鮮' => '鲜', '鳴' => '鸣', '雙' => '双', '雜' => '杂', '雖' => '虽',
        '霧' => '雾', '鋼' => '钢', '節' => '节', '覺' => '觉', '處' => '处',
        '寫' => '写', '號' => '号', '問' => '问', '總' => '总', '當' => '当',
        '經' => '经', '結' => '结', '給' => '给', '線' => '线', '認' => '认',
        '話' => '话', '該' => '该', '請' => '请', '變' => '变', '買' => '买',
        '賣' => '卖', '贏' => '赢', '輸' => '输', '選' => '选', '錢' => '钱',
        '鏡' => '镜', '鐵' => '铁', '銀' => '银', '鐘' => '钟', '閉' => '闭',
        '閱' => '阅', '隊' => '队', '際' => '际', '隨' => '随', '隱' => '隐',
        '頭' => '头', '頁' => '页', '順' => '顺', '須' => '须', '預' => '预',
        '領' => '领', '顆' => '颗', '額' => '额', '嗎' => '吗', '麼' => '么',
        '廣' => '广', '廳' => '厅', '應' => '应', '慶' => '庆', '憂' => '忧',
        '懷' => '怀', '戲' => '戏', '戰' => '战', '戶' => '户', '擇' => '择',
        '擊' => '击', '擔' => '担', '據' => '据', '換' => '换', '擺' => '摆',
        '斷' => '断', '曉' => '晓', '會' => '会', '條' => '条', '極' => '极',
        '樓' => '楼', '樹' => '树', '橋' => '桥', '機' => '机', '歸' => '归',
        '決' => '决', '沒' => '没', '淨' => '净', '測' => '测', '準' => '准',
        '漢' => '汉', '漲' => '涨', '漸' => '渐', '熱' => '热', '爛' => '烂',
        '爭' => '争', '牆' => '墙', '現' => '现', '環' => '环', '異' => '异',
        '盤' => '盘', '眾' => '众', '著' => '着', '睜' => '睁', '確' => '确',
        '種' => '种', '稱' => '称', '積' => '积', '窮' => '穷', '競' => '竞',
        '筆' => '笔', '簡' => '简', '簽' => '签', '約' => '约', '純' => '纯',
        '紙' => '纸', '級' => '级', '紛' => '纷', '細' => '细', '組' => '组',
        '絕' => '绝', '統' => '统', '絲' => '丝', '綠' => '绿', '維' => '维',
        '網' => '网', '緊' => '紧', '編' => '编', '練' => '练', '續' => '续',
        '纏' => '缠', '罰' => '罚', '義' => '义', '習' => '习', '職' => '职',
        '聯' => '联', '勝' => '胜', '臉' => '脸', '舊' => '旧', '興' => '兴',
        '舉' => '举', '蓋' => '盖', '藝' => '艺', '藥' => '药', '蘋' => '苹',
        '蘭' => '兰', '蟲' => '虫', '螢' => '萤', '裝' => '装', '補' => '补',
        '製' => '制', '複' => '复', '觀' => '观', '規' => '规', '視' => '视',
        '覽' => '览', '計' => '计', '訊' => '讯', '討' => '讨', '記' => '记',
        '設' => '设', '訴' => '诉', '評' => '评', '詞' => '词', '試' => '试',
        '誠' => '诚', '詳' => '详', '誤' => '误', '課' => '课', '調' => '调',
        '談' => '谈', '論' => '论', '謎' => '谜', '講' => '讲', '證' => '证',
        '識' => '识', '譯' => '译', '議' => '议', '護' => '护', '讀' => '读',
        '讚' | '贊' => '赞', '負' => '负', '財' => '财', '責' => '责', '貨' => '货',
        '質' => '质', '費' => '费', '貼' => '贴', '貴' => '贵', '賞' => '赏',
        '賠' => '赔', '賴' => '赖', '贈' => '赠', '趕' => '赶', '跡' => '迹',
        '躍' => '跃', '軌' => '轨', '輪' => '轮', '軟' => '软', '載' => '载',
        '較' => '较', '輔' => '辅', '輩' => '辈', '輯' => '辑', '辭' => '辞',
        '達' => '达', '違' => '违', '連' => '连', '週' => '周', '進' => '进',
        '適' => '适', '遺' => '遗', '遙' => '遥', '鄰' => '邻', '鄭' => '郑',
        '醫' => '医', '釋' => '释', '針' => '针', '釣' => '钓', '鈴' => '铃',
        '銅' => '铜', '銘' => '铭', '銷' => '销', '鋒' => '锋', '錄' => '录',
        '錦' => '锦', '錫' => '锡', '鎖' => '锁', '鎮' => '镇', '鑒' => '鉴',
        '閃' => '闪', '閒' => '闲', '悶' => '闷', '聞' => '闻', '閣' => '阁',
        '闡' => '阐', '陣' => '阵', '階' => '阶', '陸' => '陆', '險' => '险',
        '隻' => '只', '雞' => '鸡', '韓' => '韩', '韻' => '韵', '頂' => '顶',
        '項' => '项', '頑' => '顽', '頓' => '顿', '頻' => '频', '顛' => '颠',
        '飾' => '饰', '飽' => '饱', '餅' => '饼', '養' => '养', '馳' => '驰',
        '駐' => '驻', '駕' => '驾', '駛' => '驶', '駝' => '驼', '騎' => '骑',
        '騙' => '骗', '騷' => '骚', '驟' => '骤', '魯' => '鲁', '鯨' => '鲸',
        '鴨' => '鸭', '鴻' => '鸿', '鵝' => '鹅', '鶴' => '鹤', '鷹' => '鹰',
        '鹽' => '盐', '麥' => '麦', '麵' => '面', '黨' => '党', '齒' => '齿',
        '齡' => '龄', '龜' => '龟',
        _ => c,
    }
}

pub fn has_cjk(text: &str) -> bool {
    text.chars().any(|c| {
        ('\u{4E00}'..='\u{9FFF}').contains(&c)
            || ('\u{3040}'..='\u{30FF}').contains(&c)
            || ('\u{AC00}'..='\u{D7AF}').contains(&c)
    })
}

/// 判断两组歌手名是否属于跨文字体系（如 Shazam 返回英文艺名 `Jay Chou` 对中文源 `周杰伦`）。
pub fn is_cross_script_artist_pair(a: &str, b: &str) -> bool {
    let na = normalize_text(a);
    let nb = normalize_text(b);
    if na.is_empty() || nb.is_empty() {
        return false;
    }
    let a_cjk = has_cjk(&na);
    let b_cjk = has_cjk(&nb);
    a_cjk != b_cjk
}

/// 标准化比较键：全半角统一、常见繁简归并、去括号修饰、去除 feat./ft. 尾缀与标点、小写折叠空格。
pub fn normalize_text(src: &str) -> String {
    let half = to_halfwidth_str(src);
    let stripped = strip_dash_qualifier(&strip_feat_suffix(&strip_brackets(&half)));
    let mut out = String::with_capacity(stripped.len());
    for raw_c in stripped.chars() {
        let c = simplify_common_cjk(raw_c);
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

/// 严格歌名匹配：防止短中文歌名（如「晴天」「爱」）前缀误命中完全不同的曲目（如「晴天娃娃」「爱你一万年」）。
pub fn title_matches(target: &str, candidate: &str) -> bool {
    let t = normalize_text(target);
    let c = normalize_text(candidate);
    if t.is_empty() || c.is_empty() {
        return false;
    }
    if t == c {
        return true;
    }
    let t_compact = t.replace(' ', "");
    let c_compact = c.replace(' ', "");
    if t_compact == c_compact {
        return true;
    }
    // 中文/日韩歌名仅允许精确相等（已自动剥离括号修饰与 - Live/- Remastered），禁止短前缀误匹配
    if has_cjk(&t) || has_cjk(&c) {
        return false;
    }
    // 纯英文/拉丁歌名仅在较长标题且词边界对齐时允许前缀扩展（如 "heat waves" 对 "heat waves bonus"）
    let (shorter, longer) = if t.len() <= c.len() { (&t, &c) } else { (&c, &t) };
    shorter.len() >= 5 && longer.starts_with(&format!("{shorter} "))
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
            if x == y
                || x.starts_with(&format!("{y} "))
                || y.starts_with(&format!("{x} "))
            {
                return true;
            }
            let min_len = if has_cjk(x) && has_cjk(y) { 2 } else { 4 };
            x.chars().count() >= min_len
                && y.chars().count() >= min_len
                && (x.contains(y) || y.contains(x))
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
    "piano",
    "guitar",
    "dj",
    "mashup",
    "karaoke",
    "现场",
    "伴奏",
    "翻唱",
    "纯音乐",
    "钢琴",
    "吉他",
    "童声",
    "原唱",
    "改编",
    "网友",
    "降调",
    "升调",
    "戏腔",
    "女声版",
    "男声版",
];

/// 提取歌名中包含的版本限定词（如 Live、Unplugged、Remix、现场、伴奏、钢琴、翻唱、童声）。
pub fn extract_version_tags(title: &str) -> Vec<&'static str> {
    let half: String = to_halfwidth_str(title)
        .chars()
        .map(simplify_common_cjk)
        .collect::<String>()
        .to_lowercase();
    let padded = format!(
        " {} ",
        half.chars()
            .map(|c| if c.is_alphanumeric() { c } else { ' ' })
            .collect::<String>()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut tags: Vec<_> = VERSION_KEYWORDS
        .iter()
        .copied()
        .filter(|kw| {
            if kw.is_ascii() {
                padded.contains(&format!(" {kw} "))
            } else {
                half.contains(kw)
            }
        })
        .collect();
    // 同名的不同语言录音常共用伴奏，保留括号和专辑中的语种提示。
    for word in padded.split_whitespace() {
        let tag = match word {
            "live版" => "live",
            "国" | "国语" | "国语版" | "mandarin" | "普通话" => "mandarin",
            "粤" | "粤语" | "粤语版" | "cantonese" | "广东话" => "cantonese",
            _ if word.contains("国语精选") => "mandarin",
            _ if word.contains("粤语精选") => "cantonese",
            _ => continue,
        };
        if !tags.contains(&tag) { tags.push(tag); }
    }
    tags
}

pub fn language(title: &str, album: Option<&str>) -> Option<&'static str> {
    [Some(title), album].into_iter().flatten().find_map(|s| {
        extract_version_tags(s).into_iter().find(|t| matches!(*t, "mandarin" | "cantonese"))
    })
}

pub(crate) fn recording_compatible(
    query: &crate::TrackQuery, title: &str, album: Option<&str>, duration: Option<f64>,
) -> bool {
    let ours = language(&query.title, query.album.as_deref());
    let theirs = language(title, album);
    if ours != theirs {
        // 未标语种的候选需要专辑或时长佐证，避免同名专辑间串用歌词。
        let same_album = query.album.as_deref().zip(album)
            .is_some_and(|(a,b)| !a.is_empty() && normalize_text(a) == normalize_text(b));
        if ours.is_some() && theirs.is_some()
            || !(same_album || query.duration_secs.zip(duration).is_some_and(|(a,b)| (a-b).abs() <= 1.)) {
            return false;
        }
    }
    if let Some(tag) = ours.or(theirs) {
        return version_compatible(&format!("{} ({tag})",query.title), query.duration_secs,
            &format!("{title} ({tag})"), duration);
    }
    version_compatible(&query.title,query.duration_secs,title,duration)
}

/// 判断候选歌词时间轴是否匹配当前曲目版本：
/// 1. 显式版本冲突（如原曲非翻唱/钢琴/童声/DJ/伴奏，但候选带有这些标签）一律拒绝；
/// 2. 双方均有总时长时，误差须在 3.5 秒内；无时长时要求版本标签完全一致。
pub fn version_compatible(
    track_title: &str,
    track_duration: Option<f64>,
    candidate_title: &str,
    candidate_duration: Option<f64>,
) -> bool {
    let ours = extract_version_tags(track_title);
    let theirs = extract_version_tags(candidate_title);

    // 翻唱/钢琴/童声/伴奏/纯音乐/改编等非原唱版本即使时长巧合接近也严禁误匹配
    const STRICT_VARIANT_TAGS: &[&str] = &[
        "cover", "instrumental", "piano", "guitar", "dj", "mashup", "karaoke",
        "伴奏", "翻唱", "纯音乐", "钢琴", "吉他", "童声", "原唱", "改编", "网友",
        "降调", "升调", "戏腔", "女声版", "男声版",
    ];
    for tag in STRICT_VARIANT_TAGS {
        if theirs.contains(tag) != ours.contains(tag) {
            return false;
        }
    }

    if (ours.contains(&"mandarin") && theirs.contains(&"cantonese"))
        || (ours.contains(&"cantonese") && theirs.contains(&"mandarin"))
        || (ours.contains(&"remix") != theirs.contains(&"remix"))
        || (theirs.iter().any(|t| matches!(*t, "live" | "现场"))
            && !ours.iter().any(|t| matches!(*t, "live" | "现场")))
    {
        return false;
    }
    if let (Some(a), Some(b)) = (track_duration, candidate_duration) {
        return (a - b).abs() <= 3.5;
    }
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
    fn revision_checks_language_markers_survive_title_cleanup() {
        for (a, b) in [("歌曲 (國)", "歌曲 (粵)"), ("歌曲（国语版）", "歌曲（廣東話）"),
                       ("歌曲 (Mandarin)", "歌曲 (Cantonese)")] {
            assert!(!version_compatible(a, Some(213.), b, Some(213.)));
        }
        assert!(extract_version_tags("国王和皇后").is_empty());
        assert!(!version_compatible("歌曲", Some(213.), "歌曲（Live版）", Some(213.)));
        let q = crate::TrackQuery { title:"歌曲".into(), artist:"歌手".into(),
            album:Some("专辑 (國)".into()), duration_secs:None };
        assert!(recording_compatible(&q,"歌曲 (国语版)",None,Some(213.)));
        assert!(!recording_compatible(&q,"歌曲",Some("专辑（粤）"),Some(213.)));
        assert!(!recording_compatible(&q,"歌曲",None,Some(213.)));
    }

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
        assert!(!version_compatible("孤勇者", Some(256.0), "孤勇者 (童声版)", Some(256.0)));
        assert!(!version_compatible("晴天", Some(269.0), "晴天 (原唱 周杰伦)", Some(270.0)));
        assert!(title_matches("愛在西元前", "爱在西元前"));
        assert!(!title_matches("晴天", "晴天娃娃"));
        assert!(!title_matches("爱", "爱你一万年"));
        assert!(is_cross_script_artist_pair("Jay Chou", "周杰伦"));
        assert!(!artists_overlap("Li", "Billie Eilish"));
    }
}
