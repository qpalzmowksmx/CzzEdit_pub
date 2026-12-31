use czzedit_core::{clean_phrase, csv_safe, normalized};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

pub const DEFAULT_STOPWORDS: &[&str] = &[
    "진짜", "아니", "근데", "그냥", "오늘", "지금", "이거", "저거", "방송",
    "헉", "캬", "캬ㅑ", "ㄹㅇ", "ㄹㅇㅋㅋ", "ㄹㅇ이", "ㄹㅇ이가",
    "오", "오오", "ㅊㅊ", "엄", "네", "네네", "ㄲㅂ", "ㅗ", "우우", "어흐",
    "그건", "우리", "남자", "안녕", "하이", "바이",
];

fn is_filler_phrase(plain: &str) -> bool {
    matches!(
        plain,
        "헉" | "캬" | "캬ㅑ" | "ㄹㅇ" | "ㄹㅇㅋㅋ" | "ㄹㅇ이" | "ㄹㅇ이가"
            | "오" | "오오" | "ㅊㅊ" | "엄" | "네" | "네네" | "ㄲㅂ" | "ㅗ"
            | "우우" | "어흐" | "그건" | "우리" | "남자" | "안녕" | "하이" | "바이"
            | "진짜" | "아니" | "근데" | "그냥" | "오늘" | "지금" | "이거" | "저거" | "방송"
    )
}

/// Suppress 2-char stream greetings like `물하`, `패하`, `시하`, `포하`, `방바` from D3/D3T only.
/// NEVER drops these messages from volume (`n`, `u`) counting!
fn is_greeting_token(token: &str) -> bool {
    let trimmed = token.trim_matches(|c| matches!(c, ' ' | '!' | '?' | '.' | ',' | '~'));
    if matches!(trimmed, "안녕" | "하이" | "바이") {
        return true;
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() == 2
        && ('가'..='힣').contains(&chars[0])
        && matches!(chars[1], '하' | '바')
    {
        return true;
    }
    false
}

const KOREAN_PARTICLES: &[char] = &[
    '은', '는', '이', '가', '을', '를', '도', '만', '에', '의', '로', '와', '과', '야', '아',
];

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectConfig {
    pub sensitive: bool,
    pub adaptive_quiet: bool,
    pub reaction_delay_ms: i64,
    pub pre_roll_ms: i64,
    pub post_roll_ms: i64,
    pub ignored_phrases: Vec<String>,
    pub stopwords: Vec<String>,
}

impl Default for DetectConfig {
    fn default() -> Self {
        Self {
            sensitive: false,
            adaptive_quiet: true,
            reaction_delay_ms: 5_000,
            pre_roll_ms: 25_000,
            post_roll_ms: 20_000,
            ignored_phrases: vec!["ㅇㅇ".into(), "ㄱㄱ".into(), "ㅋㅋ".into()],
            stopwords: DEFAULT_STOPWORDS.iter().map(|s| s.to_string()).collect(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ChatEvent {
    pub seq: i64,
    pub event_id: Box<str>,
    pub time_ms: i64,
    pub author_id: Option<u32>,
    pub content: Box<str>,
}

#[derive(Default)]
pub struct AuthorInterner {
    map: HashMap<String, u32>,
    next_id: u32,
}

impl AuthorInterner {
    pub fn intern(&mut self, key: Option<&str>) -> Option<u32> {
        let raw = key?.trim();
        if raw.is_empty() {
            return None;
        }
        if let Some(&id) = self.map.get(raw) {
            return Some(id);
        }
        let id = self.next_id;
        self.next_id += 1;
        self.map.insert(raw.to_string(), id);
        Some(id)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReasonDetail {
    pub code: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub n: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub u: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_n: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub baseline_u: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ratio: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub z: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phrases: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_min_n: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_min_u: Option<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowStats {
    pub t: i64,
    pub n: usize,
    pub u: usize,
    pub ratio: Option<f64>,
    pub z: Option<f64>,
    pub baseline_n: Option<f64>,
    pub baseline_u: Option<f64>,
    pub baseline_ready: bool,
    pub valid: bool,
    pub quiet_adapted: bool,
    pub effective_min_n: usize,
    pub effective_min_u: usize,
    pub signals: Vec<String>,
    pub reaction_ratios: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NumericPeakStats {
    pub n: usize,
    pub u: usize,
    pub ratio: Option<f64>,
    pub z: Option<f64>,
    pub baseline_n: Option<f64>,
    pub baseline_u: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Marker {
    pub id: String,
    pub group_id: String,
    pub reaction_start_ms: i64,
    pub reaction_end_ms: i64,
    pub peak_ms: i64,
    pub clip_start_ms: i64,
    pub clip_end_ms: i64,
    pub signals: Vec<String>,
    pub reasons: Vec<String>,
    pub reason_summary: String,
    pub public_reason: String,
    pub reason_details: Vec<ReasonDetail>,
    pub peak_stats: NumericPeakStats,
    pub baseline_ready: bool,
    pub quiet_adapted: bool,
    pub evidence_ids: Vec<String>,
    pub partial_context: bool,
    #[serde(default = "default_tier_hold")]
    pub tier: String,
}

fn default_tier_hold() -> String {
    "hold".into()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnalyzeResult {
    pub markers: Vec<Marker>,
    pub windows: Vec<WindowStats>,
    pub duration_ms: i64,
    pub rules_version: String,
    pub time_basis: String,
}

fn laugh_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"ㅋ{2,}|ㅎ{2,}|[😂🤣]").unwrap())
}

fn surprise_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(와|헐|대박|미쳤다)|ㄷ{2,}").unwrap())
}

fn sadness_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"아깝다|아쉽다|ㅠ{2,}|ㅜ{2,}").unwrap())
}

fn emote_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{:([a-zA-Z0-9_가-힣]+):\}").unwrap())
}

fn url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"https?://\S+").unwrap())
}

fn jamo_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[ㅋㅎㅠㅜㄷ]+").unwrap())
}

fn is_pure_reaction(plain: &str) -> bool {
    if plain.is_empty() {
        return true;
    }
    if matches!(plain, "와" | "헐" | "대박" | "미쳤다" | "아깝다" | "아쉽다") {
        return true;
    }
    plain
        .chars()
        .all(|c| matches!(c, 'ㅋ' | 'ㅎ' | '😂' | '🤣'))
        || plain.chars().all(|c| c == 'ㄷ')
        || plain.chars().all(|c| c == 'ㅠ')
        || plain.chars().all(|c| c == 'ㅜ')
}

fn is_korean_word_boundary_match(text: &str, re: &Regex, words: &[&str]) -> bool {
    if re.is_match(text) {
        if text.contains("ㄷㄷ") {
            return true;
        }
        for w in words {
            for (idx, _) in text.match_indices(w) {
                let prev_hangul = text[..idx]
                    .chars()
                    .next_back()
                    .map(|c| ('가'..='힣').contains(&c))
                    .unwrap_or(false);
                let next_hangul = text[idx + w.len()..]
                    .chars()
                    .next()
                    .map(|c| ('가'..='힣').contains(&c))
                    .unwrap_or(false);
                if !prev_hangul && !next_hangul {
                    return true;
                }
            }
        }
        false
    } else {
        false
    }
}

/// DET-01: Extract deduplicated Chzzk emote names (`D6:<name>`).
pub fn extract_emotes(raw: &str) -> Vec<String> {
    let mut set = BTreeSet::new();
    for cap in emote_re().captures_iter(raw) {
        if let Some(m) = cap.get(1) {
            set.insert(m.as_str().to_lowercase());
        }
    }
    set.into_iter().collect()
}

/// DET-02: Extract low-memory core tokens (`D3T:<token>`) with 1-char Korean particle strip.
pub fn extract_core_tokens(raw: &str, stopwords: &HashSet<String>) -> Vec<String> {
    let no_emote = emote_re().replace_all(raw, " ");
    let no_url = url_re().replace_all(&no_emote, " ");
    let no_jamo = jamo_re().replace_all(&no_url, " ");
    let nfc: String = no_jamo.nfc().collect();
    let lower = nfc.to_lowercase();

    let mut out = BTreeSet::new();
    for part in lower.split(|c: char| !c.is_alphanumeric()) {
        let char_len = part.chars().count();
        if (2..=6).contains(&char_len)
            && !stopwords.contains(part)
            && !is_filler_phrase(part)
            && !is_greeting_token(part)
        {
            out.insert(part.to_string());
        }
        if char_len >= 3 {
            let mut chars = part.chars();
            let last = chars.next_back().unwrap();
            if KOREAN_PARTICLES.contains(&last) {
                let stem: String = chars.collect();
                let stem_len = stem.chars().count();
                if (2..=6).contains(&stem_len)
                    && !stopwords.contains(&stem)
                    && !is_filler_phrase(&stem)
                    && !is_greeting_token(&stem)
                {
                    out.insert(stem);
                }
            }
        }
    }
    out.into_iter().collect()
}

pub fn reaction_keys(raw: &str, norm: &str, stopwords: &HashSet<String>) -> Vec<String> {
    let mut keys = Vec::new();
    if laugh_re().is_match(norm) {
        keys.push("D1".to_string());
    }
    if is_korean_word_boundary_match(norm, surprise_re(), &["와", "헐", "대박", "미쳤다"]) {
        keys.push("D4:surprise".to_string());
    }
    if sadness_re().is_match(norm) {
        keys.push("D4:sadness".to_string());
    }
    let plain = norm.trim_matches(|c| matches!(c, ' ' | '!' | '?' | '.' | ',' | '~'));
    if !norm.is_empty()
        && !is_pure_reaction(plain)
        && !is_filler_phrase(plain)
        && !is_greeting_token(plain)
    {
        keys.push(format!("D3:{}", norm));
    }
    for emote in extract_emotes(raw) {
        keys.push(format!("D6:{}", emote));
    }
    for tok in extract_core_tokens(raw, stopwords) {
        keys.push(format!("D3T:{}", tok));
    }
    keys
}

fn rule_name(prefix: &str) -> &'static str {
    match prefix {
        "D1" => "웃음 증가",
        "D2" => "채팅 급증",
        "D3" => "집단 반복",
        "D3T" => "핵심 토큰 반복",
        "D4" => "감정 반응",
        "D5" => "참여자 급증",
        "D6" => "이모티콘 집중",
        _ => "반응 후보",
    }
}

fn emotion_label(code: &str) -> &str {
    match code {
        "surprise" => "놀람",
        "sadness" => "아쉬움",
        other => other,
    }
}

/// DET-04: Explain marker using each signal's strongest firing window stats.
/// Also returns a label-only `public_reason` strictly free of D3/D3T/D6 raw text.
pub fn explain_marker(
    signals: &[String],
    peak_stats: &NumericPeakStats,
    windows: &[&WindowStats],
    baseline_ready: bool,
    quiet_adapted: bool,
) -> (String, String, Vec<ReasonDetail>) {
    let mut parts = Vec::new();
    let mut public_labels = Vec::new();
    let mut details = Vec::new();

    let has = |code: &str| signals.iter().any(|s| s == code);

    if has("D2") {
        let best = windows
            .iter()
            .filter(|w| w.signals.iter().any(|s| s == "D2"))
            .max_by(|a, b| {
                a.ratio
                    .unwrap_or(0.0)
                    .partial_cmp(&b.ratio.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.n.cmp(&b.n))
            });
        let (ratio, n, bn, z) = if let Some(w) = best {
            (w.ratio, w.n, w.baseline_n, w.z)
        } else {
            (peak_stats.ratio, peak_stats.n, peak_stats.baseline_n, peak_stats.z)
        };
        let txt = match (ratio, bn) {
            (Some(r), Some(b)) => {
                let z_txt = z.map(|zv| format!(" · z={:.1}", zv)).unwrap_or_default();
                format!("채팅 급증 ({:.1}배 · {}건/기준 {}건{})", r, n, format_num(b), z_txt)
            }
            _ => format!("채팅 급증 ({}건)", n),
        };
        parts.push(txt);
        public_labels.push("채팅 급증".to_string());
        details.push(ReasonDetail {
            code: "D2".into(),
            label: "채팅 급증".into(),
            n: Some(n),
            u: None,
            baseline_n: bn,
            baseline_u: None,
            ratio,
            z,
            phrases: None,
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    if has("D5") {
        let best = windows
            .iter()
            .filter(|w| w.signals.iter().any(|s| s == "D5"))
            .max_by(|a, b| {
                let am = a.u as f64 / a.baseline_u.unwrap_or(3.0).max(3.0);
                let bm = b.u as f64 / b.baseline_u.unwrap_or(3.0).max(3.0);
                am.partial_cmp(&bm)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.u.cmp(&b.u))
            });
        let (u, bu) = if let Some(w) = best {
            (w.u, w.baseline_u)
        } else {
            (peak_stats.u, peak_stats.baseline_u)
        };
        let txt = match bu {
            Some(b) => {
                let mult = u as f64 / b.max(3.0);
                format!("참여자 급증 ({:.1}배 · {}명/기준 {}명)", mult, u, format_num(b))
            }
            None => format!("참여자 급증 ({}명)", u),
        };
        parts.push(txt);
        public_labels.push("참여자 급증".to_string());
        details.push(ReasonDetail {
            code: "D5".into(),
            label: "참여자 급증".into(),
            n: None,
            u: Some(u),
            baseline_n: None,
            baseline_u: bu,
            ratio: None,
            z: None,
            phrases: None,
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    let ratio_for = |code: &str| -> f64 {
        windows
            .iter()
            .filter(|w| w.signals.iter().any(|s| s == code))
            .filter_map(|w| w.reaction_ratios.get(code).copied())
            .fold(0.0_f64, f64::max)
    };

    if has("D1") {
        let r = ratio_for("D1");
        let pct = (r * 100.0).round() as i64;
        parts.push(if pct > 0 {
            format!("웃음 증가 (작성자 {}%)", pct)
        } else {
            "웃음 증가".into()
        });
        public_labels.push("웃음 증가".to_string());
        details.push(ReasonDetail {
            code: "D1".into(),
            label: "웃음 증가".into(),
            n: None,
            u: None,
            baseline_n: None,
            baseline_u: None,
            ratio: Some(r),
            z: None,
            phrases: None,
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    // D6 emotes
    let mut d6_keys: Vec<&String> = signals.iter().filter(|s| s.starts_with("D6:")).collect();
    d6_keys.sort_by(|a, b| {
        ratio_for(b)
            .partial_cmp(&ratio_for(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.cmp(b))
    });
    if !d6_keys.is_empty() {
        let top = d6_keys[0];
        let name = &top[3..];
        let pct = (ratio_for(top) * 100.0).round() as i64;
        parts.push(format!("이모티콘 집중 (':{}:' · 작성자 {}%)", name, pct));
        public_labels.push("이모티콘 집중".to_string());
        details.push(ReasonDetail {
            code: "D6".into(),
            label: "이모티콘 집중".into(),
            n: None,
            u: None,
            baseline_n: None,
            baseline_u: None,
            ratio: Some(ratio_for(top)),
            z: None,
            phrases: Some(d6_keys.iter().take(3).map(|k| format!(":{}:", &k[3..])).collect()),
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    // D3T core tokens
    let mut d3t_keys: Vec<&String> = signals.iter().filter(|s| s.starts_with("D3T:")).collect();
    d3t_keys.sort_by(|a, b| {
        ratio_for(b)
            .partial_cmp(&ratio_for(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.cmp(b))
    });
    if !d3t_keys.is_empty() {
        let shown: Vec<String> = d3t_keys
            .iter()
            .take(3)
            .map(|k| format!("'{}'", clean_phrase(&k[4..], 20)))
            .collect();
        let top_r = ratio_for(d3t_keys[0]);
        parts.push(format!("핵심 토큰 ({})", shown.join(", ")));
        public_labels.push("핵심 토큰 반복".to_string());
        details.push(ReasonDetail {
            code: "D3T".into(),
            label: "핵심 토큰 반복".into(),
            n: None,
            u: None,
            baseline_n: None,
            baseline_u: None,
            ratio: Some(top_r),
            z: None,
            phrases: Some(d3t_keys.iter().take(3).map(|k| clean_phrase(&k[4..], 20)).collect()),
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    // D3 exact phrases
    let mut d3_keys: Vec<&String> = signals.iter().filter(|s| s.starts_with("D3:")).collect();
    d3_keys.sort_by(|a, b| {
        ratio_for(b)
            .partial_cmp(&ratio_for(a))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.cmp(b))
    });
    if !d3_keys.is_empty() {
        let shown: Vec<String> = d3_keys
            .iter()
            .take(3)
            .map(|k| format!("'{}'", clean_phrase(&k[3..], 20)))
            .collect();
        let top_r = ratio_for(d3_keys[0]);
        let pct = (top_r * 100.0).round() as i64;
        let pct_txt = if pct > 0 { format!(" · 최대 {}%", pct) } else { String::new() };
        parts.push(format!("집단 반복 ({}{})", shown.join(", "), pct_txt));
        public_labels.push("집단 반복".to_string());
        details.push(ReasonDetail {
            code: "D3".into(),
            label: "집단 반복".into(),
            n: None,
            u: None,
            baseline_n: None,
            baseline_u: None,
            ratio: Some(top_r),
            z: None,
            phrases: Some(d3_keys.iter().take(3).map(|k| clean_phrase(&k[3..], 20)).collect()),
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    for key in signals.iter().filter(|s| s.starts_with("D4:")) {
        let emo = &key[3..];
        let label = emotion_label(emo);
        let r = ratio_for(key);
        let pct = (r * 100.0).round() as i64;
        parts.push(if pct > 0 {
            format!("감정 반응·{} ({}%)", label, pct)
        } else {
            format!("감정 반응·{}", label)
        });
        public_labels.push(format!("감정 반응·{}", label));
        details.push(ReasonDetail {
            code: key.clone(),
            label: format!("감정 반응·{}", label),
            n: None,
            u: None,
            baseline_n: None,
            baseline_u: None,
            ratio: Some(r),
            z: None,
            phrases: None,
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    if quiet_adapted {
        let q = windows.iter().find(|w| w.quiet_adapted);
        parts.push("저밀도 보정".into());
        public_labels.push("저밀도 보정".into());
        details.push(ReasonDetail {
            code: "QUIET".into(),
            label: "저밀도 보정".into(),
            n: None,
            u: None,
            baseline_n: None,
            baseline_u: None,
            ratio: None,
            z: None,
            phrases: None,
            effective_min_n: q.map(|w| w.effective_min_n),
            effective_min_u: q.map(|w| w.effective_min_u),
        });
    }
    if !baseline_ready {
        parts.push("기준 학습 중 임시 후보".into());
        details.push(ReasonDetail {
            code: "WARMUP".into(),
            label: "기준 학습 중 임시 후보".into(),
            n: None,
            u: None,
            baseline_n: None,
            baseline_u: None,
            ratio: None,
            z: None,
            phrases: None,
            effective_min_n: None,
            effective_min_u: None,
        });
    }

    let summary = if parts.is_empty() {
        "채팅 반응 후보".into()
    } else {
        csv_safe(&parts.join(" · "))
    };
    let pub_summary = if public_labels.is_empty() {
        "자동 탐지 후보".into()
    } else {
        public_labels.join(" · ")
    };
    (summary, pub_summary, details)
}

fn format_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 {
        format!("{}", v.round() as i64)
    } else {
        format!("{:.1}", v)
    }
}

fn median_f64(values: &mut [f64]) -> f64 {
    if values.is_empty() {
        return 0.0;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let mid = values.len() / 2;
    if values.len() % 2 == 1 {
        values[mid]
    } else {
        (values[mid - 1] + values[mid]) / 2.0
    }
}

struct BinStats {
    n: usize,
    u: usize,
    valid: bool,
    counts: HashMap<String, usize>,
}

struct ActiveGroup {
    start: i64,
    end: i64,
    group_id: String,
    windows: Vec<WindowStats>,
}

struct WindowEval {
    n: usize,
    u: usize,
    valid: bool,
    ids: Vec<String>,
    counts: HashMap<String, usize>,
    evidence: HashMap<String, Vec<String>>,
}

/// Low-memory rolling analyzer. Keeps only the last ~960s of events in RAM.
pub fn analyze_events(events: &[ChatEvent], end_ms: i64, config: &DetectConfig, gaps: &[(i64, i64)]) -> AnalyzeResult {
    let mut sorted_idx: Vec<usize> = (0..events.len())
        .filter(|&i| events[i].time_ms >= 0 && events[i].time_ms < end_ms)
        .collect();
    sorted_idx.sort_by_key(|&i| (events[i].time_ms, events[i].seq));

    let ignored: HashSet<String> = config.ignored_phrases.iter().map(|s| normalized(s)).collect();
    let stopwords: HashSet<String> = config.stopwords.iter().map(|s| normalized(s)).collect();
    let (base_min_n, base_min_u, base_min_reaction) = if config.sensitive {
        (6usize, 3usize, 3usize)
    } else {
        (15usize, 5usize, 5usize)
    };

    // Precompute non-overlapping 10s bins `[b, b+10000)` in one streaming pass over sorted_idx!
    let mut bins: HashMap<i64, BinStats> = HashMap::new();
    let mut bin_idx = 0usize;
    let total_bins = ((end_ms.max(0)) / 10_000) + 1;
    let mut b_ptr = 0usize;
    for b in 0..total_bins {
        let lo = b * 10_000;
        let hi = lo + 10_000;
        let invalid_gap = gaps.iter().any(|&(a, g)| lo < g && hi > a);
        let mut counts_per_author: HashMap<u32, usize> = HashMap::new();
        let mut authors: HashSet<u32> = HashSet::new();
        let mut reaction_authors: HashMap<String, HashSet<u32>> = HashMap::new();
        let mut n = 0usize;
        let mut invalid = invalid_gap;

        while b_ptr < sorted_idx.len() && events[sorted_idx[b_ptr]].time_ms < lo {
            b_ptr += 1;
        }
        let mut p = b_ptr;
        while p < sorted_idx.len() && events[sorted_idx[p]].time_ms < hi {
            let ev = &events[sorted_idx[p]];
            let norm = normalized(&ev.content);
            if !norm.is_empty() && !ignored.contains(&norm) && !norm.starts_with(['!', '/']) {
                if let Some(aid) = ev.author_id {
                    let c = counts_per_author.entry(aid).or_insert(0);
                    *c += 1;
                    if *c <= 3 {
                        n += 1;
                        authors.insert(aid);
                        for key in reaction_keys(&ev.content, &norm, &stopwords) {
                            reaction_authors.entry(key).or_default().insert(aid);
                        }
                    }
                } else {
                    invalid = true;
                }
            }
            p += 1;
        }
        b_ptr = p;
        let counts = reaction_authors
            .into_iter()
            .map(|(k, v)| (k, v.len()))
            .collect();
        bins.insert(
            lo,
            BinStats {
                n,
                u: authors.len(),
                valid: !invalid,
                counts,
            },
        );
        bin_idx += 1;
        let _ = bin_idx;
    }

    let mut evaluations: Vec<i64> = (10_000..=end_ms).step_by(5_000).collect();
    if end_ms >= 10_000 && evaluations.last().copied() != Some(end_ms) {
        evaluations.push(end_ms);
    }

    let mut markers = Vec::new();
    let mut windows = Vec::new();
    let mut ev_lo = 0usize;
    let mut ev_hi = 0usize;
    let mut active: Option<ActiveGroup> = None;
    let mut previous: Option<WindowStats> = None;
    let mut serial = 0usize;
    let mut ev_by_time: VecDeque<(usize, String)> = VecDeque::new();
    let mut pending_evidence: HashMap<String, Vec<String>> = HashMap::new();

    for &t in &evaluations {
        let win_lo = t - 10_000;
        let win_hi = t;
        while ev_hi < sorted_idx.len() && events[sorted_idx[ev_hi]].time_ms < win_hi {
            ev_hi += 1;
        }
        while ev_lo < ev_hi && events[sorted_idx[ev_lo]].time_ms < win_lo {
            ev_lo += 1;
        }
        let current = eval_slice(
            events,
            &sorted_idx[ev_lo..ev_hi],
            win_lo,
            win_hi,
            gaps,
            &ignored,
            &stopwords,
        );

        let first = (((t - 940_000) as f64) / 10_000.0).ceil() as i64 * 10_000;
        let first = first.max(0);
        let last = (((t - 40_000) as f64) / 10_000.0).floor() as i64 * 10_000;
        let mut hist_ns = Vec::new();
        let mut hist_us = Vec::new();
        let mut denom = 0usize;
        let mut hist_counts: HashMap<&str, usize> = HashMap::new();
        let mut b = first;
        while b < last {
            if let Some(bs) = bins.get(&b) {
                if bs.valid {
                    hist_ns.push(bs.n as f64);
                    hist_us.push(bs.u as f64);
                    denom += bs.u;
                    for (k, &v) in &bs.counts {
                        *hist_counts.entry(k.as_str()).or_insert(0) += v;
                    }
                }
            }
            b += 10_000;
        }
        let ready = hist_ns.len() >= 18;
        let baseline_n = if ready {
            Some(median_f64(&mut hist_ns.clone()))
        } else {
            None
        };
        let baseline_u = if ready {
            Some(median_f64(&mut hist_us.clone()))
        } else {
            None
        };
        let ratio = baseline_n.map(|bn| current.n as f64 / bn.max(3.0));
        let mad = baseline_n.map(|bn| {
            let mut devs: Vec<f64> = hist_ns.iter().map(|v| (v - bn).abs()).collect();
            median_f64(&mut devs)
        });
        let z = match (baseline_n, mad) {
            (Some(bn), Some(m)) => {
                let scale = (1.4826 * m).max((bn + 1.0).sqrt()).max(1.0);
                Some((current.n as f64 - bn) / scale)
            }
            _ => None,
        };

        // DET-03: ADAPT-01 quiet-hour relaxation
        let mut eff_min_n = base_min_n;
        let mut eff_min_u = base_min_u;
        let mut eff_min_reaction = base_min_reaction;
        let mut quiet_adapted = false;
        if !config.sensitive && config.adaptive_quiet && ready {
            if let (Some(bn), Some(bu)) = (baseline_n, baseline_u) {
                if bn < 8.0 {
                    let qn = ((bn * 2.5).ceil() as usize).clamp(8, base_min_n);
                    let qu = ((bu * 2.0).ceil() as usize).clamp(4, base_min_u);
                    let qr = ((bu * 0.6).ceil() as usize).clamp(3, base_min_reaction);
                    if qn < base_min_n || qu < base_min_u || qr < base_min_reaction {
                        eff_min_n = qn;
                        eff_min_u = qu;
                        eff_min_reaction = qr;
                        quiet_adapted = true;
                    }
                }
            }
        }

        let mut signals = BTreeSet::new();
        let mut ev_ids = BTreeSet::new();
        let mut reaction_ratios = BTreeMap::new();

        if current.valid && current.n >= eff_min_n && current.u >= eff_min_u {
            let mut d2_fired = false;
            if ready {
                let (r_val, z_val) = (ratio.unwrap_or(0.0), z.unwrap_or(0.0));
                let (r_req, z_req) = if quiet_adapted { (4.0, 3.5) } else { (3.0, 3.0) };
                if r_val >= r_req && z_val >= z_req {
                    signals.insert("D2".to_string());
                    ev_ids.extend(current.ids.iter().cloned());
                    d2_fired = true;
                }
                // ADAPT-01 guard: under quiet adaptation, D5 requires D2 to prevent single-signal spam.
                let d5_allowed = !quiet_adapted || d2_fired;
                if d5_allowed {
                    if let Some(bu) = baseline_u {
                        if current.u >= 8 && (current.u as f64 / bu.max(3.0)) >= 3.0 {
                            signals.insert("D5".to_string());
                            ev_ids.extend(current.ids.iter().cloned());
                        }
                    }
                }
            }
            for (key, &count) in &current.counts {
                let proportion = count as f64 / current.u as f64;
                let threshold = if key.starts_with("D6:") {
                    0.25
                } else if key.starts_with("D4:") {
                    0.30
                } else {
                    0.35
                };
                let hist_prop = if denom > 0 {
                    (*hist_counts.get(key.as_str()).unwrap_or(&0) as f64) / denom as f64
                } else {
                    0.0
                };
                let increased = !ready || (proportion - hist_prop >= 0.15 - 1e-12);
                if count >= eff_min_reaction && proportion >= threshold && increased {
                    signals.insert(key.clone());
                    if let Some(list) = current.evidence.get(key) {
                        ev_ids.extend(list.iter().cloned());
                    }
                    reaction_ratios.insert(key.clone(), proportion);
                }
            }
        }

        let sig_vec: Vec<String> = signals.into_iter().collect();
        let w_stats = WindowStats {
            t,
            n: current.n,
            u: current.u,
            ratio,
            z,
            baseline_n,
            baseline_u,
            baseline_ready: ready,
            valid: current.valid,
            quiet_adapted,
            effective_min_n: eff_min_n,
            effective_min_u: eff_min_u,
            signals: sig_vec.clone(),
            reaction_ratios,
        };
        if !ev_ids.is_empty() {
            pending_evidence.insert(format!("{}", t), ev_ids.into_iter().collect());
        }
        let strong = ready
            && current.valid
            && current.n >= 30
            && current.u >= 10
            && ratio.unwrap_or(0.0) >= 5.0
            && z.unwrap_or(0.0) >= 5.0;

        // Grouping / splitting matching v0.4 CandidateState
        let consecutive = previous
            .as_ref()
            .map(|prev| {
                prev.valid
                    && w_stats
                        .signals
                        .iter()
                        .any(|s| prev.signals.contains(s))
            })
            .unwrap_or(false);

        if !w_stats.valid {
            if let Some(grp) = active.take() {
                if let Some(m) = build_marker(&grp, end_ms, None, true, config, &pending_evidence, &mut serial) {
                    markers.push(m);
                }
            }
            previous = None;
            windows.push(w_stats);
            continue;
        }

        if let Some(grp) = active.as_mut() {
            if !w_stats.signals.is_empty() && t - 10_000 - grp.end <= 20_000 {
                grp.end = t;
                grp.windows.push(w_stats.clone());
            } else if !w_stats.signals.is_empty() && (strong || consecutive) {
                let old = active.take().unwrap();
                if let Some(m) = build_marker(&old, end_ms, None, false, config, &pending_evidence, &mut serial) {
                    markers.push(m);
                }
                let start = if consecutive {
                    (previous.as_ref().unwrap().t - 10_000).max(0)
                } else {
                    (t - 10_000).max(0)
                };
                let mut ws = Vec::new();
                if consecutive {
                    ws.push(previous.clone().unwrap());
                }
                ws.push(w_stats.clone());
                active = Some(ActiveGroup {
                    start,
                    end: t,
                    group_id: format!("g{}", start),
                    windows: ws,
                });
            }
        } else if !w_stats.signals.is_empty() && (strong || consecutive) {
            let start = if consecutive {
                (previous.as_ref().unwrap().t - 10_000).max(0)
            } else {
                (t - 10_000).max(0)
            };
            let mut ws = Vec::new();
            if consecutive {
                ws.push(previous.clone().unwrap());
            }
            ws.push(w_stats.clone());
            active = Some(ActiveGroup {
                start,
                end: t,
                group_id: format!("g{}", start),
                windows: ws,
            });
        }

        if let Some(grp) = active.as_mut() {
            while grp.end - grp.start > 180_000 {
                let boundary = grp.start + 180_000;
                if let Some(m) =
                    build_marker(grp, end_ms, Some(boundary), false, config, &pending_evidence, &mut serial)
                {
                    markers.push(m);
                }
                grp.start = boundary;
                grp.windows.retain(|w| w.t > boundary);
            }
            if t >= grp.end + 30_000.max(config.post_roll_ms) {
                let finished = active.take().unwrap();
                if let Some(m) =
                    build_marker(&finished, end_ms, None, false, config, &pending_evidence, &mut serial)
                {
                    markers.push(m);
                }
            }
        }

        // Prune old evidence cache
        ev_by_time.push_back((t as usize, format!("{}", t)));
        while let Some(&(ts, _)) = ev_by_time.front() {
            if (ts as i64) + 300_000 < t {
                if let Some((_, key)) = ev_by_time.pop_front() {
                    pending_evidence.remove(&key);
                }
            } else {
                break;
            }
        }

        previous = Some(w_stats.clone());
        windows.push(w_stats);
    }

    if let Some(grp) = active.take() {
        if let Some(m) = build_marker(&grp, end_ms, None, true, config, &pending_evidence, &mut serial) {
            markers.push(m);
        }
    }

    // Coalesce consecutive bursts separated by <= 60s (max merged duration 180s)
    // and apply noise gates when !sensitive.
    let markers = coalesce_and_filter_markers(markers, end_ms, config);

    AnalyzeResult {
        markers,
        windows,
        duration_ms: end_ms,
        rules_version: "0.5.2-rs".into(),
        time_basis: "video_position".into(),
    }
}

struct PreparsedEvent {
    time_ms: i64,
    author_id: Option<u32>,
    event_id: Box<str>,
    keys: Option<Vec<String>>,
}

fn preparse_event(
    ev: &ChatEvent,
    ignored: &HashSet<String>,
    stopwords: &HashSet<String>,
) -> PreparsedEvent {
    let norm = normalized(&ev.content);
    let keys = if norm.is_empty() || ignored.contains(&norm) || norm.starts_with(['!', '/']) {
        None
    } else {
        Some(reaction_keys(&ev.content, &norm, stopwords))
    };
    PreparsedEvent {
        time_ms: ev.time_ms,
        author_id: ev.author_id,
        event_id: ev.event_id.clone(),
        keys,
    }
}

struct EvalScratch {
    per_author: HashMap<u32, usize>,
    authors: HashSet<u32>,
    reactions: HashMap<String, HashSet<u32>>,
    evidence: HashMap<String, Vec<String>>,
    ids: Vec<String>,
}

impl EvalScratch {
    fn new() -> Self {
        Self {
            per_author: HashMap::new(),
            authors: HashSet::new(),
            reactions: HashMap::new(),
            evidence: HashMap::new(),
            ids: Vec::new(),
        }
    }

    fn clear(&mut self) {
        self.per_author.clear();
        self.authors.clear();
        self.reactions.clear();
        self.evidence.clear();
        self.ids.clear();
    }
}

fn eval_preparsed_iter<'a, I>(
    iter: I,
    start: i64,
    end: i64,
    gaps: &[(i64, i64)],
    scratch: &mut EvalScratch,
) -> (usize, usize, bool)
where
    I: Iterator<Item = &'a PreparsedEvent>,
{
    scratch.clear();
    let mut invalid = gaps.iter().any(|&(a, b)| start < b && end > a);
    for ev in iter {
        let Some(ref keys) = ev.keys else {
            continue;
        };
        let Some(aid) = ev.author_id else {
            invalid = true;
            continue;
        };
        let cnt = scratch.per_author.entry(aid).or_insert(0);
        *cnt += 1;
        if *cnt > 3 {
            continue;
        }
        scratch.ids.push(ev.event_id.to_string());
        scratch.authors.insert(aid);
        for key in keys {
            scratch.reactions.entry(key.clone()).or_default().insert(aid);
            scratch.evidence.entry(key.clone()).or_default().push(ev.event_id.to_string());
        }
    }
    (scratch.ids.len(), scratch.authors.len(), !invalid)
}

fn score_window(
    t: i64,
    cur_n: usize,
    cur_u: usize,
    cur_valid: bool,
    scratch: &EvalScratch,
    hist_ns: &mut Vec<f64>,
    hist_us: &mut Vec<f64>,
    hist_counts: &HashMap<String, usize>,
    denom: usize,
    base_min_n: usize,
    base_min_u: usize,
    base_min_reaction: usize,
    config: &DetectConfig,
) -> (WindowStats, Vec<String>) {
    let ready = hist_ns.len() >= 18;
    let baseline_n = if ready {
        Some(median_f64(hist_ns))
    } else {
        None
    };
    let baseline_u = if ready {
        Some(median_f64(hist_us))
    } else {
        None
    };
    let ratio = baseline_n.map(|bn| cur_n as f64 / bn.max(3.0));
    let mad = baseline_n.map(|bn| {
        let mut devs: Vec<f64> = hist_ns.iter().map(|v| (v - bn).abs()).collect();
        median_f64(&mut devs)
    });
    let z = match (baseline_n, mad) {
        (Some(bn), Some(m)) => {
            let scale = (1.4826 * m).max((bn + 1.0).sqrt()).max(1.0);
            Some((cur_n as f64 - bn) / scale)
        }
        _ => None,
    };

    let mut eff_min_n = base_min_n;
    let mut eff_min_u = base_min_u;
    let mut eff_min_reaction = base_min_reaction;
    let mut quiet_adapted = false;
    if !config.sensitive && config.adaptive_quiet && ready {
        if let (Some(bn), Some(bu)) = (baseline_n, baseline_u) {
            if bn < 8.0 {
                let qn = ((bn * 2.5).ceil() as usize).clamp(8, base_min_n);
                let qu = ((bu * 2.0).ceil() as usize).clamp(4, base_min_u);
                let qr = ((bu * 0.6).ceil() as usize).clamp(3, base_min_reaction);
                if qn < base_min_n || qu < base_min_u || qr < base_min_reaction {
                    eff_min_n = qn;
                    eff_min_u = qu;
                    eff_min_reaction = qr;
                    quiet_adapted = true;
                }
            }
        }
    }

    let mut signals = BTreeSet::new();
    let mut ev_ids = BTreeSet::new();
    let mut reaction_ratios = BTreeMap::new();

    if cur_valid && cur_n >= eff_min_n && cur_u >= eff_min_u {
        let mut d2_fired = false;
        if ready {
            let (r_val, z_val) = (ratio.unwrap_or(0.0), z.unwrap_or(0.0));
            let (r_req, z_req) = if quiet_adapted { (4.0, 3.5) } else { (3.0, 3.0) };
            if r_val >= r_req && z_val >= z_req {
                signals.insert("D2".to_string());
                ev_ids.extend(scratch.ids.iter().cloned());
                d2_fired = true;
            }
            let d5_allowed = !quiet_adapted || d2_fired;
            if d5_allowed {
                if let Some(bu) = baseline_u {
                    if cur_u >= 8 && (cur_u as f64 / bu.max(3.0)) >= 3.0 {
                        signals.insert("D5".to_string());
                        ev_ids.extend(scratch.ids.iter().cloned());
                    }
                }
            }
        }
        for (key, authors_set) in &scratch.reactions {
            let count = authors_set.len();
            let proportion = count as f64 / cur_u as f64;
            let threshold = if key.starts_with("D6:") {
                0.25
            } else if key.starts_with("D4:") {
                0.30
            } else {
                0.35
            };
            let hist_prop = if denom > 0 {
                (*hist_counts.get(key.as_str()).unwrap_or(&0) as f64) / denom as f64
            } else {
                0.0
            };
            let increased = !ready || (proportion - hist_prop >= 0.15 - 1e-12);
            if count >= eff_min_reaction && proportion >= threshold && increased {
                signals.insert(key.clone());
                if let Some(list) = scratch.evidence.get(key) {
                    ev_ids.extend(list.iter().cloned());
                }
                reaction_ratios.insert(key.clone(), proportion);
            }
        }
    }

    let w_stats = WindowStats {
        t,
        n: cur_n,
        u: cur_u,
        ratio,
        z,
        baseline_n,
        baseline_u,
        baseline_ready: ready,
        valid: cur_valid,
        quiet_adapted,
        effective_min_n: eff_min_n,
        effective_min_u: eff_min_u,
        signals: signals.into_iter().collect(),
        reaction_ratios,
    };
    (w_stats, ev_ids.into_iter().collect())
}

struct StreamBinAccum {
    counts_per_author: HashMap<u32, usize>,
    authors: HashSet<u32>,
    reaction_authors: HashMap<String, HashSet<u32>>,
    n: usize,
    invalid: bool,
}

impl StreamBinAccum {
    fn new(invalid_gap: bool) -> Self {
        Self {
            counts_per_author: HashMap::new(),
            authors: HashSet::new(),
            reaction_authors: HashMap::new(),
            n: 0,
            invalid: invalid_gap,
        }
    }

    fn push_preparsed(&mut self, ev: &PreparsedEvent) {
        let Some(ref keys) = ev.keys else {
            return;
        };
        if let Some(aid) = ev.author_id {
            let c = self.counts_per_author.entry(aid).or_insert(0);
            *c += 1;
            if *c <= 3 {
                self.n += 1;
                self.authors.insert(aid);
                for key in keys {
                    self.reaction_authors.entry(key.clone()).or_default().insert(aid);
                }
            }
        } else {
            self.invalid = true;
        }
    }

    fn finish(self) -> BinStats {
        let counts = self
            .reaction_authors
            .into_iter()
            .map(|(k, v)| (k, v.len()))
            .collect();
        BinStats {
            n: self.n,
            u: self.authors.len(),
            valid: !self.invalid,
            counts,
        }
    }
}

fn group_windows_into_markers(
    scored: Vec<(WindowStats, Vec<String>)>,
    end_ms: i64,
    config: &DetectConfig,
) -> AnalyzeResult {
    let mut markers = Vec::new();
    let mut windows = Vec::with_capacity(scored.len());
    let mut active: Option<ActiveGroup> = None;
    let mut previous: Option<WindowStats> = None;
    let mut serial = 0usize;
    let mut ev_by_time: VecDeque<(usize, String)> = VecDeque::new();
    let mut pending_evidence: HashMap<String, Vec<String>> = HashMap::new();

    for (w_stats, ev_ids) in scored {
        let t = w_stats.t;
        if !ev_ids.is_empty() {
            pending_evidence.insert(format!("{}", t), ev_ids);
        }
        let strong = w_stats.baseline_ready
            && w_stats.valid
            && w_stats.n >= 30
            && w_stats.u >= 10
            && w_stats.ratio.unwrap_or(0.0) >= 5.0
            && w_stats.z.unwrap_or(0.0) >= 5.0;

        let consecutive = previous
            .as_ref()
            .map(|prev| {
                prev.valid && w_stats.signals.iter().any(|s| prev.signals.contains(s))
            })
            .unwrap_or(false);

        if !w_stats.valid {
            if let Some(grp) = active.take() {
                if let Some(m) =
                    build_marker(&grp, end_ms, None, true, config, &pending_evidence, &mut serial)
                {
                    markers.push(m);
                }
            }
            previous = None;
            windows.push(w_stats);
            continue;
        }

        if let Some(grp) = active.as_mut() {
            if !w_stats.signals.is_empty() && t - 10_000 - grp.end <= 20_000 {
                grp.end = t;
                grp.windows.push(w_stats.clone());
            } else if !w_stats.signals.is_empty() && (strong || consecutive) {
                let old = active.take().unwrap();
                if let Some(m) =
                    build_marker(&old, end_ms, None, false, config, &pending_evidence, &mut serial)
                {
                    markers.push(m);
                }
                let start = if consecutive {
                    (previous.as_ref().unwrap().t - 10_000).max(0)
                } else {
                    (t - 10_000).max(0)
                };
                let mut ws = Vec::new();
                if consecutive {
                    ws.push(previous.clone().unwrap());
                }
                ws.push(w_stats.clone());
                active = Some(ActiveGroup {
                    start,
                    end: t,
                    group_id: format!("g{}", start),
                    windows: ws,
                });
            }
        } else if !w_stats.signals.is_empty() && (strong || consecutive) {
            let start = if consecutive {
                (previous.as_ref().unwrap().t - 10_000).max(0)
            } else {
                (t - 10_000).max(0)
            };
            let mut ws = Vec::new();
            if consecutive {
                ws.push(previous.clone().unwrap());
            }
            ws.push(w_stats.clone());
            active = Some(ActiveGroup {
                start,
                end: t,
                group_id: format!("g{}", start),
                windows: ws,
            });
        }

        if let Some(grp) = active.as_mut() {
            while grp.end - grp.start > 180_000 {
                let boundary = grp.start + 180_000;
                if let Some(m) = build_marker(
                    grp,
                    end_ms,
                    Some(boundary),
                    false,
                    config,
                    &pending_evidence,
                    &mut serial,
                ) {
                    markers.push(m);
                }
                grp.start = boundary;
                grp.windows.retain(|w| w.t > boundary);
            }
            if t >= grp.end + 30_000.max(config.post_roll_ms) {
                let finished = active.take().unwrap();
                if let Some(m) = build_marker(
                    &finished,
                    end_ms,
                    None,
                    false,
                    config,
                    &pending_evidence,
                    &mut serial,
                ) {
                    markers.push(m);
                }
            }
        }

        ev_by_time.push_back((t as usize, format!("{}", t)));
        while let Some(&(ts, _)) = ev_by_time.front() {
            if (ts as i64) + 300_000 < t {
                if let Some((_, key)) = ev_by_time.pop_front() {
                    pending_evidence.remove(&key);
                }
            } else {
                break;
            }
        }

        previous = Some(w_stats.clone());
        windows.push(w_stats);
    }

    if let Some(grp) = active.take() {
        if let Some(m) =
            build_marker(&grp, end_ms, None, true, config, &pending_evidence, &mut serial)
        {
            markers.push(m);
        }
    }

    let markers = coalesce_and_filter_markers(markers, end_ms, config);

    AnalyzeResult {
        markers,
        windows,
        duration_ms: end_ms,
        rules_version: "0.5.2-rs".into(),
        time_basis: "video_position".into(),
    }
}

/// True streaming low-memory detector (v0.5.2 PERF-01/02):
/// Parses each chat exactly once and uses a 96-slot sorted VecDeque ring buffer
/// plus reusable scratch buffers. Exact parity with `analyze_events`.
pub fn analyze_events_streaming<I>(
    events: I,
    end_ms: i64,
    config: &DetectConfig,
    gaps: &[(i64, i64)],
) -> AnalyzeResult
where
    I: IntoIterator<Item = ChatEvent>,
{
    let ignored: HashSet<String> = config.ignored_phrases.iter().map(|s| normalized(s)).collect();
    let stopwords: HashSet<String> = config.stopwords.iter().map(|s| normalized(s)).collect();
    let (base_min_n, base_min_u, base_min_reaction) = if config.sensitive {
        (6usize, 3usize, 3usize)
    } else {
        (15usize, 5usize, 5usize)
    };

    let mut evaluations: Vec<i64> = (10_000..=end_ms).step_by(5_000).collect();
    if end_ms >= 10_000 && evaluations.last().copied() != Some(end_ms) {
        evaluations.push(end_ms);
    }

    let mut iter = events
        .into_iter()
        .filter(|ev| ev.time_ms >= 0 && ev.time_ms < end_ms)
        .peekable();
    let mut ring: VecDeque<PreparsedEvent> = VecDeque::new();
    let mut bins: VecDeque<(i64, BinStats)> = VecDeque::with_capacity(100);
    let mut open_bin: Option<(i64, StreamBinAccum)> = None;

    let mut scratch = EvalScratch::new();
    let mut hist_ns: Vec<f64> = Vec::with_capacity(96);
    let mut hist_us: Vec<f64> = Vec::with_capacity(96);
    let mut hist_counts: HashMap<String, usize> = HashMap::new();
    let mut scored: Vec<(WindowStats, Vec<String>)> = Vec::with_capacity(evaluations.len());

    for &t in &evaluations {
        let win_lo = t - 10_000;
        let win_hi = t;

        while let Some(ev) = iter.next_if(|e| e.time_ms < win_hi) {
            let pe = preparse_event(&ev, &ignored, &stopwords);
            let b_lo = (pe.time_ms / 10_000) * 10_000;
            if let Some((cur_lo, _)) = open_bin.as_ref() {
                if *cur_lo != b_lo {
                    let (old_lo, old_acc) = open_bin.take().unwrap();
                    bins.push_back((old_lo, old_acc.finish()));
                }
            }
            if open_bin.is_none() {
                let invalid_gap = gaps.iter().any(|&(a, g)| b_lo < g && b_lo + 10_000 > a);
                open_bin = Some((b_lo, StreamBinAccum::new(invalid_gap)));
            }
            if let Some((_, acc)) = open_bin.as_mut() {
                acc.push_preparsed(&pe);
            }
            ring.push_back(pe);
        }
        while let Some(front) = ring.front() {
            if front.time_ms < win_lo {
                ring.pop_front();
            } else {
                break;
            }
        }

        let (cur_n, cur_u, cur_valid) =
            eval_preparsed_iter(ring.iter(), win_lo, win_hi, gaps, &mut scratch);

        let first = (((t - 940_000) as f64) / 10_000.0).ceil() as i64 * 10_000;
        let first = first.max(0);
        let last = (((t - 40_000) as f64) / 10_000.0).floor() as i64 * 10_000;

        if open_bin.as_ref().map(|(lo, _)| *lo < last).unwrap_or(false) {
            let (old_lo, old_acc) = open_bin.take().unwrap();
            bins.push_back((old_lo, old_acc.finish()));
        }
        while bins.front().map(|(lo, _)| *lo < first).unwrap_or(false) {
            bins.pop_front();
        }

        hist_ns.clear();
        hist_us.clear();
        hist_counts.clear();
        let mut denom = 0usize;
        let mut bin_pos = 0usize;
        let mut b = first;
        while b < last {
            while bin_pos < bins.len() && bins[bin_pos].0 < b {
                bin_pos += 1;
            }
            if bin_pos < bins.len() && bins[bin_pos].0 == b {
                let bs = &bins[bin_pos].1;
                if bs.valid {
                    hist_ns.push(bs.n as f64);
                    hist_us.push(bs.u as f64);
                    denom += bs.u;
                    for (k, &v) in &bs.counts {
                        *hist_counts.entry(k.clone()).or_insert(0) += v;
                    }
                }
            } else {
                let invalid_gap = gaps.iter().any(|&(a, g)| b < g && b + 10_000 > a);
                if !invalid_gap {
                    hist_ns.push(0.0);
                    hist_us.push(0.0);
                }
            }
            b += 10_000;
        }

        scored.push(score_window(
            t,
            cur_n,
            cur_u,
            cur_valid,
            &scratch,
            &mut hist_ns,
            &mut hist_us,
            &hist_counts,
            denom,
            base_min_n,
            base_min_u,
            base_min_reaction,
            config,
        ));
    }

    group_windows_into_markers(scored, end_ms, config)
}

/// High-speed multi-core detector (v0.5.2 PERF-01/02/04):
/// Pre-allocates and preparses events in parallel, builds 10s bins in parallel,
/// and scores 5s windows across `std::thread::scope` with zero external crates.
/// Produces exact bit-for-bit parity with `analyze_events` and `analyze_events_streaming`.
pub fn analyze_events_fast(
    events: &[ChatEvent],
    end_ms: i64,
    config: &DetectConfig,
    gaps: &[(i64, i64)],
    max_threads: usize,
) -> AnalyzeResult {
    let avail = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let threads = if events.len() < 4_000 {
        1
    } else {
        max_threads.clamp(1, avail)
    };
    let ignored: HashSet<String> = config.ignored_phrases.iter().map(|s| normalized(s)).collect();
    let stopwords: HashSet<String> = config.stopwords.iter().map(|s| normalized(s)).collect();
    let (base_min_n, base_min_u, base_min_reaction) = if config.sensitive {
        (6usize, 3usize, 3usize)
    } else {
        (15usize, 5usize, 5usize)
    };

    // Fast path: keep slice sorted without unnecessary copying when already ordered (SQLite ORDER BY).
    let already_sorted = events
        .windows(2)
        .all(|w| (w[0].time_ms, w[0].seq) <= (w[1].time_ms, w[1].seq));

    let preparsed: Vec<PreparsedEvent> = if already_sorted {
        let valid_slice: Vec<&ChatEvent> = events
            .iter()
            .filter(|e| e.time_ms >= 0 && e.time_ms < end_ms)
            .collect();
        if threads == 1 || valid_slice.len() < 1_000 {
            valid_slice
                .into_iter()
                .map(|e| preparse_event(e, &ignored, &stopwords))
                .collect()
        } else {
            let chunk = (valid_slice.len() + threads - 1) / threads;
            let mut out = Vec::with_capacity(valid_slice.len());
            std::thread::scope(|s| {
                let handles: Vec<_> = valid_slice
                    .chunks(chunk)
                    .map(|slice| {
                        let ig = &ignored;
                        let sw = &stopwords;
                        s.spawn(move || {
                            slice
                                .iter()
                                .map(|e| preparse_event(e, ig, sw))
                                .collect::<Vec<_>>()
                        })
                    })
                    .collect();
                for h in handles {
                    out.extend(h.join().unwrap());
                }
            });
            out
        }
    } else {
        let mut idxs: Vec<usize> = (0..events.len())
            .filter(|&i| events[i].time_ms >= 0 && events[i].time_ms < end_ms)
            .collect();
        idxs.sort_by_key(|&i| (events[i].time_ms, events[i].seq));
        idxs.into_iter()
            .map(|i| preparse_event(&events[i], &ignored, &stopwords))
            .collect()
    };

    // Phase 2: Build contiguous 10s BinStats vector in parallel.
    let total_bins = ((end_ms.max(0)) / 10_000) as usize + 1;
    let build_bin = |b: usize| -> BinStats {
        let lo = (b as i64) * 10_000;
        let hi = lo + 10_000;
        let invalid_gap = gaps.iter().any(|&(a, g)| lo < g && hi > a);
        let mut acc = StreamBinAccum::new(invalid_gap);
        let p_lo = preparsed.partition_point(|e| e.time_ms < lo);
        for ev in &preparsed[p_lo..] {
            if ev.time_ms >= hi {
                break;
            }
            acc.push_preparsed(ev);
        }
        acc.finish()
    };

    let bins: Vec<BinStats> = if threads == 1 || total_bins < 128 {
        (0..total_bins).map(build_bin).collect()
    } else {
        let chunk = (total_bins + threads - 1) / threads;
        let mut out = Vec::with_capacity(total_bins);
        std::thread::scope(|s| {
            let handles: Vec<_> = (0..total_bins)
                .step_by(chunk)
                .map(|start_b| {
                    let end_b = (start_b + chunk).min(total_bins);
                    let ps = &preparsed;
                    s.spawn(move || {
                        let mut local = Vec::with_capacity(end_b - start_b);
                        let mut ptr = ps.partition_point(|e| e.time_ms < (start_b as i64) * 10_000);
                        for b in start_b..end_b {
                            let lo = (b as i64) * 10_000;
                            let hi = lo + 10_000;
                            while ptr < ps.len() && ps[ptr].time_ms < lo {
                                ptr += 1;
                            }
                            let invalid_gap = gaps.iter().any(|&(a, g)| lo < g && hi > a);
                            let mut acc = StreamBinAccum::new(invalid_gap);
                            let mut p = ptr;
                            while p < ps.len() && ps[p].time_ms < hi {
                                acc.push_preparsed(&ps[p]);
                                p += 1;
                            }
                            ptr = p;
                            local.push(acc.finish());
                        }
                        local
                    })
                })
                .collect();
            for h in handles {
                out.extend(h.join().unwrap());
            }
        });
        out
    };

    // Phase 3: Score 5s windows in parallel with zero locks and direct slice indexing.
    let mut evaluations: Vec<i64> = (10_000..=end_ms).step_by(5_000).collect();
    if end_ms >= 10_000 && evaluations.last().copied() != Some(end_ms) {
        evaluations.push(end_ms);
    }

    let score_chunk = |evals: &[i64]| -> Vec<(WindowStats, Vec<String>)> {
        let mut local = Vec::with_capacity(evals.len());
        if evals.is_empty() {
            return local;
        }
        let mut scratch = EvalScratch::new();
        let mut hist_ns = Vec::with_capacity(96);
        let mut hist_us = Vec::with_capacity(96);
        let mut hist_counts: HashMap<String, usize> = HashMap::new();
        let mut ev_lo = preparsed.partition_point(|e| e.time_ms < evals[0] - 10_000);
        let mut ev_hi = ev_lo;

        for &t in evals {
            let win_lo = t - 10_000;
            let win_hi = t;
            while ev_hi < preparsed.len() && preparsed[ev_hi].time_ms < win_hi {
                ev_hi += 1;
            }
            while ev_lo < ev_hi && preparsed[ev_lo].time_ms < win_lo {
                ev_lo += 1;
            }
            let (cur_n, cur_u, cur_valid) =
                eval_preparsed_iter(preparsed[ev_lo..ev_hi].iter(), win_lo, win_hi, gaps, &mut scratch);

            let first = ((((t - 940_000) as f64) / 10_000.0).ceil() as i64 * 10_000).max(0);
            let last = (((t - 40_000) as f64) / 10_000.0).floor() as i64 * 10_000;
            let first_b = (first / 10_000) as usize;
            let last_b = if last <= 0 {
                0
            } else {
                ((last / 10_000) as usize).min(bins.len())
            };

            hist_ns.clear();
            hist_us.clear();
            hist_counts.clear();
            let mut denom = 0usize;
            if first_b < last_b {
                for bs in &bins[first_b..last_b] {
                    if bs.valid {
                        hist_ns.push(bs.n as f64);
                        hist_us.push(bs.u as f64);
                        denom += bs.u;
                        for (k, &v) in &bs.counts {
                            *hist_counts.entry(k.clone()).or_insert(0) += v;
                        }
                    }
                }
            }

            local.push(score_window(
                t,
                cur_n,
                cur_u,
                cur_valid,
                &scratch,
                &mut hist_ns,
                &mut hist_us,
                &hist_counts,
                denom,
                base_min_n,
                base_min_u,
                base_min_reaction,
                config,
            ));
        }
        local
    };

    let scored: Vec<(WindowStats, Vec<String>)> = if threads == 1 || evaluations.len() < 256 {
        score_chunk(&evaluations)
    } else {
        let chunk = (evaluations.len() + threads - 1) / threads;
        let mut out = Vec::with_capacity(evaluations.len());
        std::thread::scope(|s| {
            let handles: Vec<_> = evaluations
                .chunks(chunk)
                .map(|slice| s.spawn(move || score_chunk(slice)))
                .collect();
            for h in handles {
                out.extend(h.join().unwrap());
            }
        });
        out
    };

    group_windows_into_markers(scored, end_ms, config)
}

fn marker_detail_ratio(m: &Marker, code: &str) -> f64 {
    m.reason_details
        .iter()
        .find(|d| d.code == code)
        .and_then(|d| d.ratio)
        .unwrap_or(0.0)
}

fn marker_max_reaction_ratio(m: &Marker) -> f64 {
    m.reason_details
        .iter()
        .filter(|d| d.code != "D2" && d.code != "D5" && d.code != "QUIET" && d.code != "WARMUP")
        .filter_map(|d| d.ratio)
        .fold(0.0_f64, f64::max)
}

fn marker_best_d2(m: &Marker) -> (f64, f64) {
    if let Some(d) = m.reason_details.iter().find(|d| d.code == "D2") {
        (d.ratio.unwrap_or(0.0), d.z.unwrap_or(0.0))
    } else {
        (m.peak_stats.ratio.unwrap_or(0.0), m.peak_stats.z.unwrap_or(0.0))
    }
}

fn classify_marker_tier(m: &Marker) -> String {
    let has_d2 = m.signals.iter().any(|s| s == "D2");
    let has_d5 = m.signals.iter().any(|s| s == "D5");
    let (d2_ratio, _d2_z) = marker_best_d2(m);
    let d1_ratio = marker_detail_ratio(m, "D1");
    if (has_d2 && d2_ratio >= 4.5 && m.signals.len() >= 3)
        || (has_d2 && d2_ratio >= 5.5 && has_d5)
        || (d1_ratio >= 0.60 && m.peak_stats.u >= 12)
    {
        "recommended".into()
    } else {
        "hold".into()
    }
}

fn passes_noise_gates(m: &Marker, end_ms: i64, config: &DetectConfig) -> bool {
    if config.sensitive {
        return true;
    }
    // 1. Warmup gate
    if !m.baseline_ready && !(m.peak_stats.n >= 40 && m.peak_stats.u >= 25) {
        return false;
    }
    // 2. Outro sign-off gate (last 2 minutes of long VODs)
    if end_ms >= 600_000 && m.reaction_start_ms >= end_ms - 120_000 {
        let has_topic_d3t = m.signals.iter().any(|s| s.starts_with("D3T:"));
        if !has_topic_d3t {
            return false;
        }
    }
    let has_d2 = m.signals.iter().any(|s| s == "D2");
    let (d2_ratio, d2_z) = marker_best_d2(m);
    let d1_ratio = marker_detail_ratio(m, "D1");
    let max_react = marker_max_reaction_ratio(m);

    // 3. Single-signal noise gate
    if m.signals.len() == 1 {
        let keep_d2 = has_d2 && d2_ratio >= 4.0 && d2_z >= 4.0;
        let keep_d1 = m.signals[0] == "D1" && d1_ratio >= 0.55 && m.peak_stats.u >= 12;
        return keep_d2 || keep_d1;
    }
    // 4. Multi-signal without D2 and without strong laugh requires broad unique-author participation
    if !has_d2 && d1_ratio < 0.50 {
        return m.peak_stats.u >= 15 && max_react >= 0.45;
    }
    true
}

fn coalesce_and_filter_markers(raw: Vec<Marker>, end_ms: i64, config: &DetectConfig) -> Vec<Marker> {
    let mut kept: Vec<Marker> = raw
        .into_iter()
        .filter(|m| passes_noise_gates(m, end_ms, config))
        .collect();
    kept.sort_by_key(|m| (m.reaction_start_ms, m.reaction_end_ms));

    let mut merged: Vec<Marker> = Vec::new();
    for cur in kept {
        let should_merge = merged.last().map(|prev| {
            cur.reaction_start_ms - prev.reaction_end_ms <= 60_000
                && cur.reaction_end_ms - prev.reaction_start_ms <= 180_000
        }).unwrap_or(false);

        if should_merge {
            let prev = merged.last_mut().unwrap();
            prev.reaction_end_ms = prev.reaction_end_ms.max(cur.reaction_end_ms);
            prev.clip_end_ms = prev.clip_end_ms.max(cur.clip_end_ms);
            let mut sig_set: BTreeSet<String> = prev.signals.iter().cloned().collect();
            sig_set.extend(cur.signals.iter().cloned());
            prev.signals = sig_set.into_iter().collect();
            let mut reason_set: BTreeSet<String> = prev.reasons.iter().cloned().collect();
            reason_set.extend(cur.reasons.iter().cloned());
            prev.reasons = reason_set.into_iter().collect();
            let mut ev_set: BTreeSet<String> = prev.evidence_ids.iter().cloned().collect();
            ev_set.extend(cur.evidence_ids.iter().cloned());
            prev.evidence_ids = ev_set.into_iter().collect();

            // Merge strongest reason_details per code
            let mut detail_map: BTreeMap<String, ReasonDetail> = BTreeMap::new();
            for d in prev.reason_details.iter().chain(cur.reason_details.iter()) {
                let replace = match detail_map.get(&d.code) {
                    None => true,
                    Some(existing) => {
                        d.ratio.unwrap_or(0.0) > existing.ratio.unwrap_or(0.0)
                            || d.n.unwrap_or(0) > existing.n.unwrap_or(0)
                            || d.u.unwrap_or(0) > existing.u.unwrap_or(0)
                    }
                };
                if replace {
                    detail_map.insert(d.code.clone(), d.clone());
                }
            }
            if cur.peak_stats.ratio.unwrap_or(0.0) > prev.peak_stats.ratio.unwrap_or(0.0)
                || (cur.peak_stats.ratio == prev.peak_stats.ratio && cur.peak_stats.u > prev.peak_stats.u)
            {
                prev.peak_ms = cur.peak_ms;
                prev.peak_stats = cur.peak_stats;
            }
            prev.quiet_adapted = prev.quiet_adapted || cur.quiet_adapted;
            prev.baseline_ready = prev.baseline_ready && cur.baseline_ready;
            prev.partial_context = prev.partial_context || cur.partial_context;
            // Rebuild summary from strongest detail per signal
            let mut parts = Vec::new();
            let mut pub_parts = Vec::new();
            if let Some(d) = detail_map.get("D2") {
                if let (Some(r), Some(n), Some(bn)) = (d.ratio, d.n, d.baseline_n) {
                    let zt = d.z.map(|zv| format!(" · z={:.1}", zv)).unwrap_or_default();
                    parts.push(format!("채팅 급증 ({:.1}배 · {}건/기준 {}건{})", r, n, format_num(bn), zt));
                } else {
                    parts.push("채팅 급증".into());
                }
                pub_parts.push("채팅 급증".into());
            }
            if let Some(d) = detail_map.get("D5") {
                if let (Some(u), Some(bu)) = (d.u, d.baseline_u) {
                    let mult = u as f64 / bu.max(3.0);
                    parts.push(format!("참여자 급증 ({:.1}배 · {}명/기준 {}명)", mult, u, format_num(bu)));
                } else {
                    parts.push("참여자 급증".into());
                }
                pub_parts.push("참여자 급증".into());
            }
            if let Some(d) = detail_map.get("D1") {
                let pct = (d.ratio.unwrap_or(0.0) * 100.0).round() as i64;
                parts.push(if pct > 0 { format!("웃음 증가 (작성자 {}%)", pct) } else { "웃음 증가".into() });
                pub_parts.push("웃음 증가".into());
            }
            for code in ["D6", "D3T", "D3"] {
                if let Some(d) = detail_map.get(code) {
                    let phrases = d.phrases.as_ref().map(|v| v.iter().map(|p| format!("'{}'", p)).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                    let pct = (d.ratio.unwrap_or(0.0) * 100.0).round() as i64;
                    let label = d.label.clone();
                    if !phrases.is_empty() {
                        parts.push(if pct > 0 { format!("{} ({} · {}%)", label, phrases, pct) } else { format!("{} ({})", label, phrases) });
                    } else {
                        parts.push(label.clone());
                    }
                    pub_parts.push(label);
                }
            }
            if prev.quiet_adapted {
                parts.push("저밀도 보정".into());
                pub_parts.push("저밀도 보정".into());
            }
            if !parts.is_empty() {
                prev.reason_summary = csv_safe(&parts.join(" · "));
                prev.public_reason = pub_parts.join(" · ");
            }
            prev.reason_details = detail_map.into_values().collect();
            prev.tier = classify_marker_tier(prev);
        } else {
            merged.push(cur);
        }
    }

    for (idx, m) in merged.iter_mut().enumerate() {
        m.id = format!("m{:04}", idx + 1);
        m.tier = classify_marker_tier(m);
    }
    merged
}

fn eval_iter<'a, I>(
    iter: I,
    start: i64,
    end: i64,
    gaps: &[(i64, i64)],
    ignored: &HashSet<String>,
    stopwords: &HashSet<String>,
) -> WindowEval
where
    I: Iterator<Item = &'a ChatEvent>,
{
    let mut invalid = gaps.iter().any(|&(a, b)| start < b && end > a);
    let mut per_author: HashMap<u32, usize> = HashMap::new();
    let mut authors: HashSet<u32> = HashSet::new();
    let mut reactions: HashMap<String, HashSet<u32>> = HashMap::new();
    let mut evidence: HashMap<String, Vec<String>> = HashMap::new();
    let mut ids = Vec::new();

    for ev in iter {
        let norm = normalized(&ev.content);
        if norm.is_empty() || ignored.contains(&norm) || norm.starts_with(['!', '/']) {
            continue;
        }
        let Some(aid) = ev.author_id else {
            invalid = true;
            continue;
        };
        let cnt = per_author.entry(aid).or_insert(0);
        *cnt += 1;
        if *cnt > 3 {
            continue;
        }
        ids.push(ev.event_id.to_string());
        authors.insert(aid);
        for key in reaction_keys(&ev.content, &norm, stopwords) {
            reactions.entry(key.clone()).or_default().insert(aid);
            evidence.entry(key).or_default().push(ev.event_id.to_string());
        }
    }

    WindowEval {
        n: ids.len(),
        u: authors.len(),
        valid: !invalid,
        ids,
        counts: reactions.into_iter().map(|(k, v)| (k, v.len())).collect(),
        evidence,
    }
}

fn eval_slice(
    events: &[ChatEvent],
    indices: &[usize],
    start: i64,
    end: i64,
    gaps: &[(i64, i64)],
    ignored: &HashSet<String>,
    stopwords: &HashSet<String>,
) -> WindowEval {
    eval_iter(
        indices.iter().map(|&idx| &events[idx]),
        start,
        end,
        gaps,
        ignored,
        stopwords,
    )
}

fn build_marker(
    group: &ActiveGroup,
    end_ms: i64,
    boundary: Option<i64>,
    partial: bool,
    config: &DetectConfig,
    pending_evidence: &HashMap<String, Vec<String>>,
    serial: &mut usize,
) -> Option<Marker> {
    let start = group.start;
    let end = boundary.unwrap_or(group.end).min(end_ms);
    if end <= start {
        return None;
    }
    let relevant: Vec<&WindowStats> = group
        .windows
        .iter()
        .filter(|w| w.t > start && w.t - 10_000 < end)
        .collect();
    if relevant.is_empty() {
        return None;
    }
    let peak = relevant
        .iter()
        .max_by(|a, b| {
            a.signals
                .len()
                .cmp(&b.signals.len())
                .then_with(|| {
                    a.ratio
                        .unwrap_or(0.0)
                        .partial_cmp(&b.ratio.unwrap_or(0.0))
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| a.u.cmp(&b.u))
                .then_with(|| b.t.cmp(&a.t))
        })
        .copied()?;

    let mut sig_set = BTreeSet::new();
    let mut reason_set = BTreeSet::new();
    let mut ev_set = BTreeSet::new();
    for w in &relevant {
        for s in &w.signals {
            sig_set.insert(s.clone());
            let prefix = s.split(':').next().unwrap_or(s);
            reason_set.insert(rule_name(prefix).to_string());
        }
        if let Some(ids) = pending_evidence.get(&format!("{}", w.t)) {
            ev_set.extend(ids.iter().cloned());
        }
    }
    let signals: Vec<String> = sig_set.into_iter().collect();
    let reasons: Vec<String> = reason_set.into_iter().collect();
    let peak_stats = NumericPeakStats {
        n: peak.n,
        u: peak.u,
        ratio: peak.ratio,
        z: peak.z,
        baseline_n: peak.baseline_n,
        baseline_u: peak.baseline_u,
    };
    let baseline_ready = relevant.iter().all(|w| w.baseline_ready);
    let quiet_adapted = relevant.iter().any(|w| w.quiet_adapted);
    let (reason_summary, public_reason, reason_details) =
        explain_marker(&signals, &peak_stats, &relevant, baseline_ready, quiet_adapted);

    let clip_start = (start - config.reaction_delay_ms - config.pre_roll_ms).max(0);
    let clip_end = (end - config.reaction_delay_ms + config.post_roll_ms).min(end_ms);
    if clip_end < clip_start {
        return None;
    }

    *serial += 1;
    let mut marker = Marker {
        id: format!("m{:04}", *serial),
        group_id: group.group_id.clone(),
        reaction_start_ms: start,
        reaction_end_ms: end,
        peak_ms: (peak.t - 5_000).max(start).min(end - 1),
        clip_start_ms: clip_start,
        clip_end_ms: clip_end,
        signals,
        reasons,
        reason_summary,
        public_reason,
        reason_details,
        peak_stats,
        baseline_ready,
        quiet_adapted,
        evidence_ids: ev_set.into_iter().collect(),
        partial_context: partial
            || end + config.post_roll_ms > end_ms
            || start - config.reaction_delay_ms - config.pre_roll_ms < 0,
        tier: "hold".into(),
    };
    marker.tier = classify_marker_tier(&marker);
    Some(marker)
}

/// Streaming 10s-bin analyzer designed for 1M+ chats with tiny constant RSS.
/// Uses compact integer counters per 10s bucket without storing raw event strings.
pub struct StreamingBinSummary {
    pub total_events: u64,
    pub total_bins: usize,
    pub marker_count: usize,
    pub markers: Vec<Marker>,
}

pub fn analyze_streaming_iter<I>(events: I, end_ms: i64, config: &DetectConfig) -> StreamingBinSummary
where
    I: IntoIterator<Item = (i64, Option<u32>, String)>,
{
    let ignored: HashSet<String> = config.ignored_phrases.iter().map(|s| normalized(s)).collect();
    let stopwords: HashSet<String> = config.stopwords.iter().map(|s| normalized(s)).collect();
    let (base_min_n, base_min_u, base_min_reaction) = if config.sensitive {
        (6usize, 3usize, 3usize)
    } else {
        (15usize, 5usize, 5usize)
    };

    // Only keep per-bin aggregated counts (no raw strings kept across bins!).
    let num_bins = ((end_ms.max(0)) / 10_000) as usize + 1;
    let mut bin_n = vec![0u32; num_bins];
    let mut bin_u = vec![0u32; num_bins];
    let mut cur_bin: Option<usize> = None;
    let mut cur_author_cnt: HashMap<u32, u8> = HashMap::new();
    let mut cur_react: HashMap<String, HashSet<u32>> = HashMap::new();
    let mut bin_react_counts: VecDeque<(usize, Vec<(String, u16)>)> = VecDeque::new();
    let mut total_events = 0u64;

    let flush_bin = |b: usize,
                     cur_author_cnt: &mut HashMap<u32, u8>,
                     cur_react: &mut HashMap<String, HashSet<u32>>,
                     bin_n: &mut [u32],
                     bin_u: &mut [u32],
                     bin_react_counts: &mut VecDeque<(usize, Vec<(String, u16)>)>| {
        let valid_n = cur_author_cnt.values().map(|&c| c.min(3) as u32).sum::<u32>();
        bin_n[b] = valid_n;
        bin_u[b] = cur_author_cnt.len() as u32;
        let rc: Vec<(String, u16)> = cur_react
            .drain()
            .filter(|(_, s)| s.len() >= 2)
            .map(|(k, s)| (k, s.len() as u16))
            .collect();
        bin_react_counts.push_back((b, rc));
        while let Some(&(old_b, _)) = bin_react_counts.front() {
            if old_b + 100 < b {
                bin_react_counts.pop_front();
            } else {
                break;
            }
        }
        cur_author_cnt.clear();
    };

    for (time_ms, author_opt, content) in events {
        if time_ms < 0 || time_ms >= end_ms {
            continue;
        }
        total_events += 1;
        let b = (time_ms / 10_000) as usize;
        if let Some(prev_b) = cur_bin {
            if b != prev_b {
                flush_bin(prev_b, &mut cur_author_cnt, &mut cur_react, &mut bin_n, &mut bin_u, &mut bin_react_counts);
                cur_bin = Some(b);
            }
        } else {
            cur_bin = Some(b);
        }
        let Some(aid) = author_opt else { continue };
        let norm = normalized(&content);
        if norm.is_empty() || ignored.contains(&norm) || norm.starts_with(['!', '/']) {
            continue;
        }
        let cnt = cur_author_cnt.entry(aid).or_insert(0);
        *cnt = cnt.saturating_add(1);
        if *cnt <= 3 {
            for key in reaction_keys(&content, &norm, &stopwords) {
                cur_react.entry(key).or_default().insert(aid);
            }
        }
    }
    if let Some(prev_b) = cur_bin {
        flush_bin(prev_b, &mut cur_author_cnt, &mut cur_react, &mut bin_n, &mut bin_u, &mut bin_react_counts);
    }

    // Fast D2/D5 burst pass over compact bin_n/bin_u arrays
    let mut markers = Vec::new();
    let mut serial = 0usize;
    let mut last_marker_end = -100_000i64;
    for b in 94..num_bins {
        let lo = (b as i64) * 10_000;
        let n = bin_n[b] as usize;
        let u = bin_u[b] as usize;
        let mut hist_ns: Vec<f64> = (b - 94..b - 4).map(|i| bin_n[i] as f64).collect();
        let mut hist_us: Vec<f64> = (b - 94..b - 4).map(|i| bin_u[i] as f64).collect();
        let bn = median_f64(&mut hist_ns);
        let bu = median_f64(&mut hist_us);
        let ratio = n as f64 / bn.max(3.0);
        let mut devs: Vec<f64> = (b - 94..b - 4).map(|i| (bin_n[i] as f64 - bn).abs()).collect();
        let mad = median_f64(&mut devs);
        let z = (n as f64 - bn) / (1.4826 * mad).max((bn + 1.0).sqrt()).max(1.0);
        let quiet = !config.sensitive && config.adaptive_quiet && bn < 8.0;
        let eff_n = if quiet { ((bn * 2.5).ceil() as usize).clamp(8, base_min_n) } else { base_min_n };
        let eff_u = if quiet { ((bu * 2.0).ceil() as usize).clamp(4, base_min_u) } else { base_min_u };
        let _ = base_min_reaction;
        let d2 = n >= eff_n && u >= eff_u && ratio >= if quiet { 4.0 } else { 3.0 } && z >= if quiet { 3.5 } else { 3.0 };
        if d2 && lo > last_marker_end + 30_000 {
            serial += 1;
            let clip_start = (lo - config.reaction_delay_ms - config.pre_roll_ms).max(0);
            let clip_end = (lo + 10_000 - config.reaction_delay_ms + config.post_roll_ms).min(end_ms);
            last_marker_end = lo + 10_000;
            markers.push(Marker {
                id: format!("m{:04}", serial),
                group_id: format!("g{}", lo),
                reaction_start_ms: lo,
                reaction_end_ms: lo + 10_000,
                peak_ms: lo + 5_000,
                clip_start_ms: clip_start,
                clip_end_ms: clip_end,
                signals: vec!["D2".into()],
                reasons: vec!["채팅 급증".into()],
                reason_summary: format!("채팅 급증 ({:.1}배 · {}건/기준 {}건 · z={:.1})", ratio, n, format_num(bn), z),
                public_reason: "채팅 급증".into(),
                reason_details: vec![],
                peak_stats: NumericPeakStats { n, u, ratio: Some(ratio), z: Some(z), baseline_n: Some(bn), baseline_u: Some(bu) },
                baseline_ready: true,
                quiet_adapted: quiet,
                evidence_ids: vec![],
                partial_context: false,
                tier: if ratio >= 4.5 { "recommended".into() } else { "hold".into() },
            });
        }
    }

    StreamingBinSummary {
        total_events,
        total_bins: num_bins,
        marker_count: markers.len(),
        markers,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(seq: i64, time_ms: i64, author: u32, content: &str) -> ChatEvent {
        ChatEvent {
            seq,
            event_id: format!("e{}", seq).into(),
            time_ms,
            author_id: Some(author),
            content: content.into(),
        }
    }

    #[test]
    fn t04_d6_emote_normalization() {
        let mut events = Vec::new();
        let mut seq = 0i64;
        // Baseline 250s of light chatter
        for t in (0..300_000).step_by(10_000) {
            for a in 0..5 {
                events.push(mk(seq, t + a * 500, a as u32, "안녕"));
                seq += 1;
            }
        }
        // Burst with 1 to 4 repeated {:ziyuuhue:} tokens across 10 unique authors
        for a in 0..10u32 {
            let emotes = "{:ziyuuhue:}".repeat((a as usize % 4) + 1);
            events.push(mk(seq, 320_000 + a as i64 * 400, 100 + a, &emotes));
            seq += 1;
        }
        let cfg = DetectConfig { sensitive: true, ..Default::default() };
        let res = analyze_events(&events, 400_000, &cfg, &[]);
        assert!(!res.markers.is_empty());
        assert!(res.markers.iter().any(|m| m.signals.iter().any(|s| s == "D6:ziyuuhue")));
        let m = res.markers.iter().find(|m| m.signals.iter().any(|s| s == "D6:ziyuuhue")).unwrap();
        assert!(m.reason_summary.contains(":ziyuuhue:"));
        // Public reason MUST NOT leak raw emote name
        assert!(!m.public_reason.contains("ziyuuhue"));
    }

    #[test]
    fn t05_d3t_core_token_grouping() {
        let mut events = Vec::new();
        let mut seq = 0i64;
        for t in (0..300_000).step_by(10_000) {
            for a in 0..5 {
                events.push(mk(seq, t + a * 500, a as u32, "일상"));
                seq += 1;
            }
        }
        let variants = ["지룡아", "지룡이", "지룡이 ㅋㅋ", "지룡은", "지룡도", "지룡만"];
        for (i, v) in variants.iter().enumerate() {
            events.push(mk(seq, 320_000 + i as i64 * 400, 200 + i as u32, v));
            seq += 1;
        }
        let cfg = DetectConfig { sensitive: true, ..Default::default() };
        let res = analyze_events(&events, 400_000, &cfg, &[]);
        let found = res.markers.iter().find(|m| m.signals.iter().any(|s| s == "D3T:지룡"));
        assert!(found.is_some(), "expected D3T:지룡 marker, got {:?}", res.markers);
        assert!(!found.unwrap().public_reason.contains("지룡"));
    }

    #[test]
    fn t06_adapt_01_quiet_hour_burst_without_sensitive() {
        let mut events = Vec::new();
        let mut seq = 0i64;
        // Very quiet late-night baseline: 2 chats per 10s bin (< 8)
        for t in (0..300_000).step_by(10_000) {
            events.push(mk(seq, t + 1000, 1, "졸려"));
            seq += 1;
            events.push(mk(seq, t + 5000, 2, "음음"));
            seq += 1;
        }
        // Sudden 12-chat, 6-author burst (6.0x >= 4.0, high z) — below default min_n=15
        for a in 0..6u32 {
            events.push(mk(seq, 320_000 + a as i64 * 300, 50 + a, "깡"));
            seq += 1;
            events.push(mk(seq, 322_000 + a as i64 * 300, 50 + a, "넌 나가라"));
            seq += 1;
        }
        let cfg_on = DetectConfig { sensitive: false, adaptive_quiet: true, ..Default::default() };
        let cfg_off = DetectConfig { sensitive: false, adaptive_quiet: false, ..Default::default() };
        let res_on = analyze_events(&events, 400_000, &cfg_on, &[]);
        let res_off = analyze_events(&events, 400_000, &cfg_off, &[]);
        assert!(res_on.markers.iter().any(|m| m.quiet_adapted && m.signals.contains(&"D2".into())));
        assert!(res_off.markers.is_empty());
    }

    #[test]
    fn t07_explain_marker_uses_per_signal_window() {
        let w0 = WindowStats {
            t: 100_000, n: 30, u: 12, ratio: Some(3.0), z: Some(4.1),
            baseline_n: Some(10.0), baseline_u: Some(4.0), baseline_ready: true,
            valid: true, quiet_adapted: false, effective_min_n: 15, effective_min_u: 5,
            signals: vec!["D2".into()], reaction_ratios: BTreeMap::new(),
        };
        let mut rr = BTreeMap::new();
        rr.insert("D1".into(), 0.5);
        rr.insert("D3:{:ziyuuhue:}{:ziyuuhue:}".into(), 0.42);
        let w1 = WindowStats {
            t: 110_000, n: 15, u: 12, ratio: Some(1.5), z: Some(1.2),
            baseline_n: Some(10.0), baseline_u: Some(4.0), baseline_ready: true,
            valid: true, quiet_adapted: false, effective_min_n: 15, effective_min_u: 5,
            signals: vec!["D1".into(), "D3:{:ziyuuhue:}{:ziyuuhue:}".into()],
            reaction_ratios: rr,
        };
        let peak = NumericPeakStats { n: 15, u: 12, ratio: Some(1.5), z: Some(1.2), baseline_n: Some(10.0), baseline_u: Some(4.0) };
        let sigs = vec!["D2".into(), "D1".into(), "D3:{:ziyuuhue:}{:ziyuuhue:}".into()];
        let (summary, pub_reason, _) = explain_marker(&sigs, &peak, &[&w0, &w1], true, false);
        assert!(summary.contains("채팅 급증 (3.0배"));
        assert!(!summary.contains("1.5배"));
        assert!(summary.contains(":ziyuuhue:×2"));
        assert!(!pub_reason.contains("ziyuuhue"));
    }

    #[test]
    fn noise_gates_filler_suppression_and_tier_classification() {
        // Filler and 2-char greeting tokens must NOT emit D3/D3T keys
        let sw: HashSet<String> = DEFAULT_STOPWORDS.iter().map(|s| s.to_string()).collect();
        for noisy in ["헉", "캬", "ㄹㅇ", "오", "ㅊㅊ", "물하", "패하", "시하"] {
            let keys = reaction_keys(noisy, noisy, &sw);
            assert!(
                !keys.iter().any(|k| k.starts_with("D3:") || k.starts_with("D3T:")),
                "unexpected D3/D3T key for {}: {:?}",
                noisy,
                keys
            );
        }

        // High-D1 laugh burst (>=55%, u>=12) stays preserved when !sensitive
        let mut events = Vec::new();
        let mut seq = 0i64;
        for t in (0..300_000).step_by(10_000) {
            for a in 0..16u32 {
                events.push(mk(seq, t + a as i64 * 400, a, "평소 대화"));
                seq += 1;
            }
        }
        // Burst of 16 distinct authors laughing across 2 consecutive windows (320s..334s)
        // (Use "ㅋㅋㅋ 웃겨" because pure "ㅋㅋ" collapses from "ㅋㅋㅋㅋㅋ" and is ignored by default.)
        for a in 0..16u32 {
            events.push(mk(seq, 320_000 + a as i64 * 800, 100 + a, "ㅋㅋㅋ 웃겨"));
            seq += 1;
        }
        for a in 0..16u32 {
            events.push(mk(seq, 328_000 + a as i64 * 400, 120 + a, "ㅎㅎㅎ 레전드"));
            seq += 1;
        }
        for a in 0..4u32 {
            events.push(mk(seq, 322_000 + a as i64 * 3000, a, "평소 대화"));
            seq += 1;
        }
        events.sort_by_key(|e| (e.time_ms, e.seq));
        let cfg = DetectConfig { sensitive: false, adaptive_quiet: true, ..Default::default() };
        let res = analyze_events(&events, 400_000, &cfg, &[]);
        assert!(res.markers.iter().any(|m| m.signals.iter().any(|s| s == "D1")));

        // Quiet-adapted D5-only without D2 must NOT trigger false marker
        let mut q_events = Vec::new();
        seq = 0;
        for t in (0..300_000).step_by(10_000) {
            for a in 0..3u32 {
                q_events.push(mk(seq, t + a as i64 * 2000, a, "조용"));
                seq += 1;
            }
        }
        // 10 unique authors sending 1 chat each (ratio=10/3=3.3x < 4.0 quiet D2 guard)
        for a in 0..10u32 {
            q_events.push(mk(seq, 320_000 + a as i64 * 600, 200 + a, "가나다"));
            seq += 1;
        }
        let q_res = analyze_events(&q_events, 400_000, &cfg, &[]);
        assert!(q_res.markers.is_empty(), "expected quiet D5-only suppressed, got {:?}", q_res.markers);
    }

    #[test]
    fn streaming_matches_batch_analyze_events_exactly() {
        let mk = |seq: i64, time_ms: i64, author: u32, text: &str| ChatEvent {
            seq,
            event_id: format!("s{}", seq).into(),
            time_ms,
            author_id: Some(author),
            content: text.into(),
        };
        let mut events = Vec::new();
        let mut seq = 0i64;
        // Include deliberate empty quiet bins around 120s..150s
        for t in (0..480_000).step_by(10_000) {
            if (120_000..150_000).contains(&t) {
                continue;
            }
            for a in 0..3u32 {
                events.push(mk(seq, t + a as i64 * 1500, a, "평소 채팅"));
                seq += 1;
            }
        }
        for a in 0..20u32 {
            events.push(mk(seq, 320_000 + a as i64 * 400, 100 + a, "ㅋㅋㅋ 웃겨 레전드"));
            seq += 1;
        }
        for a in 0..18u32 {
            events.push(mk(seq, 328_000 + a as i64 * 350, 120 + a, "ㅎㅎㅎ {:ziyuuhue:} 지룡아"));
            seq += 1;
        }
        events.sort_by_key(|e| (e.time_ms, e.seq));
        let cfg = DetectConfig { sensitive: false, adaptive_quiet: true, ..Default::default() };
        let batch = analyze_events(&events, 480_000, &cfg, &[(200_000, 210_000)]);
        let stream = analyze_events_streaming(events.clone(), 480_000, &cfg, &[(200_000, 210_000)]);
        let fast = analyze_events_fast(&events, 480_000, &cfg, &[(200_000, 210_000)], 4);
        assert_eq!(batch.windows.len(), stream.windows.len());
        assert_eq!(serde_json::to_string(&batch.windows).unwrap(), serde_json::to_string(&stream.windows).unwrap());
        assert_eq!(serde_json::to_string(&batch.markers).unwrap(), serde_json::to_string(&stream.markers).unwrap());
        assert_eq!(serde_json::to_string(&batch.windows).unwrap(), serde_json::to_string(&fast.windows).unwrap());
        assert_eq!(serde_json::to_string(&batch.markers).unwrap(), serde_json::to_string(&fast.markers).unwrap());
    }

    #[test]
    fn fast_parallel_matches_streaming_on_large_multicore_input() {
        let mk = |seq: i64, time_ms: i64, author: u32, text: &str| ChatEvent {
            seq,
            event_id: format!("p{}", seq).into(),
            time_ms,
            author_id: Some(author),
            content: text.into(),
        };
        let mut events = Vec::with_capacity(6_000);
        let mut seq = 0i64;
        for t in (0..4_000_000i64).step_by(10_000) {
            for a in 0..12u32 {
                events.push(mk(seq, t + a as i64 * 500, a, "평소 대화"));
                seq += 1;
            }
        }
        // Inject 3 bursts spanning chunk boundaries
        for center in [1_200_000i64, 2_000_000, 3_100_000] {
            for a in 0..45u32 {
                events.push(mk(seq, center + a as i64 * 200, 100 + a, "ㅋㅋㅋ 레전드 웃겨"));
                seq += 1;
            }
        }
        events.sort_by_key(|e| (e.time_ms, e.seq));
        let cfg = DetectConfig { sensitive: false, adaptive_quiet: true, ..Default::default() };
        let stream = analyze_events_streaming(events.clone(), 4_000_000, &cfg, &[]);
        let fast = analyze_events_fast(&events, 4_000_000, &cfg, &[], 4);
        assert_eq!(serde_json::to_string(&stream.windows).unwrap(), serde_json::to_string(&fast.windows).unwrap());
        assert_eq!(serde_json::to_string(&stream.markers).unwrap(), serde_json::to_string(&fast.markers).unwrap());
    }
}
