use chrono::NaiveDate;
use czzedit_core::{
    csv_field, format_hms, format_stamp_ms, format_timecode, hidden_sessions, is_uuid32_lower,
    sha256_hex, AppError, Result,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

mod preview;
pub use preview::{export_preview, PreviewPin};

const CSV_HEADERS: &[&str] = &[
    "묶음", "순서", "용도", "방송일", "시점", "인물·소재",
    "편집용 원본 ID·경로", "시간 기준", "근거", "IN", "OUT", "역할",
    "편집 메모", "검토", "게시 확인", "공개 원본 URL", "결과물 URL", "연관 묶음",
];

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn now_f64() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// E20: Validate optional quick tags (max 3, trimmed 1..=16 chars, no control chars/newlines).
pub fn validate_tags(tags: Option<&Vec<String>>) -> Result<Vec<String>> {
    let Some(list) = tags else {
        return Ok(Vec::new());
    };
    if list.len() > 3 {
        return Err(AppError::input("태그는 최대 3개까지 지정할 수 있습니다."));
    }
    let mut out = Vec::with_capacity(list.len());
    for raw in list {
        if raw.chars().any(|c| c.is_control() || c == '\n' || c == '\r') {
            return Err(AppError::input("태그에는 제어문자나 줄바꿈을 넣을 수 없습니다."));
        }
        let trimmed = raw.trim();
        let len = trimmed.chars().count();
        if !(1..=16).contains(&len) {
            return Err(AppError::input("각 태그는 공백 제거 후 1~16자여야 합니다."));
        }
        if !out.iter().any(|existing: &String| existing == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    Ok(out)
}

#[derive(Debug, Clone, Deserialize)]
pub struct EditorCommand {
    pub op_id: String,
    pub item_id: String,
    pub kind: String,
    pub action: String,
    pub base_version: Option<i64>,
    pub live_sid: Option<String>,
    pub vod_sid: Option<String>,
    pub body: Option<Value>,
}

#[derive(Debug, Clone, Serialize)]
pub struct EditorRevisionResponse {
    pub item_id: String,
    pub version: i64,
    pub seq: i64,
    pub replayed: bool,
    pub deleted: i64,
    pub body: Value,
}

fn canonical_hash(cmd: &EditorCommand) -> String {
    let v = json!({
        "item_id": cmd.item_id,
        "kind": cmd.kind,
        "action": cmd.action,
        "base_version": cmd.base_version,
        "live_sid": cmd.live_sid,
        "vod_sid": cmd.vod_sid,
        "body": cmd.body,
    });
    sha256_hex(v.to_string().as_bytes())
}

/// Write a versioned mark or cut inside one `BEGIN IMMEDIATE` transaction (v4 schema compatible).
pub fn apply_command(conn: &mut Connection, cmd: &EditorCommand) -> Result<EditorRevisionResponse> {
    if !is_uuid32_lower(&cmd.op_id) || !is_uuid32_lower(&cmd.item_id) {
        return Err(AppError::input("op_id와 item_id는 소문자 32자리 UUID hex여야 합니다."));
    }
    if !matches!(cmd.kind.as_str(), "mark" | "cut") {
        return Err(AppError::input("kind는 mark 또는 cut이어야 합니다."));
    }
    if !matches!(cmd.action.as_str(), "create" | "update" | "delete" | "restore") {
        return Err(AppError::input("지원하지 않는 action입니다."));
    }
    if cmd.live_sid.is_none() && cmd.vod_sid.is_none() {
        return Err(AppError::input("live_sid 또는 vod_sid가 필요합니다."));
    }
    if cmd.kind == "mark" && cmd.live_sid.is_some() && cmd.vod_sid.is_some() {
        return Err(AppError::input("mark는 live_sid와 vod_sid 중 하나만 지정할 수 있습니다."));
    }

    let req_hash = canonical_hash(cmd);
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;

    // Idempotency check
    let existing_op: Option<(String, String, i64, i64, i64, String)> = tx
        .query_row(
            "SELECT request_hash, item_id, version, seq, deleted, body FROM editor_revisions WHERE op_id=?1",
            params![cmd.op_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)),
        )
        .optional()?;
    if let Some((saved_hash, item_id, version, seq, deleted, body_str)) = existing_op {
        if saved_hash != req_hash {
            return Err(AppError::conflict("OP_REUSED", "이미 다른 내용으로 사용된 op_id입니다."));
        }
        return Ok(EditorRevisionResponse {
            item_id,
            version,
            seq,
            replayed: true,
            deleted,
            body: serde_json::from_str(&body_str)?,
        });
    }

    let latest: Option<(i64, i64, String)> = tx
        .query_row(
            "SELECT version, deleted, body FROM editor_current WHERE item_id=?1",
            params![cmd.item_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let (next_version, deleted, mut body_obj) = match cmd.action.as_str() {
        "create" => {
            if latest.is_some() {
                return Err(AppError::conflict("VERSION", "이미 존재하는 item_id입니다."));
            }
            let b = cmd.body.clone().unwrap_or_else(|| json!({}));
            (1i64, 0i64, b)
        }
        "update" | "delete" | "restore" => {
            let (cur_v, _cur_del, cur_body_str) =
                latest.ok_or_else(|| AppError::not_found("편집 항목을 찾을 수 없습니다."))?;
            if cmd.base_version != Some(cur_v) {
                return Err(AppError::conflict("VERSION", "다른 탭에서 먼저 수정되었습니다. 새로고침 후 다시 시도해 주세요."));
            }
            let mut merged: Value = serde_json::from_str(&cur_body_str)?;
            if let (Some(dst), Some(src)) = (merged.as_object_mut(), cmd.body.as_ref().and_then(|v| v.as_object())) {
                for (k, v) in src {
                    dst.insert(k.clone(), v.clone());
                }
            }
            let del = if cmd.action == "delete" { 1 } else { 0 };
            (cur_v + 1, del, merged)
        }
        _ => return Err(AppError::input("지원하지 않는 action입니다.")),
    };

    // E20: validate optional `tags` in body JSON
    if let Some(obj) = body_obj.as_object_mut() {
        if let Some(tags_val) = obj.get("tags") {
            let parsed: Vec<String> = serde_json::from_value(tags_val.clone())
                .map_err(|_| AppError::input("tags는 문자열 배열이어야 합니다."))?;
            let clean = validate_tags(Some(&parsed))?;
            obj.insert("tags".into(), json!(clean));
        }
    }

    let body_str = serde_json::to_string(&body_obj)?;
    let recorded_ms = now_ms();
    tx.execute(
        "INSERT INTO editor_revisions(op_id,request_hash,item_id,version,kind,live_sid,vod_sid,deleted,recorded_ms,body)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10)",
        params![
            cmd.op_id,
            req_hash,
            cmd.item_id,
            next_version,
            cmd.kind,
            cmd.live_sid,
            cmd.vod_sid,
            deleted,
            recorded_ms,
            body_str
        ],
    )?;
    let seq = tx.last_insert_rowid();
    tx.commit()?;

    Ok(EditorRevisionResponse {
        item_id: cmd.item_id.clone(),
        version: next_version,
        seq,
        replayed: false,
        deleted,
        body: body_obj,
    })
}

pub fn get_item(conn: &Connection, item_id: &str, version: Option<i64>) -> Result<Value> {
    let row: Option<(i64, i64, String, Option<String>, Option<String>, i64, i64, String)> =
        match version {
            None => conn
                .query_row(
                    "SELECT seq, version, kind, live_sid, vod_sid, deleted, recorded_ms, body FROM editor_current WHERE item_id=?1",
                    params![item_id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
                )
                .optional()?,
            Some(v) => conn
                .query_row(
                    "SELECT seq, version, kind, live_sid, vod_sid, deleted, recorded_ms, body FROM editor_revisions WHERE item_id=?1 AND version=?2",
                    params![item_id, v],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?)),
                )
                .optional()?,
        };
    let (seq, ver, kind, live_sid, vod_sid, deleted, recorded_ms, body_str) =
        row.ok_or_else(|| AppError::not_found("편집 항목을 찾을 수 없습니다."))?;
    let hidden_live = hidden_sessions(conn, "live")?;
    let hidden_vod = hidden_sessions(conn, "vod")?;
    if live_sid.as_deref().map(|s| hidden_live.contains(s)).unwrap_or(false)
        || vod_sid.as_deref().map(|s| hidden_vod.contains(s)).unwrap_or(false)
    {
        return Err(AppError::not_found("편집 항목을 찾을 수 없습니다."));
    }
    Ok(json!({
        "seq": seq, "item_id": item_id, "version": ver, "kind": kind,
        "live_sid": live_sid, "vod_sid": vod_sid, "deleted": deleted,
        "recorded_ms": recorded_ms, "body": serde_json::from_str::<Value>(&body_str)?,
    }))
}

pub fn list_scope(conn: &Connection, scope: &str, sid: &str, after_seq: i64, limit: i64) -> Result<Value> {
    list_scope_through(conn, scope, sid, after_seq, limit, None)
}

pub fn list_scope_through(
    conn: &Connection, scope: &str, sid: &str, after_seq: i64, limit: i64, through: Option<i64>,
) -> Result<Value> {
    if !matches!(scope, "live" | "vod") {
        return Err(AppError::not_found("편집 회차를 찾을 수 없습니다."));
    }
    let lim = limit.clamp(1, 200);
    let hidden = hidden_sessions(conn, scope)?;
    if hidden.contains(sid) {
        return Err(AppError::not_found("편집 회차를 찾을 수 없습니다."));
    }
    let col = if scope == "live" { "live_sid" } else { "vod_sid" };
    let through_seq: i64 = match through {
        Some(seq) if seq < 0 => return Err(AppError::input("조회 범위를 확인해 주세요.")),
        Some(seq) => seq,
        None => conn.query_row("SELECT coalesce(max(seq), 0) FROM editor_revisions", [], |r| r.get(0))?,
    };
    let sql = format!(
        "SELECT seq, item_id, kind, version, live_sid, vod_sid, deleted, recorded_ms, body
         FROM editor_revisions WHERE {}=?1 AND seq>?2 AND seq<=?3 ORDER BY seq LIMIT ?4",
        col
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params![sid, after_seq, through_seq, lim + 1], |r| {
        let body_str: String = r.get(8)?;
        let body_val: Value = serde_json::from_str(&body_str).unwrap_or(json!({}));
        Ok(json!({
            "seq": r.get::<_, i64>(0)?,
            "item_id": r.get::<_, String>(1)?,
            "kind": r.get::<_, String>(2)?,
            "version": r.get::<_, i64>(3)?,
            "live_sid": r.get::<_, Option<String>>(4)?,
            "vod_sid": r.get::<_, Option<String>>(5)?,
            "deleted": r.get::<_, i64>(6)?,
            "recorded_ms": r.get::<_, i64>(7)?,
            "body": body_val,
        }))
    })?;
    let mut changes: Vec<Value> = rows.collect::<std::result::Result<_, _>>()?;
    let more = changes.len() as i64 > lim;
    if more {
        changes.truncate(lim as usize);
    }
    let next_seq = if more {
        changes.last().and_then(|c| c["seq"].as_i64()).unwrap_or(through_seq)
    } else {
        through_seq
    };
    Ok(json!({
        "scope": scope, "sid": sid, "through_seq": through_seq,
        "changes": changes, "next_seq": next_seq, "more": more,
    }))
}

#[derive(Debug, Clone, Serialize)]
pub struct UsedRange {
    pub item_id: String,
    pub version: i64,
    pub group: String,
    pub order: Option<i64>,
    pub in_ms: i64,
    pub out_ms: i64,
    pub review: String,
    pub release: String,
}

/// E21: Return latest non-deleted, non-hidden accepted cuts for a VOD.
pub fn used_ranges(conn: &Connection, vod_sid: &str) -> Result<Vec<UsedRange>> {
    let hidden_vod = hidden_sessions(conn, "vod")?;
    if hidden_vod.contains(vod_sid) {
        return Err(AppError::not_found("VOD 작업을 찾을 수 없습니다."));
    }
    let hidden_live = hidden_sessions(conn, "live")?;
    let mut stmt = conn.prepare(
        "SELECT item_id, version, live_sid, body FROM editor_current
         WHERE kind='cut' AND deleted=0 AND vod_sid=?1",
    )?;
    let rows = stmt.query_map(params![vod_sid], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (item_id, version, live_sid, body_str) = row?;
        if live_sid.as_deref().map(|s| hidden_live.contains(s)).unwrap_or(false) {
            continue;
        }
        let body: Value = serde_json::from_str(&body_str)?;
        if body.get("review").and_then(|v| v.as_str()) != Some("accepted") {
            continue;
        }
        let (Some(in_ms), Some(out_ms)) = (
            body.get("in_ms").and_then(|v| v.as_i64()),
            body.get("out_ms").and_then(|v| v.as_i64()),
        ) else {
            continue;
        };
        if out_ms <= in_ms {
            continue;
        }
        out.push(UsedRange {
            item_id,
            version,
            group: body.get("group").and_then(|v| v.as_str()).unwrap_or("").to_string(),
            order: body.get("order").and_then(|v| v.as_i64()),
            in_ms,
            out_ms,
            review: "accepted".into(),
            release: body.get("release").and_then(|v| v.as_str()).unwrap_or("unchecked").to_string(),
        });
    }
    out.sort_by_key(|r| (r.in_ms, r.out_ms));
    Ok(out)
}

#[derive(Debug, Clone, Serialize)]
pub struct VodLinkCandidate {
    pub vod_sid: String,
    pub video_id: String,
    pub title: String,
    pub priority_tier: u8,
    pub reference_offset_ms: Option<i64>,
    pub hint: Option<String>,
}

/// E22: Sort candidate VODs for a LIVE session (same channel ±1d -> same channel -> other)
/// and expose read-only `reference_offset_ms` from already-confirmed `aligned_ms` refs.
/// NEVER auto-applies or mutates any mark.
pub fn vod_link_candidates(conn: &Connection, live_sid: &str) -> Result<Vec<VodLinkCandidate>> {
    let hidden_live = hidden_sessions(conn, "live")?;
    let hidden_vod = hidden_sessions(conn, "vod")?;
    if hidden_live.contains(live_sid) {
        return Err(AppError::not_found("LIVE 회차를 찾을 수 없습니다."));
    }
    let live_body_str: Option<String> = conn
        .query_row("SELECT body FROM live_sessions WHERE id=?1", params![live_sid], |r| r.get(0))
        .optional()?;
    let live_body: Value = serde_json::from_str(
        &live_body_str.ok_or_else(|| AppError::not_found("LIVE 회차를 찾을 수 없습니다."))?,
    )?;
    let live_channel = live_body.get("channel_id").and_then(|v| v.as_str()).unwrap_or("");
    let live_date = live_body
        .get("started_at_ms")
        .and_then(|v| v.as_i64())
        .and_then(|ms| chrono::DateTime::from_timestamp_millis(ms))
        .map(|dt| dt.date_naive());

    // Collect read-only reference offsets from existing confirmed aligned_ms refs on `(live_sid, vod_sid)`
    let mut ref_offsets: BTreeMap<String, i64> = BTreeMap::new();
    let mut mark_anchors: BTreeMap<String, i64> = BTreeMap::new();
    {
        let mut mstmt = conn.prepare(
            "SELECT item_id, body FROM editor_current WHERE kind='mark' AND deleted=0 AND live_sid=?1",
        )?;
        let mrows = mstmt.query_map(params![live_sid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for mr in mrows {
            let (mid, bstr) = mr?;
            let b: Value = serde_json::from_str(&bstr)?;
            if let Some(ms) = b.get("anchor_ms").and_then(|v| v.as_i64()) {
                mark_anchors.insert(mid, ms);
            }
        }
    }
    {
        let mut cstmt = conn.prepare(
            "SELECT vod_sid, body FROM editor_current WHERE kind='cut' AND deleted=0 AND live_sid=?1 AND vod_sid IS NOT NULL",
        )?;
        let crows = cstmt.query_map(params![live_sid], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for cr in crows {
            let (vsid, bstr) = cr?;
            if ref_offsets.contains_key(&vsid) {
                continue;
            }
            let b: Value = serde_json::from_str(&bstr)?;
            if let Some(refs) = b.get("refs").and_then(|v| v.as_array()) {
                for rf in refs {
                    if let (Some(aligned), Some(mid)) = (
                        rf.get("aligned_ms").and_then(|v| v.as_i64()),
                        rf.get("item_id").and_then(|v| v.as_str()),
                    ) {
                        if let Some(&anchor) = mark_anchors.get(mid) {
                            ref_offsets.insert(vsid.clone(), aligned - anchor);
                            break;
                        }
                    }
                }
            }
        }
    }

    let mut stmt = conn.prepare("SELECT id, video_id, title, created FROM sessions ORDER BY created DESC")?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, f64>(3)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (vsid, vid, title, created) = row?;
        if hidden_vod.contains(&vsid) {
            continue;
        }
        let vod_meta: Option<String> = conn
            .query_row(
                "SELECT body FROM records WHERE kind='vod_meta' AND source=?1 ORDER BY created DESC LIMIT 1",
                params![vsid],
                |r| r.get(0),
            )
            .optional()?;
        let same_channel = vod_meta
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .and_then(|v| v.get("channel_id").and_then(|c| c.as_str()).map(|c| !live_channel.is_empty() && c == live_channel))
            .unwrap_or(false);
        let vod_date: Option<NaiveDate> =
            chrono::DateTime::from_timestamp(created as i64, 0).map(|dt| dt.date_naive());
        let within_one_day = match (live_date, vod_date) {
            (Some(a), Some(b)) => (a - b).num_days().abs() <= 1,
            _ => false,
        };
        let tier = if same_channel && within_one_day {
            1
        } else if same_channel {
            2
        } else {
            3
        };
        let offset = ref_offsets.get(&vsid).copied();
        let hint = offset.map(|off| {
            let sign = if off < 0 { "-" } else { "+" };
            format!("이전 대응 참고 시차: {}{} (수동 확인 필요)", sign, format_hms(off.abs()))
        });
        out.push(VodLinkCandidate {
            vod_sid: vsid,
            video_id: vid,
            title,
            priority_tier: tier,
            reference_offset_ms: offset,
            hint,
        });
    }
    out.sort_by(|a, b| a.priority_tier.cmp(&b.priority_tier).then_with(|| a.vod_sid.cmp(&b.vod_sid)));
    Ok(out)
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ExportRequest {
    pub op_id: String,
    pub mode: Option<String>,
    pub group: Option<String>,
    pub formats: Option<Vec<String>>,
    pub fps: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExportResult {
    pub op_id: String,
    pub state: String,
    pub files: Vec<String>,
    pub row_count: usize,
    pub fps: f64,
}

fn review_label(s: &str) -> &str {
    match s {
        "pending" => "미검토",
        "accepted" => "채택",
        "held" => "보류",
        "excluded" => "제외",
        other => other,
    }
}

fn release_label(s: &str) -> &str {
    match s {
        "unchecked" => "확인 전",
        "waiting" => "공개 대기",
        "cleared" => "게시 가능",
        "blocked" => "게시 제외",
        other => other,
    }
}

fn nle_public_description(body: &Value) -> String {
    let group = body.get("group").and_then(|v| v.as_str()).unwrap_or("");
    let order = body.get("order").and_then(|v| v.as_i64()).map(|n| format!("#{}", n)).unwrap_or_default();
    let role = body.get("role").and_then(|v| v.as_str()).unwrap_or("");
    let share_note = body.get("share_note").and_then(|v| v.as_str()).unwrap_or("");
    // STRICT PRIVACY BOUNDARY: never include personal `note`, D3/D3T/D6 text, chats, or author keys.
    let mut parts = Vec::new();
    if !group.is_empty() || !order.is_empty() {
        parts.push(format!("{}{}", group, if order.is_empty() { "".into() } else { format!(" {}", order) }));
    }
    if !role.is_empty() {
        parts.push(role.replace(['\t', '\r', '\n'], " "));
    }
    if !share_note.is_empty() {
        parts.push(share_note.replace(['\t', '\r', '\n'], " "));
    }
    parts.join(" | ")
}

/// E24: Generate pinned editor exports (`edit-sheet.csv`, `manifest.json`,
/// `premiere-markers.csv`, `resolve-markers.edl`, `resolve-markers.csv`).
pub fn run_export(conn: &mut Connection, workspace: &Path, req: &ExportRequest) -> Result<ExportResult> {
    run_export_inner(conn, workspace, req, None)
}

pub fn approve_export(conn: &mut Connection, workspace: &Path, req: &ExportRequest, pin: &PreviewPin) -> Result<ExportResult> {
    let mut approved = req.clone();
    approved.mode = Some(pin.mode.clone());
    approved.group = pin.group.clone();
    run_export_inner(conn, workspace, &approved, Some(pin))
}

fn run_export_inner(conn: &mut Connection, workspace: &Path, req: &ExportRequest, pin: Option<&PreviewPin>) -> Result<ExportResult> {
    if !is_uuid32_lower(&req.op_id) {
        return Err(AppError::input("op_id는 소문자 32자리 UUID hex여야 합니다."));
    }
    let fps = req.fps.unwrap_or(60.0);
    // Validate fps early
    let _ = format_timecode(0, fps)?;
    let requested: Vec<String> = req
        .formats
        .clone()
        .unwrap_or_else(|| vec!["csv".into(), "manifest".into()]);
    let allowed_formats: HashSet<&str> = ["csv", "manifest", "premiere_csv", "resolve_edl", "resolve_csv"]
        .into_iter()
        .collect();
    for fmt in &requested {
        if !allowed_formats.contains(fmt.as_str()) {
            return Err(AppError::input(format!("지원하지 않는 내보내기 형식입니다: {}", fmt)));
        }
    }

    let mode = req.mode.as_deref().unwrap_or("review");
    let group_filter = req.group.as_deref().filter(|g| !g.is_empty());

    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let request_hash = sha256_hex(&serde_json::to_vec(&(req, pin.map(|p| &p.id)))?);
    let previous: Option<String> = tx.query_row(
        "SELECT body FROM records WHERE id=?1 AND kind='editor_export'",
        [format!("editor-export:{}", req.op_id)], |r| r.get(0),
    ).optional()?;
    if let Some(raw) = previous {
        let prev: Value = serde_json::from_str(&raw)?;
        if prev["request_hash"] != request_hash || prev["state"] != "completed" {
            return Err(AppError::conflict("OP_REUSED", "이미 사용한 내보내기 작업 ID입니다."));
        }
        return Ok(ExportResult {
            op_id: req.op_id.clone(), state: "completed".into(), fps,
            files: serde_json::from_value(prev["files"].clone())?,
            row_count: serde_json::from_value(prev["row_count"].clone())?,
        });
    }
    let mut through_seq = None;
    let mut rows_out: Vec<preview::ExportRow> = Vec::new();
    if let Some(pin) = pin {
        let selected = preview::select(&tx, mode, group_filter)?;
        if pin.expires_at_ms <= now_ms() || pin.fingerprint != selected.fingerprint {
            return Err(AppError::conflict("EXPORT_STALE", "편집 상태가 바뀌었거나 미리보기가 만료되었습니다."));
        }
        through_seq = selected.preview["through_seq"].as_i64();
        rows_out = selected.rows;
    } else {
        if !matches!(mode, "review" | "publish") {
            return Err(AppError::input("편집 전달과 게시 전 점검에는 미리보기 승인이 필요합니다."));
        }
        let hidden_vod = hidden_sessions(&tx, "vod")?;
        let hidden_live = hidden_sessions(&tx, "live")?;
        let mut stmt = tx.prepare(
            "SELECT item_id, version, live_sid, vod_sid, body FROM editor_current WHERE kind='cut' AND deleted=0",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;
        for row in rows {
            let (item_id, version, live_sid, vod_sid, body_str) = row?;
            if live_sid.as_deref().map(|s| hidden_live.contains(s)).unwrap_or(false)
                || vod_sid.as_deref().map(|s| hidden_vod.contains(s)).unwrap_or(false)
            {
                continue;
            }
            let body: Value = serde_json::from_str(&body_str)?;
            if let Some(gf) = group_filter {
                if body.get("group").and_then(|v| v.as_str()).unwrap_or("") != gf {
                    continue;
                }
            }
            let rev = body.get("review").and_then(|v| v.as_str()).unwrap_or("");
            let rel = body.get("release").and_then(|v| v.as_str()).unwrap_or("");
            if mode == "publish" && (rev != "accepted" || rel != "cleared") {
                continue;
            }
            let video_id: String = if let Some(ref vsid) = vod_sid {
                tx.query_row("SELECT video_id FROM sessions WHERE id=?1", params![vsid], |r| r.get(0))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            rows_out.push((item_id, version, vod_sid.unwrap_or_default(), video_id, body));
        }
    }
    rows_out.sort_by(|a, b| {
        let ga = a.4.get("group").and_then(|v| v.as_str()).unwrap_or("");
        let gb = b.4.get("group").and_then(|v| v.as_str()).unwrap_or("");
        let oa = a.4.get("order").and_then(|v| v.as_i64()).unwrap_or(-1);
        let ob = b.4.get("order").and_then(|v| v.as_i64()).unwrap_or(-1);
        ga.cmp(gb).then_with(|| oa.cmp(&ob)).then_with(|| a.0.cmp(&b.0))
    });

    let out_dir = workspace.join("exports").join("editor").join(&req.op_id);
    std::fs::create_dir_all(&out_dir)?;
    let mut generated_files = Vec::new();

    if requested.iter().any(|f| f == "csv") {
        let mut csv = String::from("\u{FEFF}");
        csv.push_str(&CSV_HEADERS.join(","));
        csv.push('\n');
        for row in &rows_out {
            let cols = preview::cells(row);
            let line: Vec<String> = cols.iter().map(|c| csv_field(c)).collect();
            csv.push_str(&line.join(","));
            csv.push('\n');
        }
        std::fs::write(out_dir.join("edit-sheet.csv"), csv)?;
        generated_files.push("edit-sheet.csv".into());
    }

    if requested.iter().any(|f| f == "manifest") {
        // Explicit public allowlist (zero op_id, request_hash, note, D3/D3T/D6, comment desc, or AI rationale)
        let manifest_rows: Vec<Value> = rows_out
            .iter()
            .map(|(item_id, version, vod_sid, video_id, body)| {
                let evidence: Vec<Value> = body
                    .get("refs")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .map(|rf| {
                                let rtype = rf.get("type").and_then(|v| v.as_str()).unwrap_or("unknown");
                                let pub_reason = match rtype {
                                    "manual" => "수동 표시",
                                    "rule" => "자동 탐지",
                                    "live_rule" => "LIVE 자동 탐지",
                                    "viewer_comment" => "시청자 댓글 추천",
                                    "ai" => "AI 추천",
                                    "chat" => "채팅 근거",
                                    _ => "근거",
                                };
                                json!({
                                    "type": rtype,
                                    "collect_reason": pub_reason,
                                    "aligned_ms": rf.get("aligned_ms"),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                json!({
                    "item_id": item_id,
                    "version": version,
                    "group": body.get("group").and_then(|v| v.as_str()).unwrap_or(""),
                    "order": body.get("order"),
                    "vod_sid": vod_sid,
                    "video_id": video_id,
                    "in_ms": body.get("in_ms"),
                    "out_ms": body.get("out_ms"),
                    "review": body.get("review"),
                    "release": body.get("release"),
                    "evidence": evidence,
                })
            })
            .collect();
        let manifest = json!({
            "schema_version": 4,
            "mode": mode,
            "row_count": manifest_rows.len(),
            "rows": manifest_rows,
        });
        std::fs::write(out_dir.join("manifest.json"), serde_json::to_string_pretty(&manifest)?)?;
        generated_files.push("manifest.json".into());
    }

    if requested.iter().any(|f| f == "premiere_csv") {
        let mut tsv = String::from("\u{FEFF}Marker Name\tDescription\tIn\tOut\tDuration\tMarker Type\n");
        for (_, _, _, _, body) in &rows_out {
            let (in_ms, out_ms) = (
                body.get("in_ms").and_then(|v| v.as_i64()).unwrap_or(0),
                body.get("out_ms").and_then(|v| v.as_i64()).unwrap_or(0),
            );
            let dur_ms = (out_ms - in_ms).max(0);
            let name = czzedit_core::csv_safe(&format!(
                "{} #{}",
                body.get("group").and_then(|v| v.as_str()).unwrap_or("cut"),
                body.get("order").and_then(|v| v.as_i64()).unwrap_or(0)
            ))
            .replace(['\t', '\r', '\n'], " ");
            let desc = czzedit_core::csv_safe(&nle_public_description(body)).replace(['\t', '\r', '\n'], " ");
            tsv.push_str(&format!(
                "{}\t{}\t{}\t{}\t{}\tComment\n",
                name,
                desc,
                format_timecode(in_ms, fps)?,
                format_timecode(out_ms, fps)?,
                format_timecode(dur_ms, fps)?
            ));
        }
        std::fs::write(out_dir.join("premiere-markers.csv"), tsv)?;
        generated_files.push("premiere-markers.csv".into());
    }

    if requested.iter().any(|f| f == "resolve_edl") {
        let mut edl = String::from("TITLE: CzzEdit Export\nFCM: NON-DROP FRAME\n\n");
        for (idx, (_, _, _, video_id, body)) in rows_out.iter().enumerate() {
            let in_ms = body.get("in_ms").and_then(|v| v.as_i64()).unwrap_or(0);
            let out_ms = body.get("out_ms").and_then(|v| v.as_i64()).unwrap_or(in_ms + 1000);
            let tc_in = format_timecode(in_ms, fps)?;
            let tc_out = format_timecode(out_ms, fps)?;
            let desc = nle_public_description(body);
            edl.push_str(&format!(
                "{:03}  AX       V     C        {} {} {} {}\n",
                idx + 1, tc_in, tc_out, tc_in, tc_out
            ));
            edl.push_str(&format!("* FROM CLIP NAME: video_{}\n", video_id));
            edl.push_str(&format!("* COMMENT: {}\n\n", desc));
        }
        std::fs::write(out_dir.join("resolve-markers.edl"), edl)?;
        generated_files.push("resolve-markers.edl".into());
    }

    if requested.iter().any(|f| f == "resolve_csv") {
        let mut rcsv = String::from("\u{FEFF}Record In,Record Out,Duration,Color,Name,Notes,Marker Type\n");
        for (_, _, _, _, body) in &rows_out {
            let in_ms = body.get("in_ms").and_then(|v| v.as_i64()).unwrap_or(0);
            let out_ms = body.get("out_ms").and_then(|v| v.as_i64()).unwrap_or(in_ms);
            let dur_ms = (out_ms - in_ms).max(0);
            let name = format!(
                "{} #{}",
                body.get("group").and_then(|v| v.as_str()).unwrap_or("cut"),
                body.get("order").and_then(|v| v.as_i64()).unwrap_or(0)
            );
            let notes = nle_public_description(body);
            let cols = [
                format_timecode(in_ms, fps)?,
                format_timecode(out_ms, fps)?,
                format_timecode(dur_ms, fps)?,
                "Green".into(),
                name,
                notes,
                "Marker".into(),
            ];
            let line: Vec<String> = cols.iter().map(|c| csv_field(c)).collect();
            rcsv.push_str(&line.join(","));
            rcsv.push('\n');
        }
        std::fs::write(out_dir.join("resolve-markers.csv"), rcsv)?;
        generated_files.push("resolve-markers.csv".into());
    }

    let record_body = json!({
        "op_id": req.op_id,
        "state": "completed",
        "through_seq": through_seq,
        "request_hash": request_hash,
        "mode": mode,
        "fps": fps,
        "files": generated_files,
        "row_count": rows_out.len(),
    });
    tx.execute(
        "INSERT INTO records(id,kind,source,created,body) VALUES(?1,'editor_export',?2,?3,?4)",
        params![format!("editor-export:{}", req.op_id), req.op_id, now_f64(), record_body.to_string()],
    )?;
    tx.commit()?;

    Ok(ExportResult {
        op_id: req.op_id.clone(),
        state: "completed".into(),
        files: generated_files,
        row_count: rows_out.len(),
        fps,
    })
}

pub fn export_status(conn: &Connection, op_id: &str) -> Result<Value> {
    if !is_uuid32_lower(op_id) {
        return Err(AppError::not_found("내보내기 작업을 찾을 수 없습니다."));
    }
    let raw: Option<String> = conn
        .query_row(
            "SELECT body FROM records WHERE id=?1 AND kind='editor_export'",
            params![format!("editor-export:{}", op_id)],
            |r| r.get(0),
        )
        .optional()?;
    let s = raw.ok_or_else(|| AppError::not_found("내보내기 작업을 찾을 수 없습니다."))?;
    let mut result: Value = serde_json::from_str(&s)?;
    if let Some(obj) = result.as_object_mut() {
        obj.remove("request_hash");
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use czzedit_core::open_editor_db;

    fn uid() -> String {
        uuid::Uuid::new_v4().simple().to_string()
    }

    fn temp_ws(name: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let p = std::env::temp_dir().join(format!("czzedit-ed-{}-{}", name, nanos));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn t10_e20_tags_validation_and_v04_compat() {
        assert!(validate_tags(None).unwrap().is_empty());
        assert_eq!(validate_tags(Some(&vec!["promise".into(), " 노래 ".into()])).unwrap(), vec!["promise", "노래"]);
        assert!(validate_tags(Some(&vec!["a".into(), "b".into(), "c".into(), "d".into()])).is_err());
        assert!(validate_tags(Some(&vec!["bad\ntag".into()])).is_err());
    }

    #[test]
    fn approved_export_uses_the_preview_selection_and_rejects_stale_versions() {
        let ws = temp_ws("preview");
        let mut db = open_editor_db(&ws).unwrap();
        db.execute(
            "INSERT INTO sessions VALUES('s','1001','VOD',35002,35002,'salt','anonymous','finished',0,1,'[]',NULL,1.0,1.0)",
            [],
        ).unwrap();
        let mark = EditorCommand {
            op_id: uid(), item_id: uid(), kind: "mark".into(), action: "create".into(),
            base_version: None, live_sid: None, vod_sid: Some("s".into()),
            body: Some(json!({"anchor_ms":1000,"shape":"point","note":"PRIVATE"})),
        };
        apply_command(&mut db, &mark).unwrap();
        let cut = |order, review, release| EditorCommand {
            op_id: uid(), item_id: uid(), kind: "cut".into(),
            body: Some(json!({
                "group":"A", "order":order, "review":review, "release":release,
                "viewed":true, "in_ms":1000, "out_ms":9000, "role":"발단",
                "origin_url":"https://example.org/vod", "share_note":"=public", "note":"PRIVATE",
                "refs":[{"type":"manual","item_id":mark.item_id,"version":1}]
            })),
            ..mark.clone()
        };
        apply_command(&mut db, &cut(2, "accepted", "cleared")).unwrap();
        apply_command(&mut db, &cut(1, "accepted", "cleared")).unwrap();
        apply_command(&mut db, &cut(3, "held", "unchecked")).unwrap();
        let (pin, p) = export_preview(&mut db, "publish_check".into(), Some("A".into())).unwrap();
        assert_eq!(p["rows"].as_array().unwrap().len(), 2);
        assert_eq!(p["rows"][0]["order"], 1);
        assert_eq!(p["rows"][1]["video_id"], "1001");
        assert_eq!(p["rows"][1]["source_duration_ms"], 35002);
        assert_eq!(p["rows"][0]["cells"][12], "'=public");
        assert!(!p.to_string().contains("PRIVATE"));
        let req = ExportRequest {
            op_id: uid(), mode: None, group: None, formats: None, fps: None,
        };
        let result = approve_export(&mut db, &ws, &req, &pin).unwrap();
        assert_eq!(result.row_count, 2);
        let status = export_status(&db, &req.op_id).unwrap();
        assert_eq!(status["through_seq"], p["through_seq"]);
        assert!(status.get("request_hash").is_none());
        for file in result.files {
            let text = std::fs::read_to_string(ws.join("exports/editor").join(&req.op_id).join(file)).unwrap();
            assert!(!text.contains("PRIVATE"));
        }
        apply_command(&mut db, &cut(4, "accepted", "waiting")).unwrap();
        assert_eq!(approve_export(&mut db, &ws, &req, &pin).unwrap().row_count, 2);
        let next = ExportRequest { op_id: uid(), ..req.clone() };
        assert_eq!(approve_export(&mut db, &ws, &next, &pin).unwrap_err().code, "EXPORT_STALE");
        assert!(!ws.join("exports/editor").join(&next.op_id).exists());
        let (_, blocked) = export_preview(&mut db, "publish_check".into(), None).unwrap();
        assert_eq!(blocked["rows"], json!([]));
        assert_eq!(blocked["blocked_groups"][0]["reasons"][0], "release_not_cleared");
        let (fresh, edit) = export_preview(&mut db, "edit".into(), None).unwrap();
        assert_eq!(edit["rows"].as_array().unwrap().len(), 3);
        assert_eq!(approve_export(&mut db, &ws, &req, &fresh).unwrap_err().code, "OP_REUSED");
        db.execute("INSERT INTO records VALUES('hidden:vod:s','hidden_session','vod:s',0,'{}')", []).unwrap();
        assert_eq!(approve_export(&mut db, &ws, &next, &fresh).unwrap_err().code, "EXPORT_STALE");
        let (_, hidden) = export_preview(&mut db, "edit".into(), None).unwrap();
        assert_eq!(hidden["rows"], json!([]));
        assert_eq!(hidden["blocked_groups"][0]["hidden_cut_count"], 3);
        drop(db);
        std::fs::remove_dir_all(ws).unwrap();
    }

    #[test]
    fn t11_t12_t13_used_ranges_offset_hint_and_nle_exports() {
        let ws = temp_ws("t11_13");
        let mut conn = open_editor_db(&ws).unwrap();
        conn.execute(
            "INSERT INTO sessions VALUES('vod1','16920933','Ziyu VOD',3600000,3600000,'s','anonymous','finished',0,1,'[]',NULL,1.0,1.0)",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO live_sessions VALUES('live1',1.0,1.0,'s',?1)",
            params![json!({"id":"live1","channel_id":"ch1","started_at_ms":1700000000000i64,"state":"stopped"}).to_string()],
        )
        .unwrap();

        let mark_id = uid();
        apply_command(
            &mut conn,
            &EditorCommand {
                op_id: uid(),
                item_id: mark_id.clone(),
                kind: "mark".into(),
                action: "create".into(),
                base_version: None,
                live_sid: Some("live1".into()),
                vod_sid: None,
                body: Some(json!({"anchor_ms": 200_000, "tags": ["약속/발단"]})),
            },
        )
        .unwrap();
        // Second mark stays unaligned (T12)
        let mark2_id = uid();
        apply_command(
            &mut conn,
            &EditorCommand {
                op_id: uid(),
                item_id: mark2_id.clone(),
                kind: "mark".into(),
                action: "create".into(),
                base_version: None,
                live_sid: Some("live1".into()),
                vod_sid: None,
                body: Some(json!({"anchor_ms": 300_000})),
            },
        )
        .unwrap();

        // Accepted cut with secret personal `note` and confirmed aligned_ms on mark1
        let cut_id = uid();
        apply_command(
            &mut conn,
            &EditorCommand {
                op_id: uid(),
                item_id: cut_id,
                kind: "cut".into(),
                action: "create".into(),
                base_version: None,
                live_sid: Some("live1".into()),
                vod_sid: Some("vod1".into()),
                body: Some(json!({
                    "group": "예시01",
                    "order": 1,
                    "in_ms": 10_000,
                    "out_ms": 20_000,
                    "review": "accepted",
                    "release": "cleared",
                    "role": "하이라이트",
                    "share_note": "공개 편집 메모",
                    "note": "SECRET_PERSONAL_NOTE_DO_NOT_EXPORT",
                    "refs": [{"type": "manual", "item_id": mark_id, "version": 1, "aligned_ms": 50_000}]
                })),
            },
        )
        .unwrap();

        // T11: used_ranges
        let used = used_ranges(&conn, "vod1").unwrap();
        assert_eq!(used.len(), 1);
        assert_eq!((used[0].in_ms, used[0].out_ms), (10_000, 20_000));

        // T12: reference offset hint computed read-only; mark2 remains unaligned
        let cands = vod_link_candidates(&conn, "live1").unwrap();
        assert_eq!(cands[0].reference_offset_ms, Some(-150_000));
        assert!(cands[0].hint.as_deref().unwrap().contains("-00:02:30"));
        let m2 = get_item(&conn, &mark2_id, None).unwrap();
        assert!(m2["body"].get("aligned_ms").is_none());

        // T13: NLE exports contain zero personal notes
        let op = uid();
        let exp = run_export(
            &mut conn,
            &ws,
            &ExportRequest {
                op_id: op.clone(),
                mode: Some("publish".into()),
                group: None,
                formats: Some(vec![
                    "csv".into(),
                    "manifest".into(),
                    "premiere_csv".into(),
                    "resolve_edl".into(),
                    "resolve_csv".into(),
                ]),
                fps: Some(60.0),
            },
        )
        .unwrap();
        assert_eq!(exp.files.len(), 5);
        for fname in &exp.files {
            let content = std::fs::read_to_string(ws.join("exports/editor").join(&op).join(fname)).unwrap();
            assert!(!content.contains("SECRET_PERSONAL_NOTE_DO_NOT_EXPORT"), "leaked note in {}", fname);
        }
        let psv = std::fs::read_to_string(ws.join("exports/editor").join(&op).join("premiere-markers.csv")).unwrap();
        assert!(psv.starts_with("\u{FEFF}Marker Name\t"));
        assert!(psv.contains("00:00:10:00\t00:00:20:00\t00:00:10:00"));
        let edl = std::fs::read_to_string(ws.join("exports/editor").join(&op).join("resolve-markers.edl")).unwrap();
        assert!(edl.contains("FCM: NON-DROP FRAME"));
        assert!(edl.contains("FROM CLIP NAME: video_16920933"));

        let _ = std::fs::remove_dir_all(&ws);
    }
}
