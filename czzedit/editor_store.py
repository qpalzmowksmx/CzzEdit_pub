"""Short-lived, editor-only SQLite access.

The capture stores keep their long operation locks.  Editor connections instead
use a small busy timeout and explicit transactions so a mark never has to stop a
collector.  A connection belongs to one thread; request handlers must not share
it with another thread.
"""
from __future__ import annotations

import json
import sqlite3
import threading
from contextlib import contextmanager
from pathlib import Path

from .common import AppError


BUSY = ('locked', 'busy')


def _error(exc):
    message = str(exc).lower()
    if any(word in message for word in BUSY):
        return AppError('EDITOR_BUSY', '편집 저장소가 사용 중입니다. 같은 요청으로 다시 시도해 주세요.')
    return AppError('STORAGE', '편집 저장소를 읽거나 쓰지 못했습니다. 저장 공간과 권한을 확인해 주세요.')


def integer(value, name, minimum=0):
    if type(value) is not int or value < minimum:
        raise AppError('INPUT', f'{name}은 {minimum} 이상의 정수여야 합니다.')
    return value


class EditorStore:
    def __init__(self, root):
        self.root = Path(root).resolve()
        self.local = threading.local()

    @property
    def path(self):
        return self.root / 'data' / 'czzedit.sqlite'

    @property
    def db(self):
        db = getattr(self.local, 'db', None)
        if db is not None:
            return db
        try:
            db = sqlite3.connect(self.path, timeout=.25, isolation_level=None)
            db.row_factory = sqlite3.Row
            db.execute('PRAGMA foreign_keys=ON')
            mode = db.execute('PRAGMA journal_mode=WAL').fetchone()[0]
            db.execute('PRAGMA synchronous=FULL')
            synchronous = db.execute('PRAGMA synchronous').fetchone()[0]
            foreign = db.execute('PRAGMA foreign_keys').fetchone()[0]
            if str(mode).lower() != 'wal' or synchronous != 2 or foreign != 1:
                raise AppError('STORAGE', '편집 저장소의 WAL/FULL/외래 키 설정을 확인하지 못했습니다.')
        except AppError:
            raise
        except sqlite3.Error as exc:
            raise _error(exc) from None
        self.local.db = db
        return db

    def close(self):
        db = getattr(self.local, 'db', None)
        if db is not None:
            self.local.db = None
            db.close()

    def __enter__(self):
        return self

    def __exit__(self, *args):
        self.close()

    @contextmanager
    def write(self):
        db = self.db
        try:
            db.execute('BEGIN IMMEDIATE')
            yield db
            db.commit()
        except AppError:
            try:
                db.rollback()
            except sqlite3.Error:
                pass
            raise
        except sqlite3.Error as exc:
            try:
                db.rollback()
            except sqlite3.Error:
                pass
            raise _error(exc) from None
        except BaseException:
            try:
                db.rollback()
            except sqlite3.Error:
                pass
            raise

    @contextmanager
    def read(self):
        db = self.db
        try:
            db.execute('BEGIN')
            yield db
            db.commit()
        except AppError:
            try:
                db.rollback()
            except sqlite3.Error:
                pass
            raise
        except sqlite3.Error as exc:
            try:
                db.rollback()
            except sqlite3.Error:
                pass
            raise _error(exc) from None
        except BaseException:
            try:
                db.rollback()
            except sqlite3.Error:
                pass
            raise


def body(row):
    if row is None:
        return None
    return {**dict(row), 'body': json.loads(row['body'])}


def latest(db, item_id, through_seq=None):
    if through_seq is None:
        row = db.execute('SELECT * FROM editor_current WHERE item_id=?', (item_id,)).fetchone()
    else:
        row = db.execute(
            'SELECT * FROM editor_revisions WHERE item_id=? AND seq<=? '
            'ORDER BY seq DESC LIMIT 1', (item_id, through_seq)).fetchone()
    return body(row)


def item(db, item_id, version=None, through_seq=None):
    if version is None:
        return latest(db, item_id, through_seq)
    integer(version, 'version', 1)
    if through_seq is None:
        row = db.execute('SELECT * FROM editor_revisions WHERE item_id=? AND version=?',
                         (item_id, version)).fetchone()
    else:
        row = db.execute('SELECT * FROM editor_revisions WHERE item_id=? AND version=? AND seq<=?',
                         (item_id, version, through_seq)).fetchone()
    if row is None:
        raise AppError('NOT_FOUND', '요청한 편집 버전을 찾을 수 없습니다.')
    return body(row)


def current(db, through_seq=None):
    if through_seq is None:
        rows = db.execute('SELECT * FROM editor_current').fetchall()
    else:
        rows = db.execute(
            'SELECT r.* FROM editor_revisions r WHERE r.seq<=? AND NOT EXISTS '
            '(SELECT 1 FROM editor_revisions n WHERE n.item_id=r.item_id '
            'AND n.seq<=? AND n.seq>r.seq)', (through_seq, through_seq)).fetchall()
    return [body(row) for row in rows]


def scope(store, scope_name, sid, after_seq=0, limit=100, through_seq=None):
    integer(after_seq, 'after_seq')
    integer(limit, 'limit', 1)
    if limit > 200:
        raise AppError('INPUT', 'limit은 1~200 사이여야 합니다.')
    if scope_name not in ('live', 'vod') or not isinstance(sid, str):
        raise AppError('NOT_FOUND', '편집 회차를 찾을 수 없습니다.')
    with store.read() as db:
        table = 'live_sessions' if scope_name == 'live' else 'sessions'
        selected = 'body' if scope_name == 'live' else 'reported_duration_ms'
        row = db.execute(f'SELECT {selected} FROM {table} WHERE id=?', (sid,)).fetchone()
        if row is None:
            raise AppError('NOT_FOUND', '편집 회차를 찾을 수 없습니다.')
        if through_seq is None:
            through_seq = db.execute('SELECT coalesce(max(seq),0) FROM editor_revisions').fetchone()[0]
        else:
            integer(through_seq, 'through_seq')
        if scope_name == 'live':
            source = json.loads(row[0])
            basis = source.get('time_basis', 'capture_elapsed')
        else:
            basis = 'video_playback_ms'
        column = 'live_sid' if scope_name == 'live' else 'vod_sid'
        rows = db.execute(
            f'SELECT * FROM editor_revisions WHERE {column}=? AND seq>? AND seq<=? '
            'ORDER BY seq LIMIT ?', (sid, after_seq, through_seq, limit + 1)).fetchall()
        more = len(rows) > limit
        rows = rows[:limit]
        changes = []
        for row in rows:
            value = body(row)
            changes.append({key: value[key] for key in (
                'seq', 'item_id', 'kind', 'version', 'live_sid', 'vod_sid',
                'deleted', 'recorded_ms', 'body')})
        next_seq = changes[-1]['seq'] if more and changes else through_seq
        return {'scope': scope_name, 'sid': sid, 'basis': basis,
                'through_seq': through_seq, 'changes': changes,
                'next_seq': next_seq, 'more': more}


def get_item(store, item_id, version=None):
    if not isinstance(item_id, str):
        raise AppError('NOT_FOUND', '편집 항목을 찾을 수 없습니다.')
    result = item(store.db, item_id, version)
    if result is None:
        raise AppError('NOT_FOUND', '편집 항목을 찾을 수 없습니다.')
    return result
