"""S7.7h. Synthetic fault reports and independent verification in an S7 pilot."""


def maintenance(p):
    from __main__ import (calls, check_runs, grant, model, native, need, requires,
                          scoped_budget, send, wait_for)
    from s7_native import quiet
    from s77_wake import _queued

    for actor in (4, 5):
        p.team(1, 'inbox_role', role=actor, active=True, groups=['maintenance'])
        p.issue(actor)
    spec = dict(name='build', capacity=1, unit='slot', revision=1, evidence='fixture inventory')
    send(p, 'discover', 409, actor=4, **spec)
    send(p, 'discover', **spec)
    assert not model(p)['pools']
    send(p, 'adopt', id=1, reason='isolated logical builder')
    resource, = model(p)['pools']
    assert resource['name'] == 'build' and resource['mode'] == 'logical' and resource['online']

    p.action('new', title='One', detail='S7-A1')
    p.action('new', title='Two', detail='S7-A2')
    for job in (1, 2):
        requires(p, job, need('build'))
    grant(p, 'build', [1, 2])

    def fault(cause, note):
        send(p, 'fault', pool='build', generation=1, cause=cause, evidence=note)

    tickets = {}

    def repair(number, note):
        tickets[number] = send(p, 'repair', id=number, verifier=4, evidence=note)['ticket']

    def verify(number, passed, note, actor=4, want=200):
        send(p, 'verify_repair', want, actor=actor, id=number, ticket=tickets[number],
             passed=passed, evidence=note)

    def no_launch():
        state = quiet(p, 0)
        assert native(state)['groups'] == [1] and native(state)['remaining'] == 3
        for job in state['items']:
            _queued(job)
        center = state['team']['resource_center']
        assert not center['pools'][0]['online'] and not center['leases']

    fault('lost', 'first report')
    fault('lost', 'same outage from another job')
    fault('drift', 'separate problem')
    reports = model(p)['incidents']
    assert len(reports) == 2 and {r['id'] for r in reports} == {1, 2}
    assert reports[0]['key'] != reports[1]['key']
    assert all(r['state'] == 'open' and sorted(r['jobs']) == [1, 2] for r in reports)
    scoped_budget(p, 3, groups=[1])
    no_launch()

    repair(1, 'first attempted repair')
    assert [i['id'] for i in p.view(4)['repair_checks']]==[1] and 'repair_checks' not in p.view(5)
    verify(1, True, 'self approval', actor=1, want=409)
    verify(1, True, 'wrong verifier', actor=5, want=409)
    verify(1, False, 'still unavailable')
    repair(1, 'second repair')
    verify(1, True, 'independently restored')
    send(p, 'status', 409, pool='build', generation=1, capacity=1,
         online=True, evidence='cannot bypass second incident')
    repair(2, 'restored expected configuration')
    no_launch()
    verify(2, True, 'verified original configuration')

    running = wait_for(p, lambda s: s['busy'] and bool(calls(p)), '两项独验通过后启动原单')
    first, second = running['items']
    _queued(second)
    assert first['id'] == 1 and first['state'] == 'running'
    assert first['run'] == native(running)['pending'] == running['executor_seat']['run']
    center = running['team']['resource_center']
    assert center['pools'][0]['online'] and center['pools'][0]['held'] == 1
    lease, = center['leases']
    assert (lease['job'], lease['run'], lease['state']) == (1, first['run'], 'held')
    (p.work / 'release-first').touch()
    final = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '原单自检和独验')
    check_runs(p, final, 1)
    _queued(final['items'][1])
    assert native(final)['remaining'] == 0
    center = model(p)
    assert center['leases'][0]['state'] == 'released' and center['pools'][0]['held'] == 0
    old = {r['id']: r for r in center['incidents']}
    assert set(old) == {1, 2}
    fault('lost', 'outage recurred after successful verification')
    center = model(p)
    records = {r['id']: r for r in center['incidents']}
    assert len(center['incidents']) == 3 and old == {i: records[i] for i in old}
    new, = [r for i, r in records.items() if i not in old]
    assert new['state'] == 'open' and not center['pools'][0]['online']
    assert len(calls(p)) == 3
    print('H: same cause merged, two independent repairs verified, recurrence opened a new incident')
