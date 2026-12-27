"""S7.9 #48. Isolated HTTP checks with a disposable pilot and synthetic executor only.
python -I -B -X utf8 checks/s79_implementation.py EXE S7_FIXTURE_EXE
"""
from hashlib import sha256
import json
from pathlib import Path
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, native, scoped_budget, trial, wait_for
from s75 import designs, mutate


def current(p):
    return designs(p)[0]['versions'][-1]


def signed(p, count=4):
    """Create one synthetic, accepted design. Leave all implementation cards unapproved."""
    assert 1 <= count <= 20 and not p.status()['items'] and not designs(p)
    keys = [f'C{i + 1}' for i in range(count)]
    sample = dict(options=[dict(name=key, approach='candidate-S7-A2', tradeoffs='time',
                                interfaces='local', prototype='isolated') for key in ('Alpha', 'Beta')],
                  chosen='Beta', recommendation='cost', risks='migration',
                  steps=[dict(clause=key, work=f'S7-A2 draft {key}\n- retain exactly one job',
                              test=f'probe {key}', expected='verified', evidence='local record')
                         for key in reversed(keys)])
    path = p.work / 'design-sample'
    path.write_text(json.dumps(json.dumps(sample))[1:-1], encoding='ascii')
    mutate(p, 'create', source='synthetic/implementation', title='S7-A2', need='offline only',
           exclude='external\n- no dispatch', criteria='\n'.join(f'{k} | check {k}' for k in keys))
    ref = dict(id=1, revision=1)
    mutate(p, 'request', **ref)
    scoped_budget(p, 3, groups=[1])
    job, = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'design verdict')['items']
    assert job['review'].startswith('PASS') and job['author'] != job['reviewer']
    p.action('accept', id=job['id'], run=job['run'], attempt=job['attempt'])
    path.write_text('candidate-S7-A2', encoding='ascii')
    mutate(p, 'import', job=1, **ref)
    digest = current(p)['proposal']['candidate_digest']
    card = dict(card='D1-v1-C1', reason='single card', until=int(time.time()) + 300)
    mutate(p, 'implement_approve', digest=digest, want=409, **card, **ref)
    mutate(p, 'freeze', job=1, option='Beta', digest=digest, reason='cost',
           resolution='none outstanding', clear=True, **ref)
    v = current(p)
    assert len(v['implementation']['cards']) == count
    assert all(c['state'] == 'unplanned' and c['group'] is None for c in v['implementation']['cards'])
    assert p.status()['team']['design']['pending_implementation'] == 0
    digest = v['baseline']['digest']
    mutate(p, 'implement_approve', digest=digest, want=409, **card, **ref)
    mutate(p, 'generate', digest=digest, **ref)
    v = current(p)
    assert v['implementation']['digest'] == digest and v['implementation']['job'] == 1
    assert [c['clause'] for c in v['implementation']['cards']] == keys
    assert all(c['state'] == 'awaiting_approval' and c['summary'] == 'decision'
               and not c['history'] for c in v['implementation']['cards'])
    assert p.status()['team']['design']['pending_implementation'] == count
    assert len(calls(p)) == 3
    return v


def reference(version, index):
    return dict(id=version['implementation']['id'], revision=version['revision'],
                digest=version['baseline']['digest'], card=version['plan']['cards'][index]['id'])


def create_group(p, version, index):
    ref = reference(version, index)
    approval = mutate(p, 'implement_approve', reason='offline trial',
                      until=int(time.time()) + 300, **ref)['result']['approval']
    created = mutate(p, 'implement_create', approval=approval, **ref)['result']
    assert created['approval'] == approval and not created['unchanged']
    return created['group']


def exercise(p):
    v = signed(p)
    initial = p.status()
    assert not any(r['active'] and r['kind'] == 'dispatch'
                   for r in initial['team']['command_center']['requests'])
    ref, other = reference(v, 0), reference(v, 1)
    original = dict(id=1, revision=1, digest=ref['digest'])
    edited = dict(title=v['title'], need=v['need'], exclude=v['exclude'],
                  criteria=v['criteria'].replace('check C3', 'preview only'), reason='review C3')
    mutate(p, 'impact', **original, **edited)
    preview = current(p)
    assert preview['plan'] == v['plan'] and preview['implementation'] == v['implementation']
    assert preview['changes'][0]['rows'][2]['kind'] == 'changed'
    assert preview['baseline'] == v['baseline'] and preview['criteria'] == v['criteria']
    print('PASS four unapproved drafts, zero active dispatch requests, C3 remains a preview')

    def authorize(target, *, seconds=300):
        result = mutate(p, 'implement_approve', **target, reason='one card only',
                        until=int(time.time()) + seconds)['result']
        assert not result['unchanged'] and result['group'] is None
        return result['approval']

    p.issue(20)
    assert 'design' not in p.view(20)
    valid = dict(ref, reason='approval', until=int(time.time()) + 300)
    start = p.status()['revision']
    mutate(p, 'implement_approve', actor=20, want=409, **valid)
    mutate(p, 'implement_create', approval=1, want=409, **ref)
    for patch in [dict(digest=v['digest']), dict(revision=2), dict(card='D1-v1-C5'),
                  dict(reason=' '), dict(until=int(time.time())), dict(until='later'),
                  dict(approval=1), dict(actor_override=1), dict(groups=[1])]:
        mutate(p, 'implement_approve', want=409, **dict(valid, **patch))
    assert p.status()['revision'] == start
    p.action('pause')
    mutate(p, 'implement_approve', want=409, **valid)
    p.action('resume')
    first = authorize(ref)
    mutate(p, 'implement_approve', want=409, **valid)
    mutate(p, 'implement_create', approval=first, want=409, **other)
    mutate(p, 'implement_create', approval=first, want=409, **dict(ref, digest=v['digest']))
    mutate(p, 'implement_create', approval=first, actor=20, want=409, **ref)
    p.action('pause')
    mutate(p, 'implement_create', approval=first, want=409, **ref)
    mutate(p, 'implement_revoke', approval=first, reason='withdraw', **ref)
    p.action('resume')
    mutate(p, 'implement_create', approval=first, want=409, **ref)
    assert current(p)['implementation']['cards'][0]['state'] == 'revoked'
    assert p.status()['team']['design']['pending_implementation'] == 4

    short = authorize(other, seconds=3)
    until = current(p)['implementation']['cards'][1]['until']
    time.sleep(max(0, until - time.time()) + .1)
    mutate(p, 'implement_create', approval=short, want=409, **other)
    assert current(p)['implementation']['cards'][1]['state'] == 'expired'
    assert p.status()['items'] == initial['items']
    print('PASS controller, exact version, stop, withdrawal, cross-card substitution and expiry')

    approval = authorize(ref)
    assert approval > short > first
    mutate(p, 'implement_create', approval=first, want=409, **ref)
    mutate(p, 'implement_revoke', reason='obsolete', approval=first, want=409, **ref)
    before = p.status()
    assert before['team']['design']['pending_implementation'] == 3
    create = request(p, 'design', 'implement_create', approval=approval, **ref)
    reply = p.call('team', create)['result']
    group = reply['group']
    assert not reply['unchanged'] and group == 2 and reply['approval'] == approval
    assert p.call('team', create)['result'] == {'replay': True}
    after = p.status()
    job = after['items'][-1]
    assert len(after['items']) == 2 and job['group'] == job['id'] == group
    assert job['state'] == 'queued' and job['attempt'] == job['run'] == 0
    payload = json.loads(job['detail'].splitlines()[1])
    assert payload['exclude'] == v['exclude'] and payload['baseline'] == ref['digest']
    for key in ('work', 'test', 'expected', 'criterion', 'check_id', 'clause', 'evidence'):
        assert payload[key] == v['plan']['cards'][0][key]
    assert native(after)['version'] == native(before)['version']
    assert native(after)['used'] == 3 and native(after)['pending'] is None
    assert native(after)['enabled'] is False and len(calls(p)) == 3
    head = after['revision']
    retry = mutate(p, 'implement_create', approval=approval, **ref)['result']
    assert retry == dict(reply, unchanged=True)
    mutate(p, 'implement_revoke', approval=approval, reason='too late', want=409, **ref)
    assert mutate(p, 'generate', **original)['result']['unchanged']
    assert p.status()['revision'] == head
    done = current(p)
    card = done['implementation']['cards'][0]
    withdrawn, created = card['history']
    assert card['group'] == group and card['state'] == 'created' and card['summary'] == 'linked'
    assert withdrawn['approval'] == first and withdrawn['revoked']['reason'] == 'withdraw'
    assert created['approval'] == approval and created['created']['group'] == group
    assert created['card_digest'] == card['card_digest'] and created['digest'] == ref['digest']
    assert done['plan'] == v['plan'] and done['baseline'] == v['baseline']
    assert done['changes'] == preview['changes']
    print('PASS one original group, no split or grant, exact replay, unchanged plan and audit')

    p.action('stop')
    assert p.p.wait(15) == 0
    p.start()
    assert current(p) == done
    assert mutate(p, 'implement_create', approval=approval, **ref)['result'] == retry
    unspent = authorize(other)
    mutate(p, 'implement_create', approval=short, want=409, **other)
    mutate(p, 'revise', id=1, revision=1, **edited)
    mutate(p, 'implement_create', approval=unspent, want=409, **other)
    mutate(p, 'implement_approve', want=409, **valid)
    mutate(p, 'implement_create', approval=unspent, want=409, **dict(other, revision=2))
    old, new = designs(p)[0]['versions']
    assert old['implementation']['read_only'] and old['implementation']['cards'][0]['group'] == group
    assert all(c['state'] == 'stale' for c in old['implementation']['cards'])
    assert 'implementation' not in new and 'plan' not in new
    assert p.status()['team']['design']['pending_implementation'] == 0
    assert p.status()['items'] == after['items'] and len(calls(p)) == 3
    print('PASS cold reopen, original group retained, unused approvals do not follow a revision')


if __name__ == '__main__':
    exe, fixture = (Path(v).resolve(strict=True) for v in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Only a dedicated synthetic S7 fixture is permitted')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    trial(exe, fixture, digest, exercise)
