"""S7.20b real isolated replay of linked repair evidence.

python -I -B -X utf8 checks/s720_replay.py ABS_HOST ABS_FIXTURE [--expected-version X.Y.Z]
"""
import argparse
from copy import deepcopy
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
from unittest.mock import patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import report_sha256
import repair_replay
from s713_backend import binary, isolated as local_path
from s715_boundary import isolated
from s719_handoff import reports
from s719_plan import frozen
from s720_packet import bad_digest, expected, link, register_reports
from test_revision_inspection import snapshot


def verify_result(result, fields, observed, state):
    assert result == dict(issue=fields['issue'], id=fields['id'], report_sha256=fields['report_sha256'],
                          next=fields['next'], next_sha256=fields['next_sha256'],
                          observed_sha256=observed, state=state)


def run_replay(p, repo, source, failed, revised, fields, engine, digest, *, fault=None):
    before = frozen(p)
    before_git = snapshot(repo, source)
    packet = expected(fields, failed, revised)
    expected_query = dict(area='integration_query', body=dict(op='verification_packet', **fields))
    sequence = []
    private = 's720-private-callback-proof-fake-token'
    real_run = subprocess.run

    def query(message):
        assert message == expected_query
        sequence.append('query')
        if fault == 'unavailable' and sequence.count('query') == 2:
            raise OSError('fixture loses the final query')
        result = p.call('team', message)['result']
        assert result == packet and frozen(p) == before
        if fault == 'wrong-packet':
            return dict(result, revision=dict(result['revision'], report_sha256=bad_digest(fields['next_sha256'])))
        return result

    def spy(command, *args, **kwargs):
        if command[-1] == '--worker':
            sequence.append('worker')
            assert Path(command[0]).resolve() == Path(sys.executable).resolve()
            assert len(command) == 5 and tuple(command[1:3]) == ('-I', '-B')
            assert Path(command[3]).resolve() == Path(repair_replay.__file__).resolve()
            scratch = Path(kwargs['cwd']).resolve()
            assert not scratch.is_relative_to(repo) and not scratch.is_relative_to(source)
            for worktree in before_git[1]:
                assert not scratch.is_relative_to(Path(worktree).resolve())
            raw = kwargs['input']
            line, sep, pack = raw.partition(b'\n')
            assert sep and pack.startswith(b'PACK')
            frame = json.loads(line)
            assert set(frame) == {'batch', 'suite', 'engine', 'engine_sha256'}
            assert frame['batch'] == revised['report']['batch']
            assert frame['suite'] == revised['report']['suite']
            assert Path(frame['engine']).resolve() == engine and frame['engine_sha256'] == digest
            env = kwargs['env']
            assert 'S720_CALLBACK_TOKEN' not in env
            for sensitive in (p.access, p.token, private, fields['report_sha256'], fields['next_sha256']):
                assert sensitive.encode('utf8') not in line and sensitive.encode('utf8') not in pack
                assert all(sensitive not in str(value) for value in [*command, *env.values()])
        return real_run(command, *args, **kwargs)

    with patch.dict(os.environ, {'S720_CALLBACK_TOKEN': private}), patch.object(subprocess, 'run', side_effect=spy):
        if fault is None:
            result = repair_replay.replay(repo, failed, revised, issue=6, query=query,
                                          engine=engine, engine_sha256=digest)
        else:
            try:
                repair_replay.replay(repo, failed, revised, issue=6, query=query, engine=engine,
                                     engine_sha256=bad_digest(digest) if fault == 'wrong-engine' else digest)
            except (OSError, ValueError):
                result = None
            else:
                raise AssertionError('unverified replay was accepted')

    if fault is None or fault == 'unavailable':
        assert sequence == ['query', 'worker', 'query']
    elif fault == 'wrong-packet':
        assert sequence == ['query']
    else:
        assert 'worker' not in sequence
    assert frozen(p) == before and snapshot(repo, source) == before_git
    return result


def cases(exe, fixture, engine, digests, version, source, repo, good, failed, revised):
    with isolated(exe, fixture, 'pilot', digests[0]) as (p, _):
        assert p.status()['version'] == version
        _, fields = register_reports(p, good, failed, revised)
        link(p, failed, revised)
        result = run_replay(p, repo, source, failed, revised, fields, engine, digests[1])
        verify_result(result, fields, fields['next_sha256'], 'matched')
        for fault in ('wrong-packet', 'unavailable', 'wrong-engine'):
            assert run_replay(p, repo, source, failed, revised, fields, engine, digests[1], fault=fault) is None
        before = frozen(p)
        original_process = p.p
        p.action('stop')
        assert original_process.wait(15) == 0
        p.start()
        state = p.status()
        assert p.p.pid != original_process.pid and state['version'] == version and state['build'] == digests[0][:12]
        assert frozen(p)[1:3] == before[1:3]
        result = run_replay(p, repo, source, failed, revised, fields, engine, digests[1])
        verify_result(result, fields, fields['next_sha256'], 'matched')
        p.action('stop')
        assert p.p.wait(15) == 0

    alternate = deepcopy(revised)
    attempt = next(probe for probe in alternate['report']['attempts'] if probe['outcome'] == 'passed')
    attempt['proof'] = bad_digest(attempt['proof'])
    actual_digest = report_sha256(revised['report'])
    assert alternate['id'] == revised['id'] and alternate['report']['tip'] == revised['report']['tip']
    assert report_sha256(alternate['report']) != actual_digest
    with isolated(exe, fixture, 'pilot', digests[0]) as (p, _):
        assert p.status()['version'] == version
        _, fields = register_reports(p, good, failed, alternate)
        link(p, failed, alternate)
        result = run_replay(p, repo, source, failed, alternate, fields, engine, digests[1])
        verify_result(result, fields, actual_digest, 'different')
        p.action('stop')
        assert p.p.wait(15) == 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--expected-version', default='5.50.0', metavar='X.Y.Z')
    args = parser.parse_args()
    if (not __debug__ or not args.exe.is_absolute() or not args.fixture.is_absolute()
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version)):
        parser.error('须启用断言，指定受信程序绝对路径和 X.Y.Z 版本')
    try:
        exe, fixture = local_path(args.exe), local_path(args.fixture)
        engine = local_path(exe.with_name('workflow-batch' + exe.suffix))
        programs = [exe, engine, fixture]
        digests = [binary(path, synthetic=path == fixture) for path in programs]
        assert len(set(digests)) == 3
        with TemporaryDirectory(prefix='workflow-s720-replay-git-') as tmp:
            source, repo, good, failed, revised = reports(Path(tmp).resolve(), engine)
            before = snapshot(repo, source)
            cases(exe, fixture, engine, digests, args.expected_version, source, repo, good, failed, revised)
            assert snapshot(repo, source) == before
        assert [binary(path, synthetic=path == fixture) for path in programs] == digests
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'Pilot replay failed at line {line}', file=sys.stderr)
        return 1
    print('PASS Pilot replay: isolated revision, divergence, restart and no dispatch')
    return 0


if __name__ == '__main__':
    sys.exit(main())
