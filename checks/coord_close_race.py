"""Force intake between close preflight and commit on a private synthetic Pilot.

python -I -B -X utf8 checks/coord_close_race.py EXE S7_FIXTURE_EXE COORDINATOR_EXE
"""
from hashlib import sha256
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
from pathlib import Path
import secrets
import subprocess
import sys
import time

sys.path.insert(0, str(Path(__file__).resolve().parent))
from coord_pilot import write
from s7_native import MARKER, calls, native, trial, wait_for
from s79_sprint import sprint


class StrictServer(HTTPServer):
    def handle_error(self, request, client_address):
        raise


def race(p, binary, case):
    (p.work / 'release-first').touch()
    root = p.work / 'source'
    journal = p.work / 'coord'
    journal.mkdir()
    pending = journal / 'pending'
    stop = journal / 'STOP'
    s = p.status()
    assert s['mode'] == 'pilot' and p.port != 17836 and not s['items']
    policy = {k: s[k] for k in ('mode', 'root', 'build', 'baseline')}
    routine = dict(version=1, after=0, enabled=True, until=int(time.time()) + 900, harness=False)
    policy.update(schema=1, id='pilot-close', epoch=s['team']['gateway']['epoch'],
                  owner='pilot', zone='-05:00', deferred=[], batches=[], jobs=[], observations=[],
                  runtime_sha256='a' * 64, routine=routine)
    manifest = journal / 'policy.json'
    tail = [journal, manifest, write(manifest, policy)]

    def direct(verb):
        r = subprocess.run([binary, 'pilot', p.path, root, str(p.port), *tail, verb],
                           timeout=60, capture_output=True)
        assert r.returncode == 0, (r.stdout.decode(), r.stderr.decode())
        return json.loads(r.stdout.splitlines()[0])

    p.action('new', title='S7-A1', detail='S7-A1', routine='complex')
    for op in ('draft', 'freeze', 'start', 'ballot', 'activate'):
        assert direct('once')['op'] == op
    wait_for(p, lambda s: s['items'][0]['state'] == 'acceptance', 'first review')
    assert direct('once')['op'] == 'accept'
    before = p.status()
    assert sprint(before)['state'] == 'stopped' and before['items'][0]['state'] == 'done'
    assert direct('preview')['op'] == 'close'
    first_calls = calls(p)
    assert [phase for _, phase, _ in first_calls] == ['work', 'check', 'review']

    # Test endpoint for the watch process only. No configurable destination,
    # no forwarding of headers. The Pilot and this test use separate credentials.
    access, token = secrets.token_hex(32), secrets.token_hex(32)
    attempts, queries = [], []
    rejected = inserted = original = second = None

    def pending_owner():
        if not pending.exists():
            return 'none'
        data = pending.read_bytes()
        if data == original:
            return 'original close'
        if data == second:
            return 'second close'
        return 'unrelated or changed'

    class Barrier(BaseHTTPRequestHandler):
        protocol_version = 'HTTP/1.1'
        timeout = 10

        def log_message(self, *args):
            pass

        def pilot_team(self, payload, want=200):
            # Preserve the Pilot's request and reply bytes, including conflict evidence.
            c = HTTPConnection('127.0.0.1', p.port, timeout=10)
            try:
                c.request('POST', '/api/team', payload, {
                    'Origin': f'http://127.0.0.1:{p.port}', 'Content-Type': 'application/json',
                    'X-Workflow-Access': p.access, 'X-Workflow-Token': p.token})
                response = c.getresponse()
                raw = response.read()
                assert response.status == want
                return raw
            finally:
                c.close()

        def answer(self, status, raw):
            self.send_response(status)
            self.send_header('Content-Type', 'application/json')
            self.send_header('Content-Length', str(len(raw)))
            self.send_header('Connection', 'close')
            self.end_headers()
            self.wfile.write(raw)

        def do_GET(self):
            assert self.path == '/api/status' and self.headers['X-Workflow-Access'] == access
            if second is not None:
                # Only stop between decisions. The 200 must already be processed
                # and archived, with no reconciliation or third send required.
                request = attempts[1]['request']
                assert not pending.exists(), f'after close success: pending={pending_owner()}'
                assert (journal / f'action-{request}.json').read_bytes() == second
                receipt = p.call('team', dict(area='receipt_query', body=attempts[1]))
                assert receipt['result'] == dict(request=request, found=True, accepted=True)
                stop.touch()
                # End this read without giving the worker another planning snapshot.
                return
            self.answer(200, json.dumps(dict(p.status(), token=token)).encode())

        def do_POST(self):
            nonlocal rejected, inserted, original, second
            assert self.path == '/api/team' and self.headers['X-Workflow-Access'] == access
            assert self.headers['X-Workflow-Token'] == token
            length = int(self.headers['Content-Length'])
            assert 0 < length <= 65536
            payload = self.rfile.read(length)
            env = json.loads(payload)
            body = env['body']
            if env['area'] == 'receipt_query':
                assert body['request'] == attempts[0]['request']
                result = self.pilot_team(payload)
                queries.append((body, json.loads(result)))
                if case == 'lost-query' and body == attempts[0]:
                    return  # A 409 without the matching receipt is insufficient.
                if sum(q.get('ledger') == 'team' for q, _ in queries) == 2:
                    stop.touch()  # Two real polls establish a persistent wait.
                return self.answer(200, result)

            assert env['area'] == 'sprint' and body['op'] == 'close' and body['id'] == 1
            mark = pending.read_bytes()
            audit = json.loads(mark)
            assert audit['request'] == env['request'] and audit['expected'] == env['expected']
            assert audit['payload_sha256'] == sha256(payload).hexdigest()
            attempts.append(env)
            if len(attempts) == 1:
                original = mark
                assert env['expected'] == before['team']['version']
                # Exact ordering: stale bytes are already journalled but the
                # Pilot has received no close. Insert once, then deliver or drop.
                p.action('new', title='S7-A2', detail='S7-A2', routine='complex')
                inserted = p.status()
                assert inserted['team']['version'] > env['expected']
                assert sprint(inserted) == sprint(before)
                if case == 'not-delivered':
                    return
                raw = self.pilot_team(payload, 409)
                rejected = json.loads(raw)
                assert rejected['ok'] is False and rejected['error'].startswith('版本冲突')
                assert p.status()['revision'] == inserted['revision']
                if case == 'lost-409':
                    return
                return self.answer(409, raw)

            assert case == 'conflict' and len(attempts) == 2
            assert env['request'] != attempts[0]['request'] and body == attempts[0]['body']
            assert env['expected'] == inserted['team']['version']
            success = self.pilot_team(payload)
            second = mark
            self.answer(200, success)

    home = p.work / 'barrier'
    home.mkdir()
    with StrictServer(('127.0.0.1', 0), Barrier) as server:
        port = server.server_port
        assert port != 17836
        write(home / 'config.json', dict(format=1, root=s['root'], mode='pilot',
                                         port=port, access=access))
        server.timeout = .2
        args = [binary, 'pilot', home, root, str(port), *tail, 'watch']
        with subprocess.Popen(args, stdout=subprocess.PIPE, stderr=subprocess.STDOUT) as worker:
            try:
                deadline = time.monotonic() + 30
                while worker.poll() is None:
                    if time.monotonic() > deadline:
                        raise TimeoutError(case)
                    server.handle_request()
            finally:
                if worker.poll() is None:
                    worker.kill()
                log = worker.communicate(timeout=10)[0].decode()
                print(case, log, flush=True)
            assert worker.returncode == 0 and stop.exists(), f'worker exit: pending={pending_owner()}'

    current = p.status()
    first = attempts[0]
    request = first['request']
    archive = journal / f'rejected-stale-{request}.json'
    assert not (journal / f'action-{request}.json').exists()
    assert calls(p) == first_calls and current['items'][1]['attempt'] == 0
    lookup = p.call('team', dict(area='receipt_query', body=first))
    delivered = case != 'not-delivered'
    assert lookup['result'] == dict(request=request, found=delivered,
                                    accepted=False if delivered else None)
    print('revision', before['revision'], '->', inserted['revision'],
          'HTTP', 409 if delivered else 'not sent', 'receipt', lookup['result'],
          'close attempts', len(attempts), 'pending', pending_owner(), flush=True)
    if case != 'conflict':
        if case == 'lost-query':
            # The old coordinator never makes this lookup. It must still wait.
            full = [(q, reply) for q, reply in queries if 'ledger' not in q]
            assert full in ([], [(first, lookup)])
            print('full-envelope replies dropped:', len(full), flush=True)
        polls = [reply['result'] for q, reply in queries if q.get('ledger') == 'team']
        assert polls == [dict(request=request, matched=False)] * 2
        assert len(attempts) == 1 and pending.read_bytes() == original
        assert not archive.exists() and '"receipt-required"' in log
        assert current['revision'] == inserted['revision'] and sprint(current) == sprint(before)
        print('PASS:', case, 'unchanged pending, no replay or new execution', flush=True)
        return

    assert len(attempts) == 2 and not pending.exists(), (
        f'stale close left unresolved: pending={pending_owner()}')
    evidence = json.loads(archive.read_bytes())
    assert evidence['audit'] == json.loads(original)
    assert evidence['envelope'] == {k: first['body'][k] for k in ('id', 'version')}
    assert evidence['rejection'] == rejected and evidence['receipt'] == lookup
    assert (first, lookup) in queries
    assert (journal / f"action-{attempts[1]['request']}.json").is_file()
    assert sprint(current)['state'] == 'closed'
    stop.unlink()  # Release only this test's temporary stop after close.
    direct('run')
    final = p.status()
    assert [j['state'] for j in final['items']] == ['done', 'done']
    assert [row['state'] for row in final['team']['sprint']['rows']] == ['closed', 'closed']
    assert all(final['items'][0][k] == before['items'][0][k]
               for k in ('run', 'attempt', 'candidate', 'review', 'reviewer', 'author'))
    assert calls(p)[:3] == first_calls
    assert [phase for _, phase, _ in calls(p)] == ['work', 'check', 'review'] * 2
    assert native(final)['deepseek_used'] == 0 and final['team']['command_center']['audit']['ok']
    print('PASS: confirmed stale close archived; both Sprints closed, six synthetic calls')


if __name__ == '__main__':
    host, fixture, binary = [Path(f).resolve(strict=True) for f in sys.argv[1:]]
    if not __debug__ or MARKER.encode() not in fixture.read_bytes() or host == fixture:
        raise SystemExit('synthetic worker and assertions required')
    for path in (host, fixture, binary):
        print(path.name, sha256(path.read_bytes()).hexdigest(), flush=True)
    for case in ('not-delivered', 'lost-409', 'lost-query', 'conflict'):
        trial(host, fixture, sha256(host.read_bytes()).hexdigest(), lambda p: race(p, binary, case))
