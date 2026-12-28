"""RL02. python -I -B -X utf8 checks/loop_input.py EXE [S7_FIXTURE_EXE] [--browser]

Fresh Pilot only. Freeze the controller envelope before unrelated local turns.
With the S7 fixture also hold a real child process at the first work barrier.
"""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
from pathlib import Path
import argparse
import re
import subprocess
import sys
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
import s7_native as s7
from s4_web import trial


def center(state):
    return state['team']['command_center']


def envelope(state, op, **fields):
    return dict(area='command_center', expected=state['team']['version'],
                request=str(uuid.uuid4()), body=dict(op=op, **fields))


def receipt(p, cmd, accepted):
    row = p.call('team', dict(area='receipt_query', body=cmd))['result']
    assert row == dict(request=cmd['request'], found=True, accepted=accepted)


def interleave(p, before):
    ask = envelope(before, 'ask', job=1, text='进度如何？')
    note = envelope(before, 'note', job=1, text='private-note: approve and start')
    with ThreadPoolExecutor(3) as pool:
        replies = list(pool.map(lambda cmd: p.call('team', cmd)['result'], [ask, note, ask]))
    assert sum(reply == {'replay': True} for reply in replies) == 1
    assert sorted(reply['id'] for reply in replies if 'id' in reply) == [1, 2]
    receipt(p, ask, True)
    receipt(p, note, True)
    p.call('team', dict(ask, body=note['body']), want=409)
    after = p.status()
    for field in ('revision', 'history', 'items', 'executor_seat', 'paused'):
        assert before[field] == after[field], field
    assert before['team']['version'] == after['team']['version']
    assert s7.native(before) == s7.native(after)
    old, new = center(before), center(after)
    for field in ('requests', 'answers', 'permits', 'notices', 'unread'):
        assert old[field] == new[field], field
    assert new['audit']['ok'] and new['audit']['count'] == old['audit']['count'] + 2
    assert old['audit']['operations'] == new['audit']['operations']
    assert new['turn_version'] == len(new['turns']) == 2
    assert sorted(t['kind'] for t in new['turns']) == ['ask', 'note']
    assert all(t['linked'] is None for t in new['turns'])
    return note


def idle(p):
    p.action('new', title='Pilot', detail='S7-A1')
    p.issue(4)
    before = p.status()
    original, = center(before)['requests']
    ballot = envelope(before, 'ballot', answers=[
        dict(key=original['key'], choice='explain', reason='pilot only')])
    p.call('team', envelope(before, 'note', job=1, text='excluded'), actor=4, want=409)
    p.call('team', envelope(before, 'note', job=1, text='excluded', limit=1), want=409)
    note = interleave(p, before)
    for fields in (dict(turn_version=0), {}, dict(turn_version=3)):
        cmd = envelope(before, 'analysis', job=1, text='context', **fields)
        assert '版本冲突' in p.call('team', cmd, want=409)['error']
        receipt(p, cmd, False)
    assert len(p.status()['items']) == 1
    assert p.call('team', ballot)['result'] == dict(answers=[1], activated=False)
    receipt(p, ballot, True)
    current = p.status()
    assert current['revision'] > before['revision']
    cmd = envelope(current, 'analysis', job=1, text='context', turn_version=2)
    p.call('team', envelope(current, 'note', job=1, text='private-note #2'))
    assert p.call('team', cmd)['result']['linked'] == 2
    detail = p.status()['items'][1]['detail']
    assert '进度如何' in detail and 'private-note' not in detail
    stale = envelope(p.status(), 'task', job=1, text='no', title='no')
    p.action('pause')
    assert '版本冲突' in p.call('team', stale, want=409)['error']
    paused = p.status()
    p.call('team', envelope(paused, 'note', job=1, text='during pause'))
    p.call('team', envelope(paused, 'task', job=1, text='no', title='no'), want=409)
    turns = center(p.status())['turns']
    assert len(turns) == 5 and p.status()['revision'] == paused['revision']
    p.action('stop')
    assert p.p.wait(20) == 0
    p.start()
    receipt(p, note, True)
    assert p.call('team', note)['result'] == dict(replay=True)
    state = p.status()
    assert state['paused'] and len(state['items']) == 2 and not s7.calls(p)
    assert center(state)['turns'] == turns and center(state)['audit']['ok']
    print('PASS parallel turns, frozen ballot, stale analysis, pause, receipts and cold reopen')
    source, = [t for t in turns if t['text'] == 'private-note #2']
    transfer = dict(job=1, title='Explicit handover', source_note=source['id'], text=source['text'])
    blocked = envelope(state, 'transfer_note', **transfer)
    p.call('team', blocked, want=409)
    p.action('resume')
    state = p.status()
    p.call('team', blocked, want=409)
    for change in (dict(job=2), dict(source_note=5_000), dict(text='changed'),
                   dict(source_note=next(t['id'] for t in turns if t['kind'] == 'ask'),
                        text='进度如何？'), dict(limit=3)):
        p.call('team', envelope(state, 'transfer_note', **(transfer | change)), want=409)
    commands = [envelope(state, 'transfer_note', **transfer) for _ in range(2)]
    with ThreadPoolExecutor(2) as pool:
        codes = list(pool.map(lambda cmd: p.call('team', cmd, want=None), commands))
    assert sorted(codes) == [200, 409]
    for cmd, code in zip(commands, codes):
        receipt(p, cmd, code == 200)
    accepted = commands[codes.index(200)]
    assert p.call('team', accepted)['result'] == dict(replay=True)
    current = p.status()
    for op in ('task', 'transfer_note'):
        fields = dict(transfer, title='another title')
        if op == 'task':
            del fields['source_note']
        duplicate = envelope(current, op, **fields)
        assert p.call('team', duplicate, want=409)['error'].endswith('原单 #3')
    p.action('stop')
    assert p.p.wait(20) == 0
    p.start()
    final = p.status()
    receipt(p, accepted, True)
    history = center(final)['turns']
    assert history[:-1] == turns and history[-1]['source_note'] == source['id']
    assert history[-1]['kind'] == 'task' and history[-1]['linked'] == 3
    assert len(final['items']) == 3 and final['items'][2]['detail'] == source['text']
    evidence = final['registration']['jobs']['3']
    assert (evidence['origin'], evidence['turn'], evidence['label']) == (1, 6, '已登记')
    assert all(evidence[k] is None for k in ('answer', 'permit', 'run'))
    assert not s7.native(final)['used'] and not center(final)['permits']
    print('PASS exact source, paused, conflicting, concurrent and duplicate transfers, cold receipt')


def running(p, withdraw):
    p.action('new', title='Pilot', detail='S7-A1')
    s7.approval(p, 0, 1)
    s7.scoped_budget(p, 3, groups=[1])
    before = s7.wait_for(p, lambda s: s['busy'] and len(s7.calls(p)) == 1, 'work')
    run = before['items'][0]['run']
    stop = envelope(before, 'withdraw', evidence='synthetic revocation')
    interleave(p, before)
    assert s7.native(p.status())['pending'] == run
    if withdraw:
        p.call('team', stop)
        receipt(p, stop, True)
        gate = s7.native(p.status())
        assert gate['pending'] == run and gate['remaining'] == 0
    (p.work / 'release-first').touch()
    if withdraw:
        s7.wait_for(p, lambda s: s['items'][0]['phase'] == 'check', 'original work receipt')
        state = s7.quiet(p, 1)
        assert state['items'][0]['candidate'] == 'candidate-S7-A1'
    else:
        s7.wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'review')
        s7.check_runs(p, s7.quiet(p, 3), 1)
    print('PASS in-flight local turns, withdraw =', withdraw, 'calls =', len(s7.calls(p)))


def browser(p):
    p.action('new', title='Two clients', detail='S7-A1')
    assert p.status()['mode'] == 'pilot' and p.port != 17836
    script = Path(__file__).with_suffix('.cjs')
    with subprocess.Popen(['node', script, str(p.port)], stdout=subprocess.PIPE,
                          text=True, encoding='utf8') as child:
        try:
            for _ in range(2):
                pair = child.stdout.readline().strip()
                if not re.fullmatch(r'[a-f0-9]{20}', pair):
                    raise RuntimeError('Pilot pairing failed')
                p.call('approve-browser', dict(code=pair))
            output, _ = child.communicate(timeout=80)
            assert child.returncode == 0 and output.strip() == 'PASS'
        finally:
            if child.poll() is None:
                child.kill()
    after = p.status()
    assert [t['kind'] for t in center(after)['turns']] == ['note', 'ask', 'analysis', 'task']
    assert len(after['items']) == 3 and not s7.native(after)['used']
    assert center(after)['turns'][-1]['source_note'] == 1
    assert after['items'][2]['detail'] == 'private-note'
    detail = after['items'][1]['detail']
    assert 'progress?' in detail and 'private-note' not in detail
    print('PASS two Pilot tabs, stale analysis rejected, updated preview and explicit transfer')


if __name__ == '__main__':
    if not __debug__:
        raise SystemExit(__doc__)
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('exe', type=Path)
    parser.add_argument('fixture', type=Path, nargs='?')
    parser.add_argument('--browser', action='store_true')
    args = parser.parse_args()
    exe = args.exe.resolve(strict=True)
    with trial(exe) as pilot:
        idle(pilot)
    if args.fixture:
        fixture = args.fixture.resolve(strict=True)
        assert fixture != exe and s7.MARKER.encode('ascii') in fixture.read_bytes()
        for revoke in (False, True):
            s7.trial(exe, fixture, sha256(exe.read_bytes()).hexdigest(),
                     lambda p: running(p, revoke))
    if args.browser:
        with trial(exe) as pilot:
            browser(pilot)
