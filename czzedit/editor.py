"""Versioned manual marks and review cuts.

All writes use one short BEGIN IMMEDIATE transaction.  Source documents are
read through their stable IDs; no collector lock, network request, or file write
is needed to save an editor command.
"""
from __future__ import annotations

import datetime as _datetime
import json
import re
import time
from urllib.parse import urlparse

from . import editor_store, records
from .common import AppError


ID = re.compile(r'[0-9a-f]{32}\Z')
DATE = re.compile(r'\d{4}-\d{2}-\d{2}\Z')
MARK_INPUT = {'basis', 'shape', 'pick', 'end_pick', 'note', 'observed'}
MARK_COMPUTED = {'raw_ms', 'anchor_ms', 'end_ms', 'clamped', 'capture_reason'}
CUT_FIELDS = {
    'refs', 'in_ms', 'out_ms', 'viewed', 'review', 'release', 'group', 'order',
    'purpose', 'date', 'pov', 'topic', 'role', 'note', 'share_note',
    'origin_url', 'result_url', 'related_group',
}
REF_FIELDS = {
    'manual': {'type', 'item_id', 'version', 'aligned_ms'},
    'chat': {'type', 'scope', 'sid', 'event_id', 'aligned_ms'},
    'live_rule': {'type', 'sid', 'candidate_id', 'revision', 'field', 'aligned_ms'},
    'rule': {'type', 'timeline_id', 'item_id', 'field', 'aligned_ms'},
    'viewer_comment': {'type', 'timeline_id', 'item_id', 'aligned_ms'},
    'ai': {'type', 'timeline_id', 'item_id', 'aligned_ms'},
}


def _input(message='요청 형식을 확인해 주세요.'):
    raise AppError('INPUT', message)


def _source(message='근거를 확인할 수 없습니다.'):
    raise AppError('SOURCE', message)


def _time(message='시각 범위를 확인해 주세요.'):
    raise AppError('TIME_RANGE', message)


def _review(message='검토·게시 상태를 확인해 주세요.'):
    raise AppError('REVIEW', message)


def _int(value, name, minimum=None):
    if type(value) is not int or (minimum is not None and value < minimum):
        _input(f'{name}은 정수여야 합니다.')
    return value


def _identifier(value, name):
    if not isinstance(value, str) or not ID.fullmatch(value):
        _input(f'{name}은 소문자 32자리 UUID hex여야 합니다.')
    return value


def _json_command(value):
    if not isinstance(value, dict):
        _input('명령은 JSON 객체여야 합니다.')
    try:
        # Round-tripping also rejects NaN and makes key order irrelevant to the
        # idempotency digest, just as it is for an HTTP JSON decoder.
        return json.loads(json.dumps(value, ensure_ascii=False, allow_nan=False))
    except (TypeError, ValueError):
        _input('명령을 JSON으로 해석할 수 없습니다.')


def _response(row, replayed=False):
    return {
        'item_id': row['item_id'], 'version': row['version'], 'seq': row['seq'],
        'replayed': replayed, 'deleted': row['deleted'], 'body': json.loads(row['body']),
    }


def _live(db, sid):
    row = db.execute('SELECT body FROM live_sessions WHERE id=?', (sid,)).fetchone()
    if row is None:
        raise AppError('NOT_FOUND', 'LIVE 회차를 찾을 수 없습니다.')
    return json.loads(row[0])


def _vod(db, sid):
    row = db.execute('SELECT reported_duration_ms FROM sessions WHERE id=?', (sid,)).fetchone()
    if row is None:
        raise AppError('NOT_FOUND', 'VOD 작업을 찾을 수 없습니다.')
    return row[0]


def _now_ms():
    return int(time.time() * 1000)


def _live_upper(db, body, *, active_offset=2000, allow_fallback=False):
    """Return the last permissible UTC clock value for a LIVE pick.

    For `live_now`, a terminal session without `ended_at_ms` must return None
    so the caller rejects it and asks for typed input (E07).  Fallback bounds
    apply only to `typed` input.
    """
    state = body.get('state')
    ended = body.get('ended_at_ms')
    if state not in ('starting', 'collecting', 'reconnecting'):
        if type(ended) is int:
            return ended
        if not allow_fallback:
            return None
        origin = body.get('origin_ms')
        values = [body.get('last_healthy_at_ms'), body.get('last_received_at_ms')]
        values = [v for v in values if type(v) is int]
        row = db.execute('SELECT max(time_ms), max(received_at_ms) FROM live_events WHERE session_id=?',
                         (body['id'],)).fetchone()
        if row[0] is not None and type(origin) is int:
            values.append(origin + max(0, row[0]))
        if row[1] is not None:
            values.append(row[1])
        return max(values) if values else None
    # A resumed session has ended_at_ms cleared by LiveJobs.start().
    # live_now allows the browser clock to be two seconds ahead; typed input
    # must not use that allowance as a future collection position.
    return _now_ms() + active_offset


def _capture_reason(pick, clamped, info=None):
    """Build a public, note-free, raw-text-free reason for why a mark was captured."""
    mode = (pick or {}).get('mode')
    back = (pick or {}).get('back_ms', 0)
    if mode == 'live_now':
        reason = 'LIVE 지금 표시'
    elif mode == 'player':
        reason = 'VOD 재생 위치 표시'
    elif mode == 'typed':
        reason = '직접 시각 입력'
    elif mode == 'source':
        ref = (pick or {}).get('ref') or {}
        ref_type = ref.get('type')
        field = (pick or {}).get('field') or ref.get('field')
        pos_label = '정점' if field == 'peak' else '시작'
        # Strictly label-only public provenance — never copy D3 chat phrases,
        # comment descriptions, AI rationale, or personal notes.
        if ref_type == 'chat':
            scope = 'LIVE' if ref.get('scope') == 'live' else 'VOD'
            reason = f'{scope} 채팅에서 표시'
        elif ref_type == 'live_rule':
            reason = f'LIVE 자동 {pos_label}에서 표시'
        elif ref_type == 'rule':
            reason = f'통합 자동 {pos_label}에서 표시'
        elif ref_type == 'viewer_comment':
            reason = '시청자 댓글 추천에서 표시'
        elif ref_type == 'ai':
            reason = 'AI 추천에서 표시'
        else:
            reason = '근거에서 표시'
    else:
        reason = '편집자 표시'
    if back == 10000:
        reason += ' (10초 전)'
    if clamped:
        reason += ' · 0초 제한'
    return reason


def _pick_time(db, pick, live, vod, *, end=False, return_info=False):
    if not isinstance(pick, dict):
        _input('pick은 객체여야 합니다.')
    mode = pick.get('mode')
    if mode not in ('live_now', 'player', 'typed', 'source'):
        _input('pick.mode를 확인해 주세요.')
    back = pick.get('back_ms', 0)
    _int(back, 'back_ms')
    if mode in ('live_now', 'player'):
        if back not in (0, 10000) or (end and back != 0):
            _input('back_ms는 0 또는 10000이어야 하며 끝에는 0이어야 합니다.')
    elif back != 0:
        _input('직접 입력·근거 선택의 back_ms는 0이어야 합니다.')
    info = None
    if mode == 'live_now':
        if live is None:
            _input('LIVE 회차에서만 지금 표시를 사용할 수 있습니다.')
        if set(pick) - {'mode', 'pressed_at_ms', 'back_ms'}:
            _input('live_now 입력 필드를 확인해 주세요.')
        pressed = _int(pick.get('pressed_at_ms'), 'pressed_at_ms')
        origin = live.get('origin_ms')
        if type(origin) is not int or pressed < origin:
            _time('누른 시각이 방송 시작보다 빠릅니다.')
        upper = _live_upper(db, live)
        if upper is None or pressed > upper:
            _time('종료 시각을 확인할 수 없어 직접 입력으로 지정해 주세요.')
        raw = pressed - origin
    elif mode == 'player':
        if vod is None:
            _input('VOD 회차에서만 재생기 위치를 사용할 수 있습니다.')
        if set(pick) - {'mode', 'position_ms', 'back_ms'}:
            _input('player 입력 필드를 확인해 주세요.')
        raw = _int(pick.get('position_ms'), 'position_ms')
    elif mode == 'typed':
        if set(pick) - {'mode', 'position_ms', 'back_ms'}:
            _input('typed 입력 필드를 확인해 주세요.')
        raw = _int(pick.get('position_ms'), 'position_ms')
        if live is not None:
            upper = _live_upper(db, live, active_offset=0, allow_fallback=True)
            if upper is None:
                _time('LIVE 경과 상한을 확인할 수 없습니다.')
            origin = live.get('origin_ms')
            if type(origin) is not int or raw > max(0, upper - origin):
                _time('LIVE 경과 범위를 벗어났습니다.')
    else:
        if set(pick) - {'mode', 'ref', 'field', 'back_ms'}:
            _input('source 입력 필드를 확인해 주세요.')
        ref = pick.get('ref')
        if not isinstance(ref, dict):
            _source('source pick에 ref가 필요합니다.')
        field = pick.get('field')
        if field not in ('time', 'start', 'peak'):
            _source('source field는 time/start/peak 중 하나여야 합니다.')
        if ref.get('type') == 'manual':
            _source('manual 표시를 source pick의 근거로 사용할 수 없습니다.')
        allowed_fields = {
            'chat': ('time',), 'live_rule': ('start', 'peak'),
            'rule': ('start', 'peak'), 'viewer_comment': ('start',), 'ai': ('start',),
        }.get(ref.get('type'), ())
        if field not in allowed_fields:
            _source('근거 종류에 맞지 않는 field입니다.')
        info = _ref_info(db, ref, field=field, allow_deleted=False)
        if live is not None and (info['scope'] != 'live' or info['sid'] != live['id']):
            _source('LIVE 표시의 근거가 다른 회차입니다.')
        if vod is not None and (info['scope'] != 'vod' or info['sid'] != vod):
            _source('VOD 표시의 근거가 다른 회차입니다.')
        raw = info['time_ms']
    if raw < 0:
        _time('음수 시각은 저장할 수 없습니다.')
    anchor = max(0, raw - back)
    clamped = raw - back < 0
    if vod is not None:
        duration = _vod(db, vod)
        # A point/start is strictly before the reported end; an end may equal it.
        if (end and raw > duration) or (not end and raw >= duration):
            _time('VOD 영상 상한을 벗어난 시각입니다.')
    elif live is not None and mode == 'typed':
        # The upper bound was checked above; this also covers a negative origin.
        if raw < 0:
            _time('LIVE 경과 범위를 벗어났습니다.')
    if return_info:
        return raw, anchor, clamped, info
    return raw, anchor, clamped


def _text(value, name, maximum=100, *, note=False, required=False):
    if not isinstance(value, str):
        _input(f'{name}은 문자열이어야 합니다.')
    value = value.strip()
    if required and not value:
        _input(f'{name}은 비워 둘 수 없습니다.')
    if len(value) > maximum:
        _input(f'{name}은 {maximum}자 이하여야 합니다.')
    for char in value:
        code = ord(char)
        if code < 32 or code == 127:
            if note and char in ('\n', '\r', '\t'):
                continue
            _input(f'{name}에 줄바꿈·제어 문자를 사용할 수 없습니다.')
    return value


def _url(value, name):
    value = _text(value, name, 1024)
    if not value:
        return value
    try:
        parsed = urlparse(value)
        if (parsed.scheme != 'https' or not parsed.hostname or parsed.username
                or parsed.password or parsed.port not in (None, 443)):
            _input(f'{name}은 사용자 정보가 없는 HTTPS 주소여야 합니다.')
    except ValueError:
        _input(f'{name}은 유효한 HTTPS 주소여야 합니다.')
    return value


def _ref_key(ref):
    kind = ref.get('type')
    if kind == 'manual':
        return ('manual', ref.get('item_id'), ref.get('version'))
    if kind == 'chat':
        return ('chat', ref.get('scope'), ref.get('sid'), ref.get('event_id'))
    if kind == 'live_rule':
        return ('live_rule', ref.get('sid'), ref.get('candidate_id'), ref.get('revision'))
    return (kind, ref.get('timeline_id'), ref.get('item_id'))


def _ref_info(db, ref, *, field=None, allow_deleted=True, timeline_cache=None):
    if not isinstance(ref, dict) or not isinstance(ref.get('type'), str):
        _source('ref.type를 확인해 주세요.')
    kind = ref['type']
    if kind not in REF_FIELDS:
        _source('지원하지 않는 근거 종류입니다.')
    if set(ref) - REF_FIELDS[kind]:
        _source('ref에 정의되지 않은 필드가 있습니다.')
    ref_field = field if field is not None else ref.get('field')
    if ref_field is not None and kind in ('live_rule', 'rule') and ref_field not in ('start', 'peak'):
        _source('근거 field는 start 또는 peak여야 합니다.')
    if kind == 'manual':
        item_id = ref.get('item_id')
        version = ref.get('version')
        if not isinstance(item_id, str):
            _source('manual item_id를 확인해 주세요.')
        _int(version, 'version', 1)
        row = db.execute('SELECT * FROM editor_revisions WHERE item_id=? AND version=?',
                         (item_id, version)).fetchone()
        if row is None or row['kind'] != 'mark':
            _source('지정한 표시 버전을 찾을 수 없습니다.')
        data = json.loads(row['body'])
        scope_name = 'live' if row['live_sid'] else 'vod'
        sid = row['live_sid'] or row['vod_sid']
        if not allow_deleted and row['deleted']:
            _source('삭제된 표시를 새 근거로 사용할 수 없습니다.')
        if type(data.get('anchor_ms')) is not int:
            _source('표시의 저장 시각을 읽을 수 없습니다.')
        pub_reason = _capture_reason(data.get('pick'), data.get('clamped', False))
        return {'scope': scope_name, 'sid': sid, 'time_ms': data['anchor_ms'],
                'start_ms': data['anchor_ms'], 'end_ms': data.get('end_ms'),
                'peak_ms': None, 'source_ref': item_id, 'origin_id': item_id,
                'collect_reason': data.get('capture_reason') or pub_reason,
                'public_reason': pub_reason,
                'basis': data.get('basis'), 'deleted': bool(row['deleted']), 'row': row}
    if kind == 'chat':
        scope_name = ref.get('scope')
        sid = ref.get('sid')
        event_id = ref.get('event_id')
        if scope_name not in ('live', 'vod') or not isinstance(sid, str) or not isinstance(event_id, str):
            _source('chat 근거의 회차·event_id를 확인해 주세요.')
        table = 'live_events' if scope_name == 'live' else 'events'
        row = db.execute(f'SELECT time_ms FROM {table} WHERE session_id=? AND event_id=?',
                         (sid, event_id)).fetchone()
        if row is None:
            _source('지정한 채팅을 찾을 수 없습니다.')
        if scope_name == 'live':
            basis = _live(db, sid).get('time_basis', 'capture_elapsed')
        else:
            _vod(db, sid)
            basis = 'video_playback_ms'
        chat_label = f"{'LIVE' if scope_name == 'live' else 'VOD'} 저장 채팅"
        return {'scope': scope_name, 'sid': sid, 'time_ms': row[0],
                'start_ms': row[0], 'end_ms': None, 'peak_ms': None,
                'source_ref': sid, 'origin_id': event_id,
                'collect_reason': chat_label, 'public_reason': chat_label,
                'basis': basis, 'deleted': False, 'row': row}
    if kind == 'live_rule':
        sid = ref.get('sid')
        candidate_id = ref.get('candidate_id')
        revision = ref.get('revision')
        if not isinstance(sid, str) or not isinstance(candidate_id, str):
            _source('live_rule 회차·candidate_id를 확인해 주세요.')
        _int(revision, 'revision', 1)
        row = db.execute('SELECT body FROM live_changes WHERE session_id=? AND candidate_id=? AND revision=?',
                         (sid, candidate_id, revision)).fetchone()
        if row is None:
            _source('지정한 LIVE 후보 버전을 찾을 수 없습니다.')
        data = json.loads(row[0])
        start_ms = data.get('clip_start_ms')
        peak_ms = data.get('peak_ms')
        end_ms = data.get('clip_end_ms')
        value = peak_ms if ref_field == 'peak' else start_ms
        if type(value) is not int:
            _source('LIVE 후보의 시각을 읽을 수 없습니다.')
        live_public = ' · '.join(data.get('reasons') or ()) or 'LIVE 자동 후보'
        live_reason = data.get('reason_summary') or live_public
        return {'scope': 'live', 'sid': sid, 'time_ms': value,
                'start_ms': start_ms, 'end_ms': end_ms, 'peak_ms': peak_ms,
                'source_ref': candidate_id, 'origin_id': f'{candidate_id}@r{revision}',
                'collect_reason': live_reason, 'public_reason': live_public,
                'basis': _live(db, sid).get('time_basis', 'capture_elapsed'),
                'deleted': False, 'row': row}
    # Integrated VOD timeline items are immutable records.
    timeline_id = ref.get('timeline_id')
    item_id = ref.get('item_id')
    if not isinstance(timeline_id, str) or not isinstance(item_id, str):
        _source('timeline_id·item_id를 확인해 주세요.')
    cached = timeline_cache.get(timeline_id) if timeline_cache is not None else None
    if cached is None:
        row = db.execute("SELECT source,body FROM records WHERE id=? AND kind='timeline'",
                         (timeline_id,)).fetchone()
        if row is None:
            _source('지정한 통합 타임라인을 찾을 수 없습니다.')
        cached = (row[0], json.loads(row[1]), row)
        if timeline_cache is not None:
            timeline_cache[timeline_id] = cached
    sid, data, row = cached
    matches = [item for item in data.get('items', [])
               if item.get('id') == item_id and item.get('source_type') == kind]
    if len(matches) != 1:
        _source('타임라인에서 근거 항목을 하나만 찾을 수 없습니다.')
    item = matches[0]
    start_ms = item.get('anchor_ms', item.get('clip_start_ms'))
    peak_ms = item.get('peak_ms')
    end_ms = item.get('clip_end_ms', item.get('end_ms'))
    if ref_field == 'peak':
        value = peak_ms
    elif ref_field == 'time':
        value = item.get('time_ms', start_ms)
    else:
        value = start_ms
    if type(value) is not int:
        _source('타임라인 항목의 시각을 읽을 수 없습니다.')
    _vod(db, sid)
    if kind == 'rule':
        item_public = ' · '.join(item.get('reasons') or ()) or '자동 탐지 후보'
    elif kind == 'viewer_comment':
        item_public = '시청자 댓글 시각 추천'
    else:
        item_public = 'AI 검토 추천'
    item_reason = item.get('collect_reason') or item.get('reason_summary') or item_public
    return {'scope': 'vod', 'sid': sid, 'time_ms': value,
            'start_ms': start_ms, 'end_ms': end_ms, 'peak_ms': peak_ms,
            'source_ref': item.get('source_ref'), 'origin_id': item.get('origin_id'),
            'collect_reason': item_reason, 'public_reason': item_public,
            'basis': 'video_playback_ms', 'deleted': False, 'row': row}


def _mark_body(db, command, current, live, vod, *, restoring=False):
    old = current['body'] if current else None
    supplied = command['body']
    if restoring:
        # Restore copies the historical input and its server-computed values;
        # it must not re-run a LIVE clock check against a later session state.
        if set(supplied) - (MARK_INPUT | MARK_COMPUTED):
            _input('복원할 표시 본문에 미정의 필드가 있습니다.')
        data = dict(supplied)
        basis = live.get('time_basis', 'capture_elapsed') if live is not None else 'video_playback_ms'
        if data.get('basis') != basis:
            raise AppError('BASIS', '회차의 원래 시간 기준과 다릅니다.')
        if data.get('shape') not in ('point', 'open', 'range') or not isinstance(data.get('pick'), dict):
            _input('과거 표시의 형태·pick을 확인할 수 없습니다.')
        if data['shape'] == 'range':
            if not isinstance(data.get('end_pick'), dict) or type(data.get('end_ms')) is not int:
                _input('과거 구간의 끝을 확인할 수 없습니다.')
        elif data.get('end_pick') is not None or data.get('end_ms') is not None:
            _input('과거 점·열린 구간의 끝 값이 일관되지 않습니다.')
        for name in ('raw_ms', 'anchor_ms'):
            _int(data.get(name), name)
        if type(data.get('clamped')) is not bool:
            _input('과거 표시의 clamped 값을 확인할 수 없습니다.')
        data['note'] = _text(data.get('note', ''), 'note', 500, note=True)
        if data.get('observed') not in ('unknown', 'chat', 'av'):
            _input('observed는 unknown/chat/av 중 하나여야 합니다.')
        if not data.get('capture_reason'):
            data['capture_reason'] = _capture_reason(data.get('pick'), data.get('clamped', False))
        return data
    if set(supplied) - MARK_INPUT or set(supplied) & MARK_COMPUTED:
        _input('표시 본문에 서버 계산값이나 미정의 필드를 보낼 수 없습니다.')
    if old is None:
        data = {key: supplied[key] for key in supplied}
        data.setdefault('shape', 'point')
        data.setdefault('end_pick', None)
        data.setdefault('note', '')
        data.setdefault('observed', 'unknown')
    else:
        data = dict(old)
        if 'basis' in supplied and supplied['basis'] != data.get('basis'):
            raise AppError('BASIS', '표시의 원래 시간 기준은 바꿀 수 없습니다.')
        for key, value in supplied.items():
            if key != 'basis':
                data[key] = value
    basis = live.get('time_basis', 'capture_elapsed') if live is not None else 'video_playback_ms'
    if data.get('basis', basis) != basis:
        raise AppError('BASIS', '회차의 원래 시간 기준과 다릅니다.')
    data['basis'] = basis
    shape = data.get('shape')
    if shape not in ('point', 'open', 'range'):
        _input('shape는 point/open/range 중 하나여야 합니다.')
    pick = data.get('pick')
    if not isinstance(pick, dict):
        _input('pick이 필요합니다.')
    end_pick = data.get('end_pick')
    if shape in ('point', 'open'):
        if end_pick is not None:
            _input('점·열린 구간에는 end_pick을 보낼 수 없습니다.')
        data['end_pick'] = None
    else:
        if not isinstance(end_pick, dict):
            _input('구간에는 end_pick이 필요합니다.')
    if old is not None and not any(key in supplied for key in ('shape', 'pick', 'end_pick')):
        # Note/observation edits do not re-read a clock or a source reference.
        data['note'] = _text(data.get('note', ''), 'note', 500, note=True)
        if data.get('observed') not in ('unknown', 'chat', 'av'):
            _input('observed는 unknown/chat/av 중 하나여야 합니다.')
        if not data.get('capture_reason'):
            data['capture_reason'] = _capture_reason(data.get('pick'), data.get('clamped', False))
        return data
    if old is None or 'pick' in supplied:
        raw, anchor, clamped, src_info = _pick_time(db, pick, live, vod, return_info=True)
        data.update(raw_ms=raw, anchor_ms=anchor, clamped=clamped,
                    capture_reason=_capture_reason(pick, clamped, src_info))
    else:
        # Changing only the end (or only the shape) keeps the original start.
        anchor = data['anchor_ms']
        if not data.get('capture_reason'):
            data['capture_reason'] = _capture_reason(data.get('pick'), data.get('clamped', False))
    if shape == 'range':
        if old is None or 'end_pick' in supplied or data.get('end_ms') is None:
            end_raw, end_ms, _ = _pick_time(db, end_pick, live, vod, end=True)
            data['end_ms'] = end_ms
        if data['end_ms'] <= anchor:
            _time('구간 끝은 시작보다 늦어야 합니다.')
    else:
        data['end_ms'] = None
    data['note'] = _text(data.get('note', ''), 'note', 500, note=True)
    if data.get('observed') not in ('unknown', 'chat', 'av'):
        _input('observed는 unknown/chat/av 중 하나여야 합니다.')
    return data


def _cut_defaults():
    return {
        'refs': [], 'in_ms': None, 'out_ms': None, 'viewed': False,
        'review': 'pending', 'release': 'unchecked', 'group': '', 'order': None,
        'purpose': '', 'date': '', 'pov': '', 'topic': '', 'role': '',
        'note': '', 'share_note': '', 'origin_url': '', 'result_url': '',
        'related_group': '',
    }


def _cut_body(db, command, current, live, vod, *, restoring=False, restored_from=None):
    supplied = command['body']
    if set(supplied) - CUT_FIELDS:
        _input('컷 본문에 미정의 필드를 보낼 수 없습니다.')
    if current is None:
        data = _cut_defaults()
        data.update(supplied)
    else:
        data = dict(current['body'])
        data.update(supplied)
    old = current['body'] if current else None
    old_release = old.get('release', 'unchecked') if old else 'unchecked'
    old_review = old.get('review', 'pending') if old else 'pending'
    source_changed = bool(old and (
        current['vod_sid'] != vod or any(data.get(k) != old.get(k)
                                        for k in ('refs', 'in_ms', 'out_ms'))))
    metadata_changed = bool(old and any(data.get(k) != old.get(k)
                                       for k in ('origin_url', 'purpose', 'group')))
    explicit_unblock = not restoring and old_release == 'blocked' \
        and supplied.get('release') == 'unchecked'
    new_block = not restoring and supplied.get('release') == 'blocked'
    if restoring:
        data['review'] = 'held'
        data['viewed'] = False
        # Clear VOD-bound boundaries only when restoring a LIVE-only historical
        # version into a cut that now has a VOD attached (E14).  Restoring a
        # version that already belonged to the same VOD preserves its IN/OUT.
        restored_had_vod = bool(restored_from and restored_from.get('vod_sid'))
        if vod is None or not restored_had_vod:
            data['in_ms'] = None
            data['out_ms'] = None
            refs = data.get('refs')
            if isinstance(refs, list):
                for ref in refs:
                    if isinstance(ref, dict) and ref.get('type') in REF_FIELDS and 'aligned_ms' in ref:
                        ref['aligned_ms'] = None
        if old_release == 'blocked':
            data['release'] = 'blocked'
            if not _text(data.get('note', ''), 'note', 500, note=True) and old:
                data['note'] = old.get('note', '')
        else:
            data['release'] = 'unchecked'
    elif old_release == 'blocked' and not explicit_unblock:
        data['release'] = 'blocked'
        if source_changed:
            data['viewed'] = False
    elif new_block:
        data['release'] = 'blocked'
        if source_changed:
            data['viewed'] = False
    elif explicit_unblock:
        if supplied.get('review', 'excluded') != 'excluded':
            _review('게시 제외 해제는 채택과 분리해 별도로 요청해 주세요.')
        data['release'] = 'unchecked'
        data['review'] = 'excluded'
        if source_changed:
            data['viewed'] = False
    elif source_changed:
        # Any source edit invalidates the viewing check.  An old acceptance
        # additionally returns to held and must be explicitly reviewed again.
        if old_review == 'accepted':
            data['review'] = 'held'
        data['viewed'] = False
        data['release'] = 'unchecked'
    elif metadata_changed:
        data['release'] = 'unchecked'
    if data.get('release') == 'blocked':
        data['review'] = 'excluded'
        if not _text(data.get('note', ''), 'note', 500, note=True):
            _review('게시 제외 사유(note)가 필요합니다.')

    refs = data.get('refs')
    if not isinstance(refs, list) or not 1 <= len(refs) <= 16:
        _input('refs는 1~16개의 근거 목록이어야 합니다.')
    infos = []
    seen_refs = set()
    timeline_cache = {}
    for ref in refs:
        if not isinstance(ref, dict):
            _source('각 ref는 객체여야 합니다.')
        info = _ref_info(db, ref, timeline_cache=timeline_cache)
        dedup = _ref_key(ref)
        if dedup in seen_refs:
            _input('같은 근거를 중복으로 넣을 수 없습니다.')
        seen_refs.add(dedup)
        if info['sid'] not in (live, vod) or (info['scope'] == 'live' and info['sid'] != live) \
                or (info['scope'] == 'vod' and info['sid'] != vod):
            _source('컷의 회차와 다른 근거를 참조할 수 없습니다.')
        if 'aligned_ms' in ref and info['scope'] != 'live':
            _input('aligned_ms는 LIVE 근거에만 둘 수 있습니다.')
        aligned = ref.get('aligned_ms')
        if info['scope'] == 'live':
            if vod is None:
                if aligned is not None:
                    _input('VOD를 연결하지 않은 LIVE 근거에는 aligned_ms를 둘 수 없습니다.')
            elif aligned is not None:
                _int(aligned, 'aligned_ms')
                if not 0 <= aligned < _vod(db, vod):
                    _time('aligned_ms가 VOD 영상 범위를 벗어났습니다.')
        infos.append(info)
    if data.get('review') == 'accepted':
        if any(info['deleted'] for info in infos):
            _review('삭제된 근거가 있어 채택할 수 없습니다.')
        if any(info['scope'] == 'live' and ref.get('aligned_ms') is None
               for info, ref in zip(infos, refs)):
            _review('모든 LIVE 근거의 다시보기 위치를 확인해 주세요.')
        if any(ref.get('type') == 'manual'
               and json.loads(info['row']['body']).get('shape') == 'open'
               for info, ref in zip(infos, refs)):
            _review('끝 미정 구간은 채택할 수 없습니다.')
        if any(info['scope'] == 'vod' and info['time_ms'] >= _vod(db, info['sid'])
               for info in infos):
            _review('영상 상한 밖의 근거는 시각 확인 후 다시 검토해 주세요.')
        if vod is not None:
            video = db.execute('SELECT video_id FROM sessions WHERE id=?', (vod,)).fetchone()
            if video is not None and video[0] == 'demo':
                _review('demo 영상은 채택할 수 없습니다.')

    in_ms, out_ms = data.get('in_ms'), data.get('out_ms')
    if vod is None:
        if in_ms is not None or out_ms is not None:
            _input('VOD가 없는 컷의 IN/OUT은 비워 두어야 합니다.')
    elif in_ms is None or out_ms is None:
        if in_ms is not None or out_ms is not None:
            _input('IN/OUT은 둘 다 비우거나 한 쌍으로 보내야 합니다.')
    else:
        _int(in_ms, 'in_ms'); _int(out_ms, 'out_ms')
        if not 0 <= in_ms < out_ms <= _vod(db, vod):
            _time('IN/OUT이 영상 범위나 순서에 맞지 않습니다.')
    if type(data.get('viewed')) is not bool:
        _input('viewed는 true/false여야 합니다.')
    if data.get('review') not in ('pending', 'accepted', 'held', 'excluded'):
        _input('review 상태를 확인해 주세요.')
    if data.get('release') not in ('unchecked', 'waiting', 'cleared', 'blocked'):
        _input('release 상태를 확인해 주세요.')
    for name in ('group', 'purpose', 'pov', 'topic', 'role', 'related_group'):
        data[name] = _text(data.get(name, ''), name)
    data['note'] = _text(data.get('note', ''), 'note', 500, note=True)
    data['share_note'] = _text(data.get('share_note', ''), 'share_note', 500, note=True)
    if data.get('order') is not None:
        _int(data['order'], 'order', 1)
        if data['order'] > 9999:
            _input('order는 1~9999 사이여야 합니다.')
    if data.get('date'):
        date = _text(data['date'], 'date')
        if not DATE.fullmatch(date):
            _input('date는 YYYY-MM-DD 형식이어야 합니다.')
        try:
            _datetime.date.fromisoformat(date)
        except ValueError:
            _input('date가 실제 날짜가 아닙니다.')
        data['date'] = date
    else:
        data['date'] = ''
    for name in ('origin_url', 'result_url'):
        data[name] = _url(data.get(name, ''), name)
    if data['review'] == 'accepted':
        if vod is None or not data['viewed'] or in_ms is None or out_ms is None:
            _review('채택에는 VOD, 재생 확인, 유효한 IN/OUT이 필요합니다.')
        if any(not data[name] for name in ('group', 'purpose', 'date', 'pov', 'role')) \
                or data['order'] is None:
            _review('채택에는 묶음·순서·용도·방송일·시점·역할이 필요합니다.')
    if data['release'] in ('waiting', 'cleared') and data['review'] != 'accepted':
        _review('게시 대기는 채택된 컷에서만 가능합니다.')
    if data['release'] == 'cleared' and not data['origin_url']:
        _review('게시 가능에는 공개 원본 HTTPS URL이 필요합니다.')
    return data


def _check_open(db, item_id, live, vod, data):
    if data.get('shape') != 'open':
        return
    column = 'live_sid' if live is not None else 'vod_sid'
    sid = live or vod
    basis = data['basis']
    for row in db.execute(f'SELECT * FROM editor_current WHERE {column}=? AND deleted=0', (sid,)):
        if row['item_id'] == item_id or row['kind'] != 'mark':
            continue
        other = json.loads(row['body'])
        if other.get('shape') == 'open' and other.get('basis') == basis:
            raise AppError('OPEN_RANGE', '같은 회차·시간 기준에 열린 구간이 이미 있습니다.')


def _check_order(db, item_id, data):
    if data.get('review') != 'accepted':
        return
    for row in db.execute("SELECT * FROM editor_current WHERE kind='cut' AND deleted=0"):
        if row['item_id'] == item_id:
            continue
        other = json.loads(row['body'])
        if other.get('review') == 'accepted' and other.get('group') == data['group'] \
                and other.get('order') == data['order']:
            raise AppError('ORDER', '같은 묶음·순서에 다른 채택 컷이 있습니다.')


def _apply_new(db, command, request_hash):
    allowed = {'op_id', 'item_id', 'kind', 'action', 'base_version',
               'live_sid', 'vod_sid', 'body'}
    if set(command) - allowed:
        _input('명령에 미정의 필드가 있습니다.')
    for name in ('op_id', 'item_id', 'kind', 'action', 'base_version', 'body'):
        if name not in command:
            _input(f'{name}이 필요합니다.')
    _identifier(command['op_id'], 'op_id')
    _identifier(command['item_id'], 'item_id')
    if command['kind'] not in ('mark', 'cut') or command['action'] not in ('create', 'update', 'delete', 'restore'):
        _input('kind/action을 확인해 주세요.')
    base = _int(command['base_version'], 'base_version')
    if not isinstance(command['body'], dict):
        _input('body는 객체여야 합니다.')
    item_id = command['item_id']
    head = db.execute('SELECT * FROM editor_revisions WHERE item_id=? ORDER BY version DESC LIMIT 1',
                      (item_id,)).fetchone()
    current = editor_store.body(head)
    if command['action'] == 'create':
        if current is not None or base != 0:
            raise AppError('VERSION', '이미 있는 항목이거나 base_version이 맞지 않습니다.')
    else:
        if current is None or base != current['version']:
            raise AppError('VERSION', '다른 창이 먼저 수정했습니다. 최신 버전을 다시 읽으세요.')
        if current['kind'] != command['kind']:
            _input('항목의 kind는 바꿀 수 없습니다.')
        if current['deleted'] and command['action'] != 'restore':
            _input('삭제된 항목은 복원만 할 수 있습니다.')
    if command['action'] == 'restore' and current:
        # Restore never detaches or changes the current session keys.  Omitted
        # and explicit null keys both mean "keep the current keys".
        live = current['live_sid']
        vod = current['vod_sid']
        if command.get('live_sid') not in (None, live) or command.get('vod_sid') not in (None, vod):
            _input('복원 시 현재 회차 키는 유지해야 합니다.')
    else:
        live = command.get('live_sid') if 'live_sid' in command else (current['live_sid'] if current else None)
        vod = command.get('vod_sid') if 'vod_sid' in command else (current['vod_sid'] if current else None)
        if current:
            # Session keys are immutable after creation.  Null placeholders in
            # an update/delete command therefore mean "keep", not "detach".
            live = current['live_sid'] if live is None else live
            vod = current['vod_sid'] if vod is None else vod
    if live is not None and not isinstance(live, str):
        _input('live_sid를 확인해 주세요.')
    if vod is not None and not isinstance(vod, str):
        _input('vod_sid를 확인해 주세요.')
    live_body = _live(db, live) if live is not None else None
    if command['kind'] == 'mark':
        if (live is None) == (vod is None):
            _input('표시는 LIVE 또는 VOD 한 회차만 소속해야 합니다.')
        if current and (live != current['live_sid'] or vod != current['vod_sid']):
            _input('표시의 원래 회차는 바꿀 수 없습니다.')
        if live is not None:
            live_body = _live(db, live)
        else:
            live_body = None
            _vod(db, vod)
    else:
        if live is None and vod is None:
            _input('컷에는 하나 이상의 회차가 필요합니다.')
        if current:
            if current['live_sid'] != live:
                _input('컷의 LIVE 회차는 바꿀 수 없습니다.')
            if current['vod_sid'] is not None and vod != current['vod_sid']:
                _input('최초 연결 후 vod_sid는 고정입니다.')
            if current['vod_sid'] is None and vod is not None and current['live_sid'] is None:
                _input('LIVE만 있던 컷에 VOD를 연결할 수 없습니다.')
        if live is not None:
            _live(db, live)
        if vod is not None:
            _vod(db, vod)

    action = command['action']
    if action == 'delete':
        if command['body']:
            _input('delete body는 비워 두어야 합니다.')
        data = current['body']
        deleted = 1
    elif action == 'restore':
        if set(command['body']) != {'from_version'}:
            _input('restore body는 from_version만 받아야 합니다.')
        from_version = _int(command['body']['from_version'], 'from_version', 1)
        old = editor_store.item(db, item_id, from_version)
        if old['deleted']:
            _input('삭제된 과거 버전은 복원할 수 없습니다.')
        data = dict(old['body'])
        if command['kind'] == 'cut':
            # Current session keys, not the historical keys, remain visible in
            # both scopes.  Restore clears VOD boundaries when returning from
            # a VOD-attached cut to a LIVE-only version (E14).
            data = _cut_body(db, dict(command, body=data), current, live, vod,
                             restoring=True, restored_from=old)
        else:
            data = _mark_body(db, dict(command, body=data), current, live_body, vod, restoring=True)
        deleted = 0
    elif command['kind'] == 'mark':
        data = _mark_body(db, command, current, live_body, vod)
        deleted = 0
    else:
        data = _cut_body(db, command, current, live, vod)
        deleted = 0
    if command['kind'] == 'mark':
        _check_open(db, item_id, live, vod, data)
    else:
        _check_order(db, item_id, data)
    version = (current['version'] if current else 0) + 1
    cursor = db.execute(
        'INSERT INTO editor_revisions(op_id,request_hash,item_id,version,kind,'
        'live_sid,vod_sid,deleted,recorded_ms,body) VALUES(?,?,?,?,?,?,?,?,?,?)',
        (command['op_id'], request_hash, item_id, version, command['kind'], live, vod,
         deleted, _now_ms(), json.dumps(data, ensure_ascii=False, allow_nan=False)))
    row = db.execute('SELECT * FROM editor_revisions WHERE seq=?', (cursor.lastrowid,)).fetchone()
    return _response(row)


def apply_command(store, command, path='/api/editor/items'):
    """Apply one command and return its committed row (or an idempotent replay)."""
    normalized = _json_command(command)
    op_id = normalized.get('op_id')
    if not isinstance(op_id, str):
        _input('op_id가 필요합니다.')
    request_hash = records.digest([path, normalized])
    with store.write() as db:
        # This lookup intentionally precedes base_version and all domain checks.
        old = db.execute('SELECT * FROM editor_revisions WHERE op_id=?', (op_id,)).fetchone()
        if old is not None:
            if old['request_hash'] != request_hash:
                raise AppError('OP_REUSED', '같은 op_id로 다른 명령이 이미 저장되었습니다.')
            return _response(old, replayed=True)
        return _apply_new(db, normalized, request_hash)


# Small aliases keep the module convenient for local CLI/test callers.
apply = apply_command
execute = apply_command
get_item = editor_store.get_item
list_changes = editor_store.scope
