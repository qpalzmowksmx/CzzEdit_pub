use regex::Regex;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;
use unicode_normalization::UnicodeNormalization;

use crate::error::{AppError, Result};

fn bidi_control_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"[\x00-\x08\x0b\x0c\x0e-\x1f\x7f\u{202a}-\u{202e}\u{2066}-\u{2069}]").unwrap()
    })
}

fn control_space_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"[\x00-\x1f\x7f]+").unwrap())
}

fn emote_token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"\{:([^:{}\s]+):\}").unwrap())
}

pub fn normalized(text: &str) -> String {
    let nfc: String = text.nfc().collect();
    let lower = nfc.to_lowercase();
    let collapsed = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    // Collapse runs of 3+ identical chars down to 2 (matches Python v0.4 common.normalized)
    let mut out = String::with_capacity(collapsed.len());
    let mut prev: Option<char> = None;
    let mut run = 0usize;
    for ch in collapsed.chars() {
        if prev == Some(ch) {
            run += 1;
            if run <= 2 {
                out.push(ch);
            }
        } else {
            prev = Some(ch);
            run = 1;
            out.push(ch);
        }
    }
    out
}

pub fn csv_safe(value: &str) -> String {
    let cleaned = bidi_control_re().replace_all(value, "");
    let s = cleaned.as_ref();
    let trimmed = s.trim_start_matches(' ');
    let dangerous = s.starts_with('\t')
        || s.starts_with('\r')
        || trimmed.starts_with('=')
        || trimmed.starts_with('+')
        || trimmed.starts_with('-')
        || trimmed.starts_with('@');
    if dangerous {
        format!("'{}", s)
    } else {
        s.to_string()
    }
}

pub fn csv_field(value: &str) -> String {
    let safe = csv_safe(value);
    if safe.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", safe.replace('"', "\"\""))
    } else {
        safe
    }
}

pub fn clean_phrase(text: &str, limit: usize) -> String {
    let cleaned = control_space_re().replace_all(text, " ");
    let replaced = emote_token_re()
        .replace_all(cleaned.trim(), ":$1:")
        .into_owned();
    let collapsed = collapse_emote_runs(&replaced);
    let count = collapsed.chars().count();
    if count > limit && limit > 0 {
        let mut out: String = collapsed.chars().take(limit - 1).collect();
        out.push('…');
        out
    } else {
        collapsed
    }
}

fn collapse_emote_runs(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while !rest.is_empty() {
        if rest.starts_with(':') {
            if let Some(end_rel) = rest[1..].find(':') {
                let token = &rest[..end_rel + 2];
                if token.len() > 2 && !token.contains(char::is_whitespace) {
                    let mut count = 1usize;
                    let mut after = &rest[token.len()..];
                    while after.starts_with(token) {
                        count += 1;
                        after = &after[token.len()..];
                    }
                    out.push_str(token);
                    if count > 1 {
                        out.push_str(&format!("×{}", count));
                    }
                    rest = after;
                    continue;
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    out
}

pub fn format_hms(ms: i64) -> String {
    let total_sec = ms.max(0) / 1000;
    let h = total_sec / 3600;
    let m = (total_sec / 60) % 60;
    let s = total_sec % 60;
    format!("{:02}:{:02}:{:02}", h, m, s)
}

pub fn format_stamp_ms(ms: i64) -> String {
    let clamped = ms.max(0);
    let total_sec = clamped / 1000;
    let millis = clamped % 1000;
    let h = total_sec / 3600;
    let m = (total_sec / 60) % 60;
    let s = total_sec % 60;
    format!("{:02}:{:02}:{:02}.{:03}", h, m, s, millis)
}

pub fn parse_timecode_ms(raw: &str) -> Result<i64> {
    let s = raw.trim();
    let (hms, frac) = match s.split_once('.') {
        Some((a, b)) => (a, Some(b)),
        None => (s, None),
    };
    let parts: Vec<&str> = hms.split(':').collect();
    let (h, m, sec): (i64, i64, i64) = match parts.as_slice() {
        [mm, ss] => (
            0,
            mm.parse().map_err(|_| AppError::input("시각 형식을 확인해 주세요."))?,
            ss.parse().map_err(|_| AppError::input("시각 형식을 확인해 주세요."))?,
        ),
        [hh, mm, ss] => (
            hh.parse().map_err(|_| AppError::input("시각 형식을 확인해 주세요."))?,
            mm.parse().map_err(|_| AppError::input("시각 형식을 확인해 주세요."))?,
            ss.parse().map_err(|_| AppError::input("시각 형식을 확인해 주세요."))?,
        ),
        _ => return Err(AppError::input("시각 형식을 확인해 주세요.")),
    };
    if h < 0 || !(0..60).contains(&m) || !(0..60).contains(&sec) {
        return Err(AppError::input("시각 범위를 확인해 주세요."));
    }
    let ms = match frac {
        None => 0i64,
        Some(f) if f.len() <= 3 && f.chars().all(|c| c.is_ascii_digit()) => {
            let mut padded = f.to_string();
            while padded.len() < 3 {
                padded.push('0');
            }
            padded.parse().unwrap_or(0)
        }
        _ => return Err(AppError::input("밀리초 형식을 확인해 주세요.")),
    };
    Ok(((h * 3600 + m * 60 + sec) * 1000) + ms)
}

pub fn fps_nominal(fps: f64) -> Result<i64> {
    if (fps - 24.0).abs() < 1e-6 {
        Ok(24)
    } else if (fps - 29.97).abs() < 1e-3 || (fps - 30.0).abs() < 1e-6 {
        Ok(30)
    } else if (fps - 59.94).abs() < 1e-3 || (fps - 60.0).abs() < 1e-6 {
        Ok(60)
    } else {
        Err(AppError::input("fps는 24, 29.97, 30, 59.94, 60 중 하나여야 합니다."))
    }
}

/// Non-drop-frame (NDF) SMPTE timecode `HH:MM:SS:FF`.
pub fn format_timecode(ms: i64, fps: f64) -> Result<String> {
    let nominal = fps_nominal(fps)?;
    let clamped = ms.max(0);
    let total_frames = ((clamped as f64 / 1000.0) * fps).floor() as i64;
    let frames = total_frames % nominal;
    let total_sec = total_frames / nominal;
    let sec = total_sec % 60;
    let min = (total_sec / 60) % 60;
    let hr = total_sec / 3600;
    Ok(format!("{:02}:{:02}:{:02}:{:02}", hr, min, sec, frames))
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hex::encode(hasher.finalize())
}

pub fn is_uuid32_lower(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub fn strip_control_chars(s: &str) -> String {
    control_space_re().replace_all(s, " ").into_owned()
}
