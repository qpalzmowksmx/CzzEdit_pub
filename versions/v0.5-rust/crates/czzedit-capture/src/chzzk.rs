use czzedit_core::{sha256_hex, AppError, Result};
use regex::Regex;
use reqwest::redirect::Policy;
use reqwest::header::{HeaderMap, HeaderValue, REFERER, USER_AGENT};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const VOD_API: &str = "https://api.chzzk.naver.com";
const COMMENT_API: &str = "https://apis.naver.com/nng_main/nng_comment_api/v1";

fn video_url_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^https://chzzk\.naver\.com/video/([0-9]{1,20})/?(?:[?#].*)?$").unwrap())
}

fn bare_digits_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^[0-9]{1,20}$").unwrap())
}

fn comment_time_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"(?:\d+:\d{2}(?::\d{2})?|(?:\d+시간\s*)?\d+분\s*\d+초)").unwrap()
    })
}

fn comment_range_sep_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^\s*(?:~|〜|～|-|–|—)\s*$").unwrap())
}

fn kor_duration_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(?:(\d+)시간\s*)?(\d+)분\s*(\d+)초$").unwrap())
}

pub fn parse_video_id(raw: &str) -> Result<String> {
    let s = raw.trim();
    if bare_digits_re().is_match(s) {
        return Ok(s.to_string());
    }
    if let Some(cap) = video_url_re().captures(s) {
        if let Some(m) = cap.get(1) {
            return Ok(m.as_str().to_string());
        }
    }
    Err(AppError::new(
        "INVALID_URL",
        "https://chzzk.naver.com/video/영상번호 형식으로 입력해 주세요.",
    ))
}

/// RFC 2104 HMAC-SHA256 truncated to 24 lowercase hex chars (matches Python v0.4).
pub fn hmac_author_key(salt_hex: &str, raw_user_hash: Option<&str>) -> Option<String> {
    let user = raw_user_hash?;
    let mut key = hex::decode(salt_hex).ok()?;
    const BLOCK: usize = 64;
    if key.len() > BLOCK {
        let mut h = Sha256::new();
        h.update(&key);
        key = h.finalize().to_vec();
    }
    key.resize(BLOCK, 0u8);
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(user.as_bytes());
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let full = hex::encode(outer.finalize());
    Some(full[..24].to_string())
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoMeta {
    pub video_id: String,
    pub title: String,
    pub duration_ms: i64,
    pub playback_url: Option<String>,
    pub adult: bool,
}

#[derive(Debug, Clone)]
pub struct RawChatRow {
    pub time_ms: i64,
    pub user_id_hash: Option<String>,
    pub content: String,
}

#[derive(Debug, Clone)]
pub struct ChatPage {
    pub raw_json: Value,
    pub rows: Vec<RawChatRow>,
    pub following_count: usize,
    pub following_same_time: Option<i64>,
    pub next_cursor: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommentsCapture {
    pub video_id: String,
    pub source: String,
    pub comments: Vec<Value>,
    pub recommendations: Vec<Value>,
    pub manifest: Value,
}

pub struct ChzzkClient {
    vod_client: reqwest::Client,
    comment_client: reqwest::Client,
}

fn validate_and_clamp_chat_time(t: i64, reported_duration_ms: i64) -> Result<i64> {
    if t < 0 || t > reported_duration_ms + 120_000 {
        return Err(AppError::new(
            "SCHEMA_CHANGED",
            "채팅 시각이 영상 범위를 벗어났습니다.",
        ));
    }
    Ok(t.min(reported_duration_ms))
}

impl ChzzkClient {
    pub fn new() -> Result<Self> {
        let mut headers = HeaderMap::new();
        headers.insert(USER_AGENT, HeaderValue::from_static("Mozilla/5.0"));
        headers.insert(REFERER, HeaderValue::from_static("https://chzzk.naver.com/"));

        let vod_policy = Policy::custom(|attempt| {
            let url = attempt.url();
            if attempt.previous().len() >= 3 {
                return attempt.error("too many redirects");
            }
            if url.scheme() == "https" && url.host_str() == Some("api.chzzk.naver.com") {
                attempt.follow()
            } else {
                attempt.error("blocked unexpected redirect")
            }
        });

        let vod_client = reqwest::Client::builder()
            .default_headers(headers.clone())
            .redirect(vod_policy)
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::new("NETWORK", format!("HTTP 클라이언트 초기화 실패: {}", e)))?;

        let comment_client = reqwest::Client::builder()
            .default_headers(headers)
            .redirect(Policy::none())
            .timeout(Duration::from_secs(20))
            .build()
            .map_err(|e| AppError::new("NETWORK", format!("댓글 클라이언트 초기화 실패: {}", e)))?;

        Ok(Self {
            vod_client,
            comment_client,
        })
    }

    async fn get_content(&self, client: &reqwest::Client, url: &str, cancel: &Arc<AtomicBool>) -> Result<Value> {
        for attempt in 0..5u32 {
            if cancel.load(Ordering::Relaxed) {
                return Err(AppError::new(
                    "CANCELLED",
                    "수집을 중단했습니다. 저장된 위치에서 이어받을 수 있습니다.",
                ));
            }
            let resp = match client.get(url).send().await {
                Ok(r) => r,
                Err(_) => {
                    if attempt == 4 {
                        return Err(AppError::new(
                            "NETWORK",
                            "네트워크 요청에 실패했습니다. 연결을 확인한 뒤 이어받기를 눌러 주세요.",
                        ));
                    }
                    sleep_cancelable(1u64 << attempt, cancel).await?;
                    continue;
                }
            };
            let status = resp.status().as_u16();
            if matches!(status, 429 | 500 | 502 | 503 | 504) {
                if attempt == 4 {
                    return Err(AppError::new(
                        "RETRY_EXHAUSTED",
                        "서버 응답이 지연됩니다. 잠시 후 이어받아 주세요.",
                    ));
                }
                sleep_cancelable(1u64 << attempt, cancel).await?;
                continue;
            }
            if status == 401 {
                return Err(AppError::new(
                    "LOGIN_REQUIRED",
                    "일반 시청 계정 로그인이 필요합니다. 로그인 모드는 Python v0.4에서 실행해 주세요.",
                ));
            }
            if status == 403 || status == 404 {
                return Err(AppError::new(
                    "ACCESS_DENIED",
                    "영상 또는 채팅에 접근할 수 없습니다. 시청 권한·삭제 여부를 확인해 주세요.",
                ));
            }
            if status != 200 {
                return Err(AppError::new(
                    "HTTP_ERROR",
                    format!("채팅 서버가 HTTP {}을 반환했습니다.", status),
                ));
            }
            let bytes = resp
                .bytes()
                .await
                .map_err(|_| AppError::new("NETWORK", "응답 본문을 읽지 못했습니다."))?;
            if bytes.len() > 8 * 1024 * 1024 {
                return Err(AppError::new("RESPONSE_TOO_LARGE", "응답 크기가 예상 범위를 넘었습니다."));
            }
            let payload: Value = serde_json::from_slice(&bytes)
                .map_err(|_| AppError::new("SCHEMA_CHANGED", "서버가 올바른 JSON을 반환하지 않았습니다."))?;
            let code = payload.get("code").and_then(|v| v.as_i64().or_else(|| v.as_str().and_then(|s| s.parse().ok())));
            if code == Some(401) {
                return Err(AppError::new(
                    "LOGIN_REQUIRED",
                    "일반 시청 계정 로그인이 필요합니다. 로그인 모드는 Python v0.4에서 실행해 주세요.",
                ));
            }
            if code == Some(403) || code == Some(404) {
                return Err(AppError::new(
                    "ACCESS_DENIED",
                    "이 계정으로 영상 또는 채팅을 열람할 수 없습니다.",
                ));
            }
            if code != Some(200) {
                return Err(AppError::new("SCHEMA_CHANGED", "서버 응답 코드가 예상과 다릅니다."));
            }
            let content = payload
                .get("content")
                .cloned()
                .filter(|v| v.is_object())
                .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "서버 응답 내용이 예상한 형식과 다릅니다."))?;
            return Ok(content);
        }
        Err(AppError::new("NETWORK", "요청 재시도 한도를 초과했습니다."))
    }

    pub async fn fetch_video_meta(&self, video_id: &str, cancel: &Arc<AtomicBool>) -> Result<VideoMeta> {
        let vid = parse_video_id(video_id)?;
        let url = format!("{}/service/v3/videos/{}", VOD_API, vid);
        let data = self.get_content(&self.vod_client, &url, cancel).await?;
        let duration = data
            .get("duration")
            .and_then(|v| v.as_f64())
            .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "영상 길이를 확인할 수 없습니다."))?;
        if !(duration > 0.0 && duration <= 31.0 * 24.0 * 3600.0) {
            return Err(AppError::new("SCHEMA_CHANGED", "영상 길이 범위가 올바르지 않습니다."));
        }
        let title = data
            .get("videoTitle")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "영상 제목을 확인할 수 없습니다."))?
            .to_string();
        if let Some(no) = data.get("videoNo") {
            let no_s = no.as_i64().map(|n| n.to_string()).or_else(|| no.as_str().map(|s| s.to_string()));
            if let Some(actual) = no_s {
                if actual != vid {
                    return Err(AppError::new("SOURCE_CHANGED", "요청한 영상과 응답 영상이 다릅니다."));
                }
            }
        }
        if data.get("videoChatEnabled").and_then(|v| v.as_bool()) == Some(false) {
            return Err(AppError::new("CHAT_UNAVAILABLE", "이 다시보기는 채팅 제공이 꺼져 있습니다."));
        }
        let adult = data.get("adult").and_then(|v| v.as_bool()).unwrap_or(false)
            || !data.get("paidProductId").map(|v| v.is_null()).unwrap_or(true)
            || data.get("paidProduct").and_then(|v| v.as_bool()).unwrap_or(false)
            || !data.get("encryptionType").map(|v| v.is_null()).unwrap_or(true);
        let playback_url = if adult { None } else { extract_public_hls(&data) };
        Ok(VideoMeta {
            video_id: vid,
            title,
            duration_ms: (duration * 1000.0).round() as i64,
            playback_url,
            adult,
        })
    }

    pub async fn fetch_chat_page(
        &self,
        video_id: &str,
        cursor: i64,
        reported_duration_ms: i64,
        cancel: &Arc<AtomicBool>,
    ) -> Result<ChatPage> {
        let vid = parse_video_id(video_id)?;
        let url = format!(
            "{}/service/v1/videos/{}/chats?playerMessageTime={}&previousVideoChatSize=50",
            VOD_API, vid, cursor
        );
        let data = self.get_content(&self.vod_client, &url, cancel).await?;
        let previous = data
            .get("previousVideoChats")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "이전 채팅 목록 형식이 변경되었습니다."))?;
        let following = data
            .get("videoChats")
            .and_then(|v| v.as_array())
            .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "채팅 목록 형식이 변경되었습니다."))?;
        if !data.as_object().map(|m| m.contains_key("nextPlayerMessageTime")).unwrap_or(false) {
            return Err(AppError::new("SCHEMA_CHANGED", "nextPlayerMessageTime 필드가 없습니다."));
        }

        let mut rows = Vec::with_capacity(previous.len() + following.len());
        let mut following_times = HashSet::new();
        let mut max_following = None;

        for (is_prev, slice) in [(true, previous), (false, following)] {
            for item in slice {
                let obj = item
                    .as_object()
                    .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "채팅 항목이 객체가 아닙니다."))?;
                let t = obj
                    .get("playerMessageTime")
                    .and_then(|v| v.as_i64())
                    .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "채팅 시각 필드를 해석하지 못했습니다."))?;
                let content = obj
                    .get("content")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| AppError::new("SCHEMA_CHANGED", "채팅 본문 필드를 해석하지 못했습니다."))?
                    .to_string();
                let user_id_hash = match obj.get("userIdHash") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(s)) => Some(s.clone()),
                    _ => return Err(AppError::new("SCHEMA_CHANGED", "작성자 필드를 해석하지 못했습니다.")),
                };
                let clamped_t = validate_and_clamp_chat_time(t, reported_duration_ms)?;
                if (is_prev && t > cursor) || (!is_prev && t <= cursor) {
                    return Err(AppError::new(
                        "BOUNDARY_CHANGED",
                        "채팅 페이지의 시간 경계가 예상과 다릅니다. 원문을 보존하고 중단했습니다.",
                    ));
                }
                if !is_prev {
                    following_times.insert(t);
                    max_following = Some(max_following.map_or(t, |m: i64| m.max(t)));
                }
                rows.push(RawChatRow {
                    time_ms: clamped_t,
                    user_id_hash,
                    content,
                });
            }
        }

        let next_cursor = match data.get("nextPlayerMessageTime") {
            None | Some(Value::Null) => None,
            Some(Value::Number(n)) => {
                let nc = n.as_i64().ok_or_else(|| AppError::new("SCHEMA_CHANGED", "다음 조회 위치가 정수가 아닙니다."))?;
                if nc < cursor || following.is_empty() || nc <= cursor || Some(nc) != max_following {
                    return Err(AppError::new("PAGE_STALLED", "다음 채팅 위치가 진행되지 않거나 페이지와 일치하지 않습니다."));
                }
                Some(nc)
            }
            _ => return Err(AppError::new("SCHEMA_CHANGED", "다음 조회 위치 형식이 올바르지 않습니다.")),
        };

        let following_count = following.len();
        let following_same_time = if following_count >= 200 && following_times.len() == 1 {
            following_times.into_iter().next()
        } else {
            None
        };

        Ok(ChatPage {
            raw_json: data,
            rows,
            following_count,
            following_same_time,
            next_cursor,
        })
    }

    pub async fn fetch_public_comments(
        &self,
        video_id: &str,
        duration_ms: i64,
        salt_hex: &str,
        max_pages: usize,
        cancel: &Arc<AtomicBool>,
    ) -> Result<CommentsCapture> {
        let vid = parse_video_id(video_id)?;
        let base_path = format!("{}/type/STREAMING_VIDEO/id/{}/comments", COMMENT_API, vid);
        let mut by_id: BTreeMap<String, Value> = BTreeMap::new();
        let mut pages = 0usize;
        let mut issues: Vec<String> = Vec::new();
        let mut total: Option<i64> = None;

        for page in 0..max_pages {
            if cancel.load(Ordering::Relaxed) {
                issues.push("CANCELLED".into());
                break;
            }
            let url = format!(
                "{}?limit=30&offset={}&orderType=ASC&pagingType=PAGE",
                base_path,
                page * 30
            );
            let data = match self.get_content(&self.comment_client, &url, cancel).await {
                Ok(d) => d,
                Err(e) => {
                    if by_id.is_empty() {
                        return Err(e);
                    }
                    issues.push(e.code.to_string());
                    break;
                }
            };
            if data.get("commentActive").and_then(|v| v.as_bool()) == Some(false) {
                return Err(AppError::new("COMMENTS_DISABLED", "영상 댓글이 비활성화되어 있습니다."));
            }
            let Some(block) = data.get("comments").and_then(|v| v.as_object()) else {
                issues.push("COMMENT_SCHEMA".into());
                break;
            };
            let Some(arr) = block.get("data").and_then(|v| v.as_array()) else {
                issues.push("COMMENT_SCHEMA".into());
                break;
            };
            total = block.get("commentCount").and_then(|v| v.as_i64());
            let before = by_id.len();
            if let Some(best) = data.get("bestComments").and_then(|v| v.as_array()) {
                collect_comment_items(best, &vid, &mut by_id);
            }
            collect_comment_items(arr, &vid, &mut by_id);
            pages += 1;
            if let Some(tot) = total {
                if ((page + 1) * 30) as i64 >= tot {
                    break;
                }
            }
            if arr.is_empty() || by_id.len() == before {
                break;
            }
        }

        // Fetch replies best-effort within remaining page budget
        let parent_ids: Vec<(String, i64)> = by_id
            .iter()
            .filter_map(|(cid, v)| {
                let parent = v.get("parentCommentId").and_then(|p| p.as_i64()).unwrap_or(0);
                let rc = v.get("replyCount").and_then(|p| p.as_i64()).unwrap_or(0);
                if parent == 0 && rc > 0 { Some((cid.clone(), rc)) } else { None }
            })
            .collect();
        for (cid, expected) in parent_ids {
            if pages >= max_pages || cancel.load(Ordering::Relaxed) {
                break;
            }
            let mut cursor = 0i64;
            loop {
                let child_cnt = by_id
                    .values()
                    .filter(|v| v.get("parentCommentId").and_then(|p| p.as_i64()).map(|n| n.to_string()).as_deref() == Some(&cid))
                    .count() as i64;
                if child_cnt >= expected || pages >= max_pages {
                    break;
                }
                let url = format!("{}/{}/replyComments?offset={}", base_path, cid, cursor);
                let Ok(data) = self.get_content(&self.comment_client, &url, cancel).await else {
                    issues.push("reply_incomplete".into());
                    break;
                };
                let Some(rows) = data.get("comments").and_then(|c| c.get("data")).and_then(|d| d.as_array()) else {
                    issues.push("reply_incomplete".into());
                    break;
                };
                if rows.is_empty() {
                    issues.push("reply_incomplete".into());
                    break;
                }
                collect_comment_items(rows, &vid, &mut by_id);
                pages += 1;
                let next = rows
                    .last()
                    .and_then(|r| r.get("comment"))
                    .and_then(|c| c.get("commentId"))
                    .and_then(|i| i.as_i64())
                    .unwrap_or(cursor);
                if next == cursor {
                    break;
                }
                cursor = next;
            }
        }

        let (comments, recommendations) = finalize_comments(&vid, by_id.into_values().collect(), duration_ms, salt_hex, "website");
        Ok(CommentsCapture {
            video_id: vid,
            source: "website".into(),
            comments,
            recommendations,
            manifest: json!({
                "state": if issues.is_empty() { "finished" } else { "partial" },
                "issues": issues,
                "pages": pages,
                "reported_count": total,
                "completeness": "unverified",
            }),
        })
    }
}

pub fn capture_pasted_comments(video_id: &str, text: &str, duration_ms: i64, salt_hex: &str) -> Result<CommentsCapture> {
    if text.chars().count() > 12_000 {
        return Err(AppError::input("붙여넣기는 12,000자 이하 텍스트여야 합니다."));
    }
    let cid = sha256_hex(text.as_bytes())[..24].to_string();
    let row = json!({
        "comment_id": cid,
        "content": text,
        "user_id": Value::Null,
        "parentCommentId": 0,
        "deleted": false,
        "secret": false,
        "hideByCleanBot": false,
    });
    let (comments, recommendations) = finalize_comments(video_id, vec![row], duration_ms, salt_hex, "manual_paste");
    Ok(CommentsCapture {
        video_id: video_id.to_string(),
        source: "manual_paste".into(),
        comments,
        recommendations,
        manifest: json!({"state": "partial", "issues": ["manual_paste"], "pages": 0}),
    })
}

fn collect_comment_items(items: &[Value], video_id: &str, out: &mut BTreeMap<String, Value>) {
    for item in items {
        let Some(row) = item.get("comment").and_then(|v| v.as_object()) else {
            continue;
        };
        let Some(cid_num) = row.get("commentId").and_then(|v| v.as_i64()) else {
            continue;
        };
        let Some(content) = row.get("content").and_then(|v| v.as_str()) else {
            continue;
        };
        if let Some(obj_id) = row.get("objectId") {
            let s = obj_id.as_i64().map(|n| n.to_string()).or_else(|| obj_id.as_str().map(|x| x.to_string()));
            if let Some(actual) = s {
                if actual != video_id {
                    continue;
                }
            }
        }
        let cid = cid_num.to_string();
        let uid = item.get("user").and_then(|u| u.get("userIdHash")).cloned().unwrap_or(Value::Null);
        out.insert(
            cid.clone(),
            json!({
                "comment_id": cid,
                "content": content,
                "parentCommentId": row.get("parentCommentId").cloned().unwrap_or(json!(0)),
                "createdDate": row.get("createdDate").cloned().unwrap_or(Value::Null),
                "modifiedDate": row.get("modifiedDate").cloned().unwrap_or(Value::Null),
                "deleted": row.get("deleted").cloned().unwrap_or(json!(false)),
                "secret": row.get("secret").cloned().unwrap_or(json!(false)),
                "hideByCleanBot": row.get("hideByCleanBot").cloned().unwrap_or(json!(false)),
                "replyCount": row.get("replyCount").cloned().unwrap_or(json!(0)),
                "user_id": uid,
            }),
        );
        if let Some(replies) = item.get("replyComments").and_then(|v| v.as_array()) {
            collect_comment_items(replies, video_id, out);
        }
    }
}

fn parse_comment_ms(text: &str) -> Option<i64> {
    if text.contains(':') {
        let parts: Vec<i64> = text.split(':').filter_map(|p| p.parse().ok()).collect();
        match parts.as_slice() {
            [m, s] if *s < 60 => Some((m * 60 + s) * 1000),
            [h, m, s] if *m < 60 && *s < 60 => Some((h * 3600 + m * 60 + s) * 1000),
            _ => None,
        }
    } else {
        let cap = kor_duration_re().captures(text)?;
        let h: i64 = cap.get(1).and_then(|m| m.as_str().parse().ok()).unwrap_or(0);
        let m: i64 = cap.get(2)?.as_str().parse().ok()?;
        let s: i64 = cap.get(3)?.as_str().parse().ok()?;
        if s >= 60 || (h > 0 && m >= 60) {
            return None;
        }
        Some((h * 3600 + m * 60 + s) * 1000)
    }
}

pub fn parse_comment_timestamps(text: &str, duration_ms: i64) -> Vec<(i64, Option<i64>, String, usize)> {
    let matches: Vec<_> = comment_time_re().find_iter(text).collect();
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0usize;
    while i < matches.len() {
        let m = matches[i];
        let start = parse_comment_ms(m.as_str());
        let mut end = None;
        let mut after = m.end();
        let mut next_i = i + 1;
        if next_i < matches.len() {
            let between = &text[after..matches[next_i].start()];
            if comment_range_sep_re().is_match(between) {
                end = parse_comment_ms(matches[next_i].as_str());
                after = matches[next_i].end();
                next_i += 1;
                if matches!( (start, end), (Some(s), Some(e)) if e <= s || e > duration_ms ) || end.is_none() {
                    i = next_i;
                    continue;
                }
            }
        }
        if let Some(s) = start {
            if s >= 0 && s < duration_ms && seen.insert((s, end)) {
                let stop = if next_i < matches.len() { matches[next_i].start() } else { text.len() };
                let desc = text[after..stop]
                    .trim_matches(|c: char| matches!(c, ' ' | '\n' | '\r' | '/' | '|' | '-' | '~'))
                    .to_string();
                out.push((s, end, desc, m.start()));
            }
        }
        i = next_i;
    }
    out
}

fn finalize_comments(
    video_id: &str,
    rows: Vec<Value>,
    duration_ms: i64,
    salt_hex: &str,
    source: &str,
) -> (Vec<Value>, Vec<Value>) {
    let mut clean = Vec::new();
    let mut recs = Vec::new();
    for mut row in rows {
        let user_raw = row.get("user_id").and_then(|v| v.as_str()).map(|s| s.to_string());
        if let Some(obj) = row.as_object_mut() {
            obj.remove("user_id");
            obj.insert(
                "author_key".into(),
                hmac_author_key(salt_hex, user_raw.as_deref())
                    .map(Value::String)
                    .unwrap_or(Value::Null),
            );
        }
        let hidden = row.get("deleted").and_then(|v| v.as_bool()).unwrap_or(false)
            || row.get("secret").and_then(|v| v.as_bool()).unwrap_or(false)
            || row.get("hideByCleanBot").and_then(|v| v.as_bool()).unwrap_or(false);
        let content = if hidden {
            String::new()
        } else {
            row.get("content").and_then(|v| v.as_str()).unwrap_or("").to_string()
        };
        let cid = row.get("comment_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let parsed = if hidden {
            Vec::new()
        } else {
            parse_comment_timestamps(&content, duration_ms)
        };
        if let Some(obj) = row.as_object_mut() {
            obj.insert("content".into(), Value::String(content.clone()));
            obj.insert(
                "status".into(),
                Value::String(
                    if hidden {
                        "unavailable"
                    } else if !parsed.is_empty() {
                        "parsed"
                    } else {
                        "no_timestamp"
                    }
                    .into(),
                ),
            );
            obj.insert("body_sha256".into(), Value::String(sha256_hex(content.as_bytes())));
        }
        for (start_ms, end_ms, desc, offset) in parsed {
            let sig = format!("{}|{}|{}|{}|{:?}", video_id, cid, content, start_ms, end_ms);
            let rid = sha256_hex(sig.as_bytes())[..32].to_string();
            recs.push(json!({
                "id": rid,
                "comment_id": cid,
                "source_type": "viewer_comment",
                "review_state": "미검토",
                "source": source,
                "start_ms": start_ms,
                "end_ms": end_ms,
                "description": desc,
                "offset": offset,
                "parse_kind": "text_timestamp",
            }));
        }
        clean.push(row);
    }
    (clean, recs)
}

fn extract_public_hls(data: &Value) -> Option<String> {
    let raw = data.get("liveRewindPlaybackJson")?.as_str()?;
    let pb: Value = serde_json::from_str(raw).ok()?;
    let meta = pb.get("meta")?;
    if meta.get("paidLive").and_then(|v| v.as_bool()).unwrap_or(false)
        || meta.get("playbackAuthType").and_then(|v| v.as_str()) != Some("NONE")
    {
        return None;
    }
    for media in pb.get("media")?.as_array()? {
        if media.get("protocol").and_then(|v| v.as_str()) != Some("HLS") {
            continue;
        }
        let url = media.get("path").and_then(|v| v.as_str())?;
        if url.starts_with("https://") {
            let rest = &url["https://".len()..];
            let host = rest.split('/').next().unwrap_or("");
            if host.ends_with(".navercdn.com") && !host.contains('@') {
                return Some(url.to_string());
            }
        }
    }
    None
}

async fn sleep_cancelable(secs: u64, cancel: &Arc<AtomicBool>) -> Result<()> {
    for _ in 0..(secs * 10) {
        if cancel.load(Ordering::Relaxed) {
            return Err(AppError::new(
                "CANCELLED",
                "수집을 중단했습니다. 저장된 위치에서 이어받을 수 있습니다.",
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_video_id_and_comment_timestamps() {
        assert_eq!(parse_video_id("16904568").unwrap(), "16904568");
        assert_eq!(
            parse_video_id("https://chzzk.naver.com/video/16904568?currentTime=10").unwrap(),
            "16904568"
        );
        assert!(parse_video_id("https://evil.example/video/16904568").is_err());

        let parsed = parse_comment_timestamps("01:02:03 재미있는 장면\n10:20~10:45 구간", 7_200_000);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, 3_723_000);
        assert_eq!(parsed[1].0, 620_000);
        assert_eq!(parsed[1].1, Some(645_000));
    }

    #[test]
    fn hmac_author_key_is_deterministic_24_hex() {
        let k1 = hmac_author_key("0011223344556677", Some("raw_user")).unwrap();
        let k2 = hmac_author_key("0011223344556677", Some("raw_user")).unwrap();
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 24);
        assert!(!k1.contains("raw_user"));
    }

    #[test]
    fn trailing_chat_time_clamps_within_grace_window() {
        let dur = 3_600_000;
        assert_eq!(validate_and_clamp_chat_time(dur + 5_000, dur).unwrap(), dur);
        assert_eq!(validate_and_clamp_chat_time(dur + 120_000, dur).unwrap(), dur);
        assert_eq!(validate_and_clamp_chat_time(12_345, dur).unwrap(), 12_345);
        assert!(validate_and_clamp_chat_time(-1, dur).is_err());
        assert!(validate_and_clamp_chat_time(dur + 180_000, dur).is_err());
    }
}
