"""S7.8b original work leases. python -I -B -X utf8 checks/s78_lease.py EXE FIXTURE_EXE"""
from hashlib import sha256
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s7_native import MARKER, calls, native, quiet, scoped_budget, trial, wait_for
from s77 import grant, model, need, pool, requires, send


def stages(center):
    return {(r['job'], r['phase']): r for r in center['dependencies']['current']}


def statuses(row):
    return {r['pool']: r['status'] for part in row['parts'] for r in part['candidates']}


def exercise(p):
    p.action('new', title='Conditional work', detail='S7-A1')
    p.action('new', title='Contender', detail='S7-A2')
    for name in ('common', 'first', 'retry'):
        send(p, 'register', **pool(name))
    conditional = (need('first', when='first'), need('retry', when='retry'))
    requires(p, 1, need('common'))
    requires(p, 1, need('common'), *conditional, version=1)
    requires(p, 1, *conditional, phase='check')
    requires(p, 2, need('common'))
    common = grant(p, 'common', [1, 2])['id']
    scoped_budget(p, 6, groups=[1])
    release = p.work / 'release-first'
    for attempt, active, skipped in ((1, 'first', 'retry'), (2, 'retry', 'first')):
        prior = 3 * (attempt - 1)
        waiting = quiet(p, prior)
        center = waiting['team']['resource_center']
        work = stages(center)[1, 'work']
        assert (work['mode'], work['run'], work['attempt']) == ('forecast', None, attempt)
        assert statuses(work) == {'common': 'ready', active: 'permission', skipped: 'skipped'}
        assert not work['ready'] and not work['selected']
        assert native(waiting)['remaining'] == 6 - prior
        assert len(center['leases']) == prior and all(r['held'] == 0 for r in center['pools'])
        assert stages(center)[2, 'work']['ready']

        permit = grant(p, active, [1], phases=['work', 'check'])['id']
        state = wait_for(p, lambda s: s['busy'] and len(calls(p)) == prior + 1,
                         f'work attempt {attempt}')
        job, contender = state['items']
        run = job['run']
        assert (job['state'], job['attempt']) == ('running', attempt)
        assert run == native(state)['pending'] == state['executor_seat']['run']
        assert native(state)['used'] == prior + 1 and calls(p)[-1][:2] == (run, 'work')
        assert contender['run'] == contender['attempt'] == 0
        center = state['team']['resource_center']
        rows = stages(center)
        work = rows[1, 'work']
        assert (work['mode'], work['run'], work['attempt'], work['version']) == ('held', run, attempt, 2)
        assert work['ready'] and statuses(work) == {'common': 'held', active: 'held', skipped: 'skipped'}
        assert [part['when'] for part in work['parts'] if part['skipped']] == [skipped]
        assert skipped not in center['dependencies']['reverse']
        assert {r['name']: r['free'] for r in center['pools']} == {'common': 0, active: 0, skipped: 1}
        assert statuses(rows[2, 'work']) == {'common': 'busy'} and not rows[2, 'work']['selected']
        assert [(r['job'], r['status']) for r in center['dependencies']['reverse']['common']] == [
            (1, 'held'), (2, 'busy')]
        future = rows[1, 'check']
        assert (future['mode'], future['run'], future['attempt']) == ('forecast', None, attempt)
        assert statuses(future) == {active: 'busy', skipped: 'skipped'}
        held = [r for r in center['leases'] if r['state'] == 'held']
        assert len(held) == len(work['selected']) == 2
        assert {r['pool']: r['grant'] for r in held} == {'common': common, active: permit}
        assert all((r['job'], r['phase'], r['run'], r['attempt'], r['version']) ==
                   (1, 'work', run, attempt, 2) for r in held)
        assert [(r['pool'], r['grant'], r['fence']) for r in held] == [
            (r['pool'], r['grant'], r['fence']) for r in work['selected']]

        # Revocation and a newer grant cannot move the original work reservation.
        send(p, 'revoke', id=permit, reason='stop new work')
        replacement = grant(p, active, [1], phases=['work', 'check'])['id']
        after = model(p)
        assert after['leases'] == center['leases'] and stages(after)[1, 'work'] == work
        assert len(calls(p)) == prior + 1
        release.touch()
        done = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'original review')
        history = done['team']['resource_center']['leases']
        assert len(history) == prior + 3 and all(r['state'] == 'released' for r in history)
        check = history[-1]
        assert (check['phase'], check['run'], check['attempt'], check['pool'], check['grant']) == (
            'check', calls(p)[prior + 1][0], attempt, active, replacement)
        decision = dict(id=1, attempt=attempt, run=done['items'][0]['run'])
        if attempt == 1:
            release.unlink()
            p.action('return', **decision, reason='fixture revision')
        else:
            p.action('accept', **decision)

    free = quiet(p, 6)
    assert free['items'][0]['state'] == 'done' and native(free)['remaining'] == 0
    assert stages(free['team']['resource_center'])[2, 'work']['ready']
    scoped_budget(p, 3, groups=[2])
    final = wait_for(p, lambda s: s['items'][1]['state'] == 'acceptance', 'contender')
    leases = final['team']['resource_center']['leases']
    assert len(leases) == 7 and [r['fence'] for r in leases] == list(range(1, 8))
    assert (leases[-1]['job'], leases[-1]['run'], leases[-1]['pool'], leases[-1]['state']) == (
        2, calls(p)[6][0], 'common', 'released')
    assert [phase for _, phase, _ in calls(p)] == ['work', 'check', 'review'] * 3
    assert len({run for run, _, _ in calls(p)}) == native(final)['used'] == 9
    print('S78B: first and retry each held two pools, skipped one. No partial lease. Contender resumed.')


if __name__ == '__main__':
    exe, fixture = (Path(s).resolve(strict=True) for s in sys.argv[1:])
    if not __debug__ or exe == fixture or MARKER.encode('ascii') not in fixture.read_bytes():
        raise SystemExit('Requires checks/s7_fixture.rs and assertions')
    digest = sha256(exe.read_bytes()).hexdigest()
    print('host', digest, 'fixture', sha256(fixture.read_bytes()).hexdigest())
    trial(exe, fixture, digest, exercise)
