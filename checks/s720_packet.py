"""S7.20a read-only verification packet for a linked original report.

python -I -B -X utf8 checks/s720_packet.py ABS_HOST ABS_FIXTURE --expected-version 5.50.0 [--baseline ABS_5_49_0]
"""
import argparse
from copy import deepcopy
from pathlib import Path
import re
import sys
from tempfile import TemporaryDirectory

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import report_sha256
from s713_backend import binary, isolated as local_path
from s714_handoff import packed, raw_team
from s715_boundary import isolated
from s719_handoff import reports
from s719_plan import card, frozen, identity, query, register_items, worktree_snapshot
from smoke import record, request


def ask(p, fields, *, op='verification_packet', actor=1, want=200, **context):
    before = frozen(p)
    message = dict(area='integration_query', body=dict(op=op, **fields))
    message.update(context)
    reply = p.call('team', message, actor=actor, want=want)
    assert frozen(p) == before
    if want == 200:
        assert reply['ok'] is True
        return reply['result']
    assert reply['ok'] is False and 'result' not in reply
    return reply


def register_reports(p, good, failed, revised):
    register_items(p)
    assert record(p, good)['issue'] is None
    assert record(p, failed)['issue'] == 6
    assert record(p, revised)['issue'] is None
    old = identity(p, failed)
    next_card = card(p, revised)
    assert old['report_sha256'] == report_sha256(failed['report'])
    assert next_card['report_sha256'] == report_sha256(revised['report'])
    return old, dict(**old, next=revised['id'], next_sha256=next_card['report_sha256'])


def link(p, failed, revised):
    result = p.call('team', request(
        p, 'integration', 'link_repair', old=failed['id'], next=revised['id'], issue=6,
        reason='isolated fixed suite confirms revised candidates',
    ))['result']
    assert result['source'] == 'controller_linked_evidence'
    assert result['affected'] == [1, 2] and result['dependency_only'] == [4]


def expected(fields, failed, revised):
    old, next_report = failed['report'], revised['report']
    assert old['suite'] == next_report['suite'] and old['tip'] == next_report['batch']['base']
    old_rows = {row['pr']: row for row in old['batch']['changes']}
    changes = []
    for pr, row in zip([1, 2, 4], next_report['batch']['changes'], strict=True):
        assert row['pr'] == pr and row['jobs'] == [pr]
        assert row['needs'] == ([1] if pr == 4 else [])
        assert row['head'] != old_rows[pr]['head']
        changes.append(dict(pr=pr, jobs=[pr], old_head=old_rows[pr]['head'],
                            new_head=row['head'], needs=row['needs']))
    return dict(issue=6, source='controller_linked_evidence', suite=old['suite'],
                original=dict(id=failed['id'], report_sha256=fields['report_sha256'], tip=old['tip']),
                revision=dict(id=revised['id'], report_sha256=fields['next_sha256'], tip=next_report['tip']),
                changes=changes, diagnosis=[[1, 2]], affected=[1, 2], dependency_only=[4])


def bad_digest(value):
    return 'a' * 64 if value != 'a' * 64 else 'b' * 64


def pilot_case(p, good, failed, revised, version, digest):
    old, fields = register_reports(p, good, failed, revised)
    ask(p, fields, want=409)
    ask(p, dict(fields, issue=1), want=409)
    initial = frozen(p)
    link(p, failed, revised)
    linked = frozen(p)
    assert linked[0][0] == initial[0][0] + 1 and linked[1] == initial[1]
    packet = expected(fields, failed, revised)
    assert ask(p, fields) == packet

    p.issue(4)
    ask(p, fields, actor=4, want=409)
    ask(p, fields, op='repair_plan', want=409)
    ask(p, fields, area='integration', want=409)
    ask(p, fields, expected=p.status()['team']['version'], want=409)
    for invalid in [
        dict(fields, issue=1),
        dict(fields, issue=True),
        dict(fields, report_sha256=bad_digest(fields['report_sha256'])),
        dict(fields, next=good['id'], next_sha256=report_sha256(good['report'])),
        dict(fields, next_sha256=bad_digest(fields['next_sha256'])),
        dict(fields, next_sha256={'value': fields['next_sha256']}),
        dict(fields, original=old),
    ]:
        ask(p, invalid, want=409)

    # Alter only one observation proof. The same Git tip and batch identity are
    # insufficient to query a packet for this unlinked report variant.
    variant = deepcopy(revised)
    variant['report']['attempts'][0]['proof'] = bad_digest(variant['report']['attempts'][0]['proof'])
    assert variant['id'] == revised['id'] and variant['report']['tip'] == revised['report']['tip']
    variant_digest = report_sha256(variant['report'])
    assert variant_digest != fields['next_sha256']
    ask(p, dict(fields, next_sha256=variant_digest), want=409)

    before_wire = frozen(p)
    raw = packed(dict(area='integration_query', body=dict(op='verification_packet', **fields)))
    duplicate = raw.replace(b'"issue":6', b'"issue":6,"issue":6', 1)
    assert duplicate != raw
    rejection = raw_team(p, duplicate, want=409)
    assert rejection['ok'] is False and 'result' not in rejection
    assert frozen(p) == before_wire

    before_cold = frozen(p)
    process = p.p
    p.action('stop')
    assert process.wait(15) == 0
    p.start()
    live = p.status()
    assert p.p.pid != process.pid and live['version'] == version and live['build'] == digest[:12]
    assert frozen(p)[1:3] == before_cold[1:3]
    assert ask(p, fields) == packet
    assert query(p, old)['linked'] == dict(next=revised['id'], source='controller_linked_evidence')


def unsupported_case(p, good, failed, revised, *, selfhost=False):
    old, fields = register_reports(p, good, failed, revised)
    link(p, failed, revised)
    rejection = ask(p, fields, want=409)
    if selfhost:
        assert 'Pilot' in rejection['error']
    else:
        assert query(p, old)['linked'] == dict(next=revised['id'], source='controller_linked_evidence')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path)
    parser.add_argument('--expected-version', default='5.50.0', metavar='X.Y.Z')
    parser.add_argument('--baseline', type=Path)
    args = parser.parse_args()
    if (not __debug__ or not args.exe.is_absolute() or not args.fixture.is_absolute()
            or (args.baseline is not None and not args.baseline.is_absolute())
            or not re.fullmatch(r'[0-9]+\.[0-9]+\.[0-9]+', args.expected_version)):
        parser.error('须启用断言，指定受信程序绝对路径和 X.Y.Z 版本')
    try:
        exe, fixture = local_path(args.exe), local_path(args.fixture)
        engine = local_path(exe.with_name('workflow-batch' + exe.suffix))
        baseline = local_path(args.baseline) if args.baseline else None
        programs = [exe, engine, fixture] + ([baseline] if baseline else [])
        digests = [binary(path, synthetic=path == fixture) for path in programs]
        assert len(set(digests)) == len(programs)
        with TemporaryDirectory(prefix='workflow-s720-packet-git-') as tmp:
            _source, repo, good, failed, revised = reports(Path(tmp).resolve(), engine)
            worktrees = worktree_snapshot(repo)
            for host, mode, version, digest in [
                (exe, 'pilot', args.expected_version, digests[0]),
                (exe, 'selfhost', args.expected_version, digests[0]),
                *([(baseline, 'pilot', '5.49.0', digests[-1])] if baseline else []),
            ]:
                with isolated(host, fixture, mode, digest) as (p, _):
                    assert p.status()['version'] == version
                    if mode == 'pilot' and host == exe:
                        pilot_case(p, good, failed, revised, version, digest)
                    else:
                        unsupported_case(p, good, failed, revised, selfhost=mode == 'selfhost')
                    p.action('stop')
                    assert p.p.wait(15) == 0
                assert worktree_snapshot(repo) == worktrees
                label = 'baseline' if host == baseline else mode
                print(f'S7.20a {label} 通过 · 独立 Pilot/自托管边界，无派发', flush=True)
        assert [binary(path, synthetic=path == fixture) for path in programs] == digests
    except Exception as exc:
        trace = exc.__traceback__
        line = 0
        while trace is not None:
            if trace.tb_frame.f_code.co_filename == __file__:
                line = trace.tb_lineno
            trace = trace.tb_next
        print(f'S7.20a 失败 · 第 {line} 行', file=sys.stderr)
        return 1
    return 0


if __name__ == '__main__':
    sys.exit(main())
