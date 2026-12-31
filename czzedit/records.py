"""Versioned extension records; immutable captures never rewrite rule runs."""
import hashlib
import json
import os
import tempfile
import time
import uuid
from .common import AppError, atomic_text, json_text


def digest(value):
    return hashlib.sha256(json.dumps(value, ensure_ascii=False, sort_keys=True).encode()).hexdigest()


# Editor history is deliberately separate from captures and analysis records.
# Keep each statement separate: executescript() may commit an open transaction.
EDITOR_SCHEMA = [
    '''CREATE TABLE IF NOT EXISTS editor_revisions (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        op_id TEXT NOT NULL UNIQUE,
        request_hash TEXT NOT NULL,
        item_id TEXT NOT NULL,
        version INTEGER NOT NULL CHECK (version >= 1),
        kind TEXT NOT NULL CHECK (kind IN ('mark','cut')),
        live_sid TEXT REFERENCES live_sessions(id),
        vod_sid TEXT REFERENCES sessions(id),
        deleted INTEGER NOT NULL DEFAULT 0 CHECK (deleted IN (0,1)),
        recorded_ms INTEGER NOT NULL,
        body TEXT NOT NULL,
        UNIQUE (item_id, version),
        CHECK (live_sid IS NOT NULL OR vod_sid IS NOT NULL),
        CHECK (kind = 'cut' OR live_sid IS NULL OR vod_sid IS NULL)
    )''',
    'CREATE INDEX IF NOT EXISTS editor_live ON editor_revisions(live_sid, seq)',
    'CREATE INDEX IF NOT EXISTS editor_vod ON editor_revisions(vod_sid, seq)',
    '''CREATE VIEW IF NOT EXISTS editor_current AS
       SELECT r.* FROM editor_revisions r
       WHERE NOT EXISTS (SELECT 1 FROM editor_revisions n
                         WHERE n.item_id = r.item_id AND n.version > r.version)''',
]


def _backup(db, path):
    """Make a consistent, integrity-checked backup without exposing a partial file."""
    import sqlite3
    from contextlib import closing
    path.parent.mkdir(parents=True, exist_ok=True)
    target_path = path
    if target_path.exists():
        stamp = int(time.time() * 1000)
        suffix = 0
        while True:
            extra = f'-{stamp}' if suffix == 0 else f'-{stamp}-{suffix}'
            candidate = path.with_name(f'{path.stem}{extra}{path.suffix}')
            if not candidate.exists():
                target_path = candidate
                break
            suffix += 1
    fd, temporary = tempfile.mkstemp(prefix='.backup-', dir=path.parent)
    os.close(fd)
    try:
        with closing(sqlite3.connect(temporary)) as target:
            db.backup(target)
            result = target.execute('PRAGMA integrity_check').fetchone()[0]
            if result != 'ok':
                raise AppError('STORAGE', '백업 무결성 검사를 통과하지 못했습니다.')
        os.replace(temporary, target_path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


def _version(db):
    return db.execute('PRAGMA user_version').fetchone()[0]


def migrate(db, root):
    version = _version(db)
    if version > 4:
        raise AppError('SCHEMA_VERSION','이 저장소는 더 새로운 앱 버전이 필요합니다.')
    if version == 4:
        return
    import sqlite3
    from .store import WorkspaceLock
    from .live_store import SCHEMA
    from contextlib import ExitStack
    with ExitStack() as locks:
        locks.enter_context(WorkspaceLock(root, '.schema.lock'))
        for name in ('.operation.lock', '.live.lock'):
            held = getattr(WorkspaceLock.held, 'paths', {}).get((root/'data'/name).resolve())
            if held is None or held.closed:
                locks.enter_context(WorkspaceLock(root, name))
        version = _version(db)
        if version > 4:
            raise AppError('SCHEMA_VERSION','이 저장소는 더 새로운 앱 버전이 필요합니다.')
        if version == 4:
            return
        if version < 3:
            backup = root/'data'/('before-v3.sqlite' if version >= 2 else 'before-v2.sqlite')
            _backup(db, backup)
            try:
                db.execute('BEGIN IMMEDIATE')
                db.execute('CREATE TABLE IF NOT EXISTS records (id TEXT PRIMARY KEY,kind TEXT NOT NULL,source TEXT NOT NULL,created REAL NOT NULL,body TEXT NOT NULL)')
                db.execute('CREATE INDEX IF NOT EXISTS record_source ON records(kind,source,created)')
                db.execute('CREATE TABLE IF NOT EXISTS viewer_samples (seq INTEGER PRIMARY KEY,monitor_id TEXT NOT NULL,body TEXT NOT NULL)')
                for statement in SCHEMA:
                    db.execute(statement)
                db.execute('PRAGMA user_version=3')
                db.commit()
            except BaseException:
                db.rollback()
                raise
            version = _version(db)
        # The v4 backup is taken only after any older migration has committed.
        _backup(db, root/'data'/'before-v4.sqlite')
        try:
            db.execute('BEGIN IMMEDIATE')
            for statement in EDITOR_SCHEMA:
                db.execute(statement)
            if db.execute('PRAGMA foreign_key_check').fetchall():
                raise AppError('STORAGE', '편집 이력 외래 키 검사를 통과하지 못했습니다.')
            db.execute('PRAGMA user_version=4')
            db.commit()
        except BaseException:
            db.rollback()
            raise


def save(store, kind, source, body, rid=None):
    rid = rid or uuid.uuid4().hex
    with store.db:
        store.db.execute('INSERT INTO records VALUES(?,?,?,?,?)',
                         (rid, kind, source, time.time(), json_text(body)))
    return rid


def get(store, rid, kind=None):
    row = store.db.execute('SELECT * FROM records WHERE id=?', (rid,)).fetchone()
    if row is None or kind and row['kind'] != kind:
        raise AppError('NOT_FOUND', '저장된 자료를 찾을 수 없습니다.')
    return {**dict(row), 'body': json.loads(row['body'])}


def listing(store, kind, source=None):
    sql, args = 'SELECT * FROM records WHERE kind=?', [kind]
    if source is not None:
        sql += ' AND source=?'; args.append(source)
    return [{**dict(row), 'body': json.loads(row['body'])} for row in store.db.execute(sql+' ORDER BY created DESC,id', args)]


def update(store, rid, body):
    # Used only for job/monitor states. Captures and timeline snapshots are immutable.
    with store.db:
        store.db.execute('UPDATE records SET body=? WHERE id=?', (json_text(body), rid))


def export(store, sid, category, rid, files):
    # sid and rid must be database identities, never client paths.
    store.session(sid)
    get(store, rid)
    for name, value in files.items():
        atomic_text(store.root/'exports'/sid/category/rid/name,
                    value if isinstance(value, str) else json_text(value))
