"""#66. Five fault scopes, synthetic pilots only. Stdout is one JSON report.

python -I -B -X utf8 checks/s79_disaster.py EXE RECOVER S7_FIXTURE_EXE
"""
from contextlib import closing
from functools import partial
from hashlib import sha256
from http.client import HTTPConnection
import json
from pathlib import Path
import socket
import sqlite3
import subprocess
import sys
import tempfile
import time
from types import SimpleNamespace
from unittest.mock import patch
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import s4_web
from s4b_web import budget, request
from s7_native import MARKER, calls, native, scoped_budget, trial, wait_for
from s79_inventory import entry, fingerprint
from s79_trust import poll
from verify_snapshot import verify


def now():
    return time.time_ns() // 1_000_000


def digest(data):
    return sha256(data).hexdigest()


def encode(value):
    return json.dumps(value, separators=(',', ':'), ensure_ascii=False).encode()


def active(p):
    data = json.loads((p.path / 'ledger' / 'active').read_bytes())
    assert data['pending'] is None
    return data


def snapshot(p, stop=False, receipt=None):
    if stop:
        p.action('stop')
        assert p.p.wait(20) == 0
        revision = active(p)['head']['revision']
    else:
        if receipt is None:
            receipt = str(uuid.uuid4())
            p.call('command', dict(op='backup', request=receipt))
        proof = p.path / 'backups' / ('receipt-' + receipt)
        revision = int(proof.read_text('ascii').split()[0].removeprefix('snapshot-'))
    captured = now()
    verify(p.path, revision, receipt=receipt, offline_tip=stop)
    raw = (p.path / 'backups' / f'snapshot-{revision}' / 'records').read_bytes()
    segment = json.loads(raw)
    assert active(p)['head'] == segment['tip']
    return SimpleNamespace(head=segment['tip'], seq=revision, captured=captured,
                           raw=raw, entries=segment['entries'])


class Case:
    def __init__(self, level, name, point):
        self.point = point
        self.row = dict(level=level, case=name, before=point.seq, recovered=None,
                        verified_ms=point.captured, start_ms=now(), readable_ms=None,
                        single_writer_ms=None, progress_ms=None, refusals=[],
                        evidence=dict(tip_sha256=bytes(point.head['digest']).hex()))

    def refuse(self, label):
        assert label not in self.row['refusals']
        self.row['refusals'].append(label)

    def evidence(self, **details):
        self.row['evidence'].update(details)

    def readable(self, head):
        assert head == self.point.head
        self.row.update(readable_ms=now(), recovered=head['revision'])

    def writer(self, p):
        probe = run(p.exe, 'status', p.path)
        assert probe.returncode and b'Busy' in probe.stderr
        state = p.status()
        assert state['mode'] == 'pilot' and state['pid'] == p.p.pid and not state['issue']
        self.row['single_writer_ms'] = now()
        self.refuse('second_writer')
        return state

    def progress(self, p, index=0, after=0):
        def receipts(s):
            return [op for op in s['team']['command_center']['audit']['operations']
                    if op['event'] == 'receipt' and op['job'] == index + 1
                    and op['run'] > after and op['facts']['valid']]

        # Time the first *new* verified receipt. Also follow the same work
        # through review without charging the later verification to this clock.
        first = receipts(wait_for(p, receipts, 'authorized original'))[0]
        raw = (p.path / 'runs' / str(first['run']) / 'result.json').read_bytes()
        assert digest(raw) == first['facts']['result_sha256']
        assert json.loads(raw)['run'] == first['run']
        self.row['progress_ms'] = now()
        self.evidence(first_run=first['run'], first_phase=first['phase'])
        state = wait_for(p, lambda s: s['items'][index]['state'] == 'acceptance', 'review')
        job = state['items'][index]
        assert job['review'] == 'PASS\nverified-' + job['detail']
        assert job['candidate'] == 'candidate-' + job['detail']
        runs = calls(p)
        assert len(runs) == len({n for n, _, _ in runs})
        assert [phase for _, phase, _ in runs[-3:]] == ['work', 'check', 'review']
        assert runs[-1][0] == job['run'] and runs[-1][2] == runs[-2][2] != runs[-3][2]
        assert state['executor_seat']['state'] == 'free' and not native(state)['pending']
        self.evidence(job=job['id'], run=job['run'], attempt=job['attempt'],
                      stage='acceptance', calls=len(runs), charges=native(state)['used'])
        return state

    def finish(self, p):
        row = self.row
        if row['progress_ms'] is not None:
            end = snapshot(p, stop=True)
            assert end.entries[:self.point.seq] == self.point.entries
            self.evidence(final_head=end.seq)
        else:
            assert p.p.poll() is not None and row['single_writer_ms'] is None
        row['observed_ms'] = now()
        observed = [row[k] for k in ('verified_ms', 'start_ms', 'readable_ms',
                    'single_writer_ms', 'progress_ms', 'observed_ms') if row[k] is not None]
        assert observed == sorted(observed)
        # The journal has no trusted commit timestamp. A backup observation
        # cannot establish how old that commit was when interruption began.
        row['rpo_ms'] = None
        row['rto_ms'] = None if row['progress_ms'] is None else row['progress_ms'] - row['start_ms']
        row['waited_ms'] = row['observed_ms'] - row['start_ms']
        row['outcome'] = 'resumed' if row['progress_ms'] is not None else 'blocked'
        if row['recovered'] is None:
            row.update(lost=None, loss_commits=None, unknown=[1, self.point.seq])
        else:
            assert row['recovered'] == self.point.seq
            row.update(lost=[], loss_commits=0, unknown=[])
        return row


def run(*args):
    return subprocess.run(args, capture_output=True, timeout=45)


def startup(p, case, point):
    assert active(p)['head'] == point.head
    p.start()
    state = case.writer(p)
    assert state['paused'] and not native(state)['enabled']
    return state


def resume(p, case, count, index=0):
    (p.work / 'release-first').touch(exist_ok=True)
    prior = p.status()['items'][index]['run']
    p.action('resume')
    scoped_budget(p, count, groups=[index + 1])
    return case.progress(p, index, after=prior)


def before_launch(p, _recover):
    (p.work / 'release-first').touch()
    p.action('new', title='before launch', detail='S7-A1')
    point = snapshot(p)
    first = p.status()['serial'] + 1
    case = Case(1, 'before_launch', point)
    path = p.path / 'runs' / str(first)
    path.mkdir()  # The wrapper cannot start into an existing directory.
    grant = scoped_budget(p, 4, groups=[1], retry_unstarted=True)
    state = p.status()
    assert state['items'][0]['id'] == 1 and state['mode'] == 'pilot'
    verify(p.path, point.seq)
    case.readable(json.loads((p.path / 'backups' / f'snapshot-{point.seq}' / 'head').read_bytes()))
    case.writer(p)
    state = case.progress(p)
    assert (path / 'started').read_bytes() == b'sealed' and not (path / 'result.json').exists()
    assert len(calls(p)) == 3 and all(n > first for n, _, _ in calls(p))
    assert native(state)['used'] == state['executor_seat']['fence'] == 4
    assert native(state)['retry_left'] == 0 and state['items'][0]['attempt'] == 2
    assert p.call('team', grant)['result'] == {'replay': True}
    assert len(calls(p)) == 3 and native(p.status()) == native(state)
    case.refuse('original_launch')
    case.evidence(sealed_run=first, replacement=calls(p)[0][0])
    return case.finish(p)


def after_effect(p, _recover):
    p.action('new', title='effect', detail='S7-A1')
    scoped_budget(p, 3, groups=[1])
    state = wait_for(p, lambda s: s['busy'] and bool(calls(p)), 'first effect')
    original = native(state)['pending']
    assert len(calls(p)) == 1 and calls(p)[0][0] == original
    p.action('pause')
    budget(p, 0)
    point = snapshot(p)
    case = Case(1, 'effect_before_receipt', point)
    p.kill()  # The synthetic process already recorded its effect. Let it finish offline.
    (p.work / 'release-first').touch()
    result = p.path / 'runs' / str(original) / 'result.json'
    deadline = time.monotonic() + 25
    while not result.is_file():
        assert time.monotonic() < deadline
        time.sleep(.05)
    assert json.loads(result.read_bytes())['run'] == original
    verify(p.path, point.seq, offline_tip=True)
    case.readable(active(p)['head'])
    startup(p, case, point)
    isolated = poll(p, 'uncertain')
    assert native(isolated)['pending'] == isolated['executor_seat']['run'] == original
    cmd = dict(op='recover', id=1, attempt=1, run=original, reason='offline pilot',
               request=str(uuid.uuid4()))
    p.call('command', cmd)
    p.call('command', cmd)
    assert p.call('command', dict(cmd, request=str(uuid.uuid4())), want=None) in (400, 409)
    case.refuse('second_settlement')
    state = p.status()
    ops = state['team']['command_center']['audit']['operations']
    receipt, = [v for v in ops if v['event'] == 'receipt']
    assert receipt['run'] == original and receipt['facts']['source'] == 'manual'
    assert state['paused'] and not native(state)['pending'] and len(calls(p)) == 1
    assert state['items'][0]['candidate'] == 'candidate-S7-A1'
    case.evidence(original=original, settled=1, pending_at_fault=original)
    resume(p, case, 2)
    assert len(calls(p)) == 3
    return case.finish(p)


def increment(a, b):
    assert a.seq < b.seq and a.entries == b.entries[:a.seq]
    return encode(dict(base=a.head, tip=b.head, entries=b.entries[a.seq:]))


class Vault:
    """Trusted manifest outside its asset directory. No supplied runtime paths."""
    def __init__(self, recover, root, p, points, tree=b'synthetic worktree'):
        assert p.p.poll() is not None
        self.exe = recover
        self.build = p.version
        self.root = root
        self.assets = root / 'vault'
        self.assets.mkdir(parents=True)
        self.point = points[-1]
        config = (p.path / 'config.json').read_bytes()
        self.rows = []

        def add(kind, data, name=None, operation=None):
            name = name or kind
            (self.assets / name).write_bytes(data)
            row = entry(kind, name, data)
            if operation is not None:
                row['run'] = operation
            self.rows.append(row)

        add('ledger', points[0].raw)
        for i, (a, b) in enumerate(zip(points, points[1:]), 1):
            add('increment', increment(a, b), 'delta-' + str(i))
        add('config', config)
        add('program', p.exe.read_bytes())
        add('baseline', json.loads(config)['baseline'].encode())
        add('worktree', tree)
        add('lock', b'version = 4\n')
        add('dependencies', b'synthetic offline fixture')
        for n, _, _ in calls(p):
            for file in ('input.json', 'started', 'result.json'):
                kind = Path(file).stem
                add(kind, (p.path / 'runs' / str(n) / file).read_bytes(), f'{kind}-{n}', n)
        self.index = self.manifest('trusted', self.point.head, self.rows)

    def manifest(self, label, tip, rows):
        file = self.root / (label + '.json')
        file.write_bytes(encode(dict(format=1, build=self.build, head=tip, assets=rows)))
        return file

    def check(self, operation, target=None, *, index=None, reject=None):
        cmd = [self.exe, operation, index or self.index, self.assets]
        if target is not None:
            cmd.append(target)
        saved = fingerprint(self.root)
        proc = run(*cmd)
        assert fingerprint(self.root) == saved
        reply = json.loads(proc.stdout)
        assert reply['transfer'] is False
        if reject:
            assert proc.returncode and not reply['covered'] and reply['blocker'] == reject, (operation, reject)
            if operation == 'rebuild':
                assert not target.exists()
        else:
            assert proc.returncode == 0 and reply['covered'] and reply['paused'], (operation, reply.get('blocker'))
            assert reply['head'] == self.point.seq and not reply['uncertain']
        return reply

    def rebuild(self, target, case):
        reply = self.check('rebuild', target)
        assert reply['read_only'] and [f.name for f in target.iterdir()] == ['recovered.sqlite']
        path = target / 'recovered.sqlite'
        expected = {(b, k): bytes(v) for _, raw in self.point.entries for b, k, v in json.loads(raw)}
        with closing(sqlite3.connect(path.as_uri() + '?mode=ro&immutable=1', uri=True)) as db:
            lineage, seq, head = db.execute('select lineage, seq, digest from meta').fetchone()
            assert list(map(list, db.execute('select seq,payload from journal order by seq'))) == self.point.entries
            assert {(b, k): v for b, k, v in db.execute('select bucket,k,v from kv')} == expected
        case.readable(dict(lineage=list(lineage), revision=seq, digest=list(head)))
        case.evidence(transfer=False, rebuilt_sha256=digest(path.read_bytes()),
                      manifest_sha256=reply['manifest_sha256'], receipts=reply['receipts'])
        return json.loads(expected['office', 'v1'])


def quarantine(p, directory):
    original = directory.resolve(strict=True)
    assert original.parent == p.work.resolve(strict=True) and original.name in ('source', 'pilot')
    assert p.p.poll() is not None and not directory.is_symlink()
    target = p.work / ('offline-' + original.name)
    assert not target.exists()
    return directory.rename(target)


def workspace(p, recover):
    source = p.work / 'source'
    tree = {'base.txt': 'pilot baseline', 'pending.patch': 'uncommitted synthetic change'}
    for name, body in tree.items():
        (source / name).write_text(body, encoding='ascii')
    (p.work / 'release-first').touch()
    for label in ('S7-A1', 'S7-A2'):
        p.action('new', title='workspace', detail=label)
    scoped_budget(p, 1, groups=[1])
    state = wait_for(p, lambda s: s['items'][0]['phase'] == 'check', 'frozen candidate')
    p.action('pause')
    point = snapshot(p, stop=True)
    baseline = state['baseline']
    frozen, other = state['items']
    assert frozen['candidate'] == 'candidate-S7-A1' and other['run'] == 0
    saved = encode(dict(baseline=baseline, files=tree))
    vault = Vault(recover, p.work / 'retained', p, [point], saved)
    case = Case(2, 'workspace_damage', point)
    (source / 'base.txt').write_bytes(b'corrupt')
    damaged = quarantine(p, source)
    original = fingerprint(damaged)
    # A missing worktree is a recovery blocker even though the ledger is intact.
    asset = vault.assets / 'worktree'
    pending = asset.rename(vault.assets / 'withheld')
    vault.check('rebuild', p.work / 'incomplete', reject='asset')
    case.refuse('missing_worktree')
    assert not source.exists() and active(p)['head'] == point.head
    pending.rename(asset)
    office = vault.rebuild(p.work / 'isolated', case)
    assert office['items'] == [frozen, other]
    data = asset.read_bytes()
    assert digest(data) == next(r['sha256'] for r in vault.rows if r['kind'] == 'worktree')
    verified = json.loads(data)
    assert verified['baseline'] == (vault.assets / 'baseline').read_text('ascii') == baseline
    assert verified['files'] == tree
    source.mkdir()
    for name, expected in tree.items():
        file = source / name
        file.write_text(verified['files'][name], encoding='ascii')
        assert file.read_bytes() == expected.encode()
    assert fingerprint(damaged) == original
    state = startup(p, case, point)
    assert state['items'] == [frozen, other] and state['baseline'] == baseline
    state = resume(p, case, 2)
    assert state['items'][1] == other and len(calls(p)) == 3
    assert state['items'][0]['candidate'] == frozen['candidate']
    case.evidence(frozen_run=frozen['run'], other_job=other['id'], worktree_sha256=digest(data))
    return case.finish(p)


def crash(p, recover, *, committed):
    p.action('new', title='crash', detail='S7-A1')
    p.action('pause')
    old = snapshot(p)
    epoch = p.status()['team']['gateway']['epoch']
    request_id = str(uuid.uuid4())
    cmd = dict(op='backup', request=request_id)
    raw = encode(cmd)
    receipt = p.path / 'backups' / ('receipt-' + request_id)
    # Withhold one byte, or submit every byte and lose the HTTP reply. Never
    # infer an outcome from a broken connection, inspect the original journal.
    with closing(HTTPConnection('127.0.0.1', p.port, timeout=10)) as con:
        headers = {'Origin': f'http://127.0.0.1:{p.port}', 'Content-Type': 'application/json',
                   'X-Workflow-Access': p.access, 'X-Workflow-Token': p.token,
                   'Content-Length': str(len(raw))}
        con.request('POST', '/api/command', raw if committed else raw[:-1], headers)
        point = old
        if committed:
            deadline = time.monotonic() + 20
            while not receipt.exists():
                assert time.monotonic() < deadline
                time.sleep(.03)
            point = snapshot(p, receipt=request_id)
            assert point.seq > old.seq
        case = Case(3, 'after_commit' if committed else 'before_commit', point)
        p.kill()
    with socket.socket() as probe:
        probe.settimeout(2)
        assert probe.connect_ex(('127.0.0.1', p.port)) != 0
    assert receipt.exists() == committed
    assert sum(any(b == 'web_requests' and k == request_id for b, k, _ in json.loads(v))
               for _, v in point.entries) == int(committed)
    vault = Vault(recover, p.work / 'independent', p, [point])
    verify(p.path, point.seq, offline_tip=True)
    office = vault.rebuild(p.work / 'inspection', case)
    assert office['paused'] and office['items'][0]['run'] == 0
    # SQLite may retain a rollback journal on an abrupt exit. The independent
    # inspector must not repair it. Only the original, bound host may reopen it.
    generation = active(p)['generation']
    def sidecars():
        return [suffix for suffix in ('journal', 'wal', 'shm')
                if (p.path / 'ledger' / f'ledger-{generation}.sqlite-{suffix}').is_file()]

    if sidecars():
        saved = fingerprint(p.path)
        vault.check('compare', p.path, reject='ledger')
        assert fingerprint(p.path) == saved
        case.refuse('retained_journal')
        case.evidence(retained_sidecars=sidecars())
        original = run(p.exe, 'status', p.path)
        assert original.returncode == 0
        view = json.loads(original.stdout)
        assert view['head'] == point.seq and view['paused']
    # A cold read may leave the sidecar in place. Preserve it and rely on the
    # original host's own replay plus the independent, byte-checked rebuild.
    if sidecars():
        vault.check('compare', p.path, reject='ledger')
        case.evidence(stopped_probe='sidecar_refusal')
    else:
        compare = vault.check('compare', p.path)
        assert compare['current'] == point.seq and compare['lock'] == 'inspection_only'
        assert compare['generation'] == generation
        case.evidence(stopped_probe=compare['lock'])
    assert active(p)['head'] == point.head
    state = startup(p, case, point)
    assert state['team']['gateway']['epoch'] != epoch
    p.call('command', cmd)
    proof = snapshot(p, receipt=request_id)
    assert (proof.seq == point.seq) == committed
    p.call('command', cmd)
    assert active(p)['head'] == proof.head
    p.call('command', dict(cmd, op='resume'), want=409)
    assert p.status()['paused'] and active(p)['head'] == proof.head
    case.refuse('conflicting_request')
    case.evidence(committed_before_exit=committed, request_head=proof.seq,
                  stopped_generation=generation, entry_offline=True)
    resume(p, case, 3)
    return case.finish(p)


def route_effect(p):
    epoch = p.status()['team']['gateway']['epoch']

    def issue(op, **params):
        return p.call('team', request(p, 'routes', op, epoch=epoch, **params))['result']

    issue('grant', level='synthetic', path='native', quota=2, capable=True,
          until=int(time.time()) + 300, probe=True, evidence='pilot-only')
    order = dict(id='external', path='native')
    issue('queue', level='synthetic', sample='synthetic', **order)
    assert issue('send', **order)['sent'] == 1
    issue('archive', **order, origin=epoch, receipt='ack')
    assert issue('confirm', **order, receipt='ack')['effects'] == 1
    issue('revoke')


def damage_ledger(p):
    assert p.p.poll() is not None and p.path.resolve() == p.work.resolve() / 'pilot'
    folder = p.path / 'ledger'
    original = folder / f"ledger-{active(p)['generation']}.sqlite"
    assert original.resolve(strict=True).parent == p.path.resolve() / 'ledger'
    assert not original.is_symlink()
    saved = original.rename(p.work / 'quarantined.sqlite')
    assert saved.is_file()
    with original.open('xb') as file:
        file.write(b'damaged synthetic pilot')
    return original


def ledger(p, recover):
    for label in ('S7-A1', 'S7-A2'):
        p.action('new', title='journal', detail=label)
    p.action('pause')
    base = snapshot(p)
    p.action('resume')
    route_effect(p)
    (p.work / 'release-first').touch()
    scoped_budget(p, 4, groups=[1])
    state = wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'approval')
    mid = snapshot(p)
    job = state['items'][0]
    p.action('accept', id=1, run=job['run'], attempt=job['attempt'])
    budget(p, 0)
    p.action('pause')
    committed = p.status()
    assert committed['items'][0]['state'] == 'done' and not native(committed)['remaining']
    tip = snapshot(p, stop=True)
    vault = Vault(recover, p.work / 'retained', p, [base, mid, tip])
    first, middle, tail, *core = vault.rows
    assert middle['kind'] == tail['kind'] == 'increment'
    old = vault.manifest('old', base.head, [first] + [r for r in core if 'run' not in r])
    stale = vault.check('compare', p.path, index=old, reject='head')
    assert stale['uncovered'] == [base.seq + 1, tip.seq]
    prior = active(p)
    case = Case(4, 'ledger_gap', tip)
    damaged = damage_ledger(p)
    saved = fingerprint(p.path)
    vault.check('compare', p.path, reject='ledger')
    case.refuse('damaged_ledger')
    stale_restore = run(p.exe, 'restore', p.path, str(base.seq))
    assert stale_restore.returncode and b'Gap' in stale_restore.stderr
    case.refuse('stale_restore')
    gap = vault.manifest('gap', tip.head, [first, tail, *core])
    vault.check('rebuild', p.work / 'gap', index=gap, reject='invalid')
    case.refuse('missing_middle')
    short = vault.manifest('short', tip.head, [first, middle, *core])
    vault.check('rebuild', p.work / 'short', index=short, reject='invalid')
    case.refuse('missing_tail')
    wrong = vault.manifest('reordered', tip.head, [first, tail, middle, *core])
    vault.check('rebuild', p.work / 'reordered', index=wrong, reject='invalid')
    case.refuse('wrong_order')
    assert fingerprint(p.path) == saved
    vault.check('inspect')
    office = vault.rebuild(p.work / 'isolated', case)
    assert office['items'] == committed['items'] and office['paused']
    assert office['native']['remaining'] == 0 and office['native']['pending'] is None
    assert fingerprint(p.path) == saved
    # Rebuild is always read-only. A separate same-path restore uses the
    # verified current full backup, never the rebuilt database as a writer.
    verify(p.path, tip.seq, offline_tip=True)
    assert run(p.exe, 'restore', p.path, str(tip.seq)).returncode == 0
    current = active(p)
    assert current['generation'] > prior['generation'] and current['head'] == tip.head
    assert damaged.read_bytes() == b'damaged synthetic pilot'
    state = startup(p, case, tip)
    assert state['items'] == committed['items'] and native(state)['remaining'] == 0
    routes = state['team']['gateway']['routes']
    assert routes['effects'] == routes['sent'] == 1 and not routes['pending']
    state = resume(p, case, 3, index=1)
    assert state['items'][0] == committed['items'][0] and len(calls(p)) == 6
    case.evidence(full=base.seq, increments=[[base.seq + 1, mid.seq], [mid.seq + 1, tip.seq]],
                  missing_middle=[base.seq + 1, mid.seq], uncovered=stale['uncovered'],
                  old_generation=prior['generation'], new_generation=current['generation'],
                  effects=routes['effects'], writer_source='current_full_at_original_path')
    return case.finish(p)


def machine(p, recover, *, both):
    p.action('new', title='offsite', detail='S7-A1')
    p.action('pause')
    state = p.status()
    point = snapshot(p, stop=True)
    with tempfile.TemporaryDirectory(prefix='s79-offsite-') as external:
        root = Path(external).resolve()
        assert not root.is_relative_to(p.work.resolve())
        vault = Vault(recover, root / 'protected', p, [point])
        vault.check('inspect')
        case = Case(5, 'both_damaged' if both else 'former_host_returns', point)
        if both:
            damage_ledger(p)
        former = quarantine(p, p.path)
        held = fingerprint(former)
        assert not p.path.exists()
        unknown = vault.manifest('unproved', dict(point.head, revision=point.seq + 1), vault.rows)
        vault.check('rebuild', root / 'unproved', index=unknown, reject='invalid')
        case.refuse('unproven_target')
        target = root / 'clean-room'
        if both:
            original = vault.assets / 'ledger'
            original.rename(root / 'quarantined.records')
            original.write_bytes(b'damaged independent asset')
            vault.check('inspect', reject='asset')
            vault.check('rebuild', target, reject='asset')
            assert not p.path.exists() and not target.exists() and not calls(p)
            assert fingerprint(former) == held
            case.refuse('both_damaged')
            case.evidence(transfer=False, started=False, replacement_created=False)
            return case.finish(p)
        office = vault.rebuild(target, case)
        assert office['items'] == state['items'] and office['paused']
        assert not p.path.exists() and fingerprint(former) == held
        before = fingerprint(target)
        assert run(p.exe, 'status', target).returncode != 0
        assert fingerprint(target) == before
        case.refuse('rebuild_not_runnable')
        assert former.resolve().parent == p.work.resolve() and former.name == 'offline-pilot'
        former.rename(p.path)
        restarted = startup(p, case, point)
        assert restarted['items'] == state['items']
        vault.check('compare', p.path, reject='writer')
        case.refuse('original_lock')
        assert run(p.exe, 'status', target).returncode != 0
        resume(p, case, 3)
        assert len(calls(p)) == 3 and fingerprint(target) == before
        case.evidence(writer_source='original_host_only', simulated_return=True)
        return case.finish(p)


def main():
    if not __debug__ or len(sys.argv) != 4:
        raise SystemExit('requires assertions, workflow, workflow-recover and s7_fixture')
    exe, recover, fixture = [Path(s).resolve(strict=True) for s in sys.argv[1:]]
    hashes = [digest(path.read_bytes()) for path in (exe, recover, fixture)]
    assert len(set(hashes)) == 3 and MARKER.encode() in fixture.read_bytes()
    cases = []
    versions = set()

    def scenario(p):
        status = p.status()
        assert status['project'] == 'workflow-35' and status['mode'] == 'pilot'
        assert p.work.name.startswith('workflow-s7-pilot-') and p.path == p.work / 'pilot'
        assert status['pid'] == p.p.pid and Path(status['root']).resolve() == (p.work / 'source').resolve()
        p.version = status['version']
        versions.add(p.version)
        cases.append(test(p, recover))

    # Keep inherited pilot startup text out of the machine-readable stream.
    quiet = SimpleNamespace(run=partial(subprocess.run, capture_output=True),
                            Popen=partial(subprocess.Popen, stdout=subprocess.DEVNULL,
                                          stderr=subprocess.DEVNULL))
    with patch.object(s4_web, 'subprocess', quiet):
        for test in [before_launch, after_effect, workspace, partial(crash, committed=False),
                     partial(crash, committed=True), ledger, partial(machine, both=False),
                     partial(machine, both=True)]:
            trial(exe, fixture, hashes[0], scenario)
    assert hashes == [digest(path.read_bytes()) for path in (exe, recover, fixture)]
    version, = versions
    print(json.dumps(dict(format=1, build=version, threshold='PEND-OPS', host_sha256=hashes[0],
                          recover_sha256=hashes[1], fixture_sha256=hashes[2], cases=cases)))


if __name__ == '__main__':
    main()
