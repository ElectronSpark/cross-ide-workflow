"""S7.16a synthetic PR inbox against isolated Pilot and real local Git.

python -I -B -X utf8 checks/s716_inbox.py ABS_HOST [--previous ABS_PREVIOUS]
"""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from uuid import uuid4

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import git, integrate, provision, sha
from remote_events import MAIN, commit, observe
from s4_web import trial
from s714_handoff import packed, raw_team
from s715_boundary import isolated


DIGEST = re.compile(r'[0-9a-f]{64}\Z')
FIELDS = {'synthetic', 'id', 'binding', 'repo_id', 'local_pr', 'remote_pr', 'target_ref',
          'jobs', 'opened', 'merged', 'unique', 'state', 'deliveries'}


def make_report(root, engine):
    source = root / 'source'
    source.mkdir()
    git(source, 'init', '-q', '-b', 'main')
    base = commit(source, 'base.txt', 'fixture')
    lab = root / 'lab'
    repo = provision(source, lab, base, [1, 2])
    changes = [
        dict(pr=10, jobs=[1], head=commit(lab / '1', 'first.txt', 'first')),
        dict(pr=20, jobs=[2], head=commit(lab / '2', 'second.txt', 'second')),
    ]
    checker = root / 'checker.py'
    checker.write_text("from pathlib import Path\nassert Path('base.txt').is_file()\n", encoding='ascii')
    proof = integrate(engine, repo, dict(base=base, changes=changes), checker,
                      timeout=20, suite=sha(checker.read_bytes()))
    assert proof['report']['passed'] == [10, 20]
    assert not proof['report']['excluded'] and not proof['report']['diagnosis']
    head = changes[0]['head']
    worktree = root / 'synthetic-main'
    git(repo, 'worktree', 'add', '--detach', str(worktree), base)
    git(worktree, 'merge', '--no-ff', '--no-edit', head)
    merge = git(worktree, 'rev-parse', 'HEAD')
    parents = git(worktree, 'show', '-s', '--format=%P', merge).split()
    assert parents == [base, head]
    return repo, proof, changes, merge, parents


def request(p, op, **fields):
    return dict(area='integration', request=str(uuid4()), expected=p.status()['team']['version'],
                body=dict(op=op, **fields))


def status(p, batch, mode='pilot'):
    state = p.status()
    gate = state['team']['gateway']['codex']
    audit = state['team']['command_center']['audit']
    assert state['mode'] == mode and p.p.pid == state['pid'] and not state['issue']
    assert not state['busy'] and state['executor_seat']['state'] == 'free'
    assert gate['pending'] is None and not gate['enabled'] and not gate['remaining']
    assert not gate['groups'] and not gate['retry_left']
    assert gate['used'] == gate['codex_used'] == gate['deepseek_used'] == 0
    assert len(state['items']) == 2 and all(job['run'] == 0 and job['attempt'] == 0 for job in state['items'])
    assert audit['ok'] and not audit['operations'] and not any((p.path / 'runs').iterdir())
    card, = [row for row in state['team']['integration'] if row['id'] == batch]
    assert card['issue'] is None and DIGEST.fullmatch(card['report_sha256'])
    return state['revision'], state['items'], card


def projections(p, batch):
    card = status(p, batch)[2]
    rows = card.get('pr_observations', [])
    assert type(rows) is list
    return {row['binding']: row for row in rows}


def check_row(row, proof, binding, *, opened, merged, unique, state, deliveries, job=1):
    assert set(row) == FIELDS and row['synthetic'] is True and row['id'] == proof['id']
    assert DIGEST.fullmatch(row['binding'])
    assert all(row[key] == value for key, value in binding.items())
    assert row['jobs'] == [job] and row['opened'] is opened and row['merged'] == merged
    assert type(row['unique']) is int and row['unique'] == unique and row['state'] == state
    assert type(row['deliveries']) is int and row['deliveries'] == deliveries


def verify_old(p, previous):
    ledger = p.path / 'ledger' / 'active'
    original = ledger.read_bytes()
    result = subprocess.run([previous, 'status', p.path], cwd=p.work,
                            capture_output=True, timeout=15, check=False)
    assert result.returncode != 0 and b'InvalidData' in result.stderr and b'Busy' not in result.stderr
    assert ledger.read_bytes() == original


def register_report(p, proof):
    for i in (1, 2):
        p.action('new', title=f'试合并原单 {i}', detail=f'本地证据 {i}')
    assert p.call('team', request(p, 'record', reason='isolated Git report', **proof))['result']['issue'] is None


def selfhost_boundary(p, proof, fields, key, event):
    batch = proof['id']
    register_report(p, proof)
    before = status(p, batch, mode='selfhost')
    assert before[2]['report_sha256'] == fields['report_sha256']
    assert 'pr_observations' not in before[2]
    ledger = p.path / 'ledger' / 'active'
    witness = ledger.read_bytes()
    for command in [request(p, 'bind_pr', **fields), request(p, 'observe_pr', binding=key, event=event)]:
        assert command['expected'] == p.status()['team']['version']
        rejection = p.call('team', command, want=409)
        assert '仅可在 Pilot' in rejection['error'] and 'result' not in rejection
        receipt = p.call('team', dict(area='receipt_query', body=command))['result']
        assert receipt == dict(request=command['request'], found=False, accepted=None)
        assert status(p, batch, mode='selfhost') == before and ledger.read_bytes() == witness
    p.action('stop')
    assert p.p.wait(15) == 0


def exercise(p, engine, git_root, previous):
    repo, proof, changes, merge, parents = make_report(git_root, engine)
    batch = proof['id']
    register_report(p, proof)
    initial = status(p, batch)
    digest = initial[2]['report_sha256']
    assert not projections(p, batch)
    p.team(1, 'inbox_role', role=3, active=True, groups=['review'])
    p.issue(3)
    assert 'integration' not in p.view(3)

    binding = dict(repo_id=808, target_ref=MAIN, local_pr=10, remote_pr=201)
    fields = dict(id=batch, report_sha256=digest, binding=binding, reason='synthetic original report')
    good_bind = request(p, 'bind_pr', **fields)
    p.call('team', good_bind, actor=3, want=409)
    for changed in [
        dict(fields, report_sha256='0' * 64),
        dict(fields, id='0' * 64),
        dict(fields, binding=dict(binding, local_pr=99)),
        dict(fields, binding=dict(binding, target_ref='refs/heads/release')),
    ]:
        before = status(p, batch)
        p.call('team', request(p, 'bind_pr', **changed), want=409)
        assert status(p, batch) == before
    response = p.call('team', good_bind)['result']
    check_row(response, proof, binding, opened=False, merged=None, unique=0, state='bound', deliveries=0)
    key = response['binding']
    assert projections(p, batch) == {key: response}
    assert p.call('team', good_bind)['result'] == {'replay': True}
    before_conflicts = status(p, batch)
    p.call('team', request(p, 'bind_pr', **dict(fields, binding=dict(binding, remote_pr=299))), want=409)
    p.call('team', request(p, 'bind_pr', **dict(fields, binding=dict(binding, local_pr=20))), want=409)
    assert status(p, batch) == before_conflicts

    other_binding = dict(binding, local_pr=20, remote_pr=202)
    other = p.call('team', request(p, 'bind_pr', **dict(fields, binding=other_binding)))['result']
    check_row(other, proof, other_binding, opened=False, merged=None, unique=0, state='bound', deliveries=0, job=2)
    assert other['binding'] != key

    base, head = parents
    event_scope = {field: binding[field] for field in ('repo_id', 'target_ref', 'remote_pr')}
    opened = dict(delivery=700, **event_scope, base=base, head=head, merge=None, merge_parents=[])
    merged = dict(opened, delivery=701, merge=merge, merge_parents=parents)
    packet = dict(proof, binding=binding)
    p.call('team', request(p, 'observe_pr', binding=key, event=merged), actor=3, want=409)
    before_wire = status(p, batch)
    active = p.path / 'ledger' / 'active'
    before_anchor = active.read_bytes()
    malformed = request(p, 'observe_pr', binding=key, event=opened)
    encoded = packed(malformed)
    duplicate_field = encoded.replace(b'"merge":null', b'"merge":null,"merge":null', 1)
    assert duplicate_field != encoded
    rejection = raw_team(p, duplicate_field, want=409)
    assert rejection['ok'] is False and 'result' not in rejection
    raw_team(p, duplicate_field[:-1], want=400)
    missing = p.call('team', dict(area='receipt_query', body=malformed))['result']
    assert missing == dict(request=malformed['request'], found=False, accepted=None)
    assert status(p, batch) == before_wire and active.read_bytes() == before_anchor
    for target, event in [
        ('0' * 64, merged),
        (other['binding'], merged),
        (key, dict(merged, merge_parents=parents[::-1])),
        (key, dict(opened, repo_id=809)),
        (key, dict(opened, head=changes[1]['head'])),
        (key, dict(opened, delivery=0)),
    ]:
        before = status(p, batch)
        p.call('team', request(p, 'observe_pr', binding=target, event=event), want=409)
        assert status(p, batch) == before

    early = p.call('team', request(p, 'observe_pr', binding=key, event=merged))['result']
    check_row(early, proof, binding, opened=False, merged=merge, unique=1,
              state='awaiting_open', deliveries=1)
    cli = observe(engine, repo, dict(packet, events=[merged]), 'merge first')
    assert {name: early[name] for name in cli} == cli
    before_same_delivery = status(p, batch)
    duplicate = p.call('team', request(p, 'observe_pr', binding=key, event=merged))['result']
    assert all(duplicate[name] == early[name] for name in early)
    assert status(p, batch) == before_same_delivery

    original = request(p, 'observe_pr', binding=key, event=opened)
    raw_team(p, original, disconnect=True)
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        observed = projections(p, batch)[key]
        if observed['state'] == 'merged':
            break
        time.sleep(.1)
    else:
        raise AssertionError('disconnected original event was not observed')
    check_row(observed, proof, binding, opened=True, merged=merge, unique=2,
              state='merged', deliveries=2)
    cli = observe(engine, repo, dict(packet, events=[merged, opened]), 'event parity')
    assert {name: observed[name] for name in cli} == cli
    assert projections(p, batch)[other['binding']] == other

    before = status(p, batch)
    assert p.call('team', original)['result'] == {'replay': True}
    query = p.call('team', dict(area='receipt_query', body=original))['result']
    assert query == dict(request=original['request'], found=True, accepted=True)
    p.call('team', request(p, 'observe_pr', binding=key,
                           event=dict(merged, delivery=opened['delivery'])), want=409)
    p.call('team', request(p, 'observe_pr', binding=other['binding'],
                           event=dict(opened, remote_pr=202, head=changes[1]['head'])), want=409)
    assert status(p, batch) == before
    distinct = [dict(opened, delivery=702), dict(merged, delivery=703)]
    for count, event in enumerate(distinct, start=3):
        observed = p.call('team', request(p, 'observe_pr', binding=key, event=event))['result']
        check_row(observed, proof, binding, opened=True, merged=merge, unique=2,
                  state='merged', deliveries=count)
        assert projections(p, batch)[key] == observed
    cli = observe(engine, repo, dict(packet, events=[merged, opened, *distinct]), 'new deliveries')
    assert {name: observed[name] for name in cli} == cli
    before = status(p, batch)
    # The advertised parents match binding #202, but the real merge belongs to #201.
    other_head = changes[1]['head']
    assert other_head != head and git(repo, 'show', '-s', '--format=%P', merge).split() == parents
    foreign_merge = dict(merged, delivery=704, remote_pr=202, head=other_head,
                         merge_parents=[base, other_head])
    rejection = p.call('team', request(p, 'observe_pr', binding=other['binding'],
                                      event=foreign_merge), want=409)
    assert rejection['ok'] is False and 'result' not in rejection
    assert status(p, batch) == before
    assert projections(p, batch) == {key: observed, other['binding']: other}

    p.action('stop')
    assert p.p.wait(15) == 0
    if previous:
        verify_old(p, previous)
    p.start()
    stable = status(p, batch)
    assert stable[1:] == before[1:] and projections(p, batch)[key] == observed
    assert p.call('team', original)['result'] == {'replay': True}
    assert p.call('team', dict(area='receipt_query', body=original))['result'] == query
    assert status(p, batch) == stable and stable[1] == initial[1] and not git(repo, 'remote')
    p.action('stop')
    assert p.p.wait(15) == 0
    return proof, fields, key, merged


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    cli.add_argument('--previous', type=Path)
    args = cli.parse_args()
    if not __debug__ or not args.exe.is_absolute() or (args.previous and not args.previous.is_absolute()):
        cli.error('须启用断言并指定可信程序绝对路径')
    try:
        exe = args.exe.resolve(strict=True)
        engine = exe.with_name('workflow-batch' + exe.suffix)
        assert exe.is_file() and engine.is_file()
        digest = sha256(exe.read_bytes()).hexdigest()
        previous = args.previous.resolve(strict=True) if args.previous else None
        if previous:
            assert previous.is_file() and previous != exe
            assert sha256(previous.read_bytes()).hexdigest() != digest
            version = subprocess.run([previous, '--version'], capture_output=True, timeout=15, check=True)
            assert version.stdout.decode('utf8').strip() == 'KMOrchestrator（KanaMemoryOrchestrator） 5.46.0'
        with tempfile.TemporaryDirectory(prefix='workflow-s716-git-') as tmp:
            with trial(exe) as p:
                assert p.status()['build'] == digest[:12]
                proof, binding, key, event = exercise(p, engine, Path(tmp).resolve(), previous)
            # The trusted workflow binary has no executor subcommand. It is used
            # solely as the required local config placeholder, with no dispatch.
            with isolated(exe, exe, 'selfhost', digest) as (selfhost, _):
                selfhost_boundary(selfhost, proof, binding, key, event)
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.16a 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    print('S7.16a 通过 · 合成 PR 原号绑定、乱序查回、冷重开与 CLI 对照，无派发')
    print('S7.16a selfhost 通过 · 合格原报告仍拒收两种 Pilot 观察操作')
    if previous:
        print('S7.16a 跨版本通过 · 5.46.0 只读探测拒绝新版账本')
    return 0


if __name__ == '__main__':
    sys.exit(main())
