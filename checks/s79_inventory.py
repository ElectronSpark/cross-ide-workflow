"""S7.9 #64 保管清单。只接受受测程序，在临时 pilot 生成快照，离线注入反例。

python -I -B -X utf8 checks/s79_inventory.py EXE RECOVER [S7_FIXTURE_EXE]
"""
import argparse
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import s7_native
from rollout_drill import check_live, offline
from s4_web import trial
from verify_snapshot import verify


BUILD = re.search(r'const BUILD: &str = "([0-9.]+)"',
    (Path(__file__).resolve().parents[1]/'crates/workflow-host/src/bootstrap/mod.rs').read_text('utf8')).group(1)
DETAIL = 'pilot-job-body-never-print'


def snapshot(p, program):
    jobs = p.status()['items']
    p.action('stop')
    assert p.p.wait(15) == 0
    status = offline(p, p.exe)
    assert status['paused'] and status['tasks'] == len(jobs) == 1 and status['build'] == BUILD
    revision = status['head']
    verified = verify(p.path, revision, offline_tip=True)
    assert verified['paused'] and not verified['pending']
    data = json.dumps(jobs, sort_keys=True, separators=(',', ':'), ensure_ascii=False)
    assert verified['items_sha256'] == sha256(data.encode()).hexdigest()
    print(BUILD, f'snapshot-{revision}', 'paused', jobs[0]['state'])
    backup = p.path / 'backups' / f'snapshot-{revision}'
    head = json.loads((backup / 'head').read_bytes())
    config = (p.path / 'config.json').read_bytes()
    return head, {
        'ledger': (backup / 'records').read_bytes(),
        'config': config,
        'program': program,
        'baseline': json.loads(config)['baseline'].encode(),
        'lock': b'version = 4\n',
        'worktree': b'pilot-uncommitted-work',
        'dependencies': b'pilot-local-fixture available',
    }


def queued(exe, program):
    digest = sha256(program).hexdigest()
    with trial(exe) as p:
        state = p.status()
        assert state['mode'] == 'pilot' and state['pid'] == p.p.pid
        assert state['version'] == BUILD and state['build'] == digest[:12]
        p.action('pause')
        p.action('new', title='inventory', detail=DETAIL)
        jobs = p.status()['items']
        job, = jobs
        assert job['state'] == 'queued' and job['detail'] == DETAIL
        check_live(p, digest, True, jobs, 0)
        return snapshot(p, program)


def completed(exe, program, fixture):
    captured = []

    def collect(p):
        assert p.status()['version'] == BUILD
        (p.work / 'release-first').touch()
        p.action('new', title='inventory', detail='S7-A1')
        s7_native.scoped_budget(p, 3, groups=[1])
        state = s7_native.wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', '合成独验')
        job, = state['items']
        p.action('accept', id=job['id'], attempt=job['attempt'], run=job['run'])
        p.action('pause')
        state = p.status()
        assert state['paused'] and state['items'][0]['state'] == 'done'
        s7_native.check_runs(p, state, 1)
        head, files = snapshot(p, program)
        originals = {}
        for run, _, _ in s7_native.calls(p):
            for name in ('input.json', 'started', 'result.json'):
                path = p.path / 'runs' / str(run) / name
                originals[path.stem, run] = path.read_bytes()
        assert len(originals) == 9
        captured.append((head, files, originals))

    s7_native.trial(exe, fixture, sha256(program).hexdigest(), collect)
    return captured[0]


def entry(kind, file, data):
    return dict(kind=kind, file=file, bytes=len(data), sha256=sha256(data).hexdigest())


def fingerprint(root):
    result = {}
    for path in [root, *root.rglob('*')]:
        info = path.stat()
        digest = sha256(path.read_bytes()).digest() if path.is_file() else None
        result[path.relative_to(root)] = (info.st_ino, info.st_mtime_ns, digest)
    return result


def exercise(recover, root, head, files, originals=None):
    vault = root / 'vault'
    vault.mkdir()
    manifest = root / 'evidence' / 'manifest.json'
    manifest.parent.mkdir()
    private = (json.loads(files['config'])['access'].encode(), DETAIL.encode(), b'S7-A1')
    assets = {}
    for kind, data in files.items():
        name = {'ledger': 'records', 'config': 'config.json', 'program': 'workflow.exe'}.get(kind, kind)
        (vault / name).write_bytes(data)
        assets[kind] = entry(kind, name, data)
    for (kind, run), data in (originals or {}).items():
        name = f'{run}-{kind}'
        (vault / name).write_bytes(data)
        assets[kind, run] = dict(entry(kind, name, data), run=run)

    def check(case, rows=assets, *, tip=head, build=BUILD, ok=False):
        doc = dict(format=1, build=build, head=tip, assets=list(rows.values()))
        raw = json.dumps(doc).encode()
        assert not any(marker in raw for marker in private), case
        manifest.write_bytes(raw)
        before = fingerprint(root)
        proc = subprocess.run([recover, 'inspect', manifest, vault], cwd=root,
                              capture_output=True, timeout=30)
        assert fingerprint(root) == before, f'{case} 修改了检查现场'
        output = proc.stdout + proc.stderr
        assert not any(marker in output for marker in private), f'{case} 回显了受控材料'
        assert (proc.returncode == 0) == ok, case
        if ok:
            report = json.loads(proc.stdout)
            assert report['covered'] is True and report['transfer'] is False, case
            assert report['head'] == head['revision'] and report['paused'] is True, case
            assert type(report['jobs']) is int and report['jobs'] == 1, case
            expected = {(a['kind'], a.get('run')) for a in rows.values()}
            covered = {(a['kind'], a.get('run')) for a in report['assets'] if a['status'] == 'covered'}
            assert covered == expected and report['receipts'] == (3 if originals else 0), case
        else:
            assert not re.search(rb'"(?:covered|transfer)"\s*:\s*true\b', output), case
        print('covered' if ok else 'rejected', case)

    # 重算单件元数据，确保错误由账本内部链、配置绑定或原件内容拦截。
    def replaced(case, key, obj):
        data = obj if isinstance(obj, bytes) else json.dumps(obj, separators=(',', ':')).encode()
        row = assets[key]
        path = vault / row['file']
        before = path.read_bytes()
        path.write_bytes(data)
        updated = entry(row['kind'], row['file'], data)
        check(case, {**assets, key: {**row, **updated}})
        path.write_bytes(before)

    if originals:
        check('已签收一单及三个操作的九份原件', ok=True)
        for key, data in originals.items():
            kind, run = key
            label = f'{kind} {run}'
            check('漏列原件 ' + label, {k: v for k, v in assets.items() if k != key})
            check('清单错号 ' + label, {**assets, key: dict(assets[key], run=run + 1000)})
            if kind in ('input', 'result'):
                replaced('原件错号 ' + label, key, dict(json.loads(data), run=run + 1000))
            if kind == 'result':
                replaced('改动回件正文并更新单件摘要 ' + label, key, dict(json.loads(data), text='changed'))
        check('复核签收及三次回件', ok=True)
        extra = max(run for _, run in originals) + 1
        marker = b'12345\n'
        (vault / 'extra-started').write_bytes(marker)
        extra_row = dict(entry('started', 'extra-started', marker), run=extra)
        check('加入未知操作', {**assets, ('started', extra): extra_row})
        return

    check('完整清单', ok=True)
    check('不兼容版本', build='5.31.0')
    for kind, row in assets.items():
        check('清单漏列 ' + kind, {k: v for k, v in assets.items() if k != kind})
        path = vault / row['file']
        data = files[kind]
        path.write_bytes(bytes([data[0] ^ 1]) + data[1:])
        check('等长损坏 ' + kind)
        path.write_bytes(data)
    check('原件缺失', dict(assets, worktree=dict(assets['worktree'], file='absent')))
    check('长度不符', dict(assets, lock=dict(assets['lock'], bytes=len(files['lock']) + 1)))

    records = json.loads(files['ledger'])
    records['entries'][1][1] += ' '
    replaced('改动事务并更新单件摘要', 'ledger', records)
    del records['entries'][1]
    replaced('缺失中间提交', 'ledger', records)
    config = json.loads(files['config'])
    config['port'] = 12345 if config['port'] != 12345 else 12346
    replaced('配置与账本未绑定', 'config', config)
    replaced('基线夹带额外内容', 'baseline', files['baseline'] + b' extra')
    check('假水位', tip=dict(head, revision=head['revision'] + 1))
    for key in ('lineage', 'digest'):
        fake = deepcopy(head)
        fake[key][0] ^= 1
        check('水位不符 ' + key, tip=fake)

    outside = root / 'outside'
    outside.write_bytes(files['worktree'])
    for name in ('../outside', str(outside)):
        check('越过保管目录', dict(assets, worktree=dict(assets['worktree'], file=name)))
    check('同名覆盖', dict(assets, worktree=dict(assets['lock'], kind='worktree')))
    check('复核原清单', ok=True)
    (vault / 'private').write_bytes(b'synthetic-only')
    check('敏感类别', dict(assets, credential=entry('credential', 'private', b'synthetic-only')))


if __name__ == '__main__':
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    cli.add_argument('recover', type=Path)
    cli.add_argument('fixture', type=Path, nargs='?')
    args = cli.parse_args()
    if not __debug__ or not all(p.is_absolute() and p.is_file() for p in vars(args).values() if p):
        cli.error('须启用断言并提供程序的绝对路径')
    if args.fixture and (args.fixture in (args.exe, args.recover)
                         or s7_native.MARKER.encode() not in args.fixture.read_bytes()):
        cli.error('第三参数仅接受独立编译的 checks/s7_fixture.rs 模拟执行器')
    program = args.exe.read_bytes()
    with tempfile.TemporaryDirectory(prefix='s79-inventory-') as tmp:
        exercise(args.recover, Path(tmp).resolve(), *queued(args.exe, program))
    if args.fixture:
        with tempfile.TemporaryDirectory(prefix='s79-receipts-') as tmp:
            exercise(args.recover, Path(tmp).resolve(), *completed(args.exe, program, args.fixture))
        print('fixture', sha256(args.fixture.read_bytes()).hexdigest())
    print('PASS', BUILD, 'host', sha256(program).hexdigest(), 'recover', sha256(args.recover.read_bytes()).hexdigest())
