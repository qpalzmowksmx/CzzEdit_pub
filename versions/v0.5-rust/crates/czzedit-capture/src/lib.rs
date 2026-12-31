pub mod chzzk;

use czzedit_core::{normalized, AppError, Result};
use regex::Regex;
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::OnceLock;

#[derive(Debug, Clone, Deserialize)]
pub struct SearchQuery {
    pub q: String,
    #[serde(default = "default_source")]
    pub source: String,
    pub chapter_start_ms: Option<i64>,
    pub chapter_end_ms: Option<i64>,
    #[serde(default = "default_true")]
    pub group_replies: bool,
    #[serde(default = "default_search_limit")]
    pub limit: usize,
}

fn default_source() -> String {
    "all".into()
}
fn default_true() -> bool {
    true
}
fn default_search_limit() -> usize {
    200
}

#[derive(Debug, Clone, Serialize)]
pub struct ReplyGroup {
    pub comment_id: String,
    pub count: usize,
    pub item_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchResponse {
    pub timeline_id: String,
    pub query_tokens: Vec<String>,
    pub total_matches: usize,
    pub items: Vec<Value>,
    pub reply_groups: Vec<ReplyGroup>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Chapter {
    pub index: usize,
    pub start_ms: i64,
    pub end_ms: i64,
    pub title: String,
    pub origin_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ClusterQuery {
    pub q: String,
    #[serde(default = "default_match_mode")]
    pub r#match: String,
    #[serde(default = "default_window_ms")]
    pub window_ms: i64,
    #[serde(default = "default_min_hits")]
    pub min_hits: usize,
    #[serde(default = "default_min_authors")]
    pub min_authors: usize,
    #[serde(default = "default_cluster_limit")]
    pub limit: usize,
}

fn default_match_mode() -> String {
    "all".into()
}
fn default_window_ms() -> i64 {
    30_000
}
fn default_min_hits() -> usize {
    3
}
fn default_min_authors() -> usize {
    2
}
fn default_cluster_limit() -> usize {
    30
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatCluster {
    pub start_ms: i64,
    pub end_ms: i64,
    pub peak_ms: i64,
    pub hit_count: usize,
    pub unique_authors: usize,
    pub sample_event_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ClusterResponse {
    pub session_id: String,
    pub clusters: Vec<ChatCluster>,
}

fn parse_keywords(raw: &str, max_count: usize) -> Result<Vec<String>> {
    let tokens: Vec<String> = raw
        .split_whitespace()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| normalized(s))
        .collect();
    if tokens.is_empty() || tokens.len() > max_count {
        return Err(AppError::input(format!(
            "검색어는 공백으로 구분해 1~{}개 입력해 주세요.",
            max_count
        )));
    }
    if tokens.iter().any(|t| {
        let len = t.chars().count();
        len == 0 || len > 40
    }) {
        return Err(AppError::input("각 검색어는 1~40자여야 합니다."));
    }
    Ok(tokens)
}

fn load_timeline_body(conn: &Connection, timeline_id: &str) -> Result<Value> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT body FROM records WHERE id=?1 AND kind='timeline'",
            params![timeline_id],
            |r| r.get(0),
        )
        .ok();
    let body_str = raw.ok_or_else(|| AppError::not_found("타임라인을 찾을 수 없습니다."))?;
    Ok(serde_json::from_str(&body_str)?)
}

/// SRC-01: Multi-keyword AND timeline search matching individual entry description/title
/// (never matching full parent `comment_text` indiscriminately).
pub fn search_timeline(conn: &Connection, timeline_id: &str, query: &SearchQuery) -> Result<SearchResponse> {
    let tokens = parse_keywords(&query.q, 8)?;
    if !matches!(query.source.as_str(), "all" | "rule" | "viewer_comment" | "ai") {
        return Err(AppError::input("source는 all, rule, viewer_comment, ai 중 하나여야 합니다."));
    }
    if !(1..=500).contains(&query.limit) {
        return Err(AppError::input("limit은 1~500 사이여야 합니다."));
    }
    if let (Some(a), Some(b)) = (query.chapter_start_ms, query.chapter_end_ms) {
        if a < 0 || b <= a {
            return Err(AppError::input("챕터 범위를 확인해 주세요."));
        }
    }

    let body = load_timeline_body(conn, timeline_id)?;
    let empty_vec = vec![];
    let raw_items = body
        .get("items")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty_vec);

    let mut matched = Vec::new();
    for item in raw_items {
        let src_type = item.get("source_type").and_then(|v| v.as_str()).unwrap_or("");
        if query.source != "all" && src_type != query.source {
            continue;
        }
        let anchor = item.get("anchor_ms").and_then(|v| v.as_i64()).unwrap_or(0);
        let clip_start = item.get("clip_start_ms").and_then(|v| v.as_i64()).unwrap_or(anchor);
        let clip_end = item.get("clip_end_ms").and_then(|v| v.as_i64()).unwrap_or(anchor + 1);
        if let Some(cs) = query.chapter_start_ms {
            let ce = query.chapter_end_ms.unwrap_or(i64::MAX);
            // Half-open overlap check with chapter range
            if !(clip_start < ce && cs < clip_end.max(anchor + 1)) && !(anchor >= cs && anchor < ce) {
                continue;
            }
        }
        let desc = item.get("description").and_then(|v| v.as_str()).unwrap_or("");
        let title = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
        let haystack = normalized(&format!("{} {}", desc, title)).replace(' ', "");
        let compact_hay = normalized(&format!("{} {}", desc, title));
        let all_match = tokens.iter().all(|tok| {
            let tok_no_sp = tok.replace(' ', "");
            compact_hay.contains(tok) || haystack.contains(&tok_no_sp)
        });
        if all_match {
            matched.push(item.clone());
        }
    }

    let total_matches = matched.len();
    let limited: Vec<Value> = matched.into_iter().take(query.limit).collect();

    let mut reply_groups = Vec::new();
    if query.group_replies {
        let mut by_parent: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for item in &limited {
            if item.get("source_type").and_then(|v| v.as_str()) == Some("viewer_comment") {
                if let (Some(pid), Some(id)) = (
                    item.get("comment_id").and_then(|v| v.as_str()),
                    item.get("id").and_then(|v| v.as_str()),
                ) {
                    by_parent.entry(pid.to_string()).or_default().push(id.to_string());
                }
            }
        }
        for (comment_id, item_ids) in by_parent {
            let count = item_ids.len();
            reply_groups.push(ReplyGroup {
                comment_id,
                count,
                item_ids,
            });
        }
    }

    Ok(SearchResponse {
        timeline_id: timeline_id.to_string(),
        query_tokens: tokens,
        total_matches,
        items: limited,
        reply_groups,
    })
}

fn chapter_pattern_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"^(\d+\s*부|🌸|챕터|chapter\s*\d+)").unwrap())
}

/// SRC-03: Extract chapter intervals `[start_ms, next_start_ms)` from viewer_comment entries.
pub fn extract_chapters(conn: &Connection, timeline_id: &str) -> Result<Vec<Chapter>> {
    let body = load_timeline_body(conn, timeline_id)?;
    let duration_ms = body.get("duration_ms").and_then(|v| v.as_i64()).unwrap_or(0);
    let empty_vec = vec![];
    let items = body
        .get("items")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty_vec);

    let mut vc: Vec<(i64, String, Option<String>)> = items
        .iter()
        .filter(|i| i.get("source_type").and_then(|v| v.as_str()) == Some("viewer_comment"))
        .map(|i| {
            let ms = i.get("anchor_ms").and_then(|v| v.as_i64()).unwrap_or(0);
            let desc = i
                .get("description")
                .or_else(|| i.get("title"))
                .and_then(|v| v.as_str())
                .unwrap_or("챕터")
                .trim()
                .to_string();
            let oid = i.get("origin_id").and_then(|v| v.as_str()).map(|s| s.to_string());
            (ms, desc, oid)
        })
        .collect();
    vc.sort_by_key(|x| x.0);

    let mut marks: Vec<(i64, String, Option<String>)> = Vec::new();
    for (idx, (ms, desc, oid)) in vc.iter().enumerate() {
        let gap_ok = idx == 0 || (ms - vc[idx - 1].0) >= 600_000;
        let is_pat = chapter_pattern_re().is_match(&desc.to_lowercase());
        if gap_ok || is_pat {
            if marks.last().map(|last| ms - last.0 >= 60_000).unwrap_or(true) {
                marks.push((*ms, desc.clone(), oid.clone()));
            }
        }
    }

    let mut chapters = Vec::new();
    for (i, (start_ms, title, origin_id)) in marks.iter().enumerate() {
        let end_ms = marks
            .get(i + 1)
            .map(|n| n.0)
            .unwrap_or(duration_ms.max(*start_ms + 1));
        if end_ms > *start_ms {
            chapters.push(Chapter {
                index: i + 1,
                start_ms: *start_ms,
                end_ms,
                title: title.clone(),
                origin_id: origin_id.clone(),
            });
        }
    }
    Ok(chapters)
}

/// SRC-02: Streaming SQLite keyword cluster search. NEVER returns raw chat text or author IDs.
pub fn search_chat_clusters(
    conn: &Connection,
    session_id: &str,
    query: &ClusterQuery,
) -> Result<ClusterResponse> {
    let exists: Option<i64> = conn
        .query_row("SELECT 1 FROM sessions WHERE id=?1", params![session_id], |r| r.get(0))
        .ok();
    if exists.is_none() {
        return Err(AppError::not_found("VOD 작업을 찾을 수 없습니다."));
    }
    let tokens = parse_keywords(&query.q, 5)?;
    let match_all = match query.r#match.as_str() {
        "all" => true,
        "any" => false,
        _ => return Err(AppError::input("match는 all 또는 any여야 합니다.")),
    };
    if !(5_000..=180_000).contains(&query.window_ms) {
        return Err(AppError::input("window_ms는 5000~180000 사이여야 합니다."));
    }
    if !(1..=100).contains(&query.min_hits) {
        return Err(AppError::input("min_hits는 1~100 사이여야 합니다."));
    }
    if !(1..=50).contains(&query.min_authors) {
        return Err(AppError::input("min_authors는 1~50 사이여야 합니다."));
    }
    if !(1..=100).contains(&query.limit) {
        return Err(AppError::input("limit은 1~100 사이여야 합니다."));
    }

    let mut stmt = conn.prepare(
        "SELECT event_id, time_ms, author_key, content FROM events WHERE session_id=?1 ORDER BY time_ms, seq",
    )?;
    let mut rows = stmt.query(params![session_id])?;

    struct Hit {
        event_id: String,
        time_ms: i64,
        author_id: Option<u32>,
    }
    let mut author_map: HashMap<String, u32> = HashMap::new();
    let mut next_aid = 0u32;
    let mut win: VecDeque<Hit> = VecDeque::new();
    let mut raw_clusters: Vec<(i64, i64, i64, usize, usize, Vec<String>)> = Vec::new();

    while let Some(row) = rows.next()? {
        let content: String = row.get(3)?;
        let norm = normalized(&content);
        let matched = if match_all {
            tokens.iter().all(|t| norm.contains(t))
        } else {
            tokens.iter().any(|t| norm.contains(t))
        };
        if !matched {
            continue;
        }
        let event_id: String = row.get(0)?;
        let time_ms: i64 = row.get(1)?;
        let author_key: Option<String> = row.get(2)?;
        let author_id = author_key.map(|k| {
            if let Some(&id) = author_map.get(&k) {
                id
            } else {
                let id = next_aid;
                next_aid += 1;
                author_map.insert(k, id);
                id
            }
        });
        while let Some(front) = win.front() {
            if time_ms - front.time_ms > query.window_ms {
                win.pop_front();
            } else {
                break;
            }
        }
        win.push_back(Hit {
            event_id,
            time_ms,
            author_id,
        });
        let authors: HashSet<u32> = win.iter().filter_map(|h| h.author_id).collect();
        if win.len() >= query.min_hits && authors.len() >= query.min_authors {
            let start_ms = win.front().unwrap().time_ms;
            let end_ms = win.back().unwrap().time_ms + 1;
            let peak_ms = (start_ms + end_ms) / 2;
            let sample_ids: Vec<String> = win.iter().take(5).map(|h| h.event_id.clone()).collect();
            if let Some(last) = raw_clusters.last_mut() {
                if start_ms <= last.1 {
                    last.1 = last.1.max(end_ms);
                    if win.len() > last.3 {
                        last.2 = peak_ms;
                        last.3 = win.len();
                        last.4 = last.4.max(authors.len());
                    } else {
                        last.4 = last.4.max(authors.len());
                    }
                    for sid in sample_ids {
                        if last.5.len() < 5 && !last.5.contains(&sid) {
                            last.5.push(sid);
                        }
                    }
                    continue;
                }
            }
            raw_clusters.push((start_ms, end_ms, peak_ms, win.len(), authors.len(), sample_ids));
        }
    }

    raw_clusters.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| b.4.cmp(&a.4)).then_with(|| a.0.cmp(&b.0)));
    let clusters = raw_clusters
        .into_iter()
        .take(query.limit)
        .map(|(start_ms, end_ms, peak_ms, hit_count, unique_authors, sample_event_ids)| {
            ChatCluster {
                start_ms,
                end_ms,
                peak_ms,
                hit_count,
                unique_authors,
                sample_event_ids,
            }
        })
        .collect();

    Ok(ClusterResponse {
        session_id: session_id.to_string(),
        clusters,
    })
}

/// E23: Read-only lead-in preview suggestion from `[clip_start_ms - 60_000, clip_start_ms)`.
pub fn compute_lead_in_ms(clip_start_ms: i64, candidate_starts_ms: &[i64]) -> Option<i64> {
    let lo = (clip_start_ms - 60_000).max(0);
    let earliest = candidate_starts_ms
        .iter()
        .copied()
        .filter(|&ms| ms >= lo && ms < clip_start_ms)
        .min()?;
    Some((clip_start_ms - earliest).min(60_000))
}

#[cfg(test)]
mod tests {
    use super::*;
    use czzedit_core::open_general_db;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_ws(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("czzedit-cap-{}-{}", name, nanos));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn t08_src_01_multi_keyword_and_and_chapters() {
        let ws = temp_ws("t08");
        let conn = open_general_db(&ws).unwrap();
        let items: Vec<Value> = (0..6)
            .map(|i| {
                serde_json::json!({
                    "id": format!("viewer_comment:m{}", i),
                    "origin_id": format!("m{}", i),
                    "comment_id": "parent1",
                    "source_type": "viewer_comment",
                    "anchor_ms": 600_000 + i * 30_000,
                    "clip_start_ms": 600_000 + i * 30_000,
                    "clip_end_ms": 630_000 + i * 30_000,
                    "title": format!("포포 카야 대화 {}", i),
                    "description": format!("포포 카야 대화 {}", i),
                    "comment_text": "전체 댓글에는 포포 카야 그리고 다른 시간표도 있음"
                })
            })
            .chain(std::iter::once(serde_json::json!({
                "id": "viewer_comment:other",
                "origin_id": "other",
                "comment_id": "parent1",
                "source_type": "viewer_comment",
                "anchor_ms": 1_800_000,
                "clip_start_ms": 1_800_000,
                "clip_end_ms": 1_830_000,
                "title": "1부 마무리 인사",
                "description": "1부 마무리 인사",
                "comment_text": "전체 댓글에는 포포 카야 그리고 다른 시간표도 있음"
            })))
            .collect();
        let tl = serde_json::json!({
            "session_id": "s1",
            "duration_ms": 3_600_000,
            "items": items
        });
        conn.execute(
            "INSERT INTO records VALUES('tid1','timeline','s1',1.0,?1)",
            params![tl.to_string()],
        )
        .unwrap();

        let res = search_timeline(
            &conn,
            "tid1",
            &SearchQuery {
                q: "포포 카야".into(),
                source: "all".into(),
                chapter_start_ms: None,
                chapter_end_ms: None,
                group_replies: true,
                limit: 200,
            },
        )
        .unwrap();
        assert_eq!(res.total_matches, 6);
        assert_eq!(res.reply_groups.len(), 1);
        assert_eq!(res.reply_groups[0].count, 6);

        let chapters = extract_chapters(&conn, "tid1").unwrap();
        assert_eq!(chapters.len(), 2);

        // Chapter filter excludes the 6 matches when querying second chapter
        let res2 = search_timeline(
            &conn,
            "tid1",
            &SearchQuery {
                q: "포포 카야".into(),
                source: "all".into(),
                chapter_start_ms: Some(1_800_000),
                chapter_end_ms: Some(3_600_000),
                group_replies: false,
                limit: 200,
            },
        )
        .unwrap();
        assert_eq!(res2.total_matches, 0);
        let _ = std::fs::remove_dir_all(&ws);
    }

    #[test]
    fn t09_src_02_chat_clusters_hide_raw_text() {
        let ws = temp_ws("t09");
        let conn = open_general_db(&ws).unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES('s1','v1','T',600000,600000,'salt','anonymous','finished',0,1,'[]',NULL,1.0,1.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO pages VALUES(1,'s1',0,'dig','{}',1.0)",
            [],
        )
        .unwrap();
        for i in 0..5 {
            conn.execute(
                "INSERT INTO events(session_id,event_id,time_ms,author_key,content,page_id) VALUES('s1',?1,?2,?3,'비밀원문 포포 카야',1)",
                params![format!("ev{}", i), 100_000 + i * 2000, format!("author_{}", i)],
            )
            .unwrap();
        }
        let res = search_chat_clusters(
            &conn,
            "s1",
            &ClusterQuery {
                q: "포포 카야".into(),
                r#match: "all".into(),
                window_ms: 30_000,
                min_hits: 3,
                min_authors: 2,
                limit: 30,
            },
        )
        .unwrap();
        assert_eq!(res.clusters.len(), 1);
        assert!(res.clusters[0].hit_count >= 3);
        assert!(res.clusters[0].unique_authors >= 2);
        let json = serde_json::to_string(&res).unwrap();
        assert!(!json.contains("비밀원문"));
        assert!(!json.contains("author_"));
        assert_eq!(compute_lead_in_ms(100_000, &[75_000]), Some(25_000));
        let _ = std::fs::remove_dir_all(&ws);
    }
}
