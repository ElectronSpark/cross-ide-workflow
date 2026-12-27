"""在 S4 的隔离 Pilot 上比对第四端、手工 Skill 的 HTTP 路径与真实 stdio 进程。"""
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
import json
import os
from pathlib import Path
import socket
import subprocess
import tempfile


ACTOR = 29
PROTOCOL = '2025-06-18'
TOOL = 'workflow_summary'


def _summary(p, surface='fourth.local', want=200, **overrides):
    body = dict(protocol=1, surface=surface, capability='observe')
    body.update(overrides)
    reply = p.call('team', {'area': 'summary', 'body': body}, ACTOR, want)
    if want != 200:
        assert reply['ok'] is False and 'result' not in reply
        return None
    assert reply['ok'] is True
    result = reply['result']
    assert set(result) == {'protocol', 'actor', 'version', 'paused', 'pending'}
    assert all(type(result[k]) is int and result[k] >= 0
               for k in ('protocol', 'actor', 'version', 'pending'))
    assert result['protocol'] == 1 and result['actor'] == ACTOR
    assert type(result['paused']) is bool
    return result


@contextmanager
def _proxy(p, exe):
    # 代理只收到本次只读凭据。进程的参数、日志和断言不带凭据。
    env = {k: os.environ[k] for k in ('SYSTEMROOT', 'WINDIR') if k in os.environ}
    env.update(WORKFLOW_PORT=str(p.port), WORKFLOW_SEAT=p.seats[ACTOR])
    with tempfile.TemporaryDirectory(dir=p.work) as cwd, ThreadPoolExecutor(1) as reader:
        with subprocess.Popen([exe], cwd=cwd, env=env, stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.DEVNULL) as child:
            def rpc(number, method, params=None):
                request = dict(jsonrpc='2.0', method=method)
                if params is not None:
                    request['params'] = params
                if number is not None:
                    request['id'] = number
                child.stdin.write(json.dumps(request).encode() + b'\n')
                child.stdin.flush()
                if number is None:
                    return
                line = reader.submit(child.stdout.readline, 16385).result(timeout=16)
                assert len(line) <= 16384 and line.endswith(b'\n')
                assert env['WORKFLOW_SEAT'].encode() not in line
                reply = json.loads(line)
                assert reply['jsonrpc'] == '2.0' and reply['id'] == number
                assert ('error' in reply) != ('result' in reply)
                return reply

            try:
                init = dict(protocolVersion=PROTOCOL, capabilities={},
                            clientInfo=dict(name='local-pilot', version='1'))
                bad = dict(init, protocolVersion='other')
                assert rpc(1, 'initialize', bad)['error']['code'] == -32602
                assert rpc(2, 'tools/list')['error']['code'] == -32002
                hello = rpc(3, 'initialize', init)['result']
                assert hello['protocolVersion'] == PROTOCOL
                assert set(hello['capabilities']) == {'tools'}
                assert rpc(4, 'tools/call', dict(name=TOOL))['error']['code'] == -32002
                rpc(None, 'notifications/initialized')
                assert rpc(5, 'ping')['result'] == {}
                tool, = rpc(6, 'tools/list')['result']['tools']
                assert tool['name'] == TOOL and tool['annotations']['readOnlyHint'] is True
                assert tool['inputSchema']['additionalProperties'] is False
                assert rpc(7, 'tools/call', dict(name='workflow_send'))['error']['code'] == -32602
                override = dict(name=TOOL, arguments={'op': 'inbox_send'})
                assert rpc(8, 'tools/call', override)['error']['code'] == -32602
                assert rpc(9, 'workflow/write')['error']['code'] == -32601
                yield rpc
            finally:
                try:
                    child.stdin.close()
                    code = child.wait(timeout=6)
                finally:
                    if child.poll() is None:
                        child.kill()
                        child.wait(timeout=6)
            assert code == 0 and not child.stdout.read(1)
        assert not any(Path(cwd).iterdir())


def _read(rpc, number, expected):
    result = rpc(number, 'tools/call', dict(name=TOOL, arguments={}))['result']
    text, = result['content']
    assert text['type'] == 'text'
    if expected is None:
        assert result['isError'] is True and 'structuredContent' not in result
        assert text['text'] == '本机宿主离线、拒绝访问或响应无效'
    else:
        assert result['isError'] is False and result['structuredContent'] == expected
        assert json.loads(text['text']) == expected
    return result


def mcp(p, exe):
    """会冷重启试验宿主，调用方应在无执行中任务、可失效全部临时席位时使用。"""
    state = p.status()
    if not (__debug__ and exe.is_absolute() and state['mode'] == 'pilot'
            and state['pid'] == p.p.pid and not state['busy'] and ACTOR not in p.seats):
        raise RuntimeError('须在空闲隔离试验宿主上启用断言，并预留检查席位')

    def grant():
        p.seats[ACTOR] = p.call('seat', {'op': 'observe', 'actor': ACTOR})['seat']

    def revoke():
        p.call('seat', {'op': 'revoke', 'actor': ACTOR})

    grant()
    try:
        fourth = _summary(p)
        assert fourth['pending']==1 and set(fourth)=={'paused','actor','version','protocol','pending'}
        assert fourth['version'] == state['team']['version'] and fourth['paused'] == state['paused']
        assert _summary(p, 'skill.local') == fourth
        p.call('team', {'area': 'view'}, ACTOR, 409)
        _summary(p, want=409, protocol=2)
        _summary(p, want=409, capability='send_existing')
        _summary(p, want=409, op='inbox_take')
        with _proxy(p, exe) as rpc:
            first = _read(rpc, 10, fourth)
            # 主动重放同一只读帧，另以新号发起相同检查。
            assert _read(rpc, 10, fourth) == _read(rpc, 11, fourth) == first
            revoke()
            _summary(p, 'skill.local', 403)
            _read(rpc, 10, None)
            grant()
            assert _summary(p) == fourth
            _read(rpc, 12, None)
        assert _summary(p, 'skill.local') == fourth
        assert p.status()['pid'] == state['pid']

        with _proxy(p, exe) as rpc:
            _read(rpc, 10, fourth)
            p.kill()
            try:
                _read(rpc, 10, None)
                with socket.socket() as sock:
                    sock.settimeout(2)
                    assert sock.connect_ex(('127.0.0.1', p.port)) != 0
            finally:
                p.start()
            _summary(p, want=403)
            _read(rpc, 11, None)
            grant()
            assert _summary(p, 'skill.local') == fourth
            _read(rpc, 12, None)
        with _proxy(p, exe) as rpc:
            _read(rpc, 10, fourth)
        assert _summary(p) == fourth
        assert p.status()['team']['version'] == state['team']['version']
        print('G5 G6 I2: fourth / native HTTP / MCP equal, read-only replay, revocation and cold restart')
    finally:
        try:
            if p.p.poll() is None:
                revoke()
        finally:
            p.seats.pop(ACTOR, None)
