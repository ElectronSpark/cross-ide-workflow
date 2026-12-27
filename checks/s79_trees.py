"""#69. Isolated HTTP projections over synthetic, permission-scoped filters only.
python -I -B -u -X utf8 checks/s79_trees.py EXE S7_FIXTURE_EXE
"""
from hashlib import sha256
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4b_web import request
from s7_native import MARKER, calls, trial
from s77 import grant, need, pool, requires, send
from s79_delivery import board, create, proof, single


def read(p, kind='job', *, area='relations', actor=1, want=200, **query):
    payload = dict(area=area, body=dict(schema=1, kind=kind, **query))
    return p.call('team', payload, actor=actor, want=want).get('result')


def validate(result):
    tree = result['tree']
    nodes = {row['key']: row for row in tree['nodes']}
    assert len(nodes) == len(tree['nodes'])
    for row in nodes.values():
        if row['kind'] == 'reference':
            assert nodes[row['target']]['kind'] != 'reference'
        chain = set()
        cursor = row
        while cursor['parent']:
            assert cursor['key'] not in chain
            chain.add(cursor['key'])
            cursor = nodes[cursor['parent']]
            assert cursor['kind'] != 'reference'
        assert cursor['kind'] == 'project'
    ids = [n['id'] for n in nodes.values() if n['kind'] == result['kind']]
    assert ids == [r['id'] for r in result['rows']]
    assert len(ids) == result['total'] == len(set(ids))
    return nodes


def setup(p):
    """Two milestones share a single job. A second job has no milestone."""
    p.request_timeout = 90
    state = p.status()
    assert state['mode'] == 'pilot' and not state['items']
    for label in ('S7-A2', 'S7-B1'):
        p.action('new', title=label, detail=label)
    for code in ('S7B', 'S7A'):
        p.call('team', request(p, 'portfolio', 'attach', plan=code, group=1, reason='synthetic'))
    p.team(1, 'link', **{'from': 1, 'to': 2}, kind='related', reason='synthetic')
    send(p, 'register', **pool('builders', 4, aliases=['compile', 'pack', 'sk-alias']))
    send(p, 'register', **pool('slow', 3, online=False))
    send(p, 'register', **dict(pool('store', 10), unit='gb'))
    grant(p, 'compile', [1, 2], units=2)
    requires(p, 1, need('pack'))
    return p.status()


def exercise(p):
    setup(p)
    send(p, 'register', **pool('sk-hidden', 900, aliases=['hidden-branch']))
    p.action('new', title='password=synthetic', detail='sensitive title')
    p.issue(2)
    start = p.status()
    for kind in ('job', 'resource'):
        read(p, kind, actor=2, want=409)
        read(p, kind, want=409, actor_override=1)
        query = dict(columns=['id'], sort=[dict(field='id', desc=True)], limit=1)
        first = read(p, kind, area='filter', **query)
        assert first['next'] and first['total'] == 3
        read(p, kind, want=409, cursor=first['next'], **query)
        flat = read(p, kind, area='filter', **dict(query, limit=20))
        result = read(p, kind, watermark=first['watermark'], **query)
        assert result['version'] == flat['version'] and result['rows'] == flat['rows']
        assert result['watermark'] == first['watermark'] and not result['next']
        for marker in ('password=', 'sk-alias', 'sk-hidden', 'hidden-branch'):
            assert marker not in json.dumps(result)
        nodes = validate(result)
        if kind == 'job':
            assert nodes['goal:1']['parent'] == 'plan:S7A'
            assert nodes['goal:2']['parent'] == 'unassigned'
            assert any(r.get('target') == 'goal:1' and r['parent'] == 'plan:S7B' for r in nodes.values())
            assert any(r.get('target') == 'job:1' and r['parent'] == 'job:2' for r in nodes.values())
            assert result['tree']['summary']['legacy'] == 3
        else:
            units = result['tree']['summary']['units']
            assert units['slot'] == dict(capacity=7, free=4, held=0, unknown=0)
            assert units['gb'] == dict(capacity=10, free=10, held=0, unknown=0)
            assert sum(n.get('target') == 'resource:builders' for n in nodes.values()) == 2
            assert nodes['resource:builders']['grants'][0]['jobs'] == [1, 2]
            assert nodes['resource:builders']['demand'] == [1]
    read(p, 'inbox', want=409)
    subset = read(p, filter=dict(field='id', op='eq', value=1), focus=1)
    assert subset['tree']['path'] == ['project', 'plan:S7A', 'goal:1', 'legacy:1', 'job:1']
    assert len(validate(subset)) == 7
    for hidden in ('S7-B1', 'goal:2', 'job:2', 'unassigned'):
        assert hidden not in json.dumps(subset['tree'])
    blank = read(p, filter=dict(field='id', op='eq', value=99))
    assert not validate(blank) and not blank['tree']['path']
    read(p, want=409, focus=99)
    read(p, want=409, focus='1')
    read(p, 'resource', want=409, focus=1)
    read(p, 'resource', want=409, focus='sk-hidden')
    read(p, 'resource', want=409, focus='compile')
    read(p, want=409, filter=dict(field='id', op='eq', value=1), focus=2)
    state = p.status()
    for key in ('revision', 'items', 'serial', 'scheduler'):
        assert start[key] == state[key]
    assert not calls(p)
    p.team(1, 'move', id=1, version=1, column='hold')
    read(p, want=409, watermark=subset['watermark'])
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 原号和水位、多个清单、双向引用、别名、容量、受限岗位及空结果')


def clauses(p):
    version, receipt = single(p, count=4)
    create(p, version, 2)
    fields = {k: v for k, v in receipt.items() if k not in ('attempt', 'run')}
    board(p, 'delivery_scope', **fields, integration=False, release=False, reason='offline')
    original = proof(p, receipt, 'verification', 'isolated-check')['proof']
    result = read(p)
    nodes = validate(result)
    assert result['tree']['summary'] == dict(expected=4, covered=1, legacy=1, signed=1)
    assert sum(r['kind'] == 'clause' for r in nodes.values()) == 4
    card = nodes[nodes['job:2']['parent']]
    assert card['signed'] and card['joint'] and card['verification'] == 'recorded'
    assert card['integration'] == card['release'] == 'not_applicable'
    assert not nodes['clause:D1-v1-C4']['created']
    board(p, 'delivery_revoke', **fields, proof=original, reason='synthetic withdrawal')
    fresh = read(p)
    assert fresh['tree']['summary']['covered'] == 0
    assert fresh['tree']['summary']['expected'] == 4
    assert len(calls(p)) == 6
    p.action('stop')
    assert p.p.wait(90) == 0
    print('PASS 旧签收与本版条款分计、跨目标只计一次、漏项保留、撤证后回落')


if __name__ == '__main__':
    exe, fixture = (Path(path).resolve(strict=True) for path in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('须启用断言并使用独立编译的合成执行器')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    for scenario in (exercise, clauses):
        trial(exe, fixture, digest, scenario)
