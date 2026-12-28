"""S7.18b two incident receipts without resending an unobserved command.

python -I -B -X utf8 checks/s718_parallel.py ABS_WORKFLOW [--expected-version X.Y.Z]
"""
import argparse
from http.client import HTTPConnection
import json
from pathlib import Path
import re
import sys
import time

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from repair_receipt import reconcile
from s714_handoff import packed, raw_team
from s715_delegate import WORKER, delegate, incident, online, setup, withdraw
from s715_roles import REVIEWER, idle, waterline
from s718_receipt import envelope, lookup, run


def own_row(p, actor, field, number):
    view = p.view(actor)
    assert view['actor'] == actor and type(view['version']) is int
    row, = [row for row in view[field] if row['id'] == number]
    return view, row


def submission(p, number):
    view, row = own_row(p, WORKER, 'repair_assignments', number)
    assert row['verifier'] == REVIEWER
    return envelope(view, 'submit_repair', id=row['id'], grant=row['grant'],
                    evidence='isolated parallel work')


def verification(p, number):
    view, row = own_row(p, REVIEWER, 'repair_checks', number)
    return envelope(view, 'verify_repair', id=row['id'], ticket=row['ticket'], passed=True,
                    evidence='isolated parallel independent verification')


def query_batch(p, actor, originals, expected, *, expected_http=None):
    before = waterline(p)
    calls, statuses = [], []

    def query(wrapper):
        calls.append(wrapper)
        connection = HTTPConnection('127.0.0.1', p.port, timeout=5)
        try:
            connection.request(
                'POST', '/api/team', body=packed(wrapper),
                headers={'Origin': f'http://127.0.0.1:{p.port}', 'Content-Type': 'application/json',
                         'X-Workflow-Seat': p.seats[actor]},
            )
            reply = connection.getresponse()
            statuses.append(reply.status)
            return reply.status, json.load(reply)
        finally:
            connection.close()

    assert reconcile(originals, query=query) == expected
    assert calls == [dict(area='receipt_query', body=original) for original in originals]
    assert statuses == ([200] * len(originals) if expected_http is None else expected_http)
    assert waterline(p) == before


def drop_once(p, actor, original, target_state, sent):
    assert original['request'] not in sent
    sent.append(original['request'])
    raw_team(p, original, actor=actor, disconnect=True)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        if incident(p, original['body']['id'])['state'] == target_state:
            return
        time.sleep(.08)
    raise AssertionError('original did not produce a durable transition')


def parallel(p):
    setup(p, second=True)
    _, first = delegate(p, number=1, worker=WORKER, verifier=REVIEWER)
    _, second = delegate(p, number=2, worker=WORKER, verifier=REVIEWER)
    assert first != second
    rows = p.view(WORKER)['repair_assignments']
    assert {(row['id'], row['grant'], row['verifier']) for row in rows} == {
        (1, first, REVIEWER), (2, second, REVIEWER),
    }
    assert len(rows) == 2 and 'repair_checks' not in p.view(REVIEWER)
    absent, sent = submission(p, 1), []
    assert absent['body']['grant'] == first
    # The local caller was interrupted before performing the first HTTP send.
    # Keep only the exact original envelope; do not submit it or its request ID.
    query_batch(p, WORKER, [absent], ['pending'])

    second_submit = submission(p, 2)
    assert second_submit['body']['grant'] == second
    drop_once(p, WORKER, second_submit, 'verifying', sent)
    query_batch(p, WORKER, [absent, second_submit], ['pending', 'accepted'])
    query_batch(p, WORKER, [second_submit, absent], ['accepted', 'pending'])
    assert incident(p, 1)['state'] == 'open' and not online(p, 'builder')
    assert incident(p, 2)['state'] == 'verifying' and not online(p, 'control')

    second_review = verification(p, 2)
    drop_once(p, REVIEWER, second_review, 'verified', sent)
    query_batch(p, REVIEWER, [second_review], ['accepted'])
    assert incident(p, 1)['state'] == 'open' and not online(p, 'builder')
    assert incident(p, 2)['state'] == 'verified' and online(p, 'control')
    completed_second = incident(p, 2)

    assert withdraw(p, first, number=1)['withdrawn'] is True
    assert 'repair_assignments' not in p.view(WORKER)
    query_batch(p, WORKER, [absent], ['pending'])
    _, replacement = delegate(p, number=1, worker=WORKER, verifier=REVIEWER)
    assert replacement not in (first, second)
    replacement_submit = submission(p, 1)
    assert replacement_submit['body']['grant'] == replacement
    assert replacement_submit['request'] != absent['request']
    drop_once(p, WORKER, replacement_submit, 'verifying', sent)
    query_batch(p, WORKER, [absent, replacement_submit, second_submit],
                ['pending', 'accepted', 'accepted'])
    altered = dict(replacement_submit, body=dict(replacement_submit['body'], evidence='different evidence'))
    query_batch(p, WORKER, [altered, second_submit], ['blocked', 'accepted'], expected_http=[409, 200])

    replacement_review = verification(p, 1)
    drop_once(p, REVIEWER, replacement_review, 'verified', sent)
    query_batch(p, REVIEWER, [second_review, replacement_review], ['accepted', 'accepted'])
    lookup(p, WORKER, absent, found=False, accepted=None)
    assert absent['request'] not in sent
    assert sent == [item['request'] for item in
                    (second_submit, second_review, replacement_submit, replacement_review)]
    assert online(p, 'builder') and online(p, 'control')
    assert incident(p, 1)['state'] == 'verified' and incident(p, 2) == completed_second
    assert 'repair_checks' not in p.view(REVIEWER)
    idle(p)


def simultaneous_reviews(p):
    setup(p, second=True)
    for number in (1, 2):
        delegate(p, number=number, worker=WORKER, verifier=REVIEWER)
    sent = []
    first_submit = submission(p, 1)
    drop_once(p, WORKER, first_submit, 'verifying', sent)
    second_submit = submission(p, 2)
    drop_once(p, WORKER, second_submit, 'verifying', sent)
    query_batch(p, WORKER, [first_submit, second_submit], ['accepted', 'accepted'])

    view = p.view(REVIEWER)
    assert view['actor'] == REVIEWER and type(view['version']) is int
    tickets = {row['id']: row['ticket'] for row in view['repair_checks']}
    assert len(view['repair_checks']) == 2 and set(tickets) == {1, 2} and tickets[1] != tickets[2]
    first_review = verification(p, 1)
    assert first_review['body']['ticket'] == tickets[1] and first_review['expected'] == view['version']
    drop_once(p, REVIEWER, first_review, 'verified', sent)
    query_batch(p, REVIEWER, [first_review], ['accepted'])
    assert online(p, 'builder') and not online(p, 'control') and incident(p, 2)['state'] == 'verifying'

    next_view = p.view(REVIEWER)
    remaining, = next_view['repair_checks']
    assert remaining['id'] == 2 and remaining['ticket'] == tickets[2]
    second_review = verification(p, 2)
    assert second_review['body']['ticket'] == tickets[2]
    assert second_review['expected'] == next_view['version'] > first_review['expected']
    drop_once(p, REVIEWER, second_review, 'verified', sent)
    query_batch(p, REVIEWER, [first_review, second_review], ['accepted', 'accepted'])
    assert online(p, 'builder') and online(p, 'control')
    assert 'repair_checks' not in p.view(REVIEWER)
    idle(p)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('--expected-version', default='5.48.0', metavar='X.Y.Z')
    args = parser.parse_args()
    if not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version):
        parser.error('--expected-version must be X.Y.Z')
    if not __debug__ or not args.exe.is_absolute():
        parser.error(f'须启用断言并指定受信 {args.expected_version} 宿主绝对路径')
    try:
        exe = args.exe.resolve(strict=True)
        run(exe, args.expected_version, parallel)
        print('S7.18b 通过 · 同岗双故障分别查效，原查无未重发，两池分步恢复，无派发', flush=True)
        run(exe, args.expected_version, simultaneous_reviews)
        print('S7.18b 双票通过 · 原票独立，新版本逐案复验与批量查效，无派发', flush=True)
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.18b 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
