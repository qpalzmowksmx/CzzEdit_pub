"""Pinned, private-note-free editor exports.

The preview is an in-memory snapshot.  A worker only reads the exact item
versions named by that snapshot; it never turns a later edit into an export.
"""
from __future__ import annotations

import csv
import io
import json
import re
import sqlite3
import threading
import time
import uuid
from pathlib import Path

from .common import AppError, atomic_text, csv_safe, json_text, stamp
from .store import Store
from . import editor, editor_store, history, records


_UUID_HEX = re.compile(r'[0-9a-f]{32}\Z')
_CSV_HEADERS = [
    '묶음', '순서', '용도', '방송일', '시점', '인물·소재',
    '편집용 원본 ID·경로', '시간 기준', '근거', 'IN', 'OUT', '역할',
    '편집 메모', '검토', '게시 확인', '공개 원본 URL', '결과물 URL', '연관 묶음',
]
_REVIEW_LABELS = {
    'pending': '미검토', 'accepted': '채택', 'held': '보류', 'excluded': '제외',
}
_RELEASE_LABELS = {
    'unchecked': '확인 전', 'waiting': '공개 대기', 'cleared': '게시 가능', 'blocked': '게시 제외',
}
_PUBLIC_BODY_FIELDS = (
    'refs', 'in_ms', 'out_ms', 'viewed', 'review', 'release', 'group', 'order',
    'purpose', 'date', 'pov', 'topic', 'role', 'share_note',
    'origin_url', 'result_url', 'related_group',
)


def _decode_row(row):
    if isinstance(row, dict):
        result = dict(row)
    else:
        result = {key: row[key] for key in row.keys()}
    body = result.get('body')
    if isinstance(body, str):
        result['body'] = json.loads(body)
    elif not isinstance(body, dict):
        result['body'] = {}
    return result


def _public_body(body):
    return {key: body[key] for key in _PUBLIC_BODY_FIELDS if key in body}


def _public_preview_row(row):
    """Build a sanitized preview row containing the exact 18 CSV cells."""
    decoded = _decode_row(row)
    body = _public_body(decoded['body'])
    in_ms = body.get('in_ms')
    out_ms = body.get('out_ms')
    duration_ms = (out_ms - in_ms) if type(in_ms) is int and type(out_ms) is int and out_ms > in_ms else 0
    return {
        'item_id': decoded.get('item_id'),
        'version': decoded.get('version'),
        'live_sid': decoded.get('live_sid'),
        'vod_sid': decoded.get('vod_sid'),
        'group': body.get('group', ''),
        'order': body.get('order'),
        'in_ms': in_ms,
        'out_ms': out_ms,
        'duration_ms': duration_ms,
        'review': body.get('review', ''),
        'release': body.get('release', ''),
        'body': body,
        'cells': list(decoded.get('_cells', ())),
    }


def _manifest_row(row):
    """Build an explicit-allowlist manifest row (no op_id, request_hash, or note)."""
    decoded = _decode_row(row)
    body = decoded['body']
    return {
        'item_id': decoded.get('item_id'),
        'version': decoded.get('version'),
        'group': body.get('group', ''),
        'order': body.get('order'),
        'vod_sid': decoded.get('vod_sid'),
        'video_id': decoded.get('_video_id', ''),
        'in_ms': body.get('in_ms'),
        'out_ms': body.get('out_ms'),
        'review': body.get('review', ''),
        'release': body.get('release', ''),
        'evidence': list(decoded.get('_evidence_items', ())),
        'cells': list(decoded.get('_cells', ())),
    }


def _sort_key(row):
    body = row.get('body', {})
    order = body.get('order')
    if type(order) is not int:
        order = -1
    return (str(body.get('group', '')), order, str(row.get('item_id', '')))


def _hidden_sessions(db, row, hidden_vod, hidden_live, timeline_cache=None):
    """Return hidden session identities internally; never put them in output."""
    found = set()
    if row.get('live_sid') in hidden_live:
        found.add(('live', row['live_sid']))
    if row.get('vod_sid') in hidden_vod:
        found.add(('vod', row['vod_sid']))
    for ref in row.get('body', {}).get('refs', []):
        if not isinstance(ref, dict):
            continue
        try:
            info = editor._ref_info(db, ref, allow_deleted=True, timeline_cache=timeline_cache)
        except AppError:
            continue
        if not info:
            continue
        scope, sid = info.get('scope'), info.get('sid')
        if scope == 'live' and sid in hidden_live:
            found.add(('live', sid))
        elif scope == 'vod' and sid in hidden_vod:
            found.add(('vod', sid))
    return found


def _refs_resolvable(db, row, timeline_cache=None):
    for ref in row.get('body', {}).get('refs', []):
        try:
            info = editor._ref_info(db, ref, allow_deleted=False, timeline_cache=timeline_cache)
        except AppError:
            return False
        if not info or info.get('deleted'):
            return False
    return True


def _csv_guard(value):
    return csv_safe(value)


def _stamp_cell(value):
    return stamp(value) if type(value) is int and value >= 0 else ''


def _ref_label(ref, info=None):
    if not isinstance(ref, dict):
        return ''
    kind = str(ref.get('type', ''))
    if kind == 'manual':
        label = f"manual:{ref.get('item_id', '')}@v{ref.get('version', '')}"
    elif kind == 'chat':
        label = f"chat:{ref.get('scope', '')}:{ref.get('sid', '')}:{ref.get('event_id', '')}"
    elif kind == 'live_rule':
        label = f"live_rule:{ref.get('sid', '')}:{ref.get('candidate_id', '')}@r{ref.get('revision', '')}"
        if ref.get('field') == 'peak':
            label += '#peak'
    else:
        label = f"{kind}:{ref.get('timeline_id', '')}:{ref.get('item_id', '')}"
        if ref.get('field') == 'peak':
            label += '#peak'
    original = info.get('time_ms') if info else None
    if type(original) is int and original >= 0:
        label += ' ' + stamp(original)
    aligned = ref.get('aligned_ms')
    if type(aligned) is int and aligned >= 0:
        label += ' -> ' + stamp(aligned)
    return label


def _evidence_item(ref, info):
    item = {'type': str(ref.get('type', ''))}
    for key in ('item_id', 'version', 'scope', 'sid', 'event_id', 'candidate_id', 'revision', 'timeline_id', 'field'):
        if key in ref and ref[key] is not None:
            item[key] = ref[key]
    if info:
        item.update({
            'scope': info.get('scope'),
            'sid': info.get('sid'),
            'basis': info.get('basis'),
            'source_ref': info.get('source_ref'),
            'origin_id': info.get('origin_id'),
            'collect_reason': info.get('public_reason') or '',
            'anchor_ms': info.get('time_ms'),
            'start_ms': info.get('start_ms'),
            'end_ms': info.get('end_ms'),
            'peak_ms': info.get('peak_ms'),
            'deleted': bool(info.get('deleted')),
        })
    if ref.get('aligned_ms') is not None:
        item['aligned_ms'] = ref['aligned_ms']
    return item


def _row_duration_ms(row):
    body = row.get('body', {})
    in_ms, out_ms = body.get('in_ms'), body.get('out_ms')
    if type(in_ms) is int and type(out_ms) is int and out_ms > in_ms:
        return out_ms - in_ms
    return 0


def _csv_metadata(db, row, timeline_cache=None):
    """Resolve public source, evidence labels, and exact 18 CSV cells while pinned."""
    vod_sid = row.get('vod_sid')
    if vod_sid:
        session = db.execute('SELECT video_id FROM sessions WHERE id=?', (vod_sid,)).fetchone()
        video_id = session['video_id'] if session is not None else ''
        row['_video_id'] = video_id
        row['_edit_source'] = f'{vod_sid} (video:{video_id})'
    else:
        row['_video_id'] = ''
        row['_edit_source'] = ''
    labels = []
    evidence = []
    for ref in row.get('body', {}).get('refs', []):
        try:
            info = editor._ref_info(db, ref, allow_deleted=True, timeline_cache=timeline_cache)
        except AppError:
            info = None
        labels.append(_ref_label(ref, info))
        evidence.append(_evidence_item(ref, info))
    row['_evidence'] = ', '.join(filter(None, labels))
    row['_evidence_items'] = evidence
    row['_cells'] = _csv_row(row)


def _csv_row(row):
    body = row.get('body', {})
    source = row.get('_edit_source', '')
    refs = row.get('_evidence')
    if refs is None:
        refs = ', '.join(filter(None, (_ref_label(ref) for ref in body.get('refs', []))))
    values = [
        body.get('group', ''), body.get('order'), body.get('purpose', ''),
        body.get('date', ''), body.get('pov', ''), body.get('topic', ''),
        source, '치지직 VOD', refs, _stamp_cell(body.get('in_ms')),
        _stamp_cell(body.get('out_ms')), body.get('role', ''),
        body.get('share_note', ''), _REVIEW_LABELS.get(body.get('review'), body.get('review', '')),
        _RELEASE_LABELS.get(body.get('release'), body.get('release', '')),
        body.get('origin_url', ''), body.get('result_url', ''), body.get('related_group', ''),
    ]
    return [_csv_guard(value) for value in values]


def _csv_text(rows):
    output = io.StringIO(newline='')
    writer = csv.writer(output, lineterminator='\n')
    writer.writerow(_CSV_HEADERS)
    for row in rows:
        cells = row.get('_cells')
        writer.writerow(cells if cells is not None else _csv_row(row))
    return output.getvalue()


class EditorExportJobs:
    def __init__(self, root, lock=None):
        self.root = Path(root).resolve()
        self.lock = lock if lock is not None else threading.Lock()
        self.previews = {}
        self.active = {}
        # A daemon worker cannot survive a process restart.  Never leave an
        # exporting record looking like a live operation after startup.
        with Store(self.root) as store:
            for row in records.listing(store, 'editor_export'):
                body = row['body']
                if body.get('state') == 'exporting':
                    records.update(store, row['id'], {
                        **body, 'state': 'error', 'files': [],
                        'error': '앱이 종료되어 내보내기를 완료하지 못했습니다.',
                    })

    @staticmethod
    def _valid_id(value):
        return isinstance(value, str) and _UUID_HEX.fullmatch(value) is not None

    @staticmethod
    def _record(store, op_id):
        row = store.db.execute(
            'SELECT body FROM records WHERE id=? AND kind=?',
            ('editor-export:' + op_id, 'editor_export'),
        ).fetchone()
        return json.loads(row['body']) if row is not None else None

    def preview(self, mode, group=None):
        if mode not in ('edit', 'publish_check'):
            raise AppError('INPUT', '내보내기 모드를 확인해 주세요.')
        if group is not None and (not isinstance(group, str) or not group):
            raise AppError('INPUT', '묶음 이름을 확인해 주세요.')

        with Store(self.root) as store:
            db = store.db
            db.execute('BEGIN')
            try:
                through_seq = db.execute(
                    'SELECT coalesce(max(seq),0) FROM editor_revisions'
                ).fetchone()[0]
                hidden_vod = set(history.hidden(store, 'vod'))
                hidden_live = set(history.hidden(store, 'live'))
                current = [_decode_row(row) for row in editor_store.current(db, through_seq)]
                groups = {}
                for row in current:
                    body = row.get('body', {})
                    if row.get('kind') != 'cut' or row.get('deleted'):
                        continue
                    if body.get('review') != 'accepted':
                        continue
                    name = body.get('group', '')
                    if group is not None and name != group:
                        continue
                    groups.setdefault(name, []).append(row)

                included = []
                blocked = []
                group_results = []
                timeline_cache = {}
                for name in sorted(groups, key=str):
                    rows = groups[name]
                    hidden_sessions = set()
                    hidden_cut_count = 0
                    for row in rows:
                        found = _hidden_sessions(db, row, hidden_vod, hidden_live, timeline_cache=timeline_cache)
                        if found:
                            hidden_sessions.update(found)
                            hidden_cut_count += 1
                    group_duration = sum(_row_duration_ms(row) for row in rows)
                    if hidden_sessions:
                        blocked.append({
                            'group': name, 'reason': 'hidden_session',
                            'hidden_count': len(hidden_sessions),
                            'hidden_session_count': len(hidden_sessions),
                            'hidden_cut_count': hidden_cut_count,
                            'blocked_cut_count': len(rows),
                        })
                        group_results.append({
                            'group': name, 'state': 'blocked',
                            'cut_count': len(rows), 'duration_ms': None,
                            'reasons': ['hidden_session'],
                        })
                        continue
                    if mode == 'publish_check':
                        reasons = []
                        for row in rows:
                            if row.get('body', {}).get('release') != 'cleared' and 'release_not_cleared' not in reasons:
                                reasons.append('release_not_cleared')
                            if not _refs_resolvable(db, row, timeline_cache=timeline_cache) and 'unresolved_ref' not in reasons:
                                reasons.append('unresolved_ref')
                        if reasons:
                            blocked.append({
                                'group': name, 'reason': reasons[0],
                                'reasons': reasons,
                                'blocked_cut_count': len(rows),
                            })
                            group_results.append({
                                'group': name, 'state': 'blocked',
                                'cut_count': len(rows), 'duration_ms': group_duration,
                                'reasons': reasons,
                            })
                            continue
                    for row in rows:
                        _csv_metadata(db, row, timeline_cache=timeline_cache)
                    included.extend(rows)
                    group_results.append({
                        'group': name, 'state': 'included',
                        'cut_count': len(rows), 'duration_ms': group_duration,
                        'reasons': [],
                    })
            finally:
                db.commit()

        included.sort(key=_sort_key)
        rows = [_public_preview_row(row) for row in included]
        targets = [(row['item_id'], row['version']) for row in included]
        preview_id = uuid.uuid4().hex
        expires_at_ms = int(time.time() * 1000) + 600000
        snapshot = {
            'mode': mode, 'group': group, 'through_seq': through_seq,
            'hidden_vod': hidden_vod, 'hidden_live': hidden_live,
            'targets': targets, 'rows': rows, 'blocked_groups': blocked,
            'group_results': group_results, 'expires_at_ms': expires_at_ms,
        }
        with self.lock:
            now = int(time.time() * 1000)
            self.previews = {
                key: value for key, value in self.previews.items()
                if value['expires_at_ms'] > now
            }
            self.previews[preview_id] = snapshot
        return {
            'preview_id': preview_id, 'format_version': 1,
            'mode': mode, 'group': group, 'through_seq': through_seq,
            'columns': list(_CSV_HEADERS), 'rows': rows,
            'blocked_groups': blocked, 'group_results': group_results,
            'expires_at_ms': expires_at_ms,
        }

    def start(self, op_id, preview_id):
        if not self._valid_id(op_id) or not self._valid_id(preview_id):
            raise AppError('INPUT', '내보내기 요청 ID를 확인해 주세요.')
        request_hash = records.digest([
            '/api/editor/exports', {'op_id': op_id, 'preview_id': preview_id},
        ])
        with self.lock:
            # Check idempotency, preview freshness, hidden state, and insert
            # the exporting record inside ONE BEGIN IMMEDIATE transaction so no
            # editor write can sneak in between validation and registration.
            with editor_store.EditorStore(self.root) as store:
                with store.write() as db:
                    row = db.execute(
                        'SELECT body FROM records WHERE id=? AND kind=?',
                        ('editor-export:' + op_id, 'editor_export'),
                    ).fetchone()
                    if row is not None:
                        existing = json.loads(row['body'])
                        if existing.get('request_hash') != request_hash:
                            raise AppError('OP_REUSED', '이미 다른 요청에 사용된 작업 ID입니다.')
                        return {
                            'export_id': op_id, 'state': existing.get('state'),
                            'through_seq': existing.get('through_seq'),
                        }
                    snapshot = self.previews.get(preview_id)
                    if snapshot is None or snapshot['expires_at_ms'] <= int(time.time() * 1000):
                        raise AppError('EXPORT_STALE', '내보내기 미리보기가 만료되었습니다.')
                    current_seq = db.execute(
                        'SELECT coalesce(max(seq),0) FROM editor_revisions'
                    ).fetchone()[0]
                    hidden_vod = set(history.hidden(store, 'vod'))
                    hidden_live = set(history.hidden(store, 'live'))
                    if (current_seq != snapshot['through_seq']
                            or hidden_vod != snapshot['hidden_vod']
                            or hidden_live != snapshot['hidden_live']):
                        raise AppError('EXPORT_STALE', '편집 또는 숨김 상태가 변경되어 다시 미리보기해 주세요.')
                    included_groups = sum(1 for g in snapshot['group_results'] if g['state'] == 'included')
                    total_duration = sum(r.get('duration_ms', 0) for r in snapshot['rows'])
                    body = {
                        'state': 'exporting', 'request_hash': request_hash,
                        'through_seq': snapshot['through_seq'],
                        'targets': [list(target) for target in snapshot['targets']],
                        'blocked_groups': snapshot['blocked_groups'],
                        'group_results': snapshot['group_results'],
                        'counts': {
                            'rows': len(snapshot['targets']),
                            'included_groups': included_groups,
                            'blocked_groups': len(snapshot['blocked_groups']),
                            'duration_ms': total_duration,
                        },
                        'files': [], 'error': None,
                        'mode': snapshot['mode'], 'group': snapshot['group'],
                    }
                    db.execute(
                        'INSERT INTO records(id,kind,source,created,body) VALUES(?,?,?,?,?)',
                        ('editor-export:' + op_id, 'editor_export', op_id,
                         time.time(), json.dumps(body, ensure_ascii=False)),
                    )
            worker = threading.Thread(
                target=self._run, args=(op_id, snapshot), daemon=True,
            )
            self.active[op_id] = worker
            try:
                worker.start()
            except BaseException:
                self.active.pop(op_id, None)
                self._update(op_id, state='error', files=[], error='내보내기 스레드를 시작하지 못했습니다.')
                raise
        return {
            'export_id': op_id, 'state': 'exporting',
            'through_seq': snapshot['through_seq'],
        }

    def _update(self, op_id, **changes):
        for attempt in range(5):
            try:
                with Store(self.root) as store:
                    body = self._record(store, op_id)
                    if body is not None:
                        records.update(store, 'editor-export:' + op_id, {**body, **changes})
                return True
            except (AppError, sqlite3.Error) as exc:
                message = str(exc).lower()
                if attempt < 4 and any(word in message for word in ('locked', 'busy')):
                    time.sleep(0.05 * (attempt + 1))
                    continue
                return False
            except OSError:
                return False
        return False

    def _run(self, op_id, snapshot):
        try:
            rows = []
            timeline_cache = {}
            with Store(self.root) as store:
                db = store.db
                db.execute('BEGIN')
                try:
                    for item_id, version in snapshot['targets']:
                        row = db.execute(
                            '''SELECT * FROM editor_revisions
                               WHERE item_id=? AND version=? AND seq<=?
                               ORDER BY seq DESC LIMIT 1''',
                            (item_id, version, snapshot['through_seq']),
                        ).fetchone()
                        if row is None:
                            raise AppError('NOT_FOUND', '고정된 편집 버전을 읽지 못했습니다.')
                        decoded = _decode_row(row)
                        _csv_metadata(db, decoded, timeline_cache=timeline_cache)
                        rows.append(decoded)
                finally:
                    db.commit()
            rows.sort(key=_sort_key)
            group_results = snapshot.get('group_results', [])
            included_groups = sum(1 for g in group_results if g.get('state') == 'included')
            total_duration = sum(_row_duration_ms(row) for row in rows)
            counts = {
                'rows': len(rows),
                'included_groups': included_groups,
                'blocked_groups': len(snapshot['blocked_groups']),
                'duration_ms': total_duration,
            }
            files = ['edit-sheet.csv', 'manifest.json']
            directory = self.root / 'exports' / 'editor' / op_id
            atomic_text(directory / 'edit-sheet.csv', _csv_text(rows))
            manifest = {
                'format_version': 1,
                'export_id': op_id, 'mode': snapshot['mode'], 'group': snapshot['group'],
                'through_seq': snapshot['through_seq'],
                'targets': [list(target) for target in snapshot['targets']],
                'blocked_groups': snapshot['blocked_groups'],
                'group_results': group_results,
                'counts': counts, 'files': files,
                'columns': list(_CSV_HEADERS),
                'rows': [_manifest_row(row) for row in rows],
            }
            atomic_text(directory / 'manifest.json', json_text(manifest))
            self._update(
                op_id, state='completed', through_seq=snapshot['through_seq'],
                counts=counts, files=files, error=None,
            )
        except Exception:
            self._update(op_id, state='error', files=[], error='편집 내보내기를 완료하지 못했습니다.')
        finally:
            with self.lock:
                self.active.pop(op_id, None)

    def status(self, export_id):
        if not isinstance(export_id, str):
            raise AppError('NOT_FOUND', '내보내기 작업을 찾을 수 없습니다.')
        if export_id.startswith('editor-export:'):
            export_id = export_id.removeprefix('editor-export:')
        with Store(self.root) as store:
            body = self._record(store, export_id)
            if body is None:
                raise AppError('NOT_FOUND', '내보내기 작업을 찾을 수 없습니다.')
            state = body.get('state')
            error = body.get('error')
            if state == 'exporting':
                with self.lock:
                    running = export_id in self.active
                if not running:
                    # Re-read DB once after confirming worker exited to avoid
                    # returning transient error when completion just committed.
                    body = self._record(store, export_id) or body
                    state = body.get('state')
                    error = body.get('error')
                    if state == 'exporting':
                        state = 'error'
                        error = error or '내보내기 상태 갱신을 완료하지 못했습니다. 다시 시도해 주세요.'
            completed = state == 'completed'
            return {
                'state': state,
                'through_seq': body.get('through_seq'),
                'counts': body.get('counts', {}),
                'blocked_groups': body.get('blocked_groups', []),
                'group_results': body.get('group_results', []),
                'files': body.get('files', []) if completed else [],
                'error': error,
            }
