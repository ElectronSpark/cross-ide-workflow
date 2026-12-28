"""S7.22 replay report protocol on private local fixtures with dispatch disabled.

python -I -B -X utf8 checks/s722_replay.py ABS_HOST ABS_FIXTURE --baseline ABS_5_50_0
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from s713_backend import binary, child_environment, isolated as local_path, read_version, same_json_value
from s714_handoff import packed, raw_team
from s715_boundary import isolated
from s719_handoff import reports
from s719_plan import frozen
from s720_packet import ask, bad_digest, expected, link, register_reports
from smoke import request
from test_revision_inspection import snapshot


PREVIOUS = '5.50.0'
UNRESOLVED = {'kind': 'unresolved'}


def command(p, fields, observation):
    return request(p, 'integration', 'report_replay', **fields, observation=observation)


def reject(p, message, *, actor=1, error=None):
    before = frozen(p)
    office_version = p.status()['team']['version']
    if isinstance(message, bytes):
        result = raw_team(p, message, actor=actor, want=409)
    else:
        result = p.call('team', message, actor=actor, want=409)
    assert result['ok'] is False and 'result' not in result
    if error is not None:
        assert result['error'] == error
    # Rejected mutating envelopes may still have their ordinary request receipt.
    assert frozen(p)[1:] == before[1:] and p.status()['team']['version'] == office_version


def projection(fields, observation):
    digest = observation.get('observed_sha256')
    state = 'unresolved' if digest is None else ('matched' if digest == fields['next_sha256'] else 'different')
    return dict(**fields, observed_sha256=digest, state=state, source='controller_reported_replay')


def cards(p, fields, prior, value):
    current = frozen(p)
    assert current[1] == prior[1] and current[3:] == prior[3:]
    old = {row['id']: row for row in prior[2]}
    new = {row['id']: row for row in current[2]}
    assert old.keys() == new.keys()
    for identity, row in new.items():
        before = old[identity]
        if value is not None and identity in (fields['id'], fields['next']):
            assert same_json_value(row['replay'], value)
            assert before.get('replay') is None
            assert {key: item for key, item in row.items() if key != 'replay'} == {
                key: item for key, item in before.items() if key != 'replay'
            }
        else:
            assert row == before and row.get('replay') is None
    return current


def persist(p, fields, observation, prior):
    envelope = command(p, fields, observation)
    applied = p.call('team', envelope)
    value = projection(fields, observation)
    assert same_json_value(applied, dict(ok=True, result=value))
    cards(p, fields, prior, value)
    return envelope, value


def repeat(p, fields, observation, prior, envelope, value):
    before = frozen(p)
    assert p.call('team', envelope) == dict(ok=True, result=dict(replay=True))
    assert frozen(p) == before
    office_version = p.status()['team']['version']
    duplicate = command(p, fields, observation)
    assert duplicate['request'] != envelope['request']
    assert same_json_value(p.call('team', duplicate), dict(ok=True, result=dict(value, unchanged=True)))
    assert p.status()['team']['version'] == office_version
    assert cards(p, fields, prior, value)[1:] == before[1:]


def stop(p):
    process = p.p
    p.action('stop')
    assert process.wait(15) == 0
    return process


def offline_status(p, exe):
    assert p.p.poll() == 0 and p.path == p.work / 'instance'
    return subprocess.run([exe, 'status', p.path], cwd=p.work, env=child_environment(p.work),
                          capture_output=True, timeout=15)


def readable(result, version):
    assert result.returncode == 0 and not result.stderr
    output = json.loads(result.stdout)
    assert output['build'] == version and type(output['head']) is int
    return output


def offline_reader(p, previous, version, *, reject_previous):
    active = p.path / 'ledger' / 'active'
    witness = active.read_bytes()
    anchor = json.loads(witness)
    assert anchor['pending'] is None
    current = readable(offline_status(p, p.exe), version)
    assert current['head'] == anchor['head']['revision'] and current['tasks'] == 6
    assert active.read_bytes() == witness
    older = offline_status(p, previous)
    if reject_previous:
        assert older.returncode != 0 and not older.stdout
        assert b'InvalidData' in older.stderr and b'Busy' not in older.stderr
    else:
        baseline = readable(older, PREVIOUS)
        assert {key: item for key, item in baseline.items() if key != 'build'} == {
            key: item for key, item in current.items() if key != 'build'
        }
    assert active.read_bytes() == witness and readable(offline_status(p, p.exe), version) == current
    assert active.read_bytes() == witness


def restart(p, process, version, digest):
    p.start()
    live = p.status()
    assert p.p is not process and p.p.poll() is None
    assert live['version'] == version and live['build'] == digest[:12]


def cold_audit(p, prior):
    audit = frozen(p)[3]
    previous = prior[3]
    assert audit['ok'] and not audit['operations']
    assert {key: item for key, item in audit.items() if key not in ('count', 'head')} == {
        key: item for key, item in previous.items() if key not in ('count', 'head')
    }
    assert audit['count'] >= previous['count']
    assert (audit['head'] != previous['head']) == (audit['count'] > previous['count'])
    return (*prior[:3], audit, prior[4])


def pilot_case(p, good, failed, revised, version, digest, previous):
    _, fields = register_reports(p, good, failed, revised)
    reject(p, command(p, fields, UNRESOLVED))
    link(p, failed, revised)
    packet = expected(fields, failed, revised)
    assert ask(p, fields) == packet

    process = stop(p)
    assert read_version(previous, p.work, strict=True) == PREVIOUS
    offline_reader(p, previous, version, reject_previous=False)
    restart(p, process, version, digest)

    p.issue(4)
    prior = frozen(p)
    cards(p, fields, prior, None)
    reject(p, command(p, fields, UNRESOLVED), actor=4)
    for invalid in (
        dict(fields, id=good['id']),
        dict(fields, issue=True),
        dict(fields, issue=1),
        dict(fields, report_sha256=bad_digest(fields['report_sha256'])),
        dict(fields, next_sha256=bad_digest(fields['next_sha256'])),
        dict(fields, next=good['id']),
        dict(fields, source='controller_reported_replay'),
        dict(fields, extra=True),
    ):
        reject(p, command(p, invalid, UNRESOLVED))
    for invalid in (
        None, {}, {'kind': 'matched'}, {'kind': 'observed'},
        dict(kind='observed', observed_sha256=True),
        dict(kind='observed', observed_sha256='a' * 63),
        dict(kind='unresolved', observed_sha256=fields['next_sha256']),
        dict(kind='unresolved', extra=True),
        dict(kind='observed', observed_sha256=fields['next_sha256'], extra=True),
    ):
        reject(p, command(p, fields, invalid))
    original = packed(command(p, fields, UNRESOLVED))
    duplicate = original.replace(b'"kind":"unresolved"', b'"kind":"unresolved","kind":"unresolved"', 1)
    assert duplicate != original
    reject(p, duplicate)
    assert ask(p, fields) == packet

    initial, unresolved = persist(p, fields, UNRESOLVED, prior)
    repeat(p, fields, UNRESOLVED, prior, initial, unresolved)
    process = stop(p)
    offline_reader(p, previous, version, reject_previous=True)
    restart(p, process, version, digest)
    prior = cold_audit(p, prior)
    cards(p, fields, prior, unresolved)
    assert ask(p, fields) == packet

    observation = dict(kind='observed', observed_sha256=fields['next_sha256'])
    conflicting = dict(kind='observed', observed_sha256=bad_digest(fields['next_sha256']))
    reject(p, dict(initial, body=dict(initial['body'], observation=observation)), error='请求号冲突')
    final, matched = persist(p, fields, observation, prior)
    repeat(p, fields, observation, prior, final, matched)
    reject(p, command(p, fields, conflicting))
    reject(p, command(p, fields, UNRESOLVED))
    before_cold = cards(p, fields, prior, matched)
    assert ask(p, fields) == packet

    process = stop(p)
    offline_reader(p, previous, version, reject_previous=True)
    restart(p, process, version, digest)
    prior = cold_audit(p, prior)
    assert cards(p, fields, prior, matched)[1:] == (*before_cold[1:3], prior[3], before_cold[4])
    assert ask(p, fields) == packet
    repeat(p, fields, observation, prior, final, matched)
    before_replay = cards(p, fields, prior, matched)
    assert p.call('team', initial) == dict(ok=True, result=dict(replay=True))
    assert cards(p, fields, prior, matched) == before_replay


def divergent_case(p, good, failed, revised):
    _, fields = register_reports(p, good, failed, revised)
    link(p, failed, revised)
    packet = expected(fields, failed, revised)
    prior = frozen(p)
    initial, unresolved = persist(p, fields, UNRESOLVED, prior)
    assert unresolved['state'] == 'unresolved'
    observation = dict(kind='observed', observed_sha256=bad_digest(fields['next_sha256']))
    envelope, different = persist(p, fields, observation, prior)
    assert different['state'] == 'different' and envelope['request'] != initial['request']
    repeat(p, fields, observation, prior, envelope, different)
    reject(p, command(p, fields, dict(kind='observed', observed_sha256=fields['next_sha256'])))
    reject(p, command(p, fields, UNRESOLVED))
    assert ask(p, fields) == packet


def selfhost_case(p, good, failed, revised):
    _, fields = register_reports(p, good, failed, revised)
    link(p, failed, revised)
    prior = frozen(p)
    reject(p, command(p, fields, UNRESOLVED))
    cards(p, fields, prior, None)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument('exe', type=Path)
    cli.add_argument('fixture', type=Path)
    cli.add_argument('--baseline', type=Path, required=True)
    cli.add_argument('--expected-version', default='5.51.0', metavar='X.Y.Z')
    args = cli.parse_args()
    if (not __debug__ or not all(path.is_absolute() for path in (args.exe, args.fixture, args.baseline))
            or not re.fullmatch(r'(?:0|[1-9][0-9]{0,8})(?:\.(?:0|[1-9][0-9]{0,8})){2}', args.expected_version)
            or tuple(map(int, args.expected_version.split('.'))) < (5, 51, 0)):
        cli.error('须启用断言，并指定受信宿主、旧版宿主和合成执行器的绝对路径')
    try:
        exe, fixture, previous = map(local_path, (args.exe, args.fixture, args.baseline))
        engine = local_path(exe.with_name('workflow-batch' + exe.suffix))
        programs = (exe, engine, fixture, previous)
        digests = [binary(path, synthetic=path == fixture) for path in programs]
        assert len(set(digests)) == len(programs)
        version = args.expected_version
        with TemporaryDirectory(prefix='wr-') as directory:
            source, repo, good, failed, revised = reports(Path(directory).resolve(), engine)
            git_before = snapshot(repo, source)
            with isolated(exe, fixture, 'pilot', digests[0]) as (p, _):
                assert p.status()['version'] == version
                pilot_case(p, good, failed, revised, version, digests[0], previous)
                stop(p)
            assert snapshot(repo, source) == git_before
            for mode, scenario in (('pilot', divergent_case), ('selfhost', selfhost_case)):
                with isolated(exe, fixture, mode, digests[0]) as (p, _):
                    assert p.status()['version'] == version
                    scenario(p, good, failed, revised)
                    stop(p)
                assert snapshot(repo, source) == git_before
        assert [binary(path, synthetic=path == fixture) for path in programs] == digests
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.22 replay report failed at line {line}', file=sys.stderr)
        return 1
    print('PASS Pilot replay report: unresolved, matched, divergent, restart and no dispatch')
    print('PASS replay report boundaries: selfhost refusal and 5.50.0 offline reader rejection')
    return 0


if __name__ == '__main__':
    sys.exit(main())
