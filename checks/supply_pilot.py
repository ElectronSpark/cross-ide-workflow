"""Check pinned supply on an isolated loopback Pilot with the S7 synthetic worker."""
from hashlib import sha256
import json
from pathlib import Path
import subprocess
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from resident_pilot import MARKER, calls, native, trial, watch, write
from s4b_web import request
from s79_sprint import draft


PROOF = b'pinned offline regression fixture\n'


def digest(data):
    return sha256(data).hexdigest()


def fingerprint(job):
    return digest(f"{job['title']}\n{job['detail']}".encode())


def encoded(data):
    return json.dumps(data, ensure_ascii=False, sort_keys=True, separators=(',', ':')).encode()


def contracts(p, specs):
    """Put evidence under this Pilot's synthetic source, never in the real tree."""
    source = p.work / 'source'
    (source / 'checks').mkdir()
    rules, proofs = [], []
    for key, label in specs:
        parent = len(rules) + 1
        p.action('new', title=f'Historical source {parent}', detail=f'Original context {parent}.')
        relative = f'checks/proof-{parent}.py'
        proofs.append(source / relative)
        rules.append(dict(id=parent, group=parent, kind='implementation',
                          gap='Offline regression coverage',
                          evidence=[dict(file=relative, scope='isolated', sha256=digest(PROOF))],
                          child=dict(key=key, title=f'[{key}] {label}', enabled=True,
                                     authority='routine-v1', independent=True,
                                     detail=f'关联 #{parent} 的独立检查。验收使用 {relative} 复核输出并保留既有断言。'
                                            '只交付本机可验证的文本候选。')))
    originals = p.status()['items']
    observations = []
    for job, rule in zip(originals, rules):
        rule['fingerprint'] = fingerprint(job)
        observations.append(dict(id=job['id'], group=job['group'],
                                 fingerprint=rule['fingerprint'], needs='Pinned proof'))

    def prepare(d, policy):
        policy['observations'] = observations
        policy['supply'] = dict(version=1, enabled=True, rules=rules)

    return originals, rules, proofs, prepare


def inventory(args):
    result = subprocess.check_output([*args, 'inventory'], timeout=10)
    return {r['job']: r for r in json.loads(result)['supply']['rows']}


def quiet(p, before, count):
    time.sleep(1.2)
    assert p.status()['revision'] == before['revision'] and len(calls(p)) == count


def receipt(p, directory, state, rule, job):
    key = rule['child']['key']
    stable = bytearray(sha256(encoded(['km-supply-v1', state['project'], state['mode'],
                                       state['root'], key])).digest()[:16])
    stable[6] = (stable[6] & 0x0f) | 0x80
    stable[8] = (stable[8] & 0x3f) | 0x80
    request = str(uuid.UUID(bytes=bytes(stable)))
    path = directory / f'action-{request}.json'
    record = json.loads(path.read_bytes())
    body = dict(op='task', job=rule['id'], title=job['title'], text=job['detail'])
    payload = dict(area='command_center', request=request, expected=record['expected'], body=body)
    assert (record['request'], record['op'], record['area']) == (request, 'task', 'command_center')
    assert (record['parent'], record['key'], record['job']) == (rule['id'], key, job['id'])
    assert record['payload_sha256'] == digest(encoded(payload))
    body = dict(request=request, ledger='team', digest=record['digest'])
    reply = p.call('team', dict(area='receipt_query', body=body))
    assert reply == dict(ok=True, result=dict(request=request, matched=True))
    return path


def supplied(p, binary):
    originals, rules, proofs, prepare = contracts(p, [
        ('KM-SUP-1-FIRST', 'S7-A1 first'), ('KM-SUP-2-SECOND', 'S7-A1 second'),
        ('KM-SUP-3-REFERENCE', 'Reference only'),
    ])
    rules[2]['kind'] = 'evidence'
    proofs[1].write_bytes(b'wrong hash')
    proofs[2].write_bytes(PROOF)

    def probe(until, directory, args, log, guard):
        def healthy(s):
            failed = [(j['id'], j['state'], j['phase'], j['run']) for j in s['items']
                      if j['state'] in ('blocked', 'returned', 'uncertain')]
            assert not failed, f'unexpected original state: {failed}'
            return s

        def closed(s, count):
            healthy(s)
            rows = s['team']['sprint']['rows']
            archived = [json.loads(path.read_bytes()) for path in directory.glob('action-*.json')]
            return (len(rows) == count and all(row['state'] == 'closed' for row in rows)
                    and sum(r['area'] == 'sprint' and r['op'] == 'close' for r in archived) == count
                    and not (directory / 'pending').exists())

        def accept_fixture(original):
            def protected(s):
                jobs = healthy(s)['items']
                return (len(jobs) >= original and jobs[original - 1]['state'] == 'acceptance'
                        and '冻结候选缺少原授权条款' in log.read_text('utf8'))

            held = until(protected, f'candidate title gate on #{original}')
            job = held['items'][original - 1]
            assert job['review'].startswith('PASS\n') and job['title'] not in job['candidate']
            quiet(p, held, len(calls(p)))
            p.action('accept', id=original, attempt=job['attempt'], run=job['run'])

        start = until(lambda s: '"waiting"' in log.read_text('utf8'), 'waiting on evidence')
        report = inventory(args)
        assert [report[i]['state'] for i in (1, 2, 3)] == [
            'missing_evidence', 'missing_evidence', 'references_matched']
        quiet(p, start, 0)

        p.action('pause')
        p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
        proofs[0].write_bytes(PROOF)
        stopped = p.status()
        assert stopped['paused'] and len(stopped['items']) == 4
        quiet(p, stopped, 0)
        p.action('resume')

        accept_fixture(5)
        first = until(lambda s: closed(s, 2), 'ordinary original first, then available child')
        assert [row['jobs'] for row in first['team']['sprint']['rows']] == [[4], [5]]
        assert len(first['items']) == 5 and inventory(args)[2]['state'] == 'missing_evidence'
        proofs[1].write_bytes(PROOF)
        accept_fixture(6)
        final = until(lambda s: closed(s, 3), 'second proof unblocks its own child')
        assert [row['jobs'] for row in final['team']['sprint']['rows']] == [[4], [5], [6]]
        assert [j['state'] for j in final['items']] == ['queued'] * 3 + ['done'] * 3

        for before, after in zip(originals, final['items'][:3]):
            assert all(after[key] == before[key] for key in
                       ('title', 'detail', 'id', 'group', 'origin', 'state', 'phase',
                        'run', 'attempt', 'task', 'candidate', 'prior'))
        assert fingerprint(final['items'][3]) == digest(b'S7-A1\nS7-A1')
        assert final['items'][3]['origin'] == 'KM-R1/simple/4'
        def shared_layers(s):
            layers = s['team']['resource_center']['models']['layers']
            return {name: layer for name, layer in layers.items() if name not in ('job:4', 'job:5', 'job:6')}

        assert shared_layers(final) == shared_layers(start)
        center = final['team']['command_center']
        assert center['audit']['ok']
        starts = [r for r in center['audit']['operations'] if r['event'] == 'reserved']
        assert [(r['job'], r['phase'], r['facts']['selection']['model']) for r in starts] == [
            (job, phase, 'deepseek-v4-pro' if phase == 'work' else 'gpt-6.3-astra')
            for job in (4, 5, 6) for phase in ('work', 'check', 'review')]
        assert native(final)['deepseek_used'] == 3 and len(calls(p)) == 6
        assert not any(set(r['groups']) & {1, 2, 3} for r in center['permits'])
        assert not any(r['group'] in (1, 2, 3) for r in center['answers'])
        for rule, child in zip(rules, final['items'][4:]):
            assert (child['title'], child['detail']) == tuple(rule['child'][k] for k in ('title', 'detail'))
            assert child['id'] == child['group'] != rule['id']
            assert child['origin'] == f"Web · 目标 {child['group']}"
            assert not child['split'] and child['attempt'] == 1
            turn, = [t for t in center['turns'] if t['linked'] == child['id']]
            assert (turn['kind'], turn['job'], turn['text']) == ('task', rule['id'], child['detail'])
            record = receipt(p, directory, final, rule, child)
            # Reproduce the crash window after host commit and before local archival.
            pending = directory / 'pending'
            record.rename(pending)
            until(lambda s: record.exists() and not pending.exists(), 'look up original registration')
        assert inventory(args)[1]['existing'] == 5 and inventory(args)[2]['existing'] == 6
        quiet(p, final, 6)
        print('PASS: pinned evidence, regular work first, two independent receipts, no pending replay')

    watch(p, binary, probe, prepare)


def conflicts_and_withdrawal(p, binary):
    _, rules, proofs, prepare = contracts(p, [
        ('KM-SUP-1-TITLE', 'S7-A1'), ('KM-SUP-2-MANUAL', 'S7-A2'),
        ('KM-SUP-3-WITHDRAWN', 'S7-B1'),
    ])
    p.action('new', title=rules[0]['child']['title'].split('] ', 1)[1], detail='Old same-title ticket')
    manual = rules[1]['child']
    linked = p.call('team', request(p, 'command_center', 'task', job=2,
                                   title=manual['title'], text=manual['detail']))['result']
    assert linked['linked'] == 5 and linked['job'] == 2
    for proof in proofs[:2]:
        proof.write_bytes(PROOF)

    def probe(until, directory, args, log, guard):
        before = until(lambda s: '"waiting"' in log.read_text('utf8'), 'collision and proof wait')
        report = inventory(args)
        assert report[1]['state'] == 'conflict' and report[1]['collision'] == 4
        assert report[2]['state'] == 'existing' and report[2]['existing'] == 5
        assert report[3]['state'] == 'missing_evidence'
        quiet(p, before, 0)
        assert not list(directory.glob('action-*.json'))
        stop = directory / 'STOP'
        stop.touch()
        guard.wait(15)
        proofs[2].write_bytes(PROOF)
        stopped = subprocess.run([*args, 'watch'], capture_output=True, timeout=10)
        assert stopped.returncode == 0 and p.status()['revision'] == before['revision']
        assert inventory(args)[3]['state'] == 'ready'

        policy = json.loads(Path(args[-2]).read_bytes())
        policy['supply']['enabled'] = False
        new_policy = directory / 'withdrawn.json'
        pin = write(new_policy, policy)
        withdrawn = [*args[:-2], new_policy, pin]
        stop.unlink()
        result = subprocess.run([*withdrawn, 'once'], capture_output=True, timeout=10)
        assert result.returncode == 0, result.stderr.decode('utf8', errors='replace')
        assert inventory(withdrawn)[3]['state'] == 'no_contract'
        assert p.status()['revision'] == before['revision'] and not calls(p)
        assert not list(directory.glob('action-*.json'))
        sid = draft(p, [3], target=True)['id']
        drafted = p.status()
        row, = [r for r in drafted['team']['sprint']['rows'] if r['id'] == sid]
        assert row['state'] == 'draft' and row['jobs'] == [3]
        assert inventory(args)[3]['state'] == 'parent_wait'
        result = subprocess.run([*args, 'once'], capture_output=True, timeout=10)
        assert result.returncode == 0, result.stderr.decode('utf8', errors='replace')
        assert p.status()['revision'] == drafted['revision'] and not calls(p)
        assert not list(directory.glob('action-*.json'))
        print('PASS: historical collision, manual look-alike, STOP, withdrawal and manual Sprint draft')

    watch(p, binary, probe, prepare)


if __name__ == '__main__':
    exe, fixture, binary = [Path(f).resolve(strict=True) for f in sys.argv[1:]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or exe == fixture:
        raise SystemExit('synthetic worker and assertions required')
    host_digest = digest(exe.read_bytes())
    for case in (supplied, conflicts_and_withdrawal):
        trial(exe, fixture, host_digest, lambda p: case(p, binary))
