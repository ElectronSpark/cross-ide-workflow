"""S7.7f. Reconcile an expired lease and a sealed launch in separate S7 pilots."""
import time


def expired(p):
    from __main__ import (calls, check_runs, grant, model, native, need, pool,
                          requires, scoped_budget, send, wait_for)

    p.action('new', title='In-flight expiry', detail='S7-A1')
    send(p, 'register', **pool('builder'))
    for phase in ('work', 'check', 'review'):
        requires(p, 1, need('builder'), phase=phase)
    later = grant(p, 'builder', [1], phases=['check', 'review'])
    until = int(time.time()) + 5
    work = grant(p, 'builder', [1], until=until)
    budget = scoped_budget(p, 3, groups=[1])

    # S7-A1 waits for release-first. Only its work permit expires, not the gateway.
    running = wait_for(p, lambda s: s['busy'] and bool(calls(p)), '制作占用逻辑池')
    run = running['items'][0]['run']
    first, = calls(p)
    assert first[:2] == (run, 'work')
    center = running['team']['resource_center']
    lease, = center['leases']
    assert (lease['job'], lease['run'], lease['phase'], lease['pool']) == (1, run, 'work', 'builder')
    assert lease['grant'] == work['id'] and lease['state'] == 'held' and lease['until'] == until
    assert next(g for g in center['grants'] if g['id'] == work['id'])['valid']
    assert native(running)['pending'] == run and native(running)['used'] == 1

    time.sleep(max(0, until - time.time()) + .2)
    center = model(p)
    assert not next(g for g in center['grants'] if g['id'] == work['id'])['valid']
    active, = center['leases']
    assert active['state'] == 'held' and center['pools'][0]['held'] == 1
    assert (active['run'], active['grant'], active['fence']) == (run, work['id'], lease['fence'])
    assert isinstance(center['recovery'], list)
    row, = [r for r in center['recovery'] if r['run'] == run]
    assert row['decision'] == 'reconcile'
    send(p, 'status', 409, pool='builder', generation=1, capacity=2,
         online=True, evidence='expiry does not release occupancy')
    assert p.call('team', budget)['result'] == {'replay': True}
    held = p.status()
    assert not held['issue'] and held['busy'] and held['items'][0]['run'] == run
    assert held['executor_seat'] == running['executor_seat']
    assert held['executor_seat']['state'] == 'held' and held['executor_seat']['run'] == run
    assert native(held)['pending'] == run and native(held)['used'] == 1
    assert native(held)['remaining'] == 2 and calls(p) == [first]

    (p.work / 'release-first').touch()
    final = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '过期后按原号收件与复核')
    check_runs(p, final, 1)
    assert native(final)['remaining'] == 0 and calls(p)[0] == first
    center = model(p)
    assert center['pools'][0]['held'] == 0 and len(center['leases']) == 3
    for operation, phase, _ in calls(p):
        row, = [entry for entry in center['leases'] if entry['run'] == operation]
        assert (row['job'], row['phase'], row['pool'], row['state']) == (1, phase, 'builder', 'released')
        assert row['grant'] == (work if phase == 'work' else later)['id']
        if phase == 'work':
            assert row['fence'] == lease['fence']
    print('F: expired in-flight permit held through reconciliation, three original leases released')


def sealed(p):
    from __main__ import calls, model, native, need, requires, scoped_budget
    from s7_native import approval

    (p.work / 'release-first').touch()
    p.action('new', title='Retry-only pool missing', detail='S7-A1')
    requires(p, 1, need('retry-pool', when='retry'))
    before = approval(p, 0, 1)
    contract, = model(p)['dependencies']['current']
    assert contract['ready'] and contract['parts'][0]['skipped'] and not contract['selected']

    # As in s7_native.interrupted, fail directory creation before the wrapper starts.
    first = before['serial'] + 1
    path = p.path / 'runs' / str(first)
    path.mkdir()
    budget = scoped_budget(p, 4, groups=[1], retry_unstarted=True)
    # wait_for and quiet reject this intentional blocked, charged-but-unstarted case.
    deadline = time.monotonic() + 15
    while True:
        state = p.status()
        assert not state['issue'] and not calls(p) and native(state)['used'] <= 1
        if state['items'][0]['state'] == 'blocked':
            break
        if time.monotonic() >= deadline:
            raise TimeoutError('未启动封存后未按重试资源缺口阻断')
        time.sleep(.08)

    job, = state['items']
    assert (job['id'], job['attempt'], job['run'], job['phase']) == (1, 1, first, 'work')
    assert state['scheduler']['state'] == 'blocked' and not state['busy']
    assert (path / 'started').read_bytes() == b'sealed' and not (path / 'result.json').exists()
    gate = native(state)
    assert gate['used'] == 1 and gate['pending'] is None and not gate['enabled']
    seat = state['executor_seat']
    assert seat['state'] == 'free' and seat['run'] is None and seat['fence'] == 1
    center = model(p)
    assert not center['leases'] and not center['pools']
    missing, = center['dependencies']['reverse']['retry-pool']
    assert missing['job'] == 1 and missing['phase'] == 'work' and missing['status'] == 'unregistered'

    assert p.call('team', budget)['result'] == {'replay': True}
    time.sleep(1.2)
    final = p.status()
    assert not final['issue'] and not final['busy'] and final['items'] == [job]
    assert native(final) == gate and final['executor_seat'] == seat
    assert not final['team']['resource_center']['leases'] and not calls(p)
    assert list((p.path / 'runs').iterdir()) == [path] and not (path / 'result.json').exists()
    print('F: sealed launch, missing retry pool blocked replacement, one charge and no process')
