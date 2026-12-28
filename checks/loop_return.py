"""A routine job outside the active manual Sprint must survive a review RETURN.

python -I -B -X utf8 checks/loop_return.py EXE S7_FIXTURE_EXE COORDINATOR_EXE
"""
from hashlib import sha256
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from resident_pilot import watch
from s7_native import MARKER, calls, native, trial


def exercise(p, binary):
    assert p.port != 17836 and p.status()['mode'] == 'pilot'
    p.action('new', title='S7-B1', detail='S7-B1', routine='complex')
    first, = p.status()['items']

    def prepare(d, policy):
        policy['jobs'].append(dict(id=1, group=1, complexity='complex', paid=False,
            fingerprint=sha256(b'S7-B1\nS7-B1').hexdigest(), accept='manual',
            text_only=True, brief=first['plan']['brief'], required=['S7-B1']))
        policy['batches'].append(dict(name='manual', goal='external check', jobs=[1]))

    def probe(until, d, args, log, guard):
        before = until(lambda s: s['items'][0]['state'] == 'acceptance', 'manual handoff')
        original, = before['items']
        active, = before['team']['sprint']['rows']
        assert active['state'] == 'active' and active['jobs'] == [1]
        assert len(calls(p)) == 3

        # Arm the fixture only after the manual job's PASS. Both arrivals are
        # visible from the start of the first review and have no Sprint.
        p.action('pause')
        (p.work / 'coord-return-once').touch()
        p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
        p.action('new', title='S7-A2', detail='S7-A2', routine='complex')
        p.action('resume')
        s = until(lambda s: all(j['state'] == 'done' for j in s['items'][1:]),
                  'independent RETURN, original revision and successor')
        manual, repaired, successor = s['items']
        assert all(manual[k] == original[k] for k in
                   ('state', 'run', 'attempt', 'review', 'candidate', 'author', 'reviewer', 'prior'))
        row, = s['team']['sprint']['rows']
        assert row['id'] == active['id'] and row['state'] == 'active' and row['jobs'] == [1]
        assert row['used'] == 3 and row['pending'] == 0
        mapping = {m['job']: m for m in s['team']['sprint']['mapping']}
        for job in (2, 3):
            assert mapping[job]['line'] == 'unmapped' and mapping[job]['sprint'] is None

        prior, = repaired['prior']
        assert prior['attempt'] == 1 and prior['review'] == 'RETURN\ncase|expected|observed'
        assert repaired['attempt'] == 2 and repaired['review'] == 'PASS\nverified-S7-A1'
        assert successor['attempt'] == 1 and successor['review'] == 'PASS\nverified-S7-A2'
        assert len({v[k] for v in (manual, prior, repaired, successor)
                    for k in ('author', 'reviewer')}) == 8
        gate = native(s)
        assert (gate['deepseek_used'], gate['codex_used'], gate['remaining']) == (1, 11, 0)
        assert gate['pending'] is None and s['executor_seat']['state'] == 'free'
        center = s['team']['command_center']
        assert center['audit']['ok']
        permits = [v for v in center['permits'] if v['op'] == 'activate']
        assert [(v['groups'], v['limit']) for v in permits] == [
            ([1], 3), ([2], 3), ([2], 3), ([3], 3)]
        assert not permits[2].get('models') and not permits[2].get('route')
        receipts = [o for o in center['audit']['operations'] if o['event'] == 'receipt']
        assert [(o['job'], o['attempt'], o['phase'], o['permit']) for o in receipts] == [
            (job, attempt, phase, permit['id'])
            for (job, attempt), permit in zip([(1, 1), (2, 1), (2, 2), (3, 1)], permits)
            for phase in ('work', 'check', 'review')]
        assert receipts[5]['facts']['next_state'] == 'returned'
        assert len({o['run'] for o in receipts}) == 12
        # The Pilot emulates the first paid work operation inside the host.
        assert [(run, phase) for run, phase, _ in calls(p)] == [
            (o['run'], o['phase']) for i, o in enumerate(receipts) if i != 3]
        print('PASS: manual Sprint preserved, one synthetic paid work, independent RETURN, '
              'same job revised and reviewed, successor completed')

    watch(p, binary, probe, prepare)


if __name__ == '__main__':
    host, fixture, binary = [Path(f).resolve(strict=True) for f in sys.argv[1:]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or host == fixture:
        raise SystemExit('synthetic worker and assertions required')
    trial(host, fixture, sha256(host.read_bytes()).hexdigest(), lambda p: exercise(p, binary))
