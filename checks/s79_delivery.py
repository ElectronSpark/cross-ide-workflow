"""S7.9 #49 条款覆盖和撤据。独立临时 pilot，仅使用 checks/s7_fixture.rs。

python -I -B -X utf8 checks/s79_delivery.py EXE S7_FIXTURE_EXE
"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rollout_drill import offline
from verify_snapshot import verify
from s4b_web import request
from s7_native import MARKER, calls, native, scoped_budget, trial
from s75 import mutate
from s76 import check_advice
from s79_implementation import create_group, reference, signed


def board(p, op, want=200, actor=1, **fields):
    return p.call('team', request(p, 'board', op, **fields), actor=actor, want=want).get('result')


def delivery(p):
    row, = p.status()['team']['board']['deliveries']
    return row


def check(p, count, missing):
    state = p.status()
    snapshot = state['team']['board']
    row, = snapshot['deliveries']
    assert row['expected'] == [f'C{n+1}' for n in range(count)]
    assert row['missing'] == missing
    assert row['covered'] == [clause for clause in row['expected'] if clause not in missing]
    assert row['closable'] == (not missing)
    assert p.view(1)['board']['deliveries'] == [row]
    for goal in snapshot['goals']:
        group = goal['group']
        if group == 1:
            assert 'delivery' not in goal and goal['expected'] == [1]
            continue
        assert goal['delivery']['digest'] == row['digest']
        for key in ('expected', 'covered', 'missing', 'closable', 'integrated'):
            assert goal[key] == row[key]
        hint = state['team']['command_center']['next'][str(group)]
        if goal['closed'] and missing:
            assert goal['conflict'] and row['conflict'] and '冲突' in hint['reason']
        assert (hint['kind'] == 'close') == (not missing and not goal['closed'])
    return row


def create(p, version, index):
    group = create_group(p, version, index)
    return dict(reference(version, index), group=group,
                check_id=version['plan']['cards'][index]['check_id'])


def accept(p, card):
    group = card['group']
    scoped_budget(p, 3, groups=[group])
    # All three phases run once. Leave time for a debug host verifying a growing ledger.
    deadline = time.monotonic() + 90
    while True:
        state = p.status()
        job = state['items'][group-1]
        assert not state['issue'] and job['state'] not in ('blocked', 'returned', 'uncertain')
        if job['state'] == 'acceptance':
            break
        if time.monotonic() >= deadline:
            raise TimeoutError((group, job['state'], job['phase'], len(calls(p))))
        time.sleep(.2)
    assert job['group'] == job['id'] == group and job['author'] != job['reviewer']
    p.action('accept', id=group, run=job['run'], attempt=job['attempt'])
    item, = [c for c in delivery(p)['cards'] if c['group'] == group]
    assert item['signed'] and item['joint'] and item['acceptance'] > 0 and not item['covered']
    return dict(card, attempt=job['attempt'], run=job['run'])


def single(p, count=1, index=0):
    """One signed implementation, awaiting controller applicability and evidence."""
    p.request_timeout = 90
    version = signed(p, count=count)
    return version, accept(p, create(p, version, index))


def proof(p, subject, stage, ref, want=200, actor=1):
    return board(p, 'delivery_evidence', want, actor, **subject, stage=stage,
                 reference=ref, evidence='synthetic pilot record ' + ref)


def sparse(p):
    p.request_timeout = 90
    version = signed(p, count=5)
    check(p, 5, ['C1', 'C2', 'C3', 'C4', 'C5'])
    card = create(p, version, 2)
    p.team(1, 'cancel', id=card['group'], version=1)
    board(p, 'close', 409, group=card['group'])
    board(p, 'delivery_scope', 409, **card, integration=False, release=False, reason='cancelled')
    assert delivery(p)['cards'][2]['cancelled']
    p.team(1, 'restore', id=card['group'], version=2)
    p.team(1, 'move', id=card['group'], version=3, column='todo')
    evidence = accept(p, card)
    proof(p, evidence, 'verification', 'no-applicability', 409)
    board(p, 'delivery_scope', **card, integration=False, release=False, reason='offline text')
    proof(p, evidence, 'verification', 'C3-check')
    row = check(p, 5, ['C1', 'C2', 'C4', 'C5'])
    assert row['cards'][2]['release'] == row['cards'][2]['integration'] == 'not_applicable'
    check_advice(p, card['group'], 'coverage', '下一步？')
    check_advice(p, 1, 'close', '下一步？')
    legacy = board(p, 'close', group=1)
    assert legacy['closed'] and legacy['covered'] == legacy['expected'] == [1]
    assert 'delivery' not in legacy
    check_advice(p, 1, 'done', '下一步？')
    assert check(p, 5, ['C1', 'C2', 'C4', 'C5']) == row
    board(p, 'close', 409, group=card['group'])
    assert len(calls(p)) == 6
    p.action('stop')
    assert p.p.wait(20) == 0
    print('PASS 五条建一单，仅一条实证，另四条仍缺。取消期间禁止补证或关单')


def full(p):
    p.request_timeout = 90
    version = signed(p, count=3)
    cards = [create(p, version, i) for i in range(3)]
    p.issue(20)
    assert 'board' not in p.view(20)
    first, second, third = cards
    scope = dict(first, integration=True, release=True, reason='separate simulated artifacts')
    board(p, 'delivery_scope', 409, actor=20, **scope)
    for patch in [dict(digest=version['digest']), dict(revision=2), dict(group=1),
                  dict(check_id=second['check_id']), dict(release='no'), dict(reason=' '),
                  dict(unexpected=True)]:
        board(p, 'delivery_scope', 409, **dict(scope, **patch))
    board(p, 'delivery_scope', **scope)
    board(p, 'delivery_scope', 409, **dict(scope, release=False))
    for card in (second, third):
        board(p, 'delivery_scope', **card, integration=False, release=False, reason='local text')
    proof(p, dict(first, attempt=0, run=0), 'integration', 'unaccepted', 409)
    a, b, c = [accept(p, card) for card in cards]
    check(p, 3, ['C1', 'C2', 'C3'])
    proof(p, a, 'verification', 'pre-integration', 409)
    proof(p, a, 'release', 'pre-check', 409)
    for patch in [dict(attempt=a['attempt'] + 1), dict(run=b['run']), dict(group=b['group']),
                  dict(card=c['card']), dict(digest='0'*64), dict(revision=2)]:
        proof(p, dict(a, **patch), 'integration', 'invalid', 409)
    proof(p, a, 'integration', 'unauthorized', 409, actor=20)
    req = request(p, 'board', 'delivery_evidence', **a, stage='integration',
                  reference='C1-integration', evidence='simulated integration')
    original = p.call('team', req)['result']['proof']
    assert p.call('team', req)['result'] == {'replay': True}
    p.call('team', dict(req, body=dict(req['body'], reference='different')), want=409)
    proof(p, a, 'verification', 'C1-check')
    proof(p, b, 'verification', 'C2-check')
    proof(p, b, 'verification', 'C2-duplicate', 409)
    check(p, 3, ['C1', 'C3'])
    proof(p, a, 'release', 'C1-pilot-release')
    proof(p, c, 'verification', 'C2-check', 409)
    proof(p, dict(c, revision=2), 'verification', 'wrong-version', 409)
    check(p, 3, ['C3'])
    for card in cards:
        board(p, 'close', 409, group=card['group'])
    print('PASS 三条只交两条，重复、串单、错版、缺验均不能误关')
    proof(p, c, 'verification', 'C3-check')
    row = check(p, 3, [])
    assert all(card['covered'] for card in row['cards'])
    check_advice(p, a['group'], 'close', '下一步？')
    for card in row['cards']:
        assert all(proof['valid'] and not proof['revoked']
                   and proof['sha256'] == sha256(proof['evidence'].encode()).hexdigest()
                   for proof in card['proofs'])
    board(p, 'close', group=a['group'])
    check_advice(p, a['group'], 'done', '下一步？')
    for other in (second, third):
        board(p, 'delivery_revoke', 409, **other, proof=original, reason='foreign evidence')
    board(p, 'delivery_revoke', 409, **first, proof=original, reason='')
    board(p, 'delivery_revoke', **first, proof=original, reason='invalid original integration')
    board(p, 'delivery_revoke', 409, **first, proof=original, reason='duplicate')
    assert p.call('team', req)['result'] == {'replay': True}
    affected = check(p, 3, ['C1'])['cards'][0]['proofs']
    assert len(affected) == 3 and affected[0]['revoked'] and not any(x['valid'] for x in affected)
    check_advice(p, a['group'], 'conflict', '下一步？')
    check_advice(p, b['group'], 'coverage', '下一步？')
    assert 'board' not in p.view(20)
    board(p, 'close', 409, group=b['group'])
    proof(p, a, 'integration', 'new-integration')
    proof(p, a, 'release', 'no-new-verification', 409)
    check(p, 3, ['C1'])
    proof(p, a, 'verification', 'new-verification')
    check(p, 3, ['C1'])
    proof(p, a, 'release', 'new-pilot-release')
    saved = check(p, 3, [])
    assert len(saved['cards'][0]['proofs']) == 6
    p.action('pause')
    state = p.status()
    p.action('stop')
    assert p.p.wait(20) == 0
    head = offline(p, p.exe)['head']
    snapshot = verify(p.path, head, offline_tip=True)
    assert snapshot['paused'] and not snapshot['pending'] and all(
        job['state'] == 'done' for job in state['items'])
    entries = json.loads((p.path / 'backups' / f'snapshot-{head}' / 'records').read_bytes())['entries']
    tips = []
    for _, raw in entries:
        changes = {(bucket, key): bytes(data) for bucket, key, data in json.loads(raw)}
        if ('office', 'delivery') in changes:
            assert 'serial_s79_stages' in json.loads(changes['office', 'v1'])
            document = json.loads(changes['office', 'delivery'])
            tips.append(changes['office', 'delivery_tip'].decode('ascii'))
            assert document['digest'] == tips[-1]
    assert len(set(tips)) == len(tips) == 12
    p.start()
    assert delivery(p) == saved
    p.action('resume')
    mutate(p, 'revise', id=1, revision=1, title=version['title'], need='revised scope',
           exclude=version['exclude'], criteria=version['criteria'], reason='version drift')
    stale = check(p, 3, ['C1', 'C2', 'C3'])
    assert stale['read_only'] and stale['conflict']
    board(p, 'close', 409, group=b['group'])
    proof(p, b, 'verification', 'stale-check', 409)
    assert len(calls(p)) == 12 and native(p.status())['pending'] is None
    p.action('stop')
    assert p.p.wait(20) == 0
    print('PASS 3/3 后撤据保留已关冲突与历史，重验后恢复，冷启保留，换版不继承')


if __name__ == '__main__':
    exe, fixture = (Path(path).resolve(strict=True) for path in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('须启用断言并使用 checks/s7_fixture.rs 的独立模拟执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    for scenario in (sparse, full):
        trial(exe, fixture, digest, scenario)
