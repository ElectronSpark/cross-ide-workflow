"""S7.7g. Run each ordering scenario in a fresh, isolated S7 pilot."""
import json


def _targets(p):
    (p.work / 'release-first').touch()
    p.action('new', title='First target', detail='S7-A1')
    p.action('new', title='Second target', detail='S7-A2')
    assert [(j['id'], j['group']) for j in p.status()['items']] == [(1, 1), (2, 2)]


def _queue(p):
    from __main__ import model

    rows = model(p)['queue']
    assert len(rows) == 2
    return {r['job']: (r['base'], r['effective'], r['after']) for r in rows}


def _second_then_first(p):
    from __main__ import calls, native, scoped_budget, wait_for
    from s7_native import quiet
    from s77_wake import _accept, _queued, _without_client

    assert not calls(p) and native(p.status())['used'] == 0
    scoped_budget(p, 6, groups=[1, 2])
    for offset, job_id in ((0, 2), (3, 1)):
        count = offset + 3
        _without_client(p, count)
        wait_for(p, lambda s: s['items'][job_id - 1]['state'] == 'acceptance',
                 f'等待原单 #{job_id} 交回')
        state = quiet(p, count)
        assert native(state)['groups'] == [1, 2] and native(state)['remaining'] == 6 - count
        assert state['scheduler']['item'] == job_id and state['scheduler']['state'] == 'acceptance'
        if job_id == 2:
            _queued(state['items'][0])
        else:
            assert state['items'][1]['state'] == 'done'

        job = state['items'][job_id - 1]
        assert job['id'] == job['group'] == job_id
        assert job['candidate'] == f'candidate-S7-A{job_id}'
        assert job['review'] == f'PASS\nverified-S7-A{job_id}'
        rows = calls(p)[offset:count]
        assert [phase for _, phase, _ in rows] == ['work', 'check', 'review']
        assert rows[0][2] == job['author'] and rows[1][2] == rows[2][2] == job['reviewer']
        assert rows[2][0] == job['run']
        for run, _, thread in rows:
            path = p.path / 'runs' / str(run)
            result = json.loads((path / 'result.json').read_text(encoding='utf8'))
            assert (path / 'started').is_file() and not result['fault']
            assert result['run'] == run and result['thread'] == thread
        _accept(p, job)

    final = quiet(p, 6)
    runs = [run for run, _, _ in calls(p)]
    assert runs == sorted(set(runs)) and native(final)['remaining'] == 0
    assert final['scheduler']['state'] == 'idle' and all(j['state'] == 'done' for j in final['items'])
    assert len({j[k] for j in final['items'] for k in ('author', 'reviewer')}) == 4
    goals = final['team']['board']['goals']
    assert len(goals) == 2 and all(g['integrated'] and not g['missing'] for g in goals)


def priority(p):
    from __main__ import send

    _targets(p)
    before = _queue(p)
    send(p, 'rank', 409, job=2, priority=0, urgent=False, reason='missing emergency approval')
    assert _queue(p) == before
    send(p, 'rank', job=2, priority=1, urgent=False, reason='earlier deadline')
    assert _queue(p) == {1: (2, 2, []), 2: (1, 1, [])}
    _second_then_first(p)
    print('G: unauthorized P0 rejected, P1 delivered first, original P2 resumed after acceptance')


def dependencies(p):
    from __main__ import send

    _targets(p)
    send(p, 'depend', job=1, after=[2], reason='target 1 needs the accepted result of target 2')
    before = _queue(p)
    assert before == {1: (2, 2, [2]), 2: (2, 2, [])}
    send(p, 'depend', 409, job=2, after=[1], reason='cycle')
    assert _queue(p) == before
    send(p, 'rank', job=1, priority=1, urgent=False, reason='dependent deadline')
    assert _queue(p) == {1: (1, 1, [2]), 2: (2, 1, [])}
    _second_then_first(p)
    print('G: cycle rejected, prerequisite inherited P1 without a base change, both delivered')
