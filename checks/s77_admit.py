"""S7.7d admission and release on the isolated S7 executor."""


def admission(p):
    from __main__ import (calls, check_runs, grant, model, native, need, pool,
                          requires, scoped_budget, send, wait_for)
    from s7_native import quiet

    phases = ['work', 'check', 'review']
    p.action('new', title='Two-pool admission', detail='S7-A1')
    send(p, 'register', **pool('builder', 2))
    send(p, 'register', **pool('device'))
    for phase in phases:
        requires(p, 1, need('builder', units=2), dict(need('device'), exclusive=True),
                 phase=phase)
    build = grant(p, 'builder', [1], phases=phases, units=2)
    scoped_budget(p, 3, groups=[1])

    # A valid gateway and the first grant alone must not reserve anything.
    waiting = quiet(p, 0)
    job, = waiting['items']
    assert job['state'] == 'queued' and job['run'] == job['attempt'] == job['task'] == 0
    assert native(waiting)['remaining'] == 3 and not calls(p)
    center = model(p)
    assert not center['leases'] and all(r['held'] == 0 for r in center['pools'])
    assert all(not r['ready'] and not r['selected'] for r in center['dependencies']['current'])

    device = grant(p, 'device', [1], phases=phases)
    running = wait_for(p, lambda s: s['busy'] and (p.work / 'fixture.calls').is_file(),
                       '补齐第二池权限后自动实领')
    job, = running['items']
    run = job['run']
    gate = native(running)
    assert job['id'] == 1 and job['attempt'] == 1 and job['state'] == 'running'
    assert run == running['executor_seat']['run'] == gate['pending']
    assert running['executor_seat']['state'] == 'held'
    assert gate['used'] == 1 and gate['remaining'] == 2
    assert [(n, phase) for n, phase, _ in calls(p)] == [(run, 'work')]

    def verify_pair(rows, operation, phase, state):
        assert len(rows) == 2
        assert {(r['pool'], r['grant'], r['units'], r['exclusive']) for r in rows} == {
            ('builder', build['id'], 2, False), ('device', device['id'], 1, True)}
        for row in rows:
            assert (row['job'], row['run'], row['phase'], row['state']) == (1, operation, phase, state)
            assert row['generation'] == row['version'] == row['attempt'] == 1
            assert row['fence'] > 0 and row['until'] > 0

    original = model(p)['leases']
    fences = [r['fence'] for r in original]
    extension = max(r['until'] for r in original)+60
    send(p,'renew',409,run=run,fences=fences[::-1],until=extension)
    send(p,'renew',409,run=run,fences=fences,until=extension+600)
    send(p,'renew',run=run,fences=fences,until=extension)
    held = model(p)
    assert held['leases']==[dict(row,until=extension) for row in original]
    verify_pair(held['leases'], run, 'work', 'held')
    assert {r['name']: r['held'] for r in held['pools']} == {'builder': 2, 'device': 1}
    send(p, 'status', 409, pool='device', generation=1, capacity=2,
         online=True, evidence='resize while occupied')
    after = model(p)
    assert after['pools'] == held['pools'] and after['leases'] == held['leases']
    assert native(p.status()) == gate

    (p.work / 'release-first').touch()
    final = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '三阶段回收')
    check_runs(p, final, 1)
    assert native(final)['remaining'] == 0
    center = model(p)
    assert all(r['held'] == 0 for r in center['pools'])
    leases = center['leases']
    assert len(leases) == 6
    for operation, phase, _ in calls(p):
        verify_pair([r for r in leases if r['run'] == operation], operation, phase, 'released')
    assert {(r['pool'], r['fence']) for r in leases if r['run'] == run} == {
        (r['pool'], r['fence']) for r in held['leases']}
    send(p, 'status', pool='device', generation=1, capacity=2,
         online=True, evidence='resize after release')
    assert model(p)['leases'] == leases and len(calls(p)) == 3
    print('D: two-pool admission, occupied resize rejected, three original runs released')
