"""Read one completed handoff's timing. External interventions are unobservable."""
import argparse
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import re
import sqlite3
import sys

OPS = Path(__file__).resolve().parent
sys.path.insert(0, str(OPS))
from kmhub.schema import RECONNECT, Rejected, require, validate
from kmhub.storage import Store, encode


FIRST = [('create', 'open'), ('claim', 'active'), ('handoff', 'offered'),
         ('accept', 'active'), ('submit', 'review')]
REWORK = [('review', 'open'), ('claim', 'active'), ('submit', 'review')]
EPOCH = datetime(1970, 1, 1, tzinfo=timezone.utc)


def timeline(rows):
    steps, events = [], []
    previous = None
    redirects = 0
    for index, (version, action, state, at) in enumerate(rows, 1):
        require(version == index and isinstance(at, str), 'BAD_STATE', 'Invalid event')
        try:
            instant = datetime.fromisoformat(at)
        except ValueError:
            raise Rejected('BAD_STATE', 'Invalid timestamp') from None
        require(instant.tzinfo is not None and (previous is None or instant >= previous),
                'BAD_STATE', 'Expected ordered timestamps with offsets')
        previous = instant
        if action == 'redirect':
            require(steps == FIRST[:3] and state == 'offered',
                    'UNSUPPORTED_HISTORY', 'Redirect outside handoff')
            redirects += 1
            continue
        steps.append((action, state))
        if action == 'review':
            action = 'pass' if state == 'done' else 'revise'
        events.append((action, (instant - EPOCH) // timedelta(milliseconds=1)))

    rounds = (len(steps) - len(FIRST) - 1) // len(REWORK)
    require(steps == FIRST + REWORK * rounds + [('review', 'done')],
            'UNSUPPORTED_HISTORY', 'Expected one handoff and completed review')
    return events, redirects


def measure(store, task_id, project_id):
    validate('km_get', dict(task_id=task_id))
    require(not re.fullmatch(RECONNECT['previous_run']['pattern'], task_id)
            and isinstance(project_id, str) and re.fullmatch(RECONNECT['project_id']['pattern'], project_id),
            'ARGUMENTS', 'Expected task and project IDs')
    with store.transaction(write=False) as (db, project):
        require(project == project_id, 'WRONG_PROJECT', 'Check the original project ID')
        row = db.execute("""
            SELECT id, json_extract(body, '$.task_id', '$.version', '$.state')
            FROM tasks WHERE id=?
        """, (task_id,)).fetchone()
        require(row is not None, 'NOT_FOUND', 'Task not found')
        name, version, state = json.loads(row[1])
        require(row[0] == name == task_id, 'TASK_CASE', 'Use the exact task ID')
        require(type(version) is int and version > 0, 'BAD_STATE', 'Invalid version')
        require(state == 'done', 'NOT_DONE', 'Expected a completed task')
        rows = db.execute("""
            SELECT version, action, state, at FROM events WHERE task_id=? ORDER BY seq
        """, (task_id,)).fetchall()
    require(len(rows) == version, 'BAD_STATE', 'Incomplete event history')
    events, redirects = timeline(rows)
    from kmhub.cycle import summarize
    return dict(task_id=task_id, project_id=project_id, version=version, redirects=redirects,
                timing=summarize(events), external_interventions=None)


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise Rejected('ARGUMENTS', 'Invalid command line')


def main(argv=None):
    parser = Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument('task_id', metavar='TASK')
    parser.add_argument('--project-id', action='append', required=True, metavar='ID')
    try:
        args = parser.parse_args(argv)
        require(len(args.project_id) == 1, 'ARGUMENTS', 'Specify one project ID')
        print(encode(measure(Store(OPS.parent), args.task_id, args.project_id[0])))
        return 0
    except Rejected as exc:
        print(exc.code, file=sys.stderr)
    except (OSError, sqlite3.Error, ValueError, RecursionError, ImportError):
        print('STATE_UNAVAILABLE', file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main())
