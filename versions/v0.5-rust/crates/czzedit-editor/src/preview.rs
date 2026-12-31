use super::{
    format_stamp_ms, hidden_sessions, now_ms, release_label, review_label, sha256_hex, AppError,
    Connection, Result, CSV_HEADERS,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};

// Keep raw editor bodies inside the transaction. Only the fields in public_row leave it.
pub(super) type ExportRow = (String, i64, String, String, Value);

#[derive(Clone)]
pub struct PreviewPin {
    pub id: String,
    pub expires_at_ms: i64,
    pub(super) mode: String,
    pub(super) group: Option<String>,
    pub(super) fingerprint: String,
}

pub(super) fn cells(row: &ExportRow) -> Vec<String> {
    let (_, _, sid, video, body) = row;
    let field = |name: &str| body[name].as_str().unwrap_or("").to_owned();
    let time = |name: &str| body[name].as_i64().map(format_stamp_ms).unwrap_or_default();
    vec![
        field("group"),
        body["order"]
            .as_i64()
            .map(|n| n.to_string())
            .unwrap_or_default(),
        field("purpose"),
        field("date"),
        field("pov"),
        field("topic"),
        if sid.is_empty() {
            String::new()
        } else {
            format!("{sid} (video:{video})")
        },
        "치지직 VOD".into(),
        String::new(),
        time("in_ms"),
        time("out_ms"),
        field("role"),
        field("share_note"),
        review_label(&field("review")).into(),
        release_label(&field("release")).into(),
        field("origin_url"),
        field("result_url"),
        field("related_group"),
    ]
}

fn public_row(row: &ExportRow, duration: i64) -> Value {
    let (item_id, version, sid, video_id, body) = row;
    let values: Vec<_> = cells(row)
        .iter()
        .map(|s| czzedit_core::csv_safe(s))
        .collect();
    json!({
        "item_id": item_id, "version": version, "vod_sid": sid, "video_id": video_id,
        "source_duration_ms": duration, "group": body["group"], "order": body["order"],
        "review": body["review"], "release": body["release"], "cells": values,
        "in_ms": body["in_ms"], "out_ms": body["out_ms"],
        "duration_ms": body["out_ms"].as_i64().unwrap() - body["in_ms"].as_i64().unwrap(),
        "body": {"viewed": body["viewed"], "role": body["role"], "share_note": body["share_note"]},
    })
}

// Older workspaces can contain a reference whose session is missing from the cut.
// Such a reference must still hold back the whole group if its session is hidden.
fn hidden_refs(
    conn: &Connection,
    body: &Value,
    vod: &BTreeSet<String>,
    live: &BTreeSet<String>,
) -> Result<BTreeSet<String>> {
    let mut hidden = BTreeSet::new();
    if vod.is_empty() && live.is_empty() {
        return Ok(hidden);
    }
    for r in body["refs"].as_array().into_iter().flatten() {
        let source: Option<(Option<String>, Option<String>)> = match r["type"].as_str() {
            Some("manual") => conn.query_row(
                "SELECT vod_sid,live_sid FROM editor_revisions WHERE kind='mark' AND item_id=? AND version=?",
                params![r["item_id"].as_str(), r["version"].as_i64()], |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?,
            Some("rule" | "viewer_comment" | "ai") => conn.query_row(
                "SELECT source FROM records WHERE kind='timeline' AND id=?",
                [r["timeline_id"].as_str()], |row| Ok((row.get(0)?, None)),
            ).optional()?,
            Some("chat") if r["scope"] == "vod" => Some((r["sid"].as_str().map(str::to_owned), None)),
            Some("chat" | "live_rule") => Some((None, r["sid"].as_str().map(str::to_owned))),
            _ => None,
        };
        if let Some((v, l)) = source {
            if let Some(id) = v.filter(|id| vod.contains(id)) {
                hidden.insert(format!("vod:{id}"));
            }
            if let Some(id) = l.filter(|id| live.contains(id)) {
                hidden.insert(format!("live:{id}"));
            }
        }
    }
    Ok(hidden)
}

fn refs_resolve(
    conn: &Connection,
    body: &Value,
    sid: &str,
    live: Option<&str>,
    duration: i64,
) -> Result<bool> {
    let Some(refs) = body["refs"].as_array().filter(|r| !r.is_empty()) else {
        return Ok(false);
    };
    for r in refs {
        let kind = r["type"].as_str().unwrap_or("");
        let item = r["item_id"].as_str();
        let event = r["event_id"].as_str();
        let aligned = r["aligned_ms"]
            .as_i64()
            .is_some_and(|v| (0..duration).contains(&v));
        let found: bool = match kind {
            "manual" => conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM editor_revisions WHERE kind='mark' AND deleted=0
                 AND coalesce(json_extract(body,'$.shape'),'') <> 'open'
                 AND item_id=?1 AND version=?2 AND (vod_sid=?3 OR (live_sid=?4 AND ?5)))",
                params![item, r["version"].as_i64(), sid, live, aligned], |row| row.get(0),
            )?,
            "chat" if r["scope"] == "vod" && r["sid"] == sid => conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM events WHERE session_id=? AND event_id=?)",
                params![sid, event], |row| row.get(0),
            )?,
            "chat" if aligned && r["scope"] == "live" && r["sid"].as_str() == live => conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM live_events WHERE session_id=? AND event_id=?)",
                params![live, event], |row| row.get(0),
            )?,
            "live_rule" if aligned && r["sid"].as_str() == live => conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM live_changes WHERE session_id=? AND candidate_id=? AND revision=?)",
                params![live, r["candidate_id"].as_str(), r["revision"].as_i64()], |row| row.get(0),
            )?,
            "rule" | "viewer_comment" | "ai" => conn.query_row(
                "SELECT count(*)=1 FROM records r, json_each(r.body,'$.items') i
                 WHERE r.kind='timeline' AND r.id=? AND r.source=?
                 AND json_extract(i.value,'$.id')=? AND json_extract(i.value,'$.source_type')=?",
                params![r["timeline_id"].as_str(), sid, item, kind], |row| row.get(0),
            )?,
            _ => false,
        };
        if !found {
            return Ok(false);
        }
    }
    Ok(true)
}

#[derive(Default)]
struct Group {
    count: usize,
    hidden: BTreeSet<String>,
    hidden_cuts: usize,
    reasons: BTreeSet<&'static str>,
    ordered: BTreeMap<i64, (ExportRow, i64)>,
}

pub(super) struct Selection {
    pub rows: Vec<ExportRow>,
    pub preview: Value,
    pub fingerprint: String,
}

pub(super) fn select(conn: &Connection, mode: &str, filter: Option<&str>) -> Result<Selection> {
    let through: i64 = conn.query_row(
        "SELECT coalesce(max(seq),0) FROM editor_revisions",
        [],
        |r| r.get(0),
    )?;
    let hidden_vod: BTreeSet<_> = hidden_sessions(conn, "vod")?.into_iter().collect();
    let hidden_live: BTreeSet<_> = hidden_sessions(conn, "live")?.into_iter().collect();
    let mut groups = BTreeMap::<String, Group>::new();
    let mut stmt = conn.prepare(
        "SELECT c.item_id,c.version,c.live_sid,c.vod_sid,c.body,s.video_id,s.reported_duration_ms
         FROM editor_current c LEFT JOIN sessions s ON c.vod_sid=s.id
         WHERE c.kind='cut' AND c.deleted=0 AND json_extract(c.body,'$.review')='accepted'",
    )?;
    let mut cursor = stmt.query([])?;
    while let Some(row) = cursor.next()? {
        let body: Value = serde_json::from_str(&row.get::<_, String>(4)?)?;
        let name = body["group"].as_str().unwrap_or("");
        if filter.is_some_and(|f| f != name) {
            continue;
        }
        let group = groups.entry(name.to_owned()).or_default();
        group.count += 1;
        let live: Option<String> = row.get(2)?;
        let sid = row.get::<_, Option<String>>(3)?.unwrap_or_default();
        let mut hidden = hidden_refs(conn, &body, &hidden_vod, &hidden_live)?;
        if hidden_vod.contains(&sid) {
            hidden.insert(format!("vod:{sid}"));
        }
        if let Some(live_id) = live.as_ref().filter(|id| hidden_live.contains(*id)) {
            hidden.insert(format!("live:{live_id}"));
        }
        if !hidden.is_empty() {
            group.hidden.extend(hidden);
            group.hidden_cuts += 1;
            continue;
        }
        let video = row.get::<_, Option<String>>(5)?.unwrap_or_default();
        let duration = row.get::<_, Option<i64>>(6)?.unwrap_or_default();
        let order = body["order"].as_i64().unwrap_or(0);
        let start = body["in_ms"].as_i64().unwrap_or(-1);
        let end = body["out_ms"].as_i64().unwrap_or(-1);
        if video.is_empty()
            || video == "demo"
            || name.trim().is_empty()
            || body["viewed"] != true
            || !(1..=9999).contains(&order)
            || start < 0
            || end <= start
            || end > duration
            || body["release"] == "blocked"
        {
            group.reasons.insert("invalid_cut");
            continue;
        }
        if mode == "publish_check" {
            if body["release"] != "cleared"
                || !body["origin_url"]
                    .as_str()
                    .is_some_and(|url| url.starts_with("https://") && url.len() > 8)
            {
                group.reasons.insert("release_not_cleared");
            }
            if !refs_resolve(conn, &body, &sid, live.as_deref(), duration)? {
                group.reasons.insert("unresolved_ref");
            }
        }
        let entry = (row.get(0)?, row.get(1)?, sid, video, body);
        if group.ordered.insert(order, (entry, duration)).is_some() {
            group.reasons.insert("duplicate_order");
        }
    }
    let mut rows = Vec::new();
    let mut public = Vec::new();
    let mut blocked = Vec::new();
    for (name, group) in groups {
        if group.hidden_cuts > 0 {
            blocked.push(json!({
                "group": name, "reason": "hidden_session", "hidden_session_count": group.hidden.len(),
                "hidden_cut_count": group.hidden_cuts, "blocked_cut_count": group.count,
            }));
        } else if !group.reasons.is_empty() {
            blocked.push(
                json!({"group":name,"reasons":group.reasons,"blocked_cut_count":group.count}),
            );
        } else {
            for (row, duration) in group.ordered.into_values() {
                public.push(public_row(&row, duration));
                rows.push(row);
            }
        }
    }
    let preview = json!({
        "mode": mode, "group": filter, "columns": CSV_HEADERS, "rows": public,
        "blocked_groups": blocked, "through_seq": through,
    });
    let fingerprint = sha256_hex(&serde_json::to_vec(&(&preview, hidden_vod, hidden_live))?);
    Ok(Selection {
        rows,
        preview,
        fingerprint,
    })
}

pub fn export_preview(
    conn: &mut Connection,
    mode: String,
    group: Option<String>,
) -> Result<(PreviewPin, Value)> {
    if !matches!(mode.as_str(), "edit" | "publish_check") || group.as_deref() == Some("") {
        return Err(AppError::input("내보내기 모드와 묶음을 확인해 주세요."));
    }
    let tx = conn.transaction()?;
    let selection = select(&tx, &mode, group.as_deref())?;
    tx.commit()?;
    let pin = PreviewPin {
        id: uuid::Uuid::new_v4().simple().to_string(),
        expires_at_ms: now_ms() + 600_000,
        mode,
        group,
        fingerprint: selection.fingerprint,
    };
    let mut response = selection.preview;
    response["preview_id"] = json!(pin.id);
    response["expires_at_ms"] = json!(pin.expires_at_ms);
    Ok((pin, response))
}
