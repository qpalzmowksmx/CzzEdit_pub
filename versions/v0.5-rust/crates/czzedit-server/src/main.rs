use axum::{
    body::Bytes,
    extract::{Path as AxumPath, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, post},
    Json, Router,
};
use czzedit_capture::{
    chzzk::{capture_pasted_comments, hmac_author_key, parse_video_id, ChzzkClient},
    extract_chapters, search_chat_clusters, search_timeline, ClusterQuery, SearchQuery,
};
use czzedit_core::{
    csv_field, format_hms, hidden_sessions, is_uuid32_lower, open_editor_db, open_general_db,
    sha256_hex, AppError,
};
use czzedit_detector::{
    analyze_events, analyze_events_fast, analyze_events_streaming, AnalyzeResult, AuthorInterner,
    ChatEvent, DetectConfig,
};
use czzedit_editor::{
    apply_command, approve_export, export_preview, export_status, get_item, list_scope_through, run_export,
    used_ranges, vod_link_candidates, EditorCommand, ExportRequest, PreviewPin,
};
use rusqlite::{params, OptionalExtension};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use subtle::ConstantTimeEq;
use uuid::Uuid;

const MAX_JSON_BYTES: usize = 16_384;
const ALLOWED_EXPORT_FILES: &[&str] = &[
    "edit-sheet.csv",
    "manifest.json",
    "premiere-markers.csv",
    "resolve-markers.edl",
    "resolve-markers.csv",
];

#[derive(Clone)]
struct JobManager {
    status: Arc<Mutex<Value>>,
    cancel: Arc<AtomicBool>,
}

impl JobManager {
    fn new() -> Self {
        Self {
            status: Arc::new(Mutex::new(json!({
                "busy": false,
                "phase": "idle",
                "message": "Rust v0.5.2-alpha 준비됨"
            }))),
            cancel: Arc::new(AtomicBool::new(false)),
        }
    }

    fn get(&self) -> Value {
        self.status.lock().unwrap().clone()
    }

    fn set(&self, val: Value) {
        *self.status.lock().unwrap() = val;
    }

    fn try_begin(&self, phase: &str, message: &str) -> bool {
        let mut st = self.status.lock().unwrap();
        if st.get("busy").and_then(|v| v.as_bool()).unwrap_or(false) {
            return false;
        }
        self.cancel.store(false, Ordering::SeqCst);
        *st = json!({
            "busy": true,
            "phase": phase,
            "message": message,
        });
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PerfMode {
    Fast,
    LowMemory,
}

impl PerfMode {
    fn as_str(self) -> &'static str {
        match self {
            PerfMode::Fast => "fast",
            PerfMode::LowMemory => "low_memory",
        }
    }

    fn parse(s: Option<&str>, fallback: PerfMode) -> PerfMode {
        match s.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
            Some("fast") | Some("speed") => PerfMode::Fast,
            Some("low_memory") | Some("low-memory") | Some("low") | Some("memory") => {
                PerfMode::LowMemory
            }
            _ => fallback,
        }
    }
}

#[derive(Debug, Clone)]
struct HostSpec {
    cpu_cores: usize,
    total_mem_mib: u64,
    avail_mem_mib: u64,
    fast_cap_mib: u64,
}

fn detect_host_spec() -> HostSpec {
    let cpu_cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let mut total_mem_mib: u64 = 8_192;
    let mut avail_mem_mib: u64 = 2_048;

    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = std::process::Command::new("sysctl")
            .args(["-n", "hw.memsize"])
            .output()
        {
            if let Ok(s) = std::str::from_utf8(&out.stdout) {
                if let Ok(bytes) = s.trim().parse::<u64>() {
                    total_mem_mib = (bytes / 1_048_576).max(512);
                }
            }
        }
        if let Ok(out) = std::process::Command::new("vm_stat").output() {
            if let Ok(s) = std::str::from_utf8(&out.stdout) {
                let mut page_size: u64 = 16_384;
                let mut free_pages: u64 = 0;
                for line in s.lines() {
                    if let Some(pos) = line.find("page size of ") {
                        let rest = &line[pos + "page size of ".len()..];
                        if let Some(num_str) = rest.split_whitespace().next() {
                            if let Ok(ps) = num_str.parse::<u64>() {
                                page_size = ps;
                            }
                        }
                    } else if line.starts_with("Pages free:")
                        || line.starts_with("Pages inactive:")
                        || line.starts_with("Pages speculative:")
                    {
                        if let Some(val) = line.split(':').nth(1) {
                            let digits = val.trim().trim_end_matches('.');
                            if let Ok(p) = digits.parse::<u64>() {
                                free_pages += p;
                            }
                        }
                    }
                }
                if free_pages > 0 {
                    avail_mem_mib = ((free_pages.saturating_mul(page_size)) / 1_048_576).max(256);
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/proc/meminfo") {
            for line in s.lines() {
                if line.starts_with("MemTotal:") {
                    if let Some(kb) = line.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()) {
                        total_mem_mib = (kb / 1024).max(512);
                    }
                } else if line.starts_with("MemAvailable:") {
                    if let Some(kb) = line.split_whitespace().nth(1).and_then(|v| v.parse::<u64>().ok()) {
                        avail_mem_mib = (kb / 1024).max(256);
                    }
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        #[repr(C)]
        struct MemoryStatusEx {
            dw_length: u32,
            dw_memory_load: u32,
            ull_total_phys: u64,
            ull_avail_phys: u64,
            ull_total_page_file: u64,
            ull_avail_page_file: u64,
            ull_total_virtual: u64,
            ull_avail_virtual: u64,
            ull_avail_extended_virtual: u64,
        }
        #[link(name = "kernel32")]
        extern "system" {
            fn GlobalMemoryStatusEx(lp_buffer: *mut MemoryStatusEx) -> i32;
        }
        let mut status = MemoryStatusEx {
            dw_length: std::mem::size_of::<MemoryStatusEx>() as u32,
            dw_memory_load: 0,
            ull_total_phys: 0,
            ull_avail_phys: 0,
            ull_total_page_file: 0,
            ull_avail_page_file: 0,
            ull_total_virtual: 0,
            ull_avail_virtual: 0,
            ull_avail_extended_virtual: 0,
        };
        let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
        if ok != 0 {
            if status.ull_total_phys > 0 {
                total_mem_mib = (status.ull_total_phys / 1_048_576).max(512);
            }
            if status.ull_avail_phys > 0 {
                avail_mem_mib = (status.ull_avail_phys / 1_048_576).max(256);
            }
        }
    }

    // Use up to 25% of currently available RAM, hard-capped at 512 MiB.
    let fast_cap_mib = (avail_mem_mib / 4).clamp(32, 512);
    HostSpec {
        cpu_cores,
        total_mem_mib,
        avail_mem_mib,
        fast_cap_mib,
    }
}

#[derive(Debug, Clone)]
struct AdaptiveBudget {
    requested_mode: PerfMode,
    effective_mode: PerfMode,
    estimated_mib: u64,
    cap_mib: u64,
    sqlite_cache_kb: i64,
    sqlite_mmap_bytes: i64,
    threads: usize,
}

fn compute_budget(
    mode: PerfMode,
    event_count: usize,
    duration_ms: i64,
    spec: &HostSpec,
) -> AdaptiveBudget {
    let est_bytes = (event_count as u64)
        .saturating_mul(220)
        .saturating_add((duration_ms.max(0) as u64 / 10_000).saturating_mul(192));
    let estimated_mib = ((est_bytes + 1_048_575) / 1_048_576).max(1);
    if mode == PerfMode::Fast && estimated_mib <= spec.fast_cap_mib {
        let sqlite_cache_kb = ((estimated_mib.saturating_mul(512)).clamp(8_192, 65_536)) as i64;
        let sqlite_mmap_bytes = ((spec.fast_cap_mib.saturating_mul(512 * 1024)).min(268_435_456)) as i64;
        AdaptiveBudget {
            requested_mode: mode,
            effective_mode: PerfMode::Fast,
            estimated_mib,
            cap_mib: spec.fast_cap_mib,
            sqlite_cache_kb,
            sqlite_mmap_bytes,
            threads: spec.cpu_cores.max(1),
        }
    } else {
        AdaptiveBudget {
            requested_mode: mode,
            effective_mode: PerfMode::LowMemory,
            estimated_mib,
            cap_mib: 8,
            sqlite_cache_kb: 1_024,
            sqlite_mmap_bytes: 0,
            threads: 1,
        }
    }
}

fn apply_budget_pragmas(conn: &rusqlite::Connection, budget: &AdaptiveBudget) {
    let temp = if budget.effective_mode == PerfMode::Fast {
        "MEMORY"
    } else {
        "FILE"
    };
    let sql = format!(
        "PRAGMA cache_size=-{}; PRAGMA temp_store={}; PRAGMA mmap_size={};",
        budget.sqlite_cache_kb, temp, budget.sqlite_mmap_bytes
    );
    let _ = conn.execute_batch(&sql);
}

#[derive(Clone)]
struct AppState {
    workspace: PathBuf,
    web_dir: PathBuf,
    token: String,
    boot_id: String,
    port: u16,
    default_mode: PerfMode,
    host_spec: HostSpec,
    jobs: JobManager,
    previews: Arc<Mutex<HashMap<String, PreviewPin>>>,
}

fn security_headers(mut resp: Response) -> Response {
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    resp
}

fn err_resp(err: AppError) -> Response {
    let status = StatusCode::from_u16(err.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let body = Json(json!({ "code": err.code, "error": err.message }));
    security_headers((status, body).into_response())
}

fn json_ok(status: StatusCode, val: Value) -> Response {
    security_headers((status, Json(val)).into_response())
}

fn host_ok(headers: &HeaderMap, port: u16) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    host == format!("127.0.0.1:{}", port) || host == format!("localhost:{}", port)
}

fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().len() == b.as_bytes().len() && a.as_bytes().ct_eq(b.as_bytes()).into()
}

fn authorized(headers: &HeaderMap, state: &AppState) -> bool {
    if !host_ok(headers, state.port) {
        return false;
    }
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        if origin != format!("http://127.0.0.1:{}", state.port)
            && origin != format!("http://localhost:{}", state.port)
        {
            return false;
        }
    }
    let provided = headers
        .get("x-czzedit-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    ct_eq(provided, &state.token)
}

fn require_auth(headers: &HeaderMap, state: &AppState) -> Result<(), Response> {
    if !host_ok(headers, state.port) {
        return Err(err_resp(AppError::new("UNAUTHORIZED", "로컬 주소로 접속해 주세요.")));
    }
    if !authorized(headers, state) {
        return Err(err_resp(AppError::new("UNAUTHORIZED", "접근 키가 필요합니다.")));
    }
    Ok(())
}

fn parse_json_capped<T: for<'de> Deserialize<'de>>(bytes: &Bytes) -> Result<T, Response> {
    if bytes.len() > MAX_JSON_BYTES {
        return Err(err_resp(AppError::new(
            "PAYLOAD_TOO_LARGE",
            "요청 JSON이 16KB 한도를 초과했습니다.",
        )));
    }
    serde_json::from_slice(bytes).map_err(|e| err_resp(AppError::input(format!("JSON 형식 오류: {}", e))))
}

async fn index(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !host_ok(&headers, state.port) {
        return err_resp(AppError::new("UNAUTHORIZED", "로컬 주소로 접속해 주세요."));
    }
    let path = state.web_dir.join("ui.html");
    match tokio::fs::read_to_string(&path).await {
        Ok(html) => {
            let rendered = html
                .replace("__TOKEN__", &state.token)
                .replace("__BOOT_ID__", &state.boot_id);
            security_headers(
                (
                    StatusCode::OK,
                    [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
                    rendered,
                )
                    .into_response(),
            )
        }
        Err(_) => err_resp(AppError::not_found("ui.html을 찾을 수 없습니다.")),
    }
}

async fn serve_asset(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    rel: &'static str,
) -> Response {
    if !host_ok(&headers, state.port) {
        return err_resp(AppError::new("UNAUTHORIZED", "로컬 주소로 접속해 주세요."));
    }
    let path = state.web_dir.join(rel);
    match tokio::fs::read(&path).await {
        Ok(bytes) => security_headers(
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                bytes,
            )
                .into_response(),
        ),
        Err(_) => err_resp(AppError::not_found("정적 파일을 찾을 수 없습니다.")),
    }
}

async fn health(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !host_ok(&headers, state.port) {
        return err_resp(AppError::new("UNAUTHORIZED", "로컬 주소로 접속해 주세요."));
    }
    json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "engine": "rust",
            "version": "0.5.2-alpha",
            "boot_id": state.boot_id,
            "performance_mode": state.default_mode.as_str(),
            "host_spec": {
                "cpu_cores": state.host_spec.cpu_cores,
                "total_mem_mib": state.host_spec.total_mem_mib,
                "avail_mem_mib": state.host_spec.avail_mem_mib,
                "fast_cap_mib": state.host_spec.fast_cap_mib,
            },
        }),
    )
}

async fn status_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    json_ok(StatusCode::OK, state.jobs.get())
}

async fn cancel_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    state.jobs.cancel.store(true, Ordering::SeqCst);
    json_ok(StatusCode::ACCEPTED, json!({"ok": true}))
}

async fn viewers_list_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    json_ok(StatusCode::OK, json!([]))
}

async fn live_unsupported_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    err_resp(AppError::input(
        "실시간 LIVE WebSocket 수집은 현재 Python v0.4(run.sh)에서 실행됩니다. 다시보기 URL 수집과 편집·내보내기는 이 앱에서 바로 사용할 수 있습니다.",
    ))
}

async fn api_not_found(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if !host_ok(&headers, state.port) {
        return err_resp(AppError::new("UNAUTHORIZED", "로컬 주소로 접속해 주세요."));
    }
    err_resp(AppError::not_found("지원하지 않는 요청입니다."))
}

fn vod_url_str(video_id: &str, time_ms: i64) -> Option<String> {
    if video_id == "demo" {
        None
    } else {
        Some(format!("https://chzzk.naver.com/video/{}?currentTime={}", video_id, (time_ms.max(0)) / 1000))
    }
}

fn is_junk_meta_comment(desc: &str, start_ms: i64, duration_ms: i64) -> bool {
    let trimmed = desc.trim();
    if trimmed == "내글" {
        return true;
    }
    if start_ms <= 60_000 && trimmed.contains("방송 시작") {
        return true;
    }
    if duration_ms >= 300_000
        && start_ms >= duration_ms - 180_000
        && (trimmed.contains("방송 종료") || trimmed.contains("마지막 인사"))
    {
        return true;
    }
    false
}

fn leading_stars(desc: &str) -> usize {
    desc.trim_start().chars().take_while(|&c| c == '★').count()
}

fn is_wrapped_star(desc: &str) -> bool {
    let s = desc.trim();
    s.starts_with('★') && s.ends_with('★') && s.chars().count() >= 2
}

fn strip_stars(desc: &str) -> String {
    desc.trim().trim_matches('★').trim().to_string()
}

fn is_song_track_format(desc: &str) -> bool {
    let s = desc.trim();
    if s.starts_with('🎵') || s.starts_with('🎶') {
        return true;
    }
    if s.contains("OST)") || s.contains("광소곡") {
        return true;
    }
    s.to_lowercase().contains("cover") && (s.contains('/') || s.contains('|') || s.contains('★'))
}

fn is_outro_ending(desc: &str, start_ms: i64, duration_ms: i64) -> bool {
    if duration_ms < 1_800_000 || start_ms < duration_ms - 300_000 {
        return false;
    }
    let s = desc.trim();
    ["방송 종료", "마지막 인사", "방종", "취침 인사", "빠이", "수고"]
        .iter()
        .any(|kw| s.contains(kw))
}

fn rule_d1_ratio(m: &Value) -> f64 {
    m.get("reason_details")
        .and_then(|v| v.as_array())
        .and_then(|arr| {
            arr.iter()
                .find(|d| d.get("code").and_then(|v| v.as_str()) == Some("D1"))
                .and_then(|d| d.get("ratio"))
                .and_then(|v| v.as_f64())
        })
        .unwrap_or(0.0)
}

fn rule_z(m: &Value) -> f64 {
    m.get("peak_stats")
        .and_then(|p| p.get("z"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
}

fn rule_sig_kinds(m: &Value) -> HashSet<String> {
    m.get("signals")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|x| x.as_str())
                .filter_map(|s| s.split(':').next())
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

fn rule_d2_ratio(m: &Value) -> f64 {
    if let Some(details) = m.get("reason_details").and_then(|v| v.as_array()) {
        if let Some(r) = details
            .iter()
            .find(|d| d.get("code").and_then(|v| v.as_str()) == Some("D2"))
            .and_then(|d| d.get("ratio"))
            .and_then(|v| v.as_f64())
        {
            return r;
        }
    }
    m.get("peak_stats")
        .and_then(|p| p.get("ratio"))
        .and_then(|v| v.as_f64())
        .unwrap_or(0.0)
}

fn save_timeline_and_exports(
    conn: &rusqlite::Connection,
    workspace: &std::path::Path,
    sid: &str,
    run_id: Option<&str>,
    comment_id: Option<&str>,
) -> Result<String, AppError> {
    let (video_id, title, duration_ms, s_state): (String, String, i64, String) = conn.query_row(
        "SELECT video_id, title, duration_ms, state FROM sessions WHERE id=?1",
        params![sid],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )?;
    let max_seq: i64 = conn
        .query_row("SELECT coalesce(max(seq), 0) FROM events WHERE session_id=?1", params![sid], |r| r.get(0))
        .unwrap_or(0);

    // 1. Load rule markers
    let mut rule_markers: Vec<Value> = Vec::new();
    if let Some(rid) = run_id {
        let raw: String = conn.query_row("SELECT result FROM runs WHERE id=?1", params![rid], |r| r.get(0))?;
        let res: Value = serde_json::from_str(&raw)?;
        if let Some(markers) = res.get("markers").and_then(|v| v.as_array()) {
            rule_markers = markers.clone();
        }
    }

    // 2. Load & filter viewer comments (drop junk meta comments)
    let mut dropped_noise = 0usize;
    let mut used_comment_texts: HashMap<String, String> = HashMap::new();
    let mut comment_items: Vec<Value> = Vec::new();
    if let Some(cid) = comment_id {
        let raw: String = conn.query_row(
            "SELECT body FROM records WHERE id=?1 AND kind='comments'",
            params![cid],
            |r| r.get(0),
        )?;
        let body: Value = serde_json::from_str(&raw)?;
        let mut cmap = HashMap::new();
        if let Some(carr) = body.get("comments").and_then(|v| v.as_array()) {
            for c in carr {
                if let (Some(id), Some(txt)) = (
                    c.get("comment_id").and_then(|v| v.as_str()),
                    c.get("content").and_then(|v| v.as_str()),
                ) {
                    cmap.insert(id.to_string(), txt.to_string());
                }
            }
        }
        if let Some(rarr) = body.get("recommendations").and_then(|v| v.as_array()) {
            for rec in rarr {
                let start = rec.get("start_ms").and_then(|v| v.as_i64()).unwrap_or(0);
                let end = rec.get("end_ms").and_then(|v| v.as_i64()).unwrap_or((start + 30_000).min(duration_ms));
                let oid = rec.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let desc = rec.get("description").and_then(|v| v.as_str()).unwrap_or("").trim();
                if is_junk_meta_comment(desc, start, duration_ms) {
                    dropped_noise += 1;
                    continue;
                }
                let parent_id = rec.get("comment_id").and_then(|v| v.as_str()).unwrap_or("");
                if !parent_id.is_empty() && !used_comment_texts.contains_key(parent_id) {
                    if let Some(txt) = cmap.get(parent_id) {
                        used_comment_texts.insert(parent_id.to_string(), txt.clone());
                    }
                }
                let collect = if desc.is_empty() {
                    "시청자 댓글 시각 추천".to_string()
                } else {
                    format!("시청자 댓글 시각 추천 ({})", desc.chars().take(60).collect::<String>())
                };
                comment_items.push(json!({
                    "id": format!("viewer_comment:{}", oid),
                    "origin_id": oid,
                    "comment_id": parent_id,
                    "source_type": "viewer_comment",
                    "source_ref": cid,
                    "anchor_ms": start,
                    "clip_start_ms": start,
                    "clip_end_ms": end,
                    "peak_ms": start,
                    "title": if desc.is_empty() { "시청자 추천 시각" } else { desc },
                    "description": desc,
                    "collect_reason": collect,
                    "video_id": video_id,
                    "time_basis": "video_playback_ms",
                    "video_url": vod_url_str(&video_id, start),
                }));
            }
        }
    }

    // 2.5 Per-commenter star inflation check
    let mut cmt_by_parent: HashMap<String, Vec<usize>> = HashMap::new();
    for (ci, citem) in comment_items.iter().enumerate() {
        if let Some(pid) = citem.get("comment_id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
            cmt_by_parent.entry(pid.to_string()).or_default().push(ci);
        }
    }
    let mut inflated_cids: HashSet<String> = HashSet::new();
    for (pid, idxs) in &cmt_by_parent {
        if idxs.len() >= 15 {
            let star_cnt = idxs
                .iter()
                .filter(|&&i| {
                    let d = comment_items[i].get("description").and_then(|v| v.as_str()).unwrap_or("");
                    leading_stars(d) >= 1
                })
                .count();
            let wrap_cnt = idxs
                .iter()
                .filter(|&&i| {
                    let d = comment_items[i].get("description").and_then(|v| v.as_str()).unwrap_or("");
                    is_wrapped_star(d)
                })
                .count();
            let total = idxs.len() as f64;
            if (star_cnt as f64 / total) > 0.30 || (wrap_cnt as f64 / total) > 0.15 {
                inflated_cids.insert(pid.clone());
            }
        }
    }

    // 2.6 Multi-commenter starred consensus (±60s, 2+ distinct comment_ids, non-decor)
    let mut starred_consensus: HashSet<String> = HashSet::new();
    for i in 0..comment_items.len() {
        let a_desc = comment_items[i].get("description").and_then(|v| v.as_str()).unwrap_or("");
        let a_cid = comment_items[i].get("comment_id").and_then(|v| v.as_str()).unwrap_or("");
        let a_decor = is_wrapped_star(a_desc) && strip_stars(a_desc).chars().count() <= 4;
        if a_cid.is_empty() || leading_stars(a_desc) < 1 || a_decor {
            continue;
        }
        let a_ms = comment_items[i].get("anchor_ms").and_then(|v| v.as_i64()).unwrap_or(0);
        for j in 0..comment_items.len() {
            if i == j {
                continue;
            }
            let b_cid = comment_items[j].get("comment_id").and_then(|v| v.as_str()).unwrap_or("");
            if b_cid.is_empty() || b_cid == a_cid {
                continue;
            }
            let b_desc = comment_items[j].get("description").and_then(|v| v.as_str()).unwrap_or("");
            let b_decor = is_wrapped_star(b_desc) && strip_stars(b_desc).chars().count() <= 4;
            if leading_stars(b_desc) < 1 || b_decor {
                continue;
            }
            let b_ms = comment_items[j].get("anchor_ms").and_then(|v| v.as_i64()).unwrap_or(0);
            if (a_ms - b_ms).abs() <= 60_000 {
                if let Some(aid) = comment_items[i].get("id").and_then(|v| v.as_str()) {
                    starred_consensus.insert(aid.to_string());
                }
                break;
            }
        }
    }

    // 2.7 1:1 primary rule owner: each rule marker grants top_pick cross boost to ONE best comment
    let mut primary_rule_owner_by_idx: HashMap<usize, String> = HashMap::new();
    for (ridx, m) in rule_markers.iter().enumerate() {
        let r_ms = m.get("clip_start_ms").and_then(|v| v.as_i64()).unwrap_or(0);
        let mut best: Option<((usize, i64), String)> = None;
        for citem in &comment_items {
            let c_ms = citem.get("anchor_ms").and_then(|v| v.as_i64()).unwrap_or(0);
            let dist = (r_ms - c_ms).abs();
            if dist > 90_000 {
                continue;
            }
            let desc = citem.get("description").and_then(|v| v.as_str()).unwrap_or("");
            let clean_len = strip_stars(desc).chars().count();
            let eff_stars = if is_wrapped_star(desc) && clean_len <= 4 {
                0
            } else {
                leading_stars(desc)
            };
            let key = (eff_stars, -dist);
            if best.as_ref().map(|(bk, _)| key > *bk).unwrap_or(true) {
                if let Some(cid_str) = citem.get("id").and_then(|v| v.as_str()) {
                    best = Some((key, cid_str.to_string()));
                }
            }
        }
        if let Some((_, owner_id)) = best {
            primary_rule_owner_by_idx.insert(ridx, owner_id);
        }
    }

    let has_rich_comments = comment_items.len() >= 30;

    // 3. Cross-source deduplication (±90s): merge matching rule markers into viewer comments
    let mut absorbed = vec![false; rule_markers.len()];
    let mut items: Vec<Value> = Vec::new();
    for mut citem in comment_items {
        let c_ms = citem.get("anchor_ms").and_then(|v| v.as_i64()).unwrap_or(0);
        let desc = citem.get("description").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let c_item_id = citem.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let c_parent_id = citem.get("comment_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let mut matched_indices = Vec::new();
        for (idx, m) in rule_markers.iter().enumerate() {
            let r_ms = m.get("clip_start_ms").and_then(|v| v.as_i64()).unwrap_or(0);
            if (r_ms - c_ms).abs() <= 90_000 {
                matched_indices.push(idx);
                absorbed[idx] = true;
            }
        }

        let strongest = matched_indices.iter().copied().max_by(|&a, &b| {
            let ma = &rule_markers[a];
            let mb = &rule_markers[b];
            rule_d2_ratio(ma)
                .partial_cmp(&rule_d2_ratio(mb))
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| {
                    ma.get("signals").and_then(|v| v.as_array()).map(|x| x.len()).unwrap_or(0)
                        .cmp(&mb.get("signals").and_then(|v| v.as_array()).map(|x| x.len()).unwrap_or(0))
                })
        });

        let mut is_strong_cross = false;
        let mut has_rule = false;
        let mut is_primary = false;
        let mut ratio = 0.0f64;
        let mut d1_ratio = 0.0f64;
        let mut z = 0.0f64;
        let mut sig_kinds: HashSet<String> = HashSet::new();
        if let Some(best_idx) = strongest {
            has_rule = true;
            is_primary = primary_rule_owner_by_idx
                .get(&best_idx)
                .map(|o| o == &c_item_id)
                .unwrap_or(false);
            let bm = &rule_markers[best_idx];
            ratio = rule_d2_ratio(bm);
            d1_ratio = rule_d1_ratio(bm);
            z = rule_z(bm);
            sig_kinds = rule_sig_kinds(bm);
            let b_sigs = bm.get("signals").and_then(|v| v.as_array()).map(|x| x.len()).unwrap_or(0);
            let b_tier = bm.get("tier").and_then(|v| v.as_str()).unwrap_or("hold");
            let b_id = bm.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let b_reason = bm.get("reason_summary").and_then(|v| v.as_str()).unwrap_or("");
            is_strong_cross = ratio >= 4.0 || b_sigs >= 3 || b_tier == "recommended";
            if let Some(obj) = citem.as_object_mut() {
                obj.insert("cross_rule_id".into(), json!(format!("rule:{}", b_id)));
                obj.insert("cross_rule_reason".into(), json!(b_reason));
                obj.insert("cross_ratio".into(), json!(ratio));
                obj.insert("cross_signals".into(), bm.get("signals").cloned().unwrap_or(json!([])));
                let prev_reason = obj.get("collect_reason").and_then(|v| v.as_str()).unwrap_or("").to_string();
                obj.insert("collect_reason".into(), json!(format!("{} · 자동 급증 교차: {}", prev_reason, b_reason)));
            }
        }

        let ls = leading_stars(&desc);
        let wrapped = is_wrapped_star(&desc);
        let clean_len = strip_stars(&desc).chars().count();
        let is_short_wrapped_decor = wrapped && clean_len <= 4;
        let cid_inflated = !c_parent_id.is_empty() && inflated_cids.contains(&c_parent_id);
        let in_consensus = starred_consensus.contains(&c_item_id);

        let (tier, tier_reason) = if is_song_track_format(&desc) {
            ("hold", "노래·커버 트랙 (별도 확인)")
        } else if is_outro_ending(&desc, c_ms, duration_ms) {
            ("hold", "방송 마무리·인사 구간")
        } else {
            let rec_eligible = (ls >= 1 && !(is_short_wrapped_decor && !is_strong_cross)) || is_strong_cross;
            if !rec_eligible {
                ("hold", "맥락형 시청자 추천 (서사·빌드업 후보)")
            } else if !(is_short_wrapped_decor && !is_strong_cross) && ls >= 3 && clean_len > 4 {
                ("top_pick", "시청자 최고 별표 하이라이트 (★★★)")
            } else if !(is_short_wrapped_decor && !is_strong_cross)
                && ls == 2
                && !wrapped
                && (!cid_inflated || (has_rule && is_primary) || in_consensus)
            {
                ("top_pick", "시청자 핵심 별표 하이라이트 (★★)")
            } else if !(is_short_wrapped_decor && !is_strong_cross)
                && ls >= 1
                && has_rule
                && is_primary
                && (d1_ratio >= 0.35 || ratio >= 3.5 || sig_kinds.len() >= 3)
            {
                ("top_pick", "별표 하이라이트 · 채팅 폭발 교차")
            } else if !(is_short_wrapped_decor && !is_strong_cross) && in_consensus && !wrapped {
                ("top_pick", "복수 시청자 동시 별표 추천")
            } else if !(is_short_wrapped_decor && !is_strong_cross)
                && has_rule
                && is_primary
                && (d1_ratio >= 0.45 || (sig_kinds.contains("D1") && ratio >= 4.0))
            {
                ("top_pick", "시청자 추천 · 강한 웃음 폭발 교차")
            } else if !(is_short_wrapped_decor && !is_strong_cross)
                && has_rule
                && is_primary
                && ratio >= 8.0
                && z >= 8.0
                && sig_kinds.len() >= 3
            {
                ("top_pick", "시청자 추천 · 초강력 복합 급증 교차")
            } else if ls >= 1 {
                ("recommended", "시청자 별표 하이라이트")
            } else {
                ("recommended", "시청자 추천 · 자동 급증 교차 검증")
            }
        };

        if let Some(obj) = citem.as_object_mut() {
            obj.insert("tier".into(), json!(tier));
            obj.insert("tier_reason".into(), json!(tier_reason));
        }
        items.push(citem);
    }

    let merged_rule_count = absorbed.iter().filter(|&&b| b).count();

    // 4. Add surviving unabsorbed rule markers with 3-tier split
    for (idx, m) in rule_markers.into_iter().enumerate() {
        if absorbed[idx] {
            continue;
        }
        let mid = m.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let anchor = m.get("clip_start_ms").and_then(|v| v.as_i64()).unwrap_or(0);
        let reasons = m.get("reasons").and_then(|v| v.as_array())
            .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect::<Vec<_>>().join(" · "))
            .unwrap_or_else(|| "자동 탐지".into());
        let summary = m.get("reason_summary").and_then(|v| v.as_str()).unwrap_or(&reasons);
        let raw_tier = m.get("tier").and_then(|v| v.as_str()).unwrap_or("hold");
        let ratio = rule_d2_ratio(&m);
        let z = rule_z(&m);
        let sig_kinds = rule_sig_kinds(&m);
        let (tier, tier_reason) = if raw_tier == "recommended" {
            if has_rich_comments {
                if sig_kinds.len() >= 4 && ratio >= 8.0 && z >= 10.0 {
                    ("top_pick", "댓글 미기재 초강력 복합 폭발")
                } else {
                    ("recommended", "댓글 미기재 강한 다중 급증")
                }
            } else if (sig_kinds.contains("D1") && ratio >= 4.5)
                || (ratio >= 8.0 && z >= 10.0 && sig_kinds.len() >= 2)
            {
                ("top_pick", "무댓글·희소댓글 핵심 폭발")
            } else {
                ("recommended", "댓글 미기재 강한 다중 급증")
            }
        } else {
            ("hold", "중강도 자동 반응 (보조 컷 후보)")
        };
        items.push(json!({
            "id": format!("rule:{}", mid),
            "origin_id": mid,
            "source_type": "rule",
            "source_ref": run_id.unwrap_or(""),
            "anchor_ms": anchor,
            "clip_start_ms": anchor,
            "clip_end_ms": m.get("clip_end_ms").cloned().unwrap_or(json!(anchor)),
            "peak_ms": m.get("peak_ms").cloned().unwrap_or(json!(anchor)),
            "title": reasons,
            "collect_reason": summary,
            "reason_summary": summary,
            "public_reason": m.get("public_reason").cloned().unwrap_or(json!("자동 탐지")),
            "baseline_ready": m.get("baseline_ready").cloned().unwrap_or(json!(true)),
            "peak_stats": m.get("peak_stats").cloned().unwrap_or(json!({})),
            "tier": tier,
            "tier_reason": tier_reason,
            "video_id": video_id,
            "time_basis": "video_playback_ms",
            "video_url": vod_url_str(&video_id, anchor),
        }));
    }

    items.sort_by_key(|v| (
        v.get("anchor_ms").and_then(|x| x.as_i64()).unwrap_or(0),
        v.get("source_type").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        v.get("id").and_then(|x| x.as_str()).unwrap_or("").to_string(),
    ));

    let top_count = items.iter().filter(|i| i.get("tier").and_then(|v| v.as_str()) == Some("top_pick")).count();
    let rec_count = items.iter().filter(|i| i.get("tier").and_then(|v| v.as_str()) == Some("recommended")).count();
    let hold_count = items.len().saturating_sub(top_count + rec_count);

    let tid = Uuid::new_v4().simple().to_string();
    let mut tl_body = json!({
        "session_id": sid,
        "video_id": video_id,
        "title": title,
        "duration_ms": duration_ms,
        "max_seq": max_seq,
        "run_id": run_id,
        "comment_id": comment_id,
        "ai_id": Value::Null,
        "comment_texts": used_comment_texts,
        "tier_counts": {
            "top_pick": top_count,
            "recommended": rec_count,
            "hold": hold_count,
            "dropped_noise": dropped_noise,
            "merged_rule_count": merged_rule_count,
        },
        "items": items,
        "source_state": s_state,
    });
    conn.execute(
        "INSERT INTO records VALUES(?1,'timeline',?2,?3,?4)",
        params![tid, sid, now_secs(), tl_body.to_string()],
    )?;

    // Export timeline.{json,csv,txt} via streaming BufWriter (no extra JSON clone or huge String)
    let dir = workspace.join("exports").join(sid).join("timelines").join(&tid);
    if std::fs::create_dir_all(&dir).is_ok() {
        use std::io::{BufWriter, Write};
        if let Some(o) = tl_body.as_object_mut() {
            o.insert("id".into(), json!(tid));
        }
        if let Ok(f) = std::fs::File::create(dir.join("timeline.json")) {
            let mut w = BufWriter::with_capacity(64 * 1024, f);
            let _ = serde_json::to_writer(&mut w, &tl_body);
            let _ = w.flush();
        }
        let mut csv_w = std::fs::File::create(dir.join("timeline.csv"))
            .ok()
            .map(|f| BufWriter::with_capacity(64 * 1024, f));
        let mut txt_w = std::fs::File::create(dir.join("timeline.txt"))
            .ok()
            .map(|f| BufWriter::with_capacity(64 * 1024, f));
        if let Some(w) = csv_w.as_mut() {
            let _ = w.write_all("\u{FEFF}time_ms,tier,source,id,title,timeline_id,tier_reason,collect_reason\n".as_bytes());
        }
        if let Some(w) = txt_w.as_mut() {
            let _ = writeln!(
                w,
                "타임라인 {} (가장추천 {} / 추천 {} / 보류 {} / 중복 병합 {} / 노이즈 제외 {})",
                tid, top_count, rec_count, hold_count, merged_rule_count, dropped_noise
            );
        }
        if let Some(arr) = tl_body.get("items").and_then(|v| v.as_array()) {
            for item in arr {
                let ms = item.get("anchor_ms").and_then(|v| v.as_i64()).unwrap_or(0);
                let stype = item.get("source_type").and_then(|v| v.as_str()).unwrap_or("");
                let tier_lbl = match item.get("tier").and_then(|v| v.as_str()) {
                    Some("top_pick") => "가장추천",
                    Some("recommended") => "추천",
                    _ => "보류",
                };
                let label = match stype {
                    "rule" => "자동 탐지",
                    "viewer_comment" => "시청자 추천",
                    "ai" => "AI 추천",
                    _ => stype,
                };
                let id = item.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let ititle = item.get("title").and_then(|v| v.as_str()).unwrap_or("");
                let treason = item.get("tier_reason").and_then(|v| v.as_str()).unwrap_or("");
                let reason = item.get("collect_reason").and_then(|v| v.as_str()).unwrap_or(label).replace(['\r', '\n'], " ");
                if let Some(w) = csv_w.as_mut() {
                    let _ = writeln!(
                        w,
                        "{},{},{},{},{},{},{},{}",
                        ms,
                        csv_field(tier_lbl),
                        csv_field(label),
                        csv_field(id),
                        csv_field(ititle),
                        tid,
                        csv_field(treason),
                        csv_field(&reason)
                    );
                }
                if let Some(w) = txt_w.as_mut() {
                    let _ = writeln!(
                        w,
                        "{} [{}] [{}] {} ({}) | {} | 수집 사유: {}",
                        format_hms(ms),
                        tier_lbl,
                        label,
                        ititle,
                        id,
                        treason,
                        reason
                    );
                }
            }
        }
        if let Some(mut w) = csv_w {
            let _ = w.flush();
        }
        if let Some(mut w) = txt_w {
            let _ = w.flush();
        }
    }
    Ok(tid)
}

fn export_chat_txt(conn: &rusqlite::Connection, workspace: &std::path::Path, sid: &str) {
    use std::io::{BufWriter, Write};
    let dir = workspace.join("exports").join(sid);
    if std::fs::create_dir_all(&dir).is_err() {
        return;
    }
    let Ok(mut stmt) = conn.prepare(
        "SELECT time_ms, author_key, content FROM events WHERE session_id=?1 ORDER BY time_ms, seq",
    ) else {
        return;
    };
    let Ok(file) = std::fs::File::create(dir.join("chat.txt")) else {
        return;
    };
    let mut w = BufWriter::with_capacity(64 * 1024, file);
    if let Ok(rows) = stmt.query_map(params![sid], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, String>(2)?))
    }) {
        for row in rows.flatten() {
            let author = row.1.as_deref().unwrap_or("익명");
            let short = if author.len() > 8 { &author[..8] } else { author };
            let _ = writeln!(
                w,
                "[{}] {}: {}",
                format_hms(row.0),
                short,
                row.2.replace(['\r', '\n'], " ")
            );
        }
    }
    let _ = w.flush();
}

struct SqliteEventIter<'a> {
    rows: rusqlite::Rows<'a>,
    interner: AuthorInterner,
}

impl<'a> Iterator for SqliteEventIter<'a> {
    type Item = ChatEvent;

    fn next(&mut self) -> Option<Self::Item> {
        let row = self.rows.next().ok()??;
        let seq: i64 = row.get(0).ok()?;
        let eid: String = row.get(1).ok()?;
        let time_ms: i64 = row.get(2).ok()?;
        let author_key: Option<String> = row.get(3).ok()?;
        let content: String = row.get(4).ok()?;
        Some(ChatEvent {
            seq,
            event_id: eid.into_boxed_str(),
            time_ms,
            author_id: self.interner.intern(author_key.as_deref()),
            content: content.into_boxed_str(),
        })
    }
}

fn analyze_session_streaming(
    conn: &rusqlite::Connection,
    sid: &str,
    duration_ms: i64,
    cfg: &DetectConfig,
) -> Result<AnalyzeResult, AppError> {
    let mut stmt = conn.prepare(
        "SELECT seq, event_id, time_ms, author_key, content FROM events WHERE session_id=?1 ORDER BY time_ms, seq",
    )?;
    let rows = stmt.query(params![sid])?;
    let iter = SqliteEventIter {
        rows,
        interner: AuthorInterner::default(),
    };
    Ok(analyze_events_streaming(iter, duration_ms, cfg, &[]))
}

fn compact_chart_from_windows(windows: &[czzedit_detector::WindowStats], max_points: usize) -> (Vec<i64>, i64, usize) {
    let total = windows.len();
    if total == 0 {
        return (Vec::new(), 1, 0);
    }
    let limit = max_points.max(1);
    let chunk = (total + limit - 1) / limit;
    let mut points = Vec::with_capacity((total + chunk - 1) / chunk);
    let mut global_max: i64 = 1;
    let va_count = 0usize;
    for slice in windows.chunks(chunk) {
        let mut bucket_max: i64 = 0;
        for w in slice {
            let n = w.n as i64;
            if n > bucket_max {
                bucket_max = n;
            }
        }
        if bucket_max > global_max {
            global_max = bucket_max;
        }
        points.push(bucket_max);
    }
    (points, global_max, va_count)
}

fn run_detector_and_save(
    conn: &rusqlite::Connection,
    sid: &str,
    sensitive: bool,
    requested_mode: PerfMode,
) -> Result<(String, usize, Value), AppError> {
    let duration_ms: i64 = conn.query_row(
        "SELECT duration_ms FROM sessions WHERE id=?1",
        params![sid],
        |r| r.get(0),
    )?;
    let event_count: i64 = conn
        .query_row(
            "SELECT count(*) FROM events WHERE session_id=?1",
            params![sid],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let spec = detect_host_spec();
    let budget = compute_budget(requested_mode, event_count.max(0) as usize, duration_ms, &spec);
    apply_budget_pragmas(conn, &budget);

    let cfg = DetectConfig { sensitive, ..Default::default() };
    let started = std::time::Instant::now();
    let analyzed = if budget.effective_mode == PerfMode::Fast {
        let mut stmt = conn.prepare(
            "SELECT seq, event_id, time_ms, author_key, content FROM events WHERE session_id=?1 ORDER BY time_ms, seq",
        )?;
        let mut rows = stmt.query(params![sid])?;
        let mut interner = AuthorInterner::default();
        let mut events = Vec::with_capacity(event_count.max(0) as usize);
        while let Ok(Some(row)) = rows.next() {
            let seq: i64 = row.get(0)?;
            let eid: String = row.get(1)?;
            let time_ms: i64 = row.get(2)?;
            let author_key: Option<String> = row.get(3)?;
            let content: String = row.get(4)?;
            events.push(ChatEvent {
                seq,
                event_id: eid.into_boxed_str(),
                time_ms,
                author_id: interner.intern(author_key.as_deref()),
                content: content.into_boxed_str(),
            });
        }
        let res = analyze_events_fast(&events, duration_ms, &cfg, &[], budget.threads);
        drop(events);
        res
    } else {
        analyze_session_streaming(conn, sid, duration_ms, &cfg)?
    };
    let elapsed_ms = started.elapsed().as_secs_f64() * 1000.0;

    let marker_count = analyzed.markers.len();
    let window_count = analyzed.windows.len();
    let (chart_points, chart_max, va_count) = compact_chart_from_windows(&analyzed.windows, 800);
    let perf_summary = json!({
        "requested_mode": budget.requested_mode.as_str(),
        "effective_mode": budget.effective_mode.as_str(),
        "threads": budget.threads,
        "estimated_mib": budget.estimated_mib,
        "cap_mib": budget.cap_mib,
        "sqlite_cache_kb": budget.sqlite_cache_kb,
        "avail_mem_mib": spec.avail_mem_mib,
        "elapsed_ms": (elapsed_ms * 10.0).round() / 10.0,
    });
    let compact_result = json!({
        "markers": analyzed.markers,
        "chart_points": chart_points,
        "chart_max": chart_max,
        "window_count": window_count,
        "viewer_adaptive_count": va_count,
        "duration_ms": analyzed.duration_ms,
        "rules_version": analyzed.rules_version,
        "time_basis": analyzed.time_basis,
        "perf_summary": perf_summary,
    });

    let run_id = Uuid::new_v4().simple().to_string();
    conn.execute(
        "INSERT INTO runs VALUES(?1,?2,?3,?4,?5)",
        params![
            run_id,
            sid,
            now_secs(),
            serde_json::to_string(&cfg)?,
            serde_json::to_string(&compact_result)?
        ],
    )?;
    Ok((run_id, marker_count, perf_summary))
}

#[derive(Deserialize)]
struct CollectReq {
    url: String,
    resume: Option<String>,
    #[serde(default)]
    sensitive: bool,
    #[serde(default = "default_true_flag")]
    include_comments: bool,
    #[serde(default)]
    max_pages: usize,
    #[serde(default)]
    login: bool,
    #[serde(default)]
    performance_mode: Option<String>,
}
fn default_true_flag() -> bool {
    true
}

async fn collect_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let req: CollectReq = match parse_json_capped(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if req.login {
        return err_resp(AppError::input(
            "로그인 모드는 Playwright 브라우저가 필요하므로 Python v0.4(sh run.sh)에서 실행해 주세요. 공개 영상은 로그인 체크를 끄고 바로 수집할 수 있습니다.",
        ));
    }
    let video_id = match parse_video_id(&req.url) {
        Ok(v) => v,
        Err(e) => return err_resp(e),
    };
    if !state.jobs.try_begin("starting", "치지직 영상 정보를 확인하고 있습니다…") {
        return err_resp(AppError::new("BUSY", "이미 다른 수집 또는 분석 작업이 실행 중입니다."));
    }

    let ws = state.workspace.clone();
    let jobs = state.jobs.clone();
    let default_mode = state.default_mode;
    tokio::spawn(async move {
        let result = run_collect_job(&ws, &video_id, req, default_mode, &jobs).await;
        if let Err(err) = result {
            let phase = if err.code == "CANCELLED" { "paused" } else { "error" };
            jobs.set(json!({
                "busy": false,
                "phase": phase,
                "code": err.code,
                "message": err.message,
            }));
        }
    });

    json_ok(StatusCode::ACCEPTED, json!({"ok": true}))
}

async fn run_collect_job(
    ws: &std::path::Path,
    video_id: &str,
    req: CollectReq,
    default_mode: PerfMode,
    jobs: &JobManager,
) -> Result<(), AppError> {
    let client = ChzzkClient::new()?;
    let meta = client.fetch_video_meta(video_id, &jobs.cancel).await?;

    let (sid, salt_hex, mut cursor, mut pages_done) = {
        let conn = open_general_db(ws)?;
        if let Some(ref resume_id) = req.resume {
            let row: Option<(String, i64, String, i64, i64)> = conn
                .query_row(
                    "SELECT video_id, reported_duration_ms, salt, cursor, pages FROM sessions WHERE id=?1",
                    params![resume_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
                )
                .optional()?;
            let (vid, dur, salt, cur, pg) = row.ok_or_else(|| AppError::not_found("이어받을 작업을 찾을 수 없습니다."))?;
            if vid != meta.video_id || dur != meta.duration_ms {
                return Err(AppError::new("SOURCE_CHANGED", "저장 당시와 영상 정보가 다릅니다. 새 작업으로 수집해 주세요."));
            }
            conn.execute("UPDATE sessions SET state='collecting', error=NULL, updated=?1 WHERE id=?2", params![now_secs(), resume_id])?;
            (resume_id.clone(), salt, cur, pg)
        } else {
            let new_sid = Uuid::new_v4().simple().to_string();
            let salt = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
            let ts = now_secs();
            conn.execute(
                "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'anonymous','collecting',0,0,'[]',NULL,?6,?6)",
                params![new_sid, meta.video_id, meta.title, meta.duration_ms, salt, ts],
            )?;
            (new_sid, salt, 0i64, 0i64)
        }
    };

    jobs.set(json!({
        "busy": true,
        "phase": "collecting",
        "session_id": sid,
        "position_ms": cursor,
        "duration_ms": meta.duration_ms,
        "pages": pages_done,
        "message": format!("{} 채팅 저장 중…", meta.title),
    }));

    let mut pages_this_run = 0usize;
    loop {
        if jobs.cancel.load(Ordering::Relaxed) {
            let conn = open_general_db(ws)?;
            let _ = conn.execute("UPDATE sessions SET state='paused', error='CANCELLED', updated=?1 WHERE id=?2", params![now_secs(), sid]);
            export_chat_txt(&conn, ws, &sid);
            return Err(AppError::new("CANCELLED", "수집을 중단했습니다. 저장된 위치에서 이어받을 수 있습니다."));
        }
        let page = match client.fetch_chat_page(&meta.video_id, cursor, meta.duration_ms, &jobs.cancel).await {
            Ok(p) => p,
            Err(e) => {
                if let Ok(conn) = open_general_db(ws) {
                    let _ = conn.execute("UPDATE sessions SET state='paused', error=?1, updated=?2 WHERE id=?3", params![e.code, now_secs(), sid]);
                    export_chat_txt(&conn, ws, &sid);
                }
                return Err(e);
            }
        };

        let finished = page.next_cursor.is_none();
        let max_row_ms = page.rows.iter().map(|r| r.time_ms + 1).max().unwrap_or(0);
        let checkpoint = page.next_cursor.unwrap_or_else(|| meta.duration_ms.max(max_row_ms));
        let digest = sha256_hex(page.raw_json.to_string().as_bytes());
        let state_str = if finished { "finished" } else { "collecting" };

        {
            let mut conn = open_general_db(ws)?;
            let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT OR IGNORE INTO pages(session_id,cursor,digest,body,received) VALUES(?1,?2,?3,?4,?5)",
                params![sid, cursor, digest, page.raw_json.to_string(), now_secs()],
            )?;
            let page_id: i64 = tx.query_row(
                "SELECT id FROM pages WHERE session_id=?1 AND cursor=?2 AND digest=?3",
                params![sid, cursor, digest],
                |r| r.get(0),
            )?;
            for (idx, row) in page.rows.iter().enumerate() {
                let author_key = hmac_author_key(&salt_hex, row.user_id_hash.as_deref());
                let eid = sha256_hex(format!("{}|{}|{}|{}|{}", sid, cursor, idx, row.time_ms, row.content).as_bytes())[..24].to_string();
                let _ = tx.execute(
                    "INSERT OR IGNORE INTO events(session_id,event_id,time_ms,author_key,content,page_id) VALUES(?1,?2,?3,?4,?5,?6)",
                    params![sid, eid, row.time_ms, author_key, row.content, page_id],
                );
            }
            if let Some(amb_t) = page.following_same_time {
                let raw_iss: String = tx.query_row("SELECT issues FROM sessions WHERE id=?1", params![sid], |r| r.get(0)).unwrap_or_else(|_| "[]".into());
                let mut arr: Vec<Value> = serde_json::from_str(&raw_iss).unwrap_or_default();
                arr.push(json!({"code": "BOUNDARY_AMBIGUOUS", "start_ms": amb_t, "end_ms": amb_t + 1}));
                let _ = tx.execute("UPDATE sessions SET issues=?1 WHERE id=?2", params![serde_json::to_string(&arr).unwrap_or_default(), sid]);
            }
            tx.execute(
                "UPDATE sessions SET cursor=?1, pages=pages+1, state=?2, updated=?3 WHERE id=?4",
                params![checkpoint, state_str, now_secs(), sid],
            )?;
            if finished {
                // Reclaim raw API page JSON now that events are normalized in `events` table.
                let _ = tx.execute("UPDATE pages SET body='{}' WHERE session_id=?1", params![sid]);
            }
            tx.commit()?;
        }

        cursor = checkpoint;
        pages_done += 1;
        pages_this_run += 1;
        jobs.set(json!({
            "busy": true,
            "phase": "collecting",
            "session_id": sid,
            "position_ms": checkpoint,
            "duration_ms": meta.duration_ms,
            "pages": pages_done,
        }));

        if finished {
            break;
        }
        if req.max_pages > 0 && pages_this_run >= req.max_pages {
            let conn = open_general_db(ws)?;
            let _ = conn.execute("UPDATE sessions SET state='paused', updated=?1 WHERE id=?2", params![now_secs(), sid]);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    }

    jobs.set(json!({
        "busy": true,
        "phase": "analyzing",
        "session_id": sid,
        "message": "편집점 분석 및 타임라인 저장 중…",
    }));

    let mut warning: Option<String> = None;
    let mut comment_id: Option<String> = None;
    if req.include_comments {
        match client.fetch_public_comments(&meta.video_id, meta.duration_ms, &salt_hex, 20, &jobs.cancel).await {
            Ok(cap) => {
                let conn = open_general_db(ws)?;
                let cid = Uuid::new_v4().simple().to_string();
                let body = json!({
                    "video_id": cap.video_id,
                    "session_id": sid,
                    "source": cap.source,
                    "parser_version": 1,
                    "comments": cap.comments,
                    "recommendations": cap.recommendations,
                    "manifest": cap.manifest,
                });
                conn.execute("INSERT INTO records VALUES(?1,'comments',?2,?3,?4)", params![cid, sid, now_secs(), body.to_string()])?;
                comment_id = Some(cid);
            }
            Err(e) => {
                warning = Some(format!("채팅 저장 완료. 영상 댓글: {}", e.message));
            }
        }
    }

    let (run_id, marker_count, timeline_id, perf) = {
        let conn = open_general_db(ws)?;
        export_chat_txt(&conn, ws, &sid);
        let mode = PerfMode::parse(req.performance_mode.as_deref(), default_mode);
        let (rid, mcnt, perf) = run_detector_and_save(&conn, &sid, req.sensitive, mode)?;
        let tid = save_timeline_and_exports(&conn, ws, &sid, Some(&rid), comment_id.as_deref())?;
        (rid, mcnt, tid, perf)
    };

    jobs.set(json!({
        "busy": false,
        "phase": "done",
        "session_id": sid,
        "run_id": run_id,
        "timeline_id": timeline_id,
        "marker_count": marker_count,
        "perf": perf,
        "message": "저장과 분석이 끝났습니다.",
        "output_error": warning,
    }));
    Ok(())
}

#[derive(Deserialize)]
struct AnalyzeReq {
    session_id: String,
    #[serde(default)]
    sensitive: bool,
    #[serde(default)]
    performance_mode: Option<String>,
}

async fn analyze_job_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let req: AnalyzeReq = match parse_json_capped(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if !state.jobs.try_begin("analyzing", "저장된 채팅을 다시 분석하고 있습니다…") {
        return err_resp(AppError::new("BUSY", "이미 다른 작업이 실행 중입니다."));
    }
    let ws = state.workspace.clone();
    let jobs = state.jobs.clone();
    let mode = PerfMode::parse(req.performance_mode.as_deref(), state.default_mode);
    tokio::spawn(async move {
        let res = (|| -> Result<(String, usize, String, Value), AppError> {
            let conn = open_general_db(&ws)?;
            let (rid, mcnt, perf) = run_detector_and_save(&conn, &req.session_id, req.sensitive, mode)?;
            let latest_cid: Option<String> = conn
                .query_row("SELECT id FROM records WHERE kind='comments' AND source=?1 ORDER BY created DESC LIMIT 1", params![req.session_id], |r| r.get(0))
                .optional()?;
            let tid = save_timeline_and_exports(&conn, &ws, &req.session_id, Some(&rid), latest_cid.as_deref())?;
            Ok((rid, mcnt, tid, perf))
        })();
        match res {
            Ok((rid, mcnt, tid, perf)) => {
                let emode = perf.get("effective_mode").and_then(|v| v.as_str()).unwrap_or("fast");
                let ems = perf.get("elapsed_ms").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let threads = perf.get("threads").and_then(|v| v.as_u64()).unwrap_or(1);
                let lbl = if emode == "fast" { "속도 우선" } else { "메모리 절약" };
                jobs.set(json!({
                    "busy": false,
                    "phase": "done",
                    "session_id": req.session_id,
                    "run_id": rid,
                    "timeline_id": tid,
                    "marker_count": mcnt,
                    "perf": perf,
                    "message": format!("재분석 완료 ({} · {}코어 · {:.0}ms)", lbl, threads, ems),
                }));
            }
            Err(e) => jobs.set(json!({
                "busy": false,
                "phase": "error",
                "code": e.code,
                "message": e.message,
            })),
        }
    });
    json_ok(StatusCode::ACCEPTED, json!({"ok": true}))
}

#[derive(Deserialize)]
struct CommentsReq {
    url: Option<String>,
    session_id: Option<String>,
    text: Option<String>,
}

async fn comments_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let req: CommentsReq = match parse_json_capped(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    if !state.jobs.try_begin("starting", "영상 댓글을 확인하고 있습니다…") {
        return err_resp(AppError::new("BUSY", "이미 다른 작업이 실행 중입니다."));
    }
    let ws = state.workspace.clone();
    let jobs = state.jobs.clone();
    tokio::spawn(async move {
        let res = (async {
            let client = ChzzkClient::new()?;
            let (sid, vid, dur, salt) = {
                let conn = open_general_db(&ws)?;
                if let Some(ref s) = req.session_id {
                    let (vid, dur, salt): (String, i64, String) = conn.query_row(
                        "SELECT video_id, duration_ms, salt FROM sessions WHERE id=?1",
                        params![s],
                        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                    )?;
                    (s.clone(), vid, dur, salt)
                } else {
                    let url = req.url.as_deref().unwrap_or("");
                    let vid = parse_video_id(url)?;
                    let meta = client.fetch_video_meta(&vid, &jobs.cancel).await?;
                    let new_sid = Uuid::new_v4().simple().to_string();
                    let salt = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
                    let ts = now_secs();
                    conn.execute(
                        "INSERT INTO sessions VALUES(?1,?2,?3,?4,?4,?5,'anonymous','comments_only',0,0,'[]',NULL,?6,?6)",
                        params![new_sid, meta.video_id, meta.title, meta.duration_ms, salt, ts],
                    )?;
                    (new_sid, meta.video_id, meta.duration_ms, salt)
                }
            };
            let cap = if let Some(ref txt) = req.text {
                capture_pasted_comments(&vid, txt, dur, &salt)?
            } else {
                client.fetch_public_comments(&vid, dur, &salt, 20, &jobs.cancel).await?
            };
            let conn = open_general_db(&ws)?;
            let cid = Uuid::new_v4().simple().to_string();
            let cbody = json!({
                "video_id": cap.video_id,
                "session_id": sid,
                "source": cap.source,
                "parser_version": 1,
                "comments": cap.comments,
                "recommendations": cap.recommendations,
                "manifest": cap.manifest,
            });
            conn.execute("INSERT INTO records VALUES(?1,'comments',?2,?3,?4)", params![cid, sid, now_secs(), cbody.to_string()])?;
            let latest_run: Option<String> = conn
                .query_row("SELECT id FROM runs WHERE session_id=?1 ORDER BY created DESC LIMIT 1", params![sid], |r| r.get(0))
                .optional()?;
            let tid = save_timeline_and_exports(&conn, &ws, &sid, latest_run.as_deref(), Some(&cid))?;
            Ok::<_, AppError>((sid, tid))
        }).await;
        match res {
            Ok((sid, tid)) => jobs.set(json!({
                "busy": false,
                "phase": "done",
                "session_id": sid,
                "timeline_id": tid,
                "message": "댓글 수집을 마쳤습니다.",
            })),
            Err(e) => jobs.set(json!({
                "busy": false,
                "phase": "error",
                "code": e.code,
                "message": e.message,
            })),
        }
    });
    json_ok(StatusCode::ACCEPTED, json!({"ok": true}))
}

#[derive(Deserialize)]
struct CreateTimelineReq {
    session_id: Option<String>,
    run_id: Option<String>,
}

async fn create_timeline_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let req: CreateTimelineReq = match parse_json_capped(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let sid = if let Some(ref rid) = req.run_id {
        match conn.query_row("SELECT session_id FROM runs WHERE id=?1", params![rid], |r| r.get::<_, String>(0)) {
            Ok(s) => s,
            Err(_) => return err_resp(AppError::not_found("분석 결과를 찾을 수 없습니다.")),
        }
    } else if let Some(ref s) = req.session_id {
        s.clone()
    } else {
        return err_resp(AppError::input("session_id 또는 run_id가 필요합니다."));
    };
    let latest_cid: Option<String> = conn
        .query_row("SELECT id FROM records WHERE kind='comments' AND source=?1 ORDER BY created DESC LIMIT 1", params![sid], |r| r.get(0))
        .optional()
        .unwrap_or(None);
    match save_timeline_and_exports(&conn, &state.workspace, &sid, req.run_id.as_deref(), latest_cid.as_deref()) {
        Ok(tid) => json_ok(StatusCode::OK, json!({"id": tid})),
        Err(e) => err_resp(e),
    }
}

async fn resolve_playback_for_video(video_id: &str) -> Response {
    if video_id == "demo" {
        return err_resp(AppError::new("DEMO", "샘플 채팅에는 연결된 영상이 없습니다."));
    }
    let client = match ChzzkClient::new() {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let cancel = Arc::new(AtomicBool::new(false));
    match client.fetch_video_meta(video_id, &cancel).await {
        Ok(meta) => {
            if let Some(url) = meta.playback_url {
                json_ok(StatusCode::OK, json!({"url": url, "type": "hls"}))
            } else {
                err_resp(AppError::new("PLAYBACK_RESTRICTED", "이 영상은 앱 내부 공개 재생을 지원하지 않습니다."))
            }
        }
        Err(e) => err_resp(e),
    }
}

async fn run_playback_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(rid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let video_id: Option<String> = open_general_db(&state.workspace).ok().and_then(|c| {
        c.query_row(
            "SELECT s.video_id FROM runs r JOIN sessions s ON s.id=r.session_id WHERE r.id=?1",
            params![rid],
            |r| r.get(0),
        ).ok()
    });
    match video_id {
        Some(vid) => resolve_playback_for_video(&vid).await,
        None => err_resp(AppError::not_found("분석 결과를 찾을 수 없습니다.")),
    }
}

async fn timeline_playback_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(tid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let video_id: Option<String> = open_general_db(&state.workspace).ok().and_then(|c| {
        c.query_row(
            "SELECT s.video_id FROM records r JOIN sessions s ON s.id=r.source WHERE r.id=?1 AND r.kind='timeline'",
            params![tid],
            |r| r.get(0),
        ).ok()
    });
    match video_id {
        Some(vid) => resolve_playback_for_video(&vid).await,
        None => err_resp(AppError::not_found("타임라인을 찾을 수 없습니다.")),
    }
}

#[derive(Deserialize)]
struct TimeQuery {
    time_ms: i64,
}

fn bounded_chats_json(conn: &rusqlite::Connection, sid: &str, end_ms: i64, time_ms: i64) -> Value {
    if time_ms >= end_ms {
        return json!({"chats": [], "start_ms": end_ms, "end_ms": end_ms, "time_ms": time_ms, "truncated": false, "source_end_ms": end_ms});
    }
    let start = (time_ms - 30_000).max(0);
    let stop = (time_ms + 30_000).min(end_ms);
    let mut before = Vec::new();
    if let Ok(mut st) = conn.prepare(
        "SELECT event_id, time_ms, author_key, content FROM events WHERE session_id=?1 AND time_ms>=?2 AND time_ms<=?3 AND time_ms<?4 ORDER BY time_ms DESC, seq DESC LIMIT 151",
    ) {
        if let Ok(rows) = st.query_map(params![sid, start, time_ms, end_ms], |r| {
            Ok(json!({
                "event_id": r.get::<_, String>(0)?,
                "time_ms": r.get::<_, i64>(1)?,
                "author_key": r.get::<_, Option<String>>(2)?,
                "content": r.get::<_, String>(3)?,
            }))
        }) {
            before = rows.flatten().collect();
        }
    }
    let mut after = Vec::new();
    if let Ok(mut st) = conn.prepare(
        "SELECT event_id, time_ms, author_key, content FROM events WHERE session_id=?1 AND time_ms>?2 AND time_ms<?3 ORDER BY time_ms, seq LIMIT 151",
    ) {
        if let Ok(rows) = st.query_map(params![sid, time_ms, stop], |r| {
            Ok(json!({
                "event_id": r.get::<_, String>(0)?,
                "time_ms": r.get::<_, i64>(1)?,
                "author_key": r.get::<_, Option<String>>(2)?,
                "content": r.get::<_, String>(3)?,
            }))
        }) {
            after = rows.flatten().collect();
        }
    }
    let truncated = before.len() > 150 || after.len() > 150;
    before.truncate(150);
    before.reverse();
    after.truncate(150);
    before.extend(after);
    json!({"chats": before, "start_ms": start, "end_ms": stop, "time_ms": time_ms, "truncated": truncated, "source_end_ms": end_ms})
}

async fn run_chats_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(rid): AxumPath<String>,
    Query(q): Query<TimeQuery>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let row: Option<(String, i64)> = conn.query_row(
        "SELECT r.session_id, s.duration_ms FROM runs r JOIN sessions s ON s.id=r.session_id WHERE r.id=?1",
        params![rid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).ok();
    match row {
        Some((sid, dur)) => json_ok(StatusCode::OK, bounded_chats_json(&conn, &sid, dur, q.time_ms)),
        None => err_resp(AppError::not_found("분석 결과를 찾을 수 없습니다.")),
    }
}

async fn timeline_chats_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(tid): AxumPath<String>,
    Query(q): Query<TimeQuery>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let row: Option<(String, i64)> = conn.query_row(
        "SELECT r.source, s.duration_ms FROM records r JOIN sessions s ON s.id=r.source WHERE r.id=?1 AND r.kind='timeline'",
        params![tid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ).ok();
    match row {
        Some((sid, dur)) => json_ok(StatusCode::OK, bounded_chats_json(&conn, &sid, dur, q.time_ms)),
        None => err_resp(AppError::not_found("타임라인을 찾을 수 없습니다.")),
    }
}

#[derive(Deserialize)]
struct OffsetQuery {
    #[serde(default)]
    offset: i64,
    #[serde(default = "default_marker_limit")]
    limit: i64,
    #[serde(default)]
    evidence_only: Option<String>,
}
fn parse_bool_param(v: Option<&str>) -> bool {
    matches!(v.map(|s| s.trim().to_ascii_lowercase()).as_deref(), Some("1") | Some("true") | Some("yes"))
}
fn default_marker_limit() -> i64 {
    200
}

async fn marker_context_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((rid, mid)): AxumPath<(String, String)>,
    Query(q): Query<OffsetQuery>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let evidence_only = parse_bool_param(q.evidence_only.as_deref());
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let row: Option<(String, String, String)> = conn.query_row(
        "SELECT r.session_id, s.video_id, r.result FROM runs r JOIN sessions s ON s.id=r.session_id WHERE r.id=?1",
        params![rid],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ).ok();
    let Some((sid, vid, res_raw)) = row else {
        return err_resp(AppError::not_found("분석 결과를 찾을 수 없습니다."));
    };
    let res: Value = serde_json::from_str(&res_raw).unwrap_or(json!({}));
    let Some(marker) = res.get("markers").and_then(|v| v.as_array()).and_then(|arr| arr.iter().find(|m| m.get("id").and_then(|x| x.as_str()) == Some(&mid)).cloned()) else {
        return err_resp(AppError::not_found("편집 후보를 찾을 수 없습니다."));
    };
    let clip_start = marker.get("clip_start_ms").and_then(|v| v.as_i64()).unwrap_or(0);
    let clip_end = marker.get("clip_end_ms").and_then(|v| v.as_i64()).unwrap_or(clip_start);
    let peak_ms = marker.get("peak_ms").and_then(|v| v.as_i64()).unwrap_or(clip_start);
    let ev_ids: HashSet<String> = marker
        .get("evidence_ids")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
        .unwrap_or_default();
    let evidence_total = ev_ids.len();
    let lim = q.limit.clamp(1, 500);
    let off = q.offset.max(0);
    let (chats, total): (Vec<Value>, i64) = if evidence_only && !ev_ids.is_empty() {
        let mut filtered = Vec::new();
        if let Ok(mut st) = conn.prepare(
            "SELECT event_id, time_ms, author_key, content FROM events WHERE session_id=?1 AND time_ms>=?2 AND time_ms<?3 ORDER BY time_ms, seq",
        ) {
            if let Ok(rows) = st.query_map(params![sid, clip_start, clip_end], |r| {
                let eid: String = r.get(0)?;
                if !ev_ids.contains(&eid) {
                    return Ok(None);
                }
                let tms: i64 = r.get(1)?;
                Ok(Some(json!({
                    "event_id": eid,
                    "time_ms": tms,
                    "author_key": r.get::<_, Option<String>>(2)?,
                    "content": r.get::<_, String>(3)?,
                    "is_evidence": true,
                    "video_url": vod_url_str(&vid, tms),
                })))
            }) {
                filtered = rows.flatten().flatten().collect();
            }
        }
        let filtered_total = filtered.len() as i64;
        let start = (off as usize).min(filtered.len());
        let end = (start + lim as usize).min(filtered.len());
        (filtered[start..end].to_vec(), filtered_total)
    } else {
        let total: i64 = conn.query_row(
            "SELECT count(*) FROM events WHERE session_id=?1 AND time_ms>=?2 AND time_ms<?3",
            params![sid, clip_start, clip_end],
            |r| r.get(0),
        ).unwrap_or(0);
        let mut chats = Vec::new();
        if let Ok(mut st) = conn.prepare(
            "SELECT event_id, time_ms, author_key, content FROM events WHERE session_id=?1 AND time_ms>=?2 AND time_ms<?3 ORDER BY time_ms, seq LIMIT ?4 OFFSET ?5",
        ) {
            if let Ok(rows) = st.query_map(params![sid, clip_start, clip_end, lim, off], |r| {
                let eid: String = r.get(0)?;
                let tms: i64 = r.get(1)?;
                Ok(json!({
                    "event_id": eid,
                    "time_ms": tms,
                    "author_key": r.get::<_, Option<String>>(2)?,
                    "content": r.get::<_, String>(3)?,
                    "is_evidence": ev_ids.contains(&eid),
                    "video_url": vod_url_str(&vid, tms),
                }))
            }) {
                chats = rows.flatten().collect();
            }
        }
        (chats, total)
    };
    let next_offset = if off + chats.len() as i64 >= total { Value::Null } else { json!(off + chats.len() as i64) };
    json_ok(StatusCode::OK, json!({
        "marker": marker,
        "video_url": vod_url_str(&vid, clip_start),
        "peak_url": vod_url_str(&vid, peak_ms),
        "chats": chats,
        "total": total,
        "evidence_total": evidence_total,
        "evidence_only": evidence_only,
        "next_offset": next_offset,
    }))
}

fn now_secs() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

async fn list_sessions_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let hidden = hidden_sessions(&conn, "vod").unwrap_or_default();
    let mut stmt = match conn.prepare(
        "SELECT id, video_id, title, duration_ms, state, pages, issues, created, updated FROM sessions ORDER BY created DESC",
    ) {
        Ok(s) => s,
        Err(e) => return err_resp(e.into()),
    };
    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, f64>(7)?,
                r.get::<_, f64>(8)?,
            ))
        })
        .and_then(|it| it.collect::<rusqlite::Result<Vec<_>>>());
    match rows {
        Ok(list) => {
            let mut visible = Vec::new();
            for (id, video_id, title, duration_ms, s_state, pages, issues_raw, created, updated) in list {
                if hidden.contains(&id) {
                    continue;
                }
                let count: i64 = conn
                    .query_row("SELECT count(*) FROM events WHERE session_id=?1", params![id], |r| r.get(0))
                    .unwrap_or(0);
                let issues: Value = serde_json::from_str(&issues_raw).unwrap_or_else(|_| json!([]));
                let mut r_stmt = conn.prepare(
                    "SELECT id, created FROM runs WHERE session_id=?1 ORDER BY created DESC",
                ).ok();
                let runs: Vec<Value> = r_stmt
                    .as_mut()
                    .and_then(|st| {
                        st.query_map(params![id], |r| {
                            Ok(json!({"id": r.get::<_, String>(0)?, "created": r.get::<_, f64>(1)?}))
                        })
                        .ok()
                        .map(|it| it.filter_map(|v| v.ok()).collect())
                    })
                    .unwrap_or_default();
                let mut t_stmt = conn.prepare(
                    "SELECT id, created FROM records WHERE kind='timeline' AND source=?1 ORDER BY created DESC",
                ).ok();
                let timelines: Vec<Value> = t_stmt
                    .as_mut()
                    .and_then(|st| {
                        st.query_map(params![id], |r| {
                            Ok(json!({"id": r.get::<_, String>(0)?, "created": r.get::<_, f64>(1)?}))
                        })
                        .ok()
                        .map(|it| it.filter_map(|v| v.ok()).collect())
                    })
                    .unwrap_or_default();
                visible.push(json!({
                    "id": id,
                    "video_id": video_id,
                    "title": title,
                    "duration_ms": duration_ms,
                    "state": s_state,
                    "pages": pages,
                    "count": count,
                    "issues": issues,
                    "runs": runs,
                    "timelines": timelines,
                    "created": created,
                    "updated": updated,
                }));
            }
            json_ok(StatusCode::OK, json!(visible))
        }
        Err(e) => err_resp(e.into()),
    }
}

fn downsample_chart_points(windows: &[Value], max_points: usize) -> (Vec<i64>, i64, usize) {
    let total = windows.len();
    if total == 0 {
        return (Vec::new(), 1, 0);
    }
    let limit = max_points.max(1);
    let chunk = (total + limit - 1) / limit;
    let mut points = Vec::with_capacity((total + chunk - 1) / chunk);
    let mut global_max: i64 = 1;
    let mut va_count: usize = 0;
    for slice in windows.chunks(chunk) {
        let mut bucket_max: i64 = 0;
        for w in slice {
            let n = w.get("n").and_then(|v| v.as_i64()).unwrap_or(0);
            if n > bucket_max {
                bucket_max = n;
            }
            if w.get("viewer_baseline")
                .and_then(|vb| vb.get("mode"))
                .and_then(|v| v.as_str())
                == Some("viewer_adaptive")
            {
                va_count += 1;
            }
        }
        if bucket_max > global_max {
            global_max = bucket_max;
        }
        points.push(bucket_max);
    }
    (points, global_max, va_count)
}

async fn run_chart_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(rid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT config, result FROM runs WHERE id=?1",
            params![rid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    match row {
        Some((cfg_raw, res_raw)) => {
            let config: Value = serde_json::from_str(&cfg_raw).unwrap_or_else(|_| json!({}));
            let result: Value = serde_json::from_str(&res_raw).unwrap_or_else(|_| json!({}));
            let viewer_adaptive = config.get("viewer_adaptive").and_then(|v| v.as_bool()).unwrap_or(false);
            if let Some(pts) = result.get("chart_points").and_then(|v| v.as_array()) {
                let max_n = result.get("chart_max").and_then(|v| v.as_i64()).unwrap_or(1).max(1);
                let win_cnt = result.get("window_count").and_then(|v| v.as_u64()).unwrap_or(pts.len() as u64);
                let va_count = result.get("viewer_adaptive_count").and_then(|v| v.as_u64()).unwrap_or(0);
                json_ok(
                    StatusCode::OK,
                    json!({
                        "points": pts,
                        "max": max_n,
                        "window_count": win_cnt,
                        "viewer_adaptive": viewer_adaptive,
                        "viewer_adaptive_count": va_count,
                        "perf_summary": result.get("perf_summary").cloned().unwrap_or(Value::Null),
                    }),
                )
            } else {
                let windows = result.get("windows").and_then(|v| v.as_array()).map(|a| a.as_slice()).unwrap_or(&[]);
                let (points, max_n, va_count) = downsample_chart_points(windows, 800);
                json_ok(
                    StatusCode::OK,
                    json!({
                        "points": points,
                        "max": max_n,
                        "window_count": windows.len(),
                        "viewer_adaptive": viewer_adaptive,
                        "viewer_adaptive_count": va_count,
                    }),
                )
            }
        }
        None => err_resp(AppError::not_found("분석 결과를 찾을 수 없습니다.")),
    }
}

async fn get_run_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(rid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let row: Option<(String, String, String, String)> = conn
        .query_row(
            "SELECT id, session_id, config, result FROM runs WHERE id=?1",
            params![rid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    match row {
        Some((id, session_id, cfg_raw, res_raw)) => {
            let config: Value = serde_json::from_str(&cfg_raw).unwrap_or_else(|_| json!({}));
            let result: Value = serde_json::from_str(&res_raw).unwrap_or_else(|_| json!({}));
            let windows = if let Some(w) = result.get("windows") {
                w.clone()
            } else if let Some(pts) = result.get("chart_points").and_then(|v| v.as_array()) {
                Value::Array(pts.iter().map(|n| json!({"n": n})).collect())
            } else {
                json!([])
            };
            json_ok(
                StatusCode::OK,
                json!({
                    "id": id,
                    "session_id": session_id,
                    "config": config,
                    "markers": result.get("markers").cloned().unwrap_or_else(|| json!([])),
                    "windows": windows,
                    "perf_summary": result.get("perf_summary").cloned().unwrap_or(Value::Null),
                }),
            )
        }
        None => err_resp(AppError::not_found("분석 결과를 찾을 수 없습니다.")),
    }
}

async fn demo_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let mut conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let sid = Uuid::new_v4().simple().to_string();
    let run_id = Uuid::new_v4().simple().to_string();
    let tid = Uuid::new_v4().simple().to_string();
    let duration_ms: i64 = 480_000;
    let ts = now_secs();

    let mut events = Vec::new();
    let mut interner = AuthorInterner::default();
    let mut seq = 1i64;
    // Quiet baseline across first 5 minutes
    for t in (0..300_000).step_by(10_000) {
        for a in 0..4 {
            let author = format!("demo_a{}", a);
            events.push(ChatEvent {
                seq,
                event_id: format!("d{}", seq).into(),
                time_ms: t + a as i64 * 1200,
                author_id: interner.intern(Some(&author)),
                content: "안녕 오늘 방송 재밌다".into(),
            });
            seq += 1;
        }
    }
    // Burst 1: D6 emote + laugh burst around 05:20
    for a in 0..12 {
        let author = format!("burst1_a{}", a);
        let emotes = "{:ziyuuhue:}".repeat((a as usize % 3) + 1);
        events.push(ChatEvent {
            seq,
            event_id: format!("d{}", seq).into(),
            time_ms: 320_000 + a as i64 * 350,
            author_id: interner.intern(Some(&author)),
            content: format!("ㅋㅋㅋㅋ {}", emotes).into(),
        });
        seq += 1;
    }
    // Burst 2: D3T core token burst around 06:40
    let variants = ["지룡아", "지룡이", "지룡이 ㅋㅋ", "지룡은", "지룡도", "지룡만", "지룡아 헐", "지룡 대박", "지룡이 와"];
    for (i, v) in variants.iter().enumerate() {
        let author = format!("burst2_a{}", i);
        events.push(ChatEvent {
            seq,
            event_id: format!("d{}", seq).into(),
            time_ms: 400_000 + i as i64 * 400,
            author_id: interner.intern(Some(&author)),
            content: (*v).into(),
        });
        seq += 1;
    }

    let cfg = DetectConfig { sensitive: true, ..Default::default() };
    let analyzed = analyze_events(&events, duration_ms, &cfg, &[]);
    let mut items = Vec::new();
    for m in &analyzed.markers {
        items.push(json!({
            "id": format!("rule:{}", m.id),
            "origin_id": m.id,
            "source_type": "rule",
            "source_ref": run_id,
            "anchor_ms": m.clip_start_ms,
            "clip_start_ms": m.clip_start_ms,
            "clip_end_ms": m.clip_end_ms,
            "peak_ms": m.peak_ms,
            "title": m.reasons.join(" · "),
            "collect_reason": m.reason_summary,
            "reason_summary": m.reason_summary,
            "public_reason": m.public_reason,
            "baseline_ready": m.baseline_ready,
            "peak_stats": m.peak_stats,
            "evidence_ids": m.evidence_ids,
        }));
    }

    let tx = match conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate) {
        Ok(t) => t,
        Err(e) => return err_resp(e.into()),
    };
    if let Err(e) = tx.execute(
        "INSERT INTO sessions VALUES(?1,'demo','CzzEdit 데모 체험 (합성 채팅)',?2,?2,'demo','anonymous','finished',0,1,'[]',NULL,?3,?3)",
        params![sid, duration_ms, ts],
    ) {
        return err_resp(e.into());
    }
    if let Err(e) = tx.execute(
        "INSERT INTO pages(session_id,cursor,digest,body,received) VALUES(?1,0,'demo','{}',?2)",
        params![sid, ts],
    ) {
        return err_resp(e.into());
    }
    let page_id = tx.last_insert_rowid();
    for ev in &events {
        let _ = tx.execute(
            "INSERT INTO events(session_id,event_id,time_ms,author_key,content,page_id) VALUES(?1,?2,?3,?4,?5,?6)",
            params![sid, ev.event_id.as_ref(), ev.time_ms, format!("u{}", ev.author_id.unwrap_or(0)), ev.content.as_ref(), page_id],
        );
    }
    let cfg_json = serde_json::to_string(&cfg).unwrap();
    let res_json = serde_json::to_string(&analyzed).unwrap();
    if let Err(e) = tx.execute(
        "INSERT INTO runs VALUES(?1,?2,?3,?4,?5)",
        params![run_id, sid, ts, cfg_json, res_json],
    ) {
        return err_resp(e.into());
    }
    let tl_body = json!({
        "session_id": sid,
        "video_id": "demo",
        "title": "CzzEdit 데모 체험 (합성 채팅)",
        "duration_ms": duration_ms,
        "max_seq": events.len(),
        "run_id": run_id,
        "comment_id": null,
        "ai_id": null,
        "items": items,
        "source_state": "finished",
    });
    if let Err(e) = tx.execute(
        "INSERT INTO records VALUES(?1,'timeline',?2,?3,?4)",
        params![tid, sid, ts, tl_body.to_string()],
    ) {
        return err_resp(e.into());
    }
    if let Err(e) = tx.commit() {
        return err_resp(e.into());
    }
    json_ok(
        StatusCode::ACCEPTED,
        json!({"ok": true, "session_id": sid, "run_id": run_id, "timeline_id": tid, "marker_count": analyzed.markers.len()}),
    )
}

async fn history_change_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    restore: bool,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let changed: usize = if restore {
        conn.execute("DELETE FROM records WHERE kind='hidden_session'", [])
            .unwrap_or(0)
    } else {
        let ts = now_secs();
        let a = conn
            .execute(
                "INSERT OR IGNORE INTO records(id,kind,source,created,body) SELECT 'hidden:vod:' || id,'hidden_session','vod:' || id,?1,'{}' FROM sessions",
                params![ts],
            )
            .unwrap_or(0);
        let b = conn
            .execute(
                "INSERT OR IGNORE INTO records(id,kind,source,created,body) SELECT 'hidden:live:' || id,'hidden_session','live:' || id,?1,'{}' FROM live_sessions",
                params![ts],
            )
            .unwrap_or(0);
        a + b
    };
    json_ok(
        StatusCode::OK,
        json!({"changed": changed, "restored": restore, "data_deleted": false}),
    )
}

async fn list_live_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let hidden = hidden_sessions(&conn, "live").unwrap_or_default();
    let mut stmt = match conn.prepare("SELECT id, body FROM live_sessions ORDER BY created DESC") {
        Ok(s) => s,
        Err(e) => return err_resp(e.into()),
    };
    let rows = stmt
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
        .and_then(|it| it.collect::<rusqlite::Result<Vec<_>>>());
    match rows {
        Ok(list) => {
            let visible: Vec<Value> = list
                .into_iter()
                .filter(|(id, _)| !hidden.contains(id))
                .filter_map(|(_, b)| serde_json::from_str::<Value>(&b).ok())
                .collect();
            json_ok(StatusCode::OK, json!(visible))
        }
        Err(e) => err_resp(e.into()),
    }
}

async fn get_timeline_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(tid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let row: Option<(String, String, f64, String)> = conn
        .query_row(
            "SELECT id, source, created, body FROM records WHERE id=?1 AND kind='timeline'",
            params![tid],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .ok();
    match row {
        Some((id, source, created, body)) => {
            let val: Value = serde_json::from_str(&body).unwrap_or(json!({}));
            json_ok(
                StatusCode::OK,
                json!({"id": id, "kind": "timeline", "source": source, "created": created, "body": val}),
            )
        }
        None => err_resp(AppError::not_found("타임라인을 찾을 수 없습니다.")),
    }
}

async fn timeline_search_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(tid): AxumPath<String>,
    Query(query): Query<SearchQuery>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match search_timeline(&conn, &tid, &query) {
        Ok(res) => json_ok(StatusCode::OK, serde_json::to_value(res).unwrap()),
        Err(e) => err_resp(e),
    }
}

async fn timeline_chapters_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(tid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match extract_chapters(&conn, &tid) {
        Ok(chapters) => json_ok(StatusCode::OK, json!({"timeline_id": tid, "chapters": chapters})),
        Err(e) => err_resp(e),
    }
}

async fn chat_clusters_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(sid): AxumPath<String>,
    Query(query): Query<ClusterQuery>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match search_chat_clusters(&conn, &sid, &query) {
        Ok(res) => json_ok(StatusCode::OK, serde_json::to_value(res).unwrap()),
        Err(e) => err_resp(e),
    }
}

async fn analyze_v2_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(sid): AxumPath<String>,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let cfg: DetectConfig = if body.is_empty() {
        DetectConfig::default()
    } else {
        match parse_json_capped(&body) {
            Ok(c) => c,
            Err(r) => return r,
        }
    };
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let duration_ms: Option<i64> = conn
        .query_row("SELECT duration_ms FROM sessions WHERE id=?1", params![sid], |r| r.get(0))
        .ok();
    let Some(end_ms) = duration_ms else {
        return err_resp(AppError::not_found("VOD 작업을 찾을 수 없습니다."));
    };
    let result = match analyze_session_streaming(&conn, &sid, end_ms, &cfg) {
        Ok(r) => r,
        Err(e) => return err_resp(e),
    };
    json_ok(StatusCode::OK, serde_json::to_value(result).unwrap())
}

async fn maintenance_compact_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_general_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let db_path = state.workspace.join("data").join("czzedit.sqlite");
    let before_bytes = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    let pruned_pages = conn
        .execute(
            "UPDATE pages SET body='{}' WHERE body!='{}' AND session_id IN (SELECT id FROM sessions WHERE state='finished')",
            [],
        )
        .unwrap_or(0);
    let _ = conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;");
    let after_bytes = std::fs::metadata(&db_path).map(|m| m.len()).unwrap_or(0);
    json_ok(
        StatusCode::OK,
        json!({
            "ok": true,
            "pruned_pages": pruned_pages,
            "before_bytes": before_bytes,
            "after_bytes": after_bytes,
        }),
    )
}

async fn used_ranges_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(sid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match used_ranges(&conn, &sid) {
        Ok(ranges) => json_ok(StatusCode::OK, json!({"vod_sid": sid, "ranges": ranges})),
        Err(e) => err_resp(e),
    }
}

async fn vod_candidates_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(sid): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match vod_link_candidates(&conn, &sid) {
        Ok(cands) => json_ok(StatusCode::OK, json!({"live_sid": sid, "candidates": cands})),
        Err(e) => err_resp(e),
    }
}

#[derive(Deserialize)]
struct ScopeQuery {
    #[serde(default)]
    after_seq: i64,
    through_seq: Option<i64>,
    #[serde(default = "default_scope_limit")]
    limit: i64,
}
fn default_scope_limit() -> i64 {
    100
}

async fn editor_scope_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((scope, sid)): AxumPath<(String, String)>,
    Query(q): Query<ScopeQuery>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match list_scope_through(&conn, &scope, &sid, q.after_seq, q.limit, q.through_seq) {
        Ok(val) => json_ok(StatusCode::OK, val),
        Err(e) => err_resp(e),
    }
}

#[derive(Deserialize)]
struct ItemQuery {
    version: Option<i64>,
}

async fn editor_get_item_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<ItemQuery>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match get_item(&conn, &id, q.version) {
        Ok(val) => json_ok(StatusCode::OK, val),
        Err(e) => err_resp(e),
    }
}

async fn editor_post_item_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let cmd: EditorCommand = match parse_json_capped(&body) {
        Ok(c) => c,
        Err(r) => return r,
    };
    let mut conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match apply_command(&mut conn, &cmd) {
        Ok(res) => json_ok(
            if res.replayed { StatusCode::OK } else { StatusCode::CREATED },
            serde_json::to_value(res).unwrap(),
        ),
        Err(e) => err_resp(e),
    }
}

async fn pick_media_api(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    if !cfg!(target_os = "macos") {
        return err_resp(AppError::input("Mac 파일 선택기를 사용할 수 없습니다. 경로를 직접 입력해 주세요."));
    }
    // The native dialog is the only source of paths. No script or arguments from the client.
    let mut task = tokio::process::Command::new("/usr/bin/osascript");
    task.kill_on_drop(true).args([
        "-l", "JavaScript", "-e", include_str!("../../../../../shared/macos/pick-media.js"),
    ]);
    let result = tokio::time::timeout(std::time::Duration::from_secs(120), task.output()).await;
    if let Ok(Ok(output)) = result {
        if output.status.success() {
            if let Ok(value) = serde_json::from_slice(&output.stdout) {
                return json_ok(StatusCode::OK, value);
            }
        }
    }
    err_resp(AppError::input("파일 선택을 완료하지 못했습니다. 경로를 직접 입력하거나 다시 시도해 주세요."))
}

#[derive(Deserialize)]
struct PreviewRequest {
    mode: String,
    group: Option<String>,
}

async fn editor_preview_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let req: PreviewRequest = match parse_json_capped(&body) {
        Ok(req) => req,
        Err(r) => return r,
    };
    let mut conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match export_preview(&mut conn, req.mode, req.group) {
        Ok((pin, response)) => {
            let mut previews = state.previews.lock().unwrap();
            previews.retain(|_, p| p.expires_at_ms > (now_secs() * 1000.0) as i64);
            previews.insert(pin.id.clone(), pin);
            json_ok(StatusCode::OK, response)
        }
        Err(e) => err_resp(e),
    }
}

#[derive(Deserialize)]
struct ApprovalRequest {
    preview_id: Option<String>,
    #[serde(flatten)]
    export: ExportRequest,
}

async fn editor_export_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let req: ApprovalRequest = match parse_json_capped(&body) {
        Ok(r) => r,
        Err(r) => return r,
    };
    let mut conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let result = match req.preview_id {
        Some(id) => {
            let pin = state.previews.lock().unwrap().get(&id).cloned();
            let Some(pin) = pin else {
                return err_resp(AppError::conflict("EXPORT_STALE", "미리보기를 다시 생성해 주세요."));
            };
            approve_export(&mut conn, &state.workspace, &req.export, &pin)
        }
        None => run_export(&mut conn, &state.workspace, &req.export),
    };
    match result {
        Ok(res) => json_ok(StatusCode::OK, serde_json::to_value(res).unwrap()),
        Err(e) => err_resp(e),
    }
}

async fn editor_export_status_api(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(op_id): AxumPath<String>,
) -> Response {
    if let Err(r) = require_auth(&headers, &state) {
        return r;
    }
    let conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    match export_status(&conn, &op_id) {
        Ok(val) => json_ok(StatusCode::OK, val),
        Err(e) => err_resp(e),
    }
}

async fn general_export_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath(rel): AxumPath<String>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if !host_ok(&headers, state.port) {
        return err_resp(AppError::new("UNAUTHORIZED", "로컬 주소로 접속해 주세요."));
    }
    let supplied = params.get("key").map(|s| s.as_str()).unwrap_or("");
    if !ct_eq(supplied, &state.token) {
        return err_resp(AppError::new("UNAUTHORIZED", "접근 키가 필요합니다."));
    }
    let parts: Vec<&str> = rel.split('/').filter(|p| !p.is_empty()).collect();
    if parts.iter().any(|p| *p == ".." || p.contains('\\') || p.contains('\0')) {
        return err_resp(AppError::not_found("파일을 찾을 수 없습니다."));
    }
    if parts.first() == Some(&"editor") {
        if parts.len() != 3 {
            return err_resp(AppError::not_found("파일을 찾을 수 없습니다."));
        }
        return editor_export_file(State(state), headers, AxumPath((parts[1].to_string(), parts[2].to_string())), Query(params)).await;
    }
    let base = match state.workspace.join("exports").canonicalize() {
        Ok(b) => b,
        Err(_) => return err_resp(AppError::not_found("파일을 찾을 수 없습니다.")),
    };
    let joined = base.join(parts.join("/"));
    let target = match joined.canonicalize() {
        Ok(t) => t,
        Err(_) => return err_resp(AppError::not_found("파일을 찾을 수 없습니다.")),
    };
    if !target.starts_with(&base) || !target.is_file() {
        return err_resp(AppError::not_found("파일을 찾을 수 없습니다."));
    }
    let ext = target.extension().and_then(|e| e.to_str()).unwrap_or("");
    if !matches!(ext, "txt" | "csv" | "json" | "jsonl" | "edl") {
        return err_resp(AppError::not_found("파일을 찾을 수 없습니다."));
    }
    match tokio::fs::read(&target).await {
        Ok(bytes) => {
            let mime = match ext {
                "json" => "application/json; charset=utf-8",
                "csv" => "text/csv; charset=utf-8",
                _ => "text/plain; charset=utf-8",
            };
            let fname = target.file_name().and_then(|n| n.to_str()).unwrap_or("download.txt");
            security_headers(
                (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, mime.to_string()),
                        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"{}\"", fname)),
                    ],
                    bytes,
                ).into_response(),
            )
        }
        Err(_) => err_resp(AppError::not_found("파일을 찾을 수 없습니다.")),
    }
}

async fn editor_export_file(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    AxumPath((op_id, filename)): AxumPath<(String, String)>,
    Query(params): Query<HashMap<String, String>>,
) -> Response {
    if !host_ok(&headers, state.port) {
        return err_resp(AppError::new("UNAUTHORIZED", "로컬 주소로 접속해 주세요."));
    }
    let supplied = params.get("key").map(|s| s.as_str()).unwrap_or("");
    if !ct_eq(supplied, &state.token) {
        return err_resp(AppError::new("UNAUTHORIZED", "접근 키가 필요합니다."));
    }
    if !is_uuid32_lower(&op_id) || !ALLOWED_EXPORT_FILES.contains(&filename.as_str()) {
        return err_resp(AppError::not_found("파일을 찾을 수 없습니다."));
    }
    let conn = match open_editor_db(&state.workspace) {
        Ok(c) => c,
        Err(e) => return err_resp(e),
    };
    let status = match export_status(&conn, &op_id) {
        Ok(v) => v,
        Err(_) => return err_resp(AppError::not_found("파일을 찾을 수 없습니다.")),
    };
    let listed = status
        .get("files")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().any(|x| x.as_str() == Some(&filename)))
        .unwrap_or(false);
    if status.get("state").and_then(|v| v.as_str()) != Some("completed") || !listed {
        return err_resp(AppError::not_found("파일을 찾을 수 없습니다."));
    }
    let file_path = state
        .workspace
        .join("exports")
        .join("editor")
        .join(&op_id)
        .join(&filename);
    match tokio::fs::read(&file_path).await {
        Ok(bytes) => {
            let mime = if filename.ends_with(".json") {
                "application/json; charset=utf-8"
            } else if filename.ends_with(".csv") {
                "text/csv; charset=utf-8"
            } else {
                "text/plain; charset=utf-8"
            };
            security_headers(
                (
                    StatusCode::OK,
                    [
                        (header::CONTENT_TYPE, mime.to_string()),
                        (
                            header::CONTENT_DISPOSITION,
                            format!("attachment; filename=\"{}\"", filename),
                        ),
                    ],
                    bytes,
                )
                    .into_response(),
            )
        }
        Err(_) => err_resp(AppError::not_found("파일을 찾을 수 없습니다.")),
    }
}

fn parse_args() -> (PathBuf, u16, PathBuf, PerfMode) {
    let mut workspace = PathBuf::from(".czzedit");
    let mut port: u16 = 8765;
    let mut web_dir = PathBuf::from("shared/web");
    let env_mode = std::env::var("CZZEDIT_MODE").ok();
    let mut default_mode = PerfMode::parse(env_mode.as_deref(), PerfMode::Fast);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--workspace" => {
                if let Some(v) = args.next() {
                    workspace = PathBuf::from(v);
                }
            }
            "--port" => {
                if let Some(v) = args.next() {
                    if let Ok(p) = v.parse::<u16>() {
                        port = p;
                    }
                }
            }
            "--web-dir" => {
                if let Some(v) = args.next() {
                    web_dir = PathBuf::from(v);
                }
            }
            "--mode" => {
                if let Some(v) = args.next() {
                    default_mode = PerfMode::parse(Some(&v), default_mode);
                }
            }
            _ => {}
        }
    }
    (workspace, port, web_dir, default_mode)
}

#[tokio::main]
async fn main() {
    let (workspace, requested_port, web_dir, default_mode) = parse_args();
    let host_spec = detect_host_spec();
    let addr = SocketAddr::from(([127, 0, 0, 1], requested_port));
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("Failed to bind local port");
    let actual_port = listener.local_addr().unwrap().port();
    let _ = open_general_db(&workspace).expect("Failed to open SQLite v4 workspace");

    let token = format!(
        "{}{}",
        Uuid::new_v4().simple(),
        Uuid::new_v4().simple()
    );
    let boot_id = Uuid::new_v4().simple().to_string();

    let state = Arc::new(AppState {
        workspace: workspace.clone(),
        web_dir: web_dir.clone(),
        token,
        boot_id,
        port: actual_port,
        default_mode,
        host_spec,
        jobs: JobManager::new(),
        previews: Arc::new(Mutex::new(HashMap::new())),
    });

    let app = Router::new()
        .route("/", get(index))
        .route("/live.js", get(|s, h| serve_asset(s, h, "live.js")))
        .route("/v2.js", get(|s, h| serve_asset(s, h, "v2.js")))
        .route("/player.js", get(|s, h| serve_asset(s, h, "player.js")))
        .route("/editor.js", get(|s, h| serve_asset(s, h, "editor.js")))
        .route("/nle.js", get(|s, h| serve_asset(s, h, "nle.js")))
        .route(
            "/vendor/hls.min.js",
            get(|s, h| serve_asset(s, h, "vendor/hls.min.js")),
        )
        .route("/api/health", get(health))
        .route("/api/status", get(status_api))
        .route("/api/collect", post(collect_api))
        .route("/api/analyze", post(analyze_job_api))
        .route("/api/comments", post(comments_api))
        .route("/api/cancel", post(cancel_api))
        .route("/api/viewers", get(viewers_list_api))
        .route("/api/sessions", get(list_sessions_api))
        .route("/api/runs/{id}", get(get_run_api))
        .route("/api/runs/{id}/chart", get(run_chart_api))
        .route("/api/runs/{id}/playback", get(run_playback_api))
        .route("/api/runs/{id}/chats", get(run_chats_api))
        .route("/api/runs/{id}/markers/{mid}", get(marker_context_api))
        .route("/api/demo", post(demo_api))
        .route("/api/history/hide", post(|s, h| history_change_api(s, h, false)))
        .route("/api/history/restore", post(|s, h| history_change_api(s, h, true)))
        .route("/api/live", get(list_live_api))
        .route("/api/live/sessions", get(list_live_api))
        .route("/api/live/inspect", post(live_unsupported_api))
        .route("/api/live/start", post(live_unsupported_api))
        .route("/api/timelines", post(create_timeline_api))
        .route("/api/timelines/{id}", get(get_timeline_api))
        .route("/api/timelines/{id}/playback", get(timeline_playback_api))
        .route("/api/timelines/{id}/chats", get(timeline_chats_api))
        .route("/api/timelines/{id}/search", get(timeline_search_api))
        .route("/api/timelines/{id}/chapters", get(timeline_chapters_api))
        .route("/api/sessions/{sid}/chat-clusters", get(chat_clusters_api))
        .route("/api/sessions/{sid}/analyze-v2", post(analyze_v2_api))
        .route("/api/maintenance/compact", post(maintenance_compact_api))
        .route("/api/editor/vod/{sid}/used-ranges", get(used_ranges_api))
        .route(
            "/api/editor/live/{sid}/vod-candidates",
            get(vod_candidates_api),
        )
        .route("/api/editor/scopes/{scope}/{sid}", get(editor_scope_api))
        .route("/api/editor/{scope}/{sid}", get(editor_scope_api))
        .route("/api/editor/items", post(editor_post_item_api))
        .route("/api/editor/items/{id}", get(editor_get_item_api))
        .route("/api/editor/pick-media", post(pick_media_api))
        .route("/api/editor/exports/preview", post(editor_preview_api))
        .route("/api/editor/exports", post(editor_export_api))
        .route("/api/editor/exports/{op_id}", get(editor_export_status_api))
        .route("/files/{*rel}", get(general_export_file))
        .route("/api/{*rest}", any(api_not_found))
        .with_state(state);

    println!(
        "CzzEdit v0.5-rust: http://127.0.0.1:{}\nworkspace: {}",
        actual_port,
        workspace.display()
    );
    axum::serve(listener, app).await.expect("Server error");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn star_and_wrap_helpers() {
        assert_eq!(leading_stars("★★★ 코인 룰렛 전액 청산"), 3);
        assert_eq!(leading_stars("  ★★ 하이라이트"), 2);
        assert_eq!(leading_stars("일반 댓글 ★"), 0);
        assert!(is_wrapped_star("★어흐★"));
        assert!(is_wrapped_star("★★★여섯 번째★★★"));
        assert!(!is_wrapped_star("★ 갑작스러운 괴성"));
        assert_eq!(strip_stars("★★★여섯 번째★★★"), "여섯 번째");
        assert_eq!(strip_stars("★어흐★"), "어흐");
    }

    #[test]
    fn minimal_song_track_and_outro_guards() {
        assert!(is_song_track_format("🎵 Wham! - Last Christmas"));
        assert!(is_song_track_format("🎶 아이유 - 미리 메리 크리스마스"));
        assert!(is_song_track_format("같이 눈사람 만들래?(겨울왕국 OST)"));
        assert!(is_song_track_format("★미소녀 무죄♡파이레츠 / 로즈 COVER★"));
        assert!(is_song_track_format("당신의 연인이 되고 싶어 | 블레어 로즈 Cover"));
        assert!(!is_song_track_format("노래 부르다 삑사리 난 장면"));
        assert!(!is_song_track_format("★ 아야와 우연히 노래가 겹치는 장면"));
        assert!(!is_song_track_format("밴당한 애교"));
        assert!(!is_song_track_format("★★★ 할머니의 구독권 쌀먹 이야기"));
        assert!(!is_song_track_format("★★ 20만 치즈 후원이 바로 들어오며 오이 10개 당첨"));
        assert!(!is_song_track_format("★★★여섯 번째★★★"));

        let dur = 39_419_000;
        assert!(is_outro_ending("방송 종료 및 마지막 인사", dur - 184_000, dur));
        assert!(is_outro_ending("빠이린", dur - 38_000, dur));
        assert!(!is_outro_ending("★★★ 방송 시작 5분 만에 방종 위기", 305_000, dur));
        assert!(!is_outro_ending("오늘도 수고한 멤버들 이야기", 3_600_000, dur));
    }

    #[test]
    fn chart_downsampling_preserves_peaks_within_800_points() {
        let mut windows: Vec<Value> = (0..3240).map(|i| json!({"n": (i % 10)})).collect();
        windows[1500] = json!({"n": 247, "viewer_baseline": {"mode": "viewer_adaptive"}});
        let (points, max_n, va_count) = downsample_chart_points(&windows, 800);
        assert!(points.len() <= 800);
        assert_eq!(max_n, 247);
        assert!(points.contains(&247));
        assert_eq!(va_count, 1);
    }

    #[test]
    fn adaptive_budget_scales_and_falls_back_safely() {
        let rich_host = HostSpec {
            cpu_cores: 10,
            total_mem_mib: 16_384,
            avail_mem_mib: 8_192,
            fast_cap_mib: 512,
        };
        let b_fast = compute_budget(PerfMode::Fast, 80_111, 39_419_000, &rich_host);
        assert_eq!(b_fast.effective_mode, PerfMode::Fast);
        assert_eq!(b_fast.threads, 10);
        assert_eq!(b_fast.cap_mib, 512);
        assert!(b_fast.estimated_mib >= 15 && b_fast.estimated_mib <= 25);

        let b_low = compute_budget(PerfMode::LowMemory, 80_111, 39_419_000, &rich_host);
        assert_eq!(b_low.effective_mode, PerfMode::LowMemory);
        assert_eq!(b_low.threads, 1);
        assert_eq!(b_low.sqlite_cache_kb, 1_024);

        let tight_host = HostSpec {
            cpu_cores: 4,
            total_mem_mib: 4_096,
            avail_mem_mib: 256,
            fast_cap_mib: 64,
        };
        // 500,000 events (~105 MiB) exceeds tight 64 MiB cap -> auto-fallback to LowMemory!
        let b_fallback = compute_budget(PerfMode::Fast, 500_000, 43_000_000, &tight_host);
        assert_eq!(b_fallback.requested_mode, PerfMode::Fast);
        assert_eq!(b_fallback.effective_mode, PerfMode::LowMemory);
        assert_eq!(b_fallback.threads, 1);
    }
}
