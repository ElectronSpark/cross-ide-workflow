"""Offline checks. No IDE, stdio server, model process, scheduler or real queue."""
from contextlib import closing
import hashlib
import json
from pathlib import Path
import runpy
import secrets
import sys
import tempfile
import unittest
from unittest.mock import patch
from types import SimpleNamespace as Args
from uuid import uuid4

BASE = Path(__file__).resolve().parents[1]
OPS = BASE / 'ops'
sys.path.insert(0, str(OPS))
sys.path.insert(0, str(BASE))
import bootstrap, configure, lane_view, probe, progress, route
from health import clean_context, op_wire, op_copy
from kmhub import entry, recovery
from kmhub.engine import Run
from kmhub.schema import Rejected
from kmhub.storage import Store


def nonce():
    return secrets.token_hex(12)


class Offline(unittest.TestCase):
    def setUp(self):
        self.enterContext(patch('subprocess.Popen', side_effect=AssertionError('process prohibited')))
        self.enterContext(patch('socket.socket', side_effect=AssertionError('network prohibited')))
        self.enterContext(patch.object(recovery, 'Marker', return_value=Args(binding=None)))
        self.enterContext(patch.object(recovery, '_session', None))
        self.project = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.assertNotEqual(self.project, BASE)
        self.assertFalse(self.project.is_relative_to(BASE))
        (self.project / 'ops').mkdir()
        self.store = Store(self.project)
        self.root = self.project / 'runtime' / 'continuous-v1'
        self.q = progress.q
        for obj, attr, val in [(bootstrap, 'PROJECT', self.project), (bootstrap, 'OPS', self.project/'ops'),
                               (bootstrap, 'STORE', self.store), (bootstrap, 'ROOT', self.root),
                               (lane_view, 'LOCAL_ROOT', self.root), (self.q, 'LOCAL_ROOT', self.root),
                               (self.q, 'ready', progress.prioritized_ready), (route, 'load', lambda: progress)]:
            self.enterContext(patch.object(obj, attr, val))
        self.assertFalse(bootstrap.status()['initialized'])
        bootstrap.initialize()

    def test_empty_queues_and_refuse_reinitialization(self):
        state = bootstrap.status()
        self.assertEqual(state['collaboration'], 0)
        self.assertEqual([v['total'] for v in state['queues'].values()], [0, 0])
        self.assertTrue(lane_view.query(self.root, {})['ok'])
        with self.assertRaises(ValueError):
            bootstrap.initialize()
        self.assertEqual(state, bootstrap.status())

    def test_no_foreign_state(self):
        other = self.project / 'other'
        other.mkdir()
        with self.assertRaises(ValueError):
            self.q.open_queue(other, 'content', readonly=True)
        self.assertFalse(lane_view.query(other, {})['ok'])
        data = json.loads(self.store.marker.read_bytes())
        del data['format']
        self.store.marker.write_text(json.dumps(data), encoding='utf8')
        with self.assertRaises(Rejected):
            bootstrap.status()
        with self.assertRaises(ValueError):
            self.q.open_queue(self.root, 'program', readonly=True)
        self.assertFalse(lane_view.query(self.root, {})['ok'])

    def test_three_adapter_renderers_without_installing(self):
        for name, target in configure.TARGETS.items():
            module = runpy.run_path(str(OPS/'adapters'/name/'entry.py'))
            python = Path(sys.executable)
            content = (module['render'](python) if name == 'codex' else
                       json.dumps(module['configuration'](python)))
            wire = json.dumps([dict(path=target, content=content)]).encode()
            with patch.object(configure, 'adapter', return_value=wire):
                self.assertEqual(configure.render(name), content.encode())

    def test_discovery_protocols_in_memory(self):
        for name in configure.TARGETS:
            # Only discover protocol metadata. The handler is not listening on any transport.
            handler = entry.Endpoint(Run(Store(BASE), name))
            def rpc(method, **params):
                return handler.handle(dict(jsonrpc='2.0', id=1, method=method, params=params))['result']
            self.assertEqual(rpc('server/discover')['ttlMs'], 0)
            catalog = rpc('tools/list', _meta={'io.modelcontextprotocol/protocolVersion': entry.MODERN})
            self.assertEqual(catalog['ttlMs'], 0)
            self.assertEqual({t['name'] for t in catalog['tools']}, probe.TOOLS)
            self.assertEqual(rpc('initialize', protocolVersion=probe.PROTOCOL)['serverInfo']['name'], 'workflow_hub')
            self.assertEqual(rpc('tools/list')['tools'], catalog['tools'])

    def test_handoff_rework_and_blind_review(self):
        lead, worker = Run(self.store, 'codex'), Run(self.store, 'antigravity')
        target = worker.call('km_session', dict(availability='available'))
        key = nonce()
        folder = self.project / 'evidence' / key
        folder.mkdir()
        created = lead.call('km_create', dict(task_id=key, request_id=nonce(), title=nonce(),
                            scope='ops/'+key, baseline=nonce(), criteria=nonce()))
        def step(who, op, previous, **fields):
            return who.call('km_'+op, dict(task_id=key, request_id=nonce(),
                                           version=previous['version'], **fields))
        claim = step(lead, 'claim', created)
        offer = step(lead, 'handoff', claim, target_run=target['run_id'], stopped=True, note=nonce())
        current = step(worker, 'accept', offer)
        with self.assertRaises(Rejected):
            worker.call('km_session', dict(mode='review', context_clean=True))
        for verdict in ['revise', 'pass']:
            proof = nonce()+'.txt'
            (folder / proof).write_text(nonce())
            submitted = step(worker, 'submit', current, candidate=nonce(), evidence=proof, stopped=True)
            reviewer = Run(self.store, 'claude')
            reviewer.call('km_session', dict(mode='review', context_clean=True))
            with self.assertRaises(Rejected):
                reviewer.call('km_list', {})
            packet = reviewer.call('km_review_packet', dict(task_id=key))
            self.assertEqual(submitted['version'], packet['version'])
            check = nonce()+'.txt'
            (folder / check).write_text(nonce())
            result = step(reviewer, 'review', submitted, verdict=verdict,
                          evidence=check, independent=True, note=nonce())
            if verdict == 'revise':
                self.assertEqual(result['state'], 'open')
                current = step(worker, 'claim', result)
        self.assertEqual(result['state'], 'done')

    def test_rejected_context_cannot_be_reused(self):
        client = Run(self.store, 'claude')
        for flag in (False, True):
            with self.assertRaises(Rejected):
                client.call('km_session', dict(mode='review', context_clean=flag))
        self.assertEqual(op_wire.bridge()['PROBE'], clean_context.PROBE)

    def test_context_uncertain_blocks_before_copy(self):
        records = []
        class FakeReader:
            def __init__(self, folder, **options):
                self.proc = Args(pid=0, poll=lambda: None)
            def start(self):
                self.tid = str(uuid4())
            def turn(self, prompt, seconds):
                self.tx = str(uuid4())
                return self.tx, 'NNUNNN'
            def close(self):
                self.proc.poll = lambda: 0
        with patch.object(op_wire, 'make_reader', return_value=FakeReader):
            with self.assertRaisesRegex(ValueError, 'unclean'):
                op_wire.operate(self.project, lambda *_: self.fail('unexpected access'),
                                lambda stage, info: records.append(stage), lambda: None,
                                executable=None, expected=None)
        self.assertEqual(records, ['probe'])

    def test_local_dependency_pins(self):
        self.assertEqual(hashlib.sha256((OPS/'dispatch.py').read_bytes()).hexdigest(), progress.PIN)
        self.assertEqual(hashlib.sha256((OPS/'lane_view.py').read_bytes()).hexdigest(), entry.VIEW_PIN)
        self.assertEqual(route.load().VERSION, progress.VERSION)
        self.assertEqual(hashlib.sha256((BASE/'health/clean_context.py').read_bytes()).hexdigest(), op_wire.PIN)

    def test_two_lanes_dedup_and_continuation(self):
        for lane in self.q.LANES:
            requests = []
            for _ in range(2):
                req = Args(root=self.root, ref=lane+'/'+nonce(), goal=nonce(), basis=nonce(),
                           expect=nonce(), objective='delivery', effect='product', client='codex', register=False)
                self.assertEqual(route.route(req)['state'], 'new')
                req.register = True
                result = route.route(req)
                self.assertEqual(result['state'], 'queued')
                self.assertEqual(route.route(req)['state'], 'existing')
                requests.append((result['id'], req.expect))
            db, folder = self.q.open_queue(self.root, lane)
            with closing(db):
                def act(name, **fields):
                    return progress.apply(db, folder, Args(action=name, lane=lane, **fields))
                claim = act('claim', run=nonce())
                key = claim['key']
                self.assertEqual(key, requests[0][0])
                self.assertEqual(act('claim', run=nonce())['state'], 'busy')
                work, review = folder/'work'/key, folder/'review'/key
                work.mkdir()
                review.mkdir()
                artifact = work / 'output.txt'
                artifact.write_text(nonce())
                hash_output = self.q.digest(artifact)
                rel = artifact.relative_to(folder).as_posix()
                impact = work / 'impact.json'
                impact.write_text(json.dumps(dict(id=key, objective='delivery', effect='product',
                    expect=requests[0][1], result=nonce(), evidence=rel, evidence_sha256=hash_output)))
                check = review / 'check.json'
                check.write_text(json.dumps(dict(id=key, sha256=hash_output, verdict='pass', method=nonce(),
                    mode='independent', reviewer=nonce(), impact_sha256=self.q.digest(impact))))
                outcome = act('done', key=key, leave=False, artifact=rel, sha256=hash_output,
                              ticket=claim['ticket'], check=check.relative_to(folder).as_posix())
                self.assertEqual(outcome['next']['key'], requests[1][0])
                self.assertEqual(act('verify')['verified_links'], 1)
                db.commit()
            self.assertTrue(lane_view.query(self.root, {'lane':lane})['ok'])
        self.assertEqual([v['done'] for v in bootstrap.status()['queues'].values()], [1, 1])

    def test_copy_roundtrip(self):
        root = self.project / 'copies'
        root.mkdir()
        pins = {}
        for version in ['base','parent','joint']:
            folder = root / version
            folder.mkdir()
            (folder / 'data.txt').write_text(nonce())
            pins[version] = op_copy.digest(folder)
        def check(folder, phase):
            return dict(ok=True, sha256=hashlib.sha256((folder/'data.txt').read_bytes()).hexdigest())
        observed = op_copy.exercise(root, pins, check)
        self.assertTrue(observed['ok'])
        self.assertEqual(len(observed['phases']), 10)
        self.assertFalse(observed['authority'])
        self.assertFalse(op_copy.exercise(root, pins, lambda *_: {})['ok'])
