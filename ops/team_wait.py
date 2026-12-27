"""Wait once for one work task. Re-read with native km_get before acting."""
import argparse
import json
from pathlib import Path
import re
import sqlite3
import sys
from time import monotonic, sleep

OPS = Path(__file__).resolve().parent
sys.path.insert(0, str(OPS))
from kmhub.schema import RECONNECT, TOOLS, Rejected, require, validate
from kmhub.storage import Store, encode


STATES = TOOLS['km_list']['inputSchema']['properties']['state']['enum']
DEFAULT_SECONDS = 60
ACTIONS = {
    'create', 'claim', 'handoff', 'accept', 'pause', 'ack_stop', 'block',
    'resource', 'submit', 'review', 'redirect', 'release-stale', 'confirm-stop', 'resume',
}


def review_signal(db, task_id, version, state, action):
    # A task retains its last review across revisions. Check recency in this
    # same read transaction. No reason text, files or connection IDs are read.
    from kmhub.review_state import classify
    fields = db.execute("""
        SELECT json_type(body, '$.last_review'),
            json_extract(body,'$.last_review.version','$.last_review.verdict'),
            json_type(body, '$.submission.candidate')='text' AND
            json_extract(body,'$.submission.candidate')=json_extract(body,'$.last_review.candidate')
        FROM tasks WHERE id=?
    """, (task_id,)).fetchone()
    kind = fields[0]
    reviewed, verdict = json.loads(fields[1])
    if kind not in (None, 'null', 'object') or (kind == 'object' and reviewed is None):
        return 'verify'
    try:
        signal = classify(state, version, reviewed, verdict)
    except ValueError:
        return 'verify'
    if signal == 'accepted' and fields[2] != 1:
        return 'verify'
    if (action == 'review') != (signal in ('rework', 'accepted')):
        return 'verify'
    return signal


def read_once(store, task_id, project_id, after, with_review=False):
    with store.transaction(write=False) as (db, project):
        require(project == project_id, 'WRONG_PROJECT', 'Check the original project ID')
        # Select only the signal fields. The task body can contain private notes and run IDs.
        row = db.execute("""
            SELECT id, json_extract(body, '$.task_id', '$.version', '$.state', '$.generation')
            FROM tasks WHERE id=?
        """, (task_id,)).fetchone()
        if row is None:
            require(after == 0, 'NOT_FOUND', 'Previously seen task is missing')
            empty = dict(version=0, state=None, generation=None, last_action=None)
            if with_review:
                empty['review_signal'] = None
            return empty

        name, version, state, generation = json.loads(row[1])
        require(row[0] == name == task_id, 'TASK_CASE', 'Use the exact task ID')
        require(type(version) is int and version >= 1 and state in STATES
                and type(generation) is int and 0 <= generation < version,
                'BAD_STATE', 'Invalid task signal')
        require(version >= after, 'VERSION_REGRESSED', 'Task version went backwards')
        event = db.execute("""
            SELECT version, state, action FROM events
            WHERE task_id=? ORDER BY version DESC LIMIT 1
        """, (task_id,)).fetchone()
        require(event is not None and event[0] == version and event[1] == state
                and event[2] in ACTIONS, 'BAD_STATE', 'Invalid task event')
        result = dict(version=version, state=state, generation=generation, last_action=event[2])
        if with_review:
            result['review_signal'] = review_signal(db, task_id, version, state, event[2])
        return result


def wait_for_task(store, task_id, project_id, after, seconds=DEFAULT_SECONDS, *, with_review=False):
    validate('km_events', dict(task_id=task_id, after=after))
    require(not re.fullmatch(RECONNECT['previous_run']['pattern'], task_id),
            'ARGUMENTS', 'A run ID cannot be used as a task signal')
    require(isinstance(project_id, str) and re.fullmatch(RECONNECT['project_id']['pattern'], project_id),
            'ARGUMENTS', 'Invalid project ID')
    require(type(seconds) is int and 1 <= seconds <= 600, 'ARGUMENTS', 'Invalid wait duration')
    deadline = monotonic() + seconds
    delay = 0.25
    while True:
        signal = read_once(store, task_id, project_id, after, with_review)
        changed = signal['version'] > after
        remaining = deadline - monotonic()
        if changed or remaining <= 0:
            return dict(project_id=project_id, task_id=task_id, **signal, changed=changed,
                        reason='changed' if changed else 'timeout')
        sleep(min(delay, remaining))
        delay = min(2.0, 2 * delay)


class Parser(argparse.ArgumentParser):
    def error(self, message):
        # argparse's default diagnostics can echo unexpected or sensitive inputs.
        raise Rejected('ARGUMENTS', 'Invalid command line')


def decimal(value):
    require(re.fullmatch('[0-9]{1,10}', value), 'ARGUMENTS', 'Expected a decimal integer')
    return int(value)


def single(values):
    require(len(values) == 1, 'ARGUMENTS', 'Specify each option once')
    return values[0]


def main(argv=None):
    parser = Parser(description=__doc__, allow_abbrev=False)
    parser.add_argument('task_id', metavar='TASK')
    parser.add_argument('--project-id', required=True, action='append', metavar='ID')
    parser.add_argument('--with-review', action='store_true',
                        help='Classify review recency without exposing notes or author IDs')
    parser.add_argument('--after', required=True, action='append', type=decimal, metavar='N',
                        help='Last observed version, or 0 to wait for creation')
    parser.add_argument('--seconds', action='append', type=decimal, metavar='S',
                        help='1 to 600 seconds (default 60)')
    try:
        args = parser.parse_args(argv)
        result = wait_for_task(Store(OPS.parent), args.task_id, single(args.project_id),
                               single(args.after), single(args.seconds or [DEFAULT_SECONDS]),
                               with_review=args.with_review)
        print(encode(result))
        return 0
    except Rejected as exc:
        print(exc.code, file=sys.stderr)
    except (OSError, sqlite3.Error, ValueError, RecursionError):
        print('STATE_UNAVAILABLE', file=sys.stderr)
    return 2


if __name__ == '__main__':
    sys.exit(main())
