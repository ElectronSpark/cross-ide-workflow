"""Report local activation state. Only --init-empty creates any persistent state."""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import sqlite3
import sys

OPS = Path(__file__).resolve().parent
sys.path.insert(0, str(OPS))
from kmhub.storage import Store
from kmhub.schema import Rejected
from progress import q

PROJECT = OPS.parent
STORE = Store(PROJECT)
ROOT = q.LOCAL_ROOT


def initialize():
    q.plain(PROJECT)
    q.plain(OPS)
    for path in (STORE.directory, STORE.marker, ROOT.parent, PROJECT / 'evidence'):
        q.need(not os.path.lexists(path), 'existing state or partial setup, inspect before continuing')
    project = STORE.init()
    (PROJECT / 'evidence').mkdir()
    ROOT.parent.mkdir()
    ROOT.mkdir()
    for lane in q.LANES:
        folder = ROOT / lane
        folder.mkdir()
        for part in ('work', 'review', 'plan', 'clearance'):
            (folder / part).mkdir()
        path = folder / 'line.sqlite3'
        path.touch(exist_ok=False)
        db, _ = q.open_queue(ROOT, lane, init=path)
        with closing(db):
            db.execute('INSERT INTO meta VALUES(?,?,?,?,NULL)', (lane, str(ROOT), q.VERSION, project))
            q.audit(db, 'start')
            db.commit()
    return project


def status():
    if not any(os.path.lexists(p) for p in (STORE.directory, STORE.marker, ROOT.parent, PROJECT / 'evidence')):
        return dict(state='unbound', initialized=False, queues=None)
    with STORE.transaction() as (conn, project):
        count = conn.execute('SELECT count(*) FROM tasks').fetchone()[0]
    queues = {}
    for lane in q.LANES:
        db, folder = q.open_queue(ROOT, lane, readonly=True)
        with closing(db):
            data = q.status(db, folder)
            q.need(data['origin'] == project, 'different project identity')
            queues[lane] = {k: data[k] for k in ('total', 'done', 'active', 'waiting', 'paused', 'stale')}
            queues[lane].update(ready=len(data['ready']), blocked=len(data['blocked']))
    return dict(state='initialized', initialized=True, collaboration=count, queues=queues)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--init-empty', action='store_true')
    args = parser.parse_args()
    try:
        if args.init_empty:
            initialize()
        print(json.dumps(status(), ensure_ascii=False))
    except (OSError, ValueError, KeyError, Rejected, sqlite3.Error):
        print('Setup incomplete, already present or inconsistent. No reset attempted.', file=sys.stderr)
        sys.exit(2)
