"""Single-watch continuation after repeated conflicts on a disposable Pilot.

python -I -B -X utf8 checks/loop_coord.py EXE S7_FIXTURE_EXE COORDINATOR_EXE
"""
from hashlib import sha256
from http.client import HTTPConnection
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
from s7_native import MARKER, calls, native, trial


def exercise(p, binary):
    (p.work / 'release-first').touch()
    s = p.status()
    assert s['mode'] == 'pilot' and p.port != 17836 and not s['items']
    policy = {k: s[k] for k in ('mode', 'root', 'build', 'baseline')}
    policy.update(schema=1, id='pilot-loop', epoch=s['team']['gateway']['epoch'],
                  owner='pilot', zone='-05:00', deferred=[], batches=[], jobs=[], observations=[],
                  runtime_sha256='a' * 64, routine=dict(version=1, after=0, enabled=True,
                  until=int(time.time()) + 900, harness=False))
    journal = p.work / 'journal'
    journal.mkdir()
    manifest = journal / 'policy.json'
    pin = write(manifest, policy)
    home = p.work / 'barrier'
    home.mkdir()
    access, token = secrets.token_hex(32), secrets.token_hex(32)
    stop = journal / 'STOP'
    log = journal / 'watch.log'
    p.action('new', title='S7-A1', detail='S7-A1', routine='complex')
    rejected, confirmed, reads = [], [], []
    finished = False

    class Barrier(BaseHTTPRequestHandler):
        timeout = 10
        protocol_version = 'HTTP/1.1'

        def log_message(self, *args):
            pass

        def answer(self, status, raw):
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(raw)))
            self.send_header('Connection', 'close')
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            nonlocal finished
            assert self.path == '/api/status' and self.headers['X-Workflow-Access'] == access
            if len(rejected) == 3 and not confirmed and len(reads) == 1:
                # Another unrelated revision during the required quiet window.
                p.action('new', title='unclassified-5', detail='KM-R1/complex/5')
            state = p.status()
            if len(rejected) == 3 and not confirmed:
                reads.append(state['revision'])
            if len(confirmed) == 2:
                if finished:
                    stop.touch()
                    return
                finished = True
            self.answer(200, json.dumps(dict(state, token=token)).encode())

        def do_POST(self):
            assert self.path in ('/api/team', '/api/command')
            assert self.headers['X-Workflow-Access'] == access
            assert self.headers['X-Workflow-Token'] == token
            length = int(self.headers['Content-Length'])
            assert 0 < length <= 65536
            payload = self.rfile.read(length)
            env = json.loads(payload)
            close = env.get('area') == 'sprint' and env['body']['op'] == 'close'
            conflict = close and len(rejected) < 3
            if close:
                assert env['body']['id'] == 1 + len(confirmed)
                mark = json.loads((journal / 'pending').read_bytes())
                assert mark['payload_sha256'] == sha256(payload).hexdigest()
                if conflict:
                    if not rejected:
                        p.action('new', title='S7-A2', detail='S7-A2', routine='complex')
                    else:
                        i = len(rejected) + 2
                        p.action('new', title=f'unclassified-{i}', detail=f'KM-R1/complex/{i}')
                elif not confirmed:
                    # Three consecutive matching observations plus the preflight.
                    assert len(reads) >= 5 and reads[0] < reads[1] and len(set(reads[-4:])) == 1
            # Separate test credentials. Preserve exact request and response
            # bytes, including the original receipt lookup and HTTP 409.
            con = HTTPConnection('127.0.0.1', p.port, timeout=10)
            try:
                con.request('POST', self.path, payload, {
                    'Origin': f'http://127.0.0.1:{p.port}', 'Content-Type': 'application/json',
                    'X-Workflow-Access': p.access, 'X-Workflow-Token': p.token})
                response = con.getresponse()
                raw = response.read()
                assert response.status == (409 if conflict else 200), (self.path, response.status)
                if close:
                    (rejected if conflict else confirmed).append(env['request'])
                self.answer(response.status, raw)
            finally:
                con.close()

    with StrictServer(('127.0.0.1', 0), Barrier) as server:
        port = server.server_port
        assert port != 17836
        server.timeout = .2
        write(home / 'config.json', dict(format=1, root=s['root'], mode='pilot',
                                         port=port, access=access))
        args = [binary, 'pilot', home, p.work / 'source', str(port), journal, manifest, pin]
        with log.open('wb') as sink, subprocess.Popen([*args, 'watch'], stdout=sink,
                                                      stderr=subprocess.STDOUT) as worker:
            try:
                deadline = time.monotonic() + 90
                while worker.poll() is None:
                    if time.monotonic() > deadline:
                        raise TimeoutError('watch did not close both batches')
                    server.handle_request()
            finally:
                if worker.poll() is None:
                    worker.kill()
                worker.wait(timeout=10)
                print(log.read_text('utf8'), flush=True)
            assert worker.returncode == 0 and stop.exists() and finished

    events = [json.loads(line) for line in log.read_text('utf8').splitlines() if line.startswith('{')]
    assert any(e.get('watch') == 'await-stable-version' for e in events)
    gates = next(e['gates'] for e in reversed(events) if 'gates' in e)
    assert {g['job'] for g in gates if 'inventory' in g['reason']} == {3, 4, 5}
    assert len(set(rejected + confirmed)) == 5 and not (journal / 'pending').exists()
    for request in rejected:
        evidence = json.loads((journal / f'rejected-stale-{request}.json').read_bytes())
        assert evidence['receipt']['result'] == dict(request=request, found=True, accepted=False)
        assert not (journal / f'action-{request}.json').exists()
    assert all((journal / f'action-{request}.json').exists() for request in confirmed)
    state = p.status()
    assert state['team']['command_center']['audit']['ok'] and native(state)['deepseek_used'] == 0
    assert [j['state'] for j in state['items'][:2]] == ['done'] * 2
    assert [j['attempt'] for j in state['items']] == [1, 1, 0, 0, 0]
    assert [r['state'] for r in state['team']['sprint']['rows']] == ['closed'] * 2
    assert [phase for _, phase, _ in calls(p)] == ['work', 'check', 'review'] * 2
    print('PASS: one watch, three proven rejections, stable reread, two closed Sprints, '
          'six synthetic calls, three unclassified originals explained and untouched')


if __name__ == '__main__':
    host, fixture, binary = [Path(f).resolve(strict=True) for f in sys.argv[1:]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or host == fixture:
        raise SystemExit('synthetic worker and assertions required')
    trial(host, fixture, sha256(host.read_bytes()).hexdigest(), lambda p: exercise(p, binary))
