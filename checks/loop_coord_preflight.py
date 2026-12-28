"""Cold Pilot and isolated coordinator decision test.

python -I -B -X utf8 checks/loop_coord_preflight.py EXE S7_FIXTURE_EXE COORDINATOR_EXE

Pilot always treats Codex as available. Produce a real zero-reservation
failure with a missing synthetic Harness, then substitute ONLY the reason
in an isolated copy for the Codex decision test. No recovery POST reaches
the Pilot or a provider.
"""
from hashlib import sha256
from http.server import BaseHTTPRequestHandler
import json
from pathlib import Path
import secrets
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from coord_close_race import StrictServer
from coord_pilot import write
from s7_native import MARKER, calls, native, trial, wait_for
from s76 import post


def exercise(p, binary):
    s = p.status()
    assert s['mode'] == 'pilot' and p.port != 17836 and not s['items']
    p.action('new', title='S7-A1', detail='S7-A1', routine='simple')
    state = p.status()
    key = state['team']['command_center']['next']['1']['key']
    models = dict(job=1, version=0, complexity='simple', paid_calls=1,
                  allow_failover=False, allow_revision=False, runtime_sha256='b' * 64)
    until = int(time.time()) + 600
    post(p, 'ballot', answers=[dict(key=key, choice='approve', reason='fixture', limit=3,
                                   until=until, models=models)])
    post(p, 'activate', keys=[key], evidence='fixture', limit=3, until=until, models=models)
    before = wait_for(p, lambda st: native(st)['remaining'] == 0, 'preflight')
    assert not calls(p) and native(before)['used'] == 0
    p.kill()
    p.start()
    state = wait_for(p, lambda st: st['team']['command_center']['next']['1']['kind']
                     == 'approval', 'cold approval')
    assert native(state) == dict(native(before), same_epoch=False,
                                 reason='入口代次已变，需重新核对')
    gateway = state['team']['gateway']
    center = state['team']['command_center']
    permit, = center['permits']
    assert permit['version'] + 1 == native(state)['version'] and not center['audit']['operations']
    problem, = [r for r in state['history'] if '模型预检未通过，未启动' in r['message']]
    assert 'DeepSeek 不可用' in problem['message']
    pin = dict(job=1, permit=permit['id'], version=native(state)['version'],
               request=center['next']['1']['request'], failure_time=problem['time'],
               codex_sha256=gateway['codex_binding_sha256'], until=int(time.time()) + 300)
    policy = {k: state[k] for k in ('mode', 'root', 'build', 'baseline')}
    bound = dict(id=1, group=1, required=['S7-A1'], brief=state['items'][0]['plan']['brief'], complexity='simple',
                 fingerprint=sha256(b'S7-A1\nS7-A1').hexdigest(), accept='text', text_only=True,
                 paid=True, allow_failover=False)
    policy.update(schema=1, id='pilot-preflight', epoch=gateway['epoch'], owner='pilot',
                  zone='-05:00', deferred=[], batches=[], jobs=[bound], observations=[],
                  runtime_sha256='b' * 64, routine=dict(version=1, after=0, enabled=True,
                  until=until, harness=True, preflight_resume=pin))
    home = p.work / 'barrier'
    home.mkdir()
    journal = p.work / 'journal'
    journal.mkdir()
    manifest = journal / 'policy.json'
    access = secrets.token_hex(32)
    state['token'] = secrets.token_hex(32)
    actions = []

    class Capture(BaseHTTPRequestHandler):
        timeout = 10
        protocol_version = 'HTTP/1.1'

        def log_message(self, *args):
            pass

        def answer(self, value):
            raw = json.dumps(value).encode()
            self.send_response(200)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(raw)))
            self.send_header('Connection', 'close')
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            assert self.path == '/api/status' and self.headers['X-Workflow-Access'] == access
            self.answer(state)

        def do_POST(self):
            assert self.path == '/api/team' and self.headers['X-Workflow-Access'] == access
            assert self.headers['X-Workflow-Token'] == state['token']
            data = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            assert data['area'] == 'command_center' and data['expected'] == state['team']['version']
            actions.append(data['body'])
            self.answer(dict(ok=True, result=dict(captured=True)))

    with StrictServer(('127.0.0.1', 0), Capture) as server:
        server.timeout = .1
        port = server.server_port
        assert port != 17836
        write(home / 'config.json', dict(format=1, root=s['root'], mode='pilot',
                                         port=port, access=access))

        def once(op):
            args = [binary, 'pilot', home, p.work / 'source', str(port), journal, manifest,
                    write(manifest, policy), 'once']
            count = len(actions)
            with subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as proc:
                try:
                    end = time.monotonic() + 15
                    while proc.poll() is None:
                        if time.monotonic() > end:
                            raise TimeoutError(op)
                        server.handle_request()
                finally:
                    if proc.poll() is None:
                        proc.kill()
                    out = proc.communicate(timeout=5)[0].decode()
                assert proc.returncode == 0 and json.loads(out.splitlines()[0])['op'] == op, out
                assert len(actions) == count + int(op is not None)

        once(None)  # Wrong failure, despite a matching zero-use grant.
        problem['message'] = '模型预检未通过，未启动 · Codex 不可用，无法保证复核'
        once('ballot')
        fresh, = actions[-1]['answers']
        assert fresh['models'] == models and fresh['limit'] == 3 and fresh['until'] == pin['until']
        current, = [r for r in center['requests'] if r['active']]
        current['approval'] = center['next']['1']['kind'] = 'activate'
        center['answers'].append(dict(fresh, id=2, actor=1, group=1, time=int(time.time()),
            request=current['id'], references=[], version=current['version'], epoch=gateway['epoch'],
            role_policy=2, model_binding=native(state)['models']))
        state['revision'] += 1
        state['team']['version'] += 1
        once('activate')
        assert actions[-1]['keys'] == [current['key']] and actions[-1]['models'] == models
        assert actions[-1]['limit'] == 3 and actions[-1]['until'] == pin['until']
        center['permits'].append(dict(permit, id=2, answers=[2]))
        once(None)  # Never grant a third time.
    assert not calls(p) and not any((p.path / 'runs').iterdir())
    assert p.status()['team']['command_center']['permits'] == [permit]
    print('PASS: Pilot cold preflight ledger preserved, synthetic Codex reason and fresh '
          'answer captured one ballot/activation, no recovery forwarded')


if __name__ == '__main__':
    host, fixture, binary = [Path(f).resolve(strict=True) for f in sys.argv[1:]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or host == fixture:
        raise SystemExit('synthetic worker and assertions required')
    trial(host, fixture, sha256(host.read_bytes()).hexdigest(), lambda p: exercise(p, binary))
