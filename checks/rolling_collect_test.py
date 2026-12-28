"""python -I -B checks/rolling_collect_test.py. No real workbench or model."""
from pathlib import Path
from hashlib import sha256
import json
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rolling_collect as c


class Collector(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name)
        self.root = self.base / 'batch'
        self.pins = self.base / 'pins'
        self.output = self.base / 'approval'
        for name in ('checks', 'inbox'):
            (self.root / name).mkdir(parents=True)
        self.scope = dict(epoch='test', commit='b'*40, baseline='a'*40, build='build', jobs={})
        self.ops = []
        audit = dict(ok=True, operations=self.ops)
        self.state = dict(root=str(self.base), pid=777, build='build', baseline='a'*40, revision=123,
                          project='workflow-35', mode='selfhost', items=[],
                          team=dict(gateway=dict(epoch='test'), command_center=dict(audit=audit)))
        for n, key in enumerate(c.KEYS, 1):
            spec = dict(id=n, group=n, title=key)
            self.scope['jobs'][key] = dict(spec, fingerprint=c.sha(key + '\nfixture'))
            author = f'00000000-0000-0000-0000-{2*n:012d}'
            reviewer = f'00000000-0000-0000-0000-{2*n+1:012d}'
            item = dict(spec, attempt=1, detail='fixture', author=author, reviewer=reviewer,
                        review='PASS\nchecked', phase='review', run=3*n, state='acceptance',
                        candidate=f'approved\n```rust\n//{key}\n```\n')
            self.state['items'].append(item)
            item['review'] = 'PASS\r\nchecked'
            item['task'] = n
            raw = f'office/{n}/{3*n-2}/candidate\n'.encode() + item['candidate'].encode()
            binding = item['binding'] = dict(task=n, digest=list(sha256(raw).digest()), revision=1, branch=5,
                                             seat='Blind', reviewer=999+3*n, context=999+3*n)
            for phase, run, text, who in [('work', 3*n-2, item['candidate'], author),
                                          ('check', 3*n-1, 'CLEAN', reviewer),
                                          ('review', 3*n, item['review'], reviewer)]:
                shared = dict(fence=run, epoch='test', input_sha256=c.sha(phase))
                origin = dict(shared, session_sha256=c.sha(who) if phase == 'review' else None,
                              binding=binding if phase == 'review' else None)
                launch = dict(wrapper=True, started_sha256=c.sha(str(run)))
                facts = dict(shared, valid=True, transport_ok=True, session_sha256=c.sha(who),
                             digest=c.sha(text), result_sha256=c.sha(str(run)),
                             binding=None if phase == 'work' else binding,
                             started_sha256=c.sha(str(run)),
                             next_state='acceptance' if phase == 'review' else 'queued')
                for event, data in [('reserved', origin), ('launched', launch), ('receipt', facts)]:
                    self.ops.append(dict(job=n, group=n, attempt=1, event=event, run=run,
                                         phase=phase, facts=data, id=len(self.ops)+1, permit=1, time=1))

    def test_run_timing(self):
        self.state['items'][1].update(state='running', phase='work', run=4)
        del self.ops[11:]
        agent = dict(id='R4', job=2, source='host', role='worker', run=4, runner=True,
                     activity='running', liveness='fresh')
        seat = dict(state='held', run=4, fence=4)
        self.state.update(agents=dict(ok=True, rows=[agent]), executor_seat=seat)
        path = self.root / 'inbox' / 'work-4.json'

        def sample():
            c.collect(self.state, self.scope, self.root, interval=(1100, 1200),
                      clocks=(1100000000, 1200000000))
            self.assertFalse(path.exists())
            self.assertTrue((self.root / 'inbox' / '3.json').exists())

        for obj, key, bad in [(self.state['agents'], 'ok', False), (agent, 'runner', False),
                              (agent, 'activity', 'ended'), (agent, 'role', 'check'),
                              (agent, 'source', 'external'), (agent, 'liveness', 'unknown'),
                              (seat, 'run', 5), (seat, 'fence', 3), (seat, 'state', 'free')]:
            with patch.dict(obj, {key: bad}):
                sample()
        with patch.dict(self.state['agents'], rows=[agent, agent]):
            sample()
        for interval in [(2000, 2300), (3400, 3600)]:
            c.collect(self.state, self.scope, self.root, interval=interval,
                      clocks=tuple(t * 1000000 for t in interval))
        result = c.load(path)
        self.assertEqual((result['start_ms'], result['end_ms']), (2300, 3400))
        self.assertEqual(result['samples'][0]['agent_id'], 'R4')
        c.collect(self.state, self.scope, self.root, interval=(5000, 5200),
                  clocks=(3900000000, 4100000000))
        self.assertEqual(result, c.load(path))
        with patch.dict(self.ops[-1]['facts'], started_sha256='0'*64):
            c.collect(self.state, self.scope, self.root, interval=(5000, 5200),
                      clocks=(5000000000, 5200000000))
        self.assertEqual(result, c.load(path))

    def test_verification_fence(self):
        source = '```rust\n//overlap\n```\n'
        for label in ('powershell', 'sh', 'bash', 'shell', 'console'):
            for newline in ('\n', '\r\n'):
                with self.subTest(label=label, newline=newline):
                    text = source + f'Verification\n```{label}\necho example\n```'
                    self.assertEqual(c.code(text.replace('\n', newline)),
                                     ('//overlap' + newline).encode())
        shell = '```sh\nverify\n```\n'
        for bad in (shell + source, source * 2, source + shell * 2, source + shell + source,
                    source + '```bash\nverify', source + '```\nverify\n```',
                    source + '```python\nverify\n```', source + '~~~sh\nverify\n~~~',
                    source + '```sh\n' + shell + '```', '```rust\n' + shell + '```',
                    '```rust\n//empty', '```rust\n\n```\n' + shell):
            with self.subTest(bad=bad):
                self.assertRaises(c.Blocked, c.code, bad)

    def test_verification_bound_but_not_exported(self):
        job = self.state['items'][0]
        job['candidate'] += 'Verify\n```powershell\nWrite-Output only-in-example\n```'
        self.ops[2]['facts']['digest'] = c.sha(job['candidate'])
        job['binding']['digest'] = list(sha256(
            b'office/1/1/candidate\n' + job['candidate'].encode()).digest())
        self.poll()
        self.assertEqual((self.root / 'checks' / 'rolling_overlap.rs').read_bytes(),
                         b'//overlap\n')
        for path in self.root.rglob('*'):
            if path.is_file():
                self.assertNotIn(b'only-in-example', path.read_bytes())
        job['candidate'] = job['candidate'].replace('only-in-example', 'changed')
        self.ops[2]['facts']['digest'] = c.sha(job['candidate'])
        self.assertRaises(c.Blocked, c.extract, job, self.ops, self.scope['jobs']['overlap'],
                          self.scope['commit'])

    def test_candidate_seal(self):
        job = self.state['items'][0]
        spec = self.scope['jobs']['overlap']
        body, _ = c.extract(job, self.ops, spec, self.scope['commit'])
        self.assertEqual(body, b'//overlap\n')
        # All three records share this binding. Agreement alone is insufficient.
        job['binding']['digest'][0] ^= 1
        self.assertRaises(c.Blocked, c.extract, job, self.ops, spec, self.scope['commit'])
        job['binding']['digest'][0] ^= 1
        job['candidate'] = 'changed preamble\n' + job['candidate']
        self.ops[2]['facts']['digest'] = c.sha(job['candidate'])
        self.assertEqual(c.code(job['candidate']), body)
        self.assertRaises(c.Blocked, c.extract, job, self.ops, spec, self.scope['commit'])

    def test_chain(self):
        job = self.state['items'][1]
        spec = self.scope['jobs']['coverage']
        def extract():
            return c.extract(job, self.ops, spec, self.scope['commit'])
        self.ops.insert(9, dict(self.ops[11], run=1, facts=dict(valid=False), id=2))
        extract()
        for index in (10, 11, 13, 14, 15, 16, 17):
            row = self.ops.pop(index)
            self.assertRaises(c.Blocked, extract)
            self.ops.insert(index, row)
        self.ops[16]['facts']['binding'] = None
        self.assertRaises(c.Blocked, extract)

    def poll(self):
        return c.collect(self.state, self.scope, self.root, self.pins, self.output)

    def test_incremental(self):
        self.state['items'][1]['state'] = 'queued'
        self.assertFalse(self.poll())
        self.assertFalse(self.output.exists())
        original = (self.root / 'inbox' / '3.json').read_bytes()
        self.state['items'][0]['state'] = 'done'
        self.state['items'][1]['state'] = 'acceptance'
        self.assertFalse(self.poll())
        self.assertTrue((self.root / 'checks' / 'rolling_coverage.rs').is_file())
        c.save(self.pins, {'overlap': c.sha('//overlap\n')})
        self.assertFalse(self.poll())
        self.assertEqual(set(c.load(self.output)), {'overlap'})
        c.save(self.pins, {k: c.sha('//' + k + '\n') for k in c.KEYS})
        self.assertTrue(self.poll())
        self.assertTrue(self.poll())
        self.assertEqual(original, (self.root / 'inbox' / '3.json').read_bytes())
        self.assertEqual(c.load(self.output)['coverage']['baseline'], self.scope['commit'])
        self.assertEqual(json.loads(original)['binding']['database_baseline'], self.state['baseline'])
        self.state['pid'] += 1
        self.assertRaises(c.Blocked, self.poll)

    def test_refuse(self):
        self.ops.append(self.ops[8])
        self.ops[11]['facts']['digest'] = '0'*64
        self.assertFalse(self.poll())
        self.assertEqual(list((self.root / 'checks').iterdir()), [])
        self.assertRaises(c.Blocked, c.code, '```rust\n1\n```\n```rust\n2\n```')
        self.assertRaises(c.Blocked, c.code, '```python\na\n```')
        self.state['items'][0]['detail'] += '!'
        self.assertRaises(c.Blocked, self.poll)

    def test_read_only(self):
        c.save(self.base / 'config.json', dict(format=1, root=str(self.base), mode='selfhost',
                                                port=17836, access='a'*64))
        with patch.object(c, 'HTTPConnection') as network:
            conn = network.return_value
            reply = conn.getresponse.return_value
            reply.status = 200
            reply.read.return_value = json.dumps(self.state).encode()
            self.assertEqual(c.snapshot(self.base, self.base), self.state)
            network.assert_called_once_with('127.0.0.1', 17836, timeout=45)
            self.assertEqual(conn.request.call_args.args, ('GET', '/api/status'))
            reply.status = 302
            self.assertRaises(c.Blocked, c.snapshot, self.base, self.base)
            self.assertRaises(c.Blocked, c.snapshot, self.base, self.root)
            self.assertEqual(conn.request.call_count, 2)


if __name__ == '__main__':
    unittest.main()
