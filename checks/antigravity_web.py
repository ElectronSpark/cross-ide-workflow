"""工单 10。用临时 pilot、回环 HTTP 和真实代理管道验证接入，不启动 IDE 或供应商。"""
import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import uuid

sys.path.insert(0, str(Path(__file__).resolve().parent))
from s4_web import trial


ACTOR, OTHER = 40004, 29
PROTOCOL = '2025-06-18'
INTERFACES = ['inbox', 'decisions', 'knowledge', 'receipt', 'action']
TOOLS = {'workflow_' + name for name in ('connect', 'summary', *INTERFACES)}
ENV = {k: os.environ[k] for k in ('SYSTEMROOT', 'WINDIR') if k in os.environ}


def params(name, args):
    return dict(name='workflow_' + name, arguments=args or {})


@contextmanager
def stdio(cmd, root, check_output):
    """持续使用同一条管道，使断线、换代和撤权检查覆盖旧进程。"""
    with ThreadPoolExecutor(2) as pool, subprocess.Popen(
            [*cmd, 'stdio'], cwd=root, env=ENV, stdin=subprocess.PIPE,
            stdout=subprocess.PIPE, stderr=subprocess.PIPE) as child:
        errors = pool.submit(child.stderr.read)
        seq = 0

        def rpc(method, body=None, notify=False):
            nonlocal seq
            frame = dict(jsonrpc='2.0', method=method, params=body or {})
            if not notify:
                seq += 1
                frame['id'] = seq
            child.stdin.write(json.dumps(frame).encode() + b'\n')
            child.stdin.flush()
            if notify:
                return
            line = pool.submit(child.stdout.readline, 65537).result(timeout=16)
            assert len(line) <= 65536 and line.endswith(b'\n')
            check_output(line)
            reply = json.loads(line)
            assert reply['jsonrpc'] == '2.0' and reply['id'] == seq
            assert ('error' in reply) != ('result' in reply)
            return reply

        def tool(name, args=None, *, denied=False):
            reply = rpc('tools/call', params(name, args))
            result = reply.get('result', {})
            failed = 'error' in reply or result.get('isError') is True
            assert failed == denied, (name, seq)
            if denied:
                assert 'structuredContent' not in result and 'ag-material' not in str(reply)
                return
            content, = result['content']
            assert content['type'] == 'text'
            data = json.loads(content['text'])
            assert result.get('structuredContent', data) == data
            return data

        try:
            init = dict(protocolVersion=PROTOCOL, capabilities={},
                        clientInfo=dict(name='workflow-pilot', version='1'))
            assert 'error' in rpc('tools/list')
            assert 'error' in rpc('initialize', dict(init, protocolVersion='other'))
            hello = rpc('initialize', init)['result']
            assert hello['protocolVersion'] == PROTOCOL
            assert set(hello['capabilities']) == {'tools'}
            tool('connect', denied=True)
            rpc('notifications/initialized', notify=True)
            tools = rpc('tools/list')['result']['tools']
            assert sorted(t['name'] for t in tools) == sorted(TOOLS)
            yield tool
        finally:
            try:
                child.stdin.close()
                code = child.wait(timeout=6)
            finally:
                if child.poll() is None:
                    child.kill()
                    child.wait(timeout=6)
            check_output(errors.result(timeout=6))
        assert code == 0 and not child.stdout.read(1)


def check(p, exe):
    state = p.status()
    root, binding = p.work/'source', p.path/'antigravity.json'
    assert state['mode'] == 'pilot' and state['pid'] == p.p.pid and not state['busy']
    assert Path(state['root']).samefile(root) and not binding.exists()
    cmd = [exe, '--runtime', p.path]
    secrets = {p.access, p.token}

    def check_output(raw):
        assert all(s.encode() not in raw for s in secrets)
        assert all(marker not in raw for marker in (b'other-private', b'blind-candidate', b'new-unclaimed'))

    def cli(name='connect', args=None, *, cwd=root, denied=False):
        mode = 'connect' if name == 'connect' and args is None else 'call'
        data = b'' if mode == 'connect' else json.dumps(params(name, args)).encode()
        child = subprocess.run([*cmd, mode], input=data, cwd=cwd, env=ENV,
                               capture_output=True, timeout=16)
        check_output(child.stdout)
        check_output(child.stderr)
        if denied:
            assert child.returncode != 0 and b'ag-material' not in child.stdout + child.stderr
            return
        assert child.returncode == 0, name
        return json.loads(child.stdout)

    def status(enabled, transport=''):
        link = p.status()['team']['gateway']['antigravity']
        assert link['actor'] == ACTOR and link['enabled'] is enabled
        assert link['connected'] is bool(transport) and link['transport'] == transport
        assert bool(link['last_seen']) is bool(transport)
        if not enabled and binding.exists():
            assert json.loads(binding.read_bytes()) == {'disabled': True}

    def guarded(op):
        guard = p.status()['team']['gateway']['antigravity']['guard']
        assert type(guard) is int
        return dict(op=op, actor=ACTOR, guard=guard)

    def change(op):
        packet = guarded(op)
        p.call('seat', dict(op=op, actor=ACTOR), want=400)
        assert p.call('seat', packet) == {'ok': True}
        p.call('seat', packet, want=400)

    def load_binding():
        status(True)
        config = json.loads(binding.read_bytes())
        assert set(config) == {'root', 'actor', 'seat', 'port', 'epoch'}
        assert Path(config['root']).samefile(root) and config['port'] == p.port
        assert config['actor'] == ACTOR and config['epoch']
        assert config['seat'] and config['seat'] not in secrets
        secrets.update((p.token, config['seat']))
        p.seats[ACTOR] = config['seat']
        return config['epoch']

    def version():
        return p.status()['team']['version']

    def action(op, **fields):
        return dict(epoch=epoch, request=str(uuid.uuid4()), expected=version(),
                    body=dict(op=op, **fields))

    def summary(data, pending, transport='stdio'):
        snapshot = p.status()
        assert set(data) == {'actor', 'version', 'protocol', 'paused', 'pending', 'epoch', 'tools',
                             'interfaces', 'transport'}
        assert data['interfaces'] == INTERFACES and data['transport'] == transport
        assert data['actor'] == ACTOR and data['version'] == snapshot['team']['version']
        assert data['paused'] is snapshot['paused'] and data['pending'] == pending
        assert data['protocol'] == 1 and data['epoch'] == epoch and sorted(data['tools']) == sorted(TOOLS)

    def receipt(call, req, accepted):
        data = call('receipt', dict(request=req))
        assert data == dict(actor=ACTOR, epoch=epoch, request=req, found=accepted is not None,
                            accepted=accepted)

    cli(denied=True)
    for actor in (1, OTHER):
        p.call('seat', dict(guarded('ag_enable'), actor=actor), want=400)
    p.call('seat', guarded('ag_enable'), want=400)
    for operation in ('issue', 'observe', 'revoke'):
        p.call('seat', dict(op=operation, actor=ACTOR), want=400)
    status(False)
    assert not binding.exists()
    for actor in (ACTOR, OTHER, 4, 5):
        p.team(1, 'inbox_role', role=actor, active=True)
    deadline = int(time.time()) + 600
    for role, label in ((ACTOR, 'ag'), (OTHER, 'other-private')):
        p.team(1, 'inbox_send', mode='each', roles=[role], until=deadline,
               summary=label+'-subject', material=label+'-material')
        p.team(1, 'knowledge_add', layer='project', scope='pilot', readers=[role],
               summary=label+'-note', refs=[], expires=deadline)
    p.team(1, 'decision_open', question='ag-vote', candidate='blind-candidate', options=['A', 'B'],
           voters=[ACTOR, OTHER], required=[ACTOR], threshold=2, blind=4, operator=5,
           deadline=deadline, depth=2, budget=2)
    p.issue(OTHER)
    secrets.add(p.seats[OTHER])
    foreign = str(uuid.uuid4())
    p.call('team', dict(area='inbox', request=foreign, expected=version(),
                        body=dict(op='inbox_take', id=2)), OTHER)
    change('ag_enable')
    epoch = load_binding()
    p.call('status', actor=ACTOR, want=403)
    p.call('seat', guarded('ag_disable'), actor=ACTOR, want=403)
    cli(cwd=p.work, denied=True)
    cli('inbox', cwd=p.work, denied=True)
    with stdio(cmd, p.work, check_output) as outside:
        outside('connect', denied=True)
    status(True)
    before = version()
    summary(cli(), 1, 'local')
    summary(cli('summary'), 1, 'local')
    status(True, 'local')
    with stdio(cmd, root, check_output) as tool:
        for name in ('summary', 'inbox', 'knowledge', 'decisions'):
            tool(name, denied=True)
        tool('receipt', dict(request=foreign), denied=True)
        tool('action', action('inbox_take', id=1), denied=True)
        for call in (cli, tool):
            call('connect', dict(actor=1), denied=True)
            call('connect', dict(actor=OTHER), denied=True)
        summary(tool('connect'), 1)
        status(True, 'stdio')
        summary(tool('summary'), 1)
        tool('send', denied=True)
        inbox = tool('inbox')
        assert inbox == cli('inbox') and 'ag-material' not in str(inbox)
        message, = inbox['inbox']['messages']
        assert message['summary'] == 'ag-subject' and 'material' not in message
        for call in (cli, tool):
            note, = call('knowledge')['knowledge']
            poll, = call('decisions')['decisions']
            assert note['summary'] == 'ag-note' and poll['question'] == 'ag-vote'
            for name in ('summary', 'inbox', 'knowledge', 'decisions'):
                call(name, dict(actor=OTHER), denied=True)
            receipt(call, foreign, None)
            call('receipt', dict(actor=OTHER, request=foreign), denied=True)
        tool('action', action('inbox_role', role=ACTOR, active=False), denied=True)
        tool('action', action('inbox_take', id=2), denied=True)
        tool('action', action('decision_accept', id=1, revision=1), denied=True)
        assert version() == before
        p.action('pause')
        paused = action('inbox_take', id=1)
        tool('action', paused, denied=True)
        summary(tool('summary'), 1)
        p.action('resume')
        receipt(tool, paused['request'], False)
        take = action('inbox_take', id=1)
        taken = tool('action', take)
        assert taken['request'] == take['request'] and taken['id'] == 1 and taken['taken'] > 0
        after = version()
        assert after == take['expected'] + 1
        receipt(cli, take['request'], True)
        for req, found in ((foreign, True), (take['request'], False)):
            own = p.call('team', dict(area='receipt', request=req), OTHER)['result']
            assert own['actor'] == OTHER and own['found'] is found
        assert cli('action', take) == dict(actor=ACTOR, epoch=epoch, request=take['request'], replay=True)
        tool('action', dict(take, expected=after), denied=True)
        summary(tool('summary'), 0)
        summary(tool('connect'), 0)
        message, = tool('inbox')['inbox']['messages']
        assert version() == after and message['material'] == 'ag-material'
        print('Antigravity pilot: bound root, handshake, scoped reads, pause, one take and replay')

        old = epoch
        p.kill()
        tool('inbox', denied=True)
        p.start()
        p.call('team', dict(area='view'), ACTOR, 403)
        epoch = load_binding()
        assert old != epoch
        tool('inbox', denied=True)
        summary(tool('connect'), 0)
        tool('action', take, denied=True)
        receipt(tool, take['request'], True)
        vote = action('decision_vote', id=1, revision=1, choice='A', evidence='synthetic')
        tool('action', dict(vote, epoch=old), denied=True)
        assert version() == vote['expected']
        receipt(tool, vote['request'], None)
        assert tool('action', vote)['received'] is True
        receipt(tool, vote['request'], True)
        assert tool('action', vote)['replay'] is True
        decision, = p.view(1)['decisions']['decisions']
        assert decision['votes'] == {str(ACTOR): dict(choice='A', evidence='synthetic')}
        assert decision['gate'] == 'pending' and version() == vote['expected'] + 1
        change('ag_disable')
        status(False)
        p.call('team', dict(area='view'), ACTOR, 403)
        tool('inbox', denied=True)
        tool('connect', denied=True)
        cli(denied=True)
        p.kill()
        p.start()
        secrets.add(p.token)
        status(False)
        cli(denied=True)
        tool('connect', denied=True)

        # 撤销跨冷启保持。沿原岗重新授权，两条入口重连只能核对，不能代收新件。
        sent = p.team(1, 'inbox_send', mode='each', roles=[ACTOR], until=deadline,
                      summary='new-subject', material='new-unclaimed')
        change('ag_enable')
        p.call('team', dict(area='view'), ACTOR, 403)
        epoch = load_binding()
        assert epoch not in (old, vote['epoch'])
        before = version()
        tool('inbox', denied=True)
        summary(cli(), 1, 'local')
        status(True, 'local')
        summary(tool('connect'), 1)
        status(True, 'stdio')
        for call in (cli, tool):
            call('action', vote, denied=True)
            receipt(call, vote['request'], True)
            summary(call('summary'), 1, 'local' if call is cli else 'stdio')
        latest = p.view(1)['inbox']['messages'][-1]
        assert latest['id'] == sent['id'] and latest['recipients'][0]['taken'] is False
        assert version() == before

        # 保留已连接管道和原号，先试读，再试重新接入，避免仅测到握手前拒绝。
        p.team(1, 'inbox_role', role=ACTOR, active=False)
        for call in (cli, tool):
            for name in ('summary', 'inbox', 'knowledge', 'decisions'):
                call(name, denied=True)
            call('receipt', dict(request=vote['request']), denied=True)
            call('connect', denied=True)
        p.call('seat', guarded('ag_enable'), want=400)
    assert not any(root.iterdir()) and not any((p.path/'runs').iterdir())
    p.action('stop')
    assert p.p.wait(10) == 0
    print('Antigravity pilot: guarded rotation, one vote, reauthorized without take, inactive seat refused')


if __name__ == '__main__':
    parser = argparse.ArgumentParser()
    parser.add_argument('host', type=Path)
    parser.add_argument('bridge', type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error('须启用断言')
    with trial(args.host) as pilot:
        check(pilot, args.bridge.resolve())
