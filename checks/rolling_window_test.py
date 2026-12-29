"""python -I -B checks/rolling_window_test.py. Local fixtures, no host or model.

Compile the first-batch test doubles only. Window is never supplied here.
"""
from copy import deepcopy
from pathlib import Path
from tempfile import TemporaryDirectory
from types import SimpleNamespace
import sys
import time
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rolling_window as w
import rolling_collect_test
import rolling_delivery_test
from rolling_window import c, d


class Window(unittest.TestCase):
    def test_intersection(self):
        def stage(start, end):
            return dict(stage='boundary', start_ms=start, end_ms=end,
                        start_monotonic_ns=start*10**6, end_monotonic_ns=end*10**6)

        def run(key, args, code, output):
            if key == 'overlap':
                a, b, x, y = map(int, args)
                self.assertEqual(int(output), max(0, min(b, y) - max(a, x)))
            return output

        samples = [dict(request_ms=i, response_ms=i+1, revision=1,
                        request_monotonic_ns=i*10**6, response_monotonic_ns=(i+1)*10**6)
                   for i in (2, 8)]
        work = dict(identity=dict(operation=7), start_ms=3, end_ms=8, samples=samples)
        probes = dict(stages=[stage(1, 3), stage(8, 10)])
        self.assertIn('reason', w.measure(run, None, probes))
        self.assertIn('reason', w.measure(run, work, None))
        self.assertEqual(w.measure(run, work, probes)['observed_ms'], 0)
        probes['stages'].insert(1, stage(4, 6))
        self.assertEqual(w.measure(run, work, probes)['observed_ms'], 2)
        probes['stages'][1].update(start_monotonic_ns=8*10**6, end_monotonic_ns=9*10**6)
        self.assertEqual(w.measure(run, work, probes)['observed_ms'], 0)

    def test_two_clocks_choose_one_test_and_separate_builds(self):
        def stage(label, x, y, a, b):
            return dict(stage=label, start_ms=x, end_ms=y,
                        start_monotonic_ns=a*10**6, end_monotonic_ns=b*10**6)

        samples = [dict(request_ms=i, response_ms=i+1, revision=1,
                        request_monotonic_ns=i*10**6, response_monotonic_ns=(i+1)*10**6)
                   for i in (1, 99)]
        work = dict(identity=dict(operation=7), start_ms=2, end_ms=99, samples=samples)
        calls = []

        def run(key, args, code, output):
            calls.append((key, args, code, output))
            if key == 'overlap':
                a, b, x, y = map(int, args)
                self.assertLess(x, y)
                self.assertEqual(int(output), max(0, min(b, y) - max(a, x)))
            return output

        # The longest UTC test fits in one coarse Windows monotonic tick.
        tests = [stage('boundary', 4, 15, 1, 16), stage('unit', 18, 32, 16, 16)]
        builds = [stage('build-tests', 34, 62, 32, 63), stage('build-cli', 65, 83, 64, 80)]
        result = w.measure(run, work, dict(stages=tests + builds))
        self.assertEqual((result['stage_index'], result['utc_ms'], result['monotonic_ns'],
                          result['observed_ms']), (0, 11, 14_000_000, 11))
        self.assertEqual((result['test_stages'], result['positive_test_stages']), (2, 1))
        self.assertEqual(result['builds']['build-tests']['observed_ms'], 28)
        self.assertEqual(result['builds']['build-cli']['observed_ms'], 16)
        self.assertEqual([row[3] for row in calls], ['2 99', '11', '14000000', 'PASS'])

        # Positive build intervals alone can never satisfy test coverage.
        for probes in (builds, tests[1:] + builds, builds + [stage('unit', 99, 117, 99, 115)]):
            calls.clear()
            result = w.measure(run, work, dict(stages=probes))
            self.assertEqual(result['observed_ms'], 0)
            self.assertEqual(result['positive_test_stages'], 0)
            self.assertEqual(result['builds']['build-tests']['observed_ms'], 28)
            self.assertNotIn('PASS', [row[3] for row in calls])
        # Neither a maximum from another test nor sub-ms rounding can inflate the score.
        stages = [stage('unit', 3, 23, 3, 5), stage('boundary', 24, 28, 6, 26)]
        stages[1]['end_monotonic_ns'] = 9_999_999
        result = w.measure(run, work, dict(stages=stages))
        self.assertEqual((result['stage_index'], result['observed_ms']), (1, 3))
        stages[1]['end_monotonic_ns'] = 6_999_999
        result = w.measure(run, work, dict(stages=stages))
        self.assertEqual((result['stage_index'], result['observed_ms']), (0, 2))
        stages[1]['end_monotonic_ns'] = 100_000_000
        self.assertRaises(c.Blocked, w.measure, run, work, dict(stages=stages))
        self.assertRaises(c.Blocked, w.measure, run, work, dict(stages=builds * 2))

    def test_explain_zero_overlap_reasons_and_exclusions(self):
        def stage(kind, start, end, start_ns, end_ns):
            return dict(stage=kind, start_ms=start, end_ms=end,
                        start_monotonic_ns=start_ns, end_monotonic_ns=end_ns)

        samples = dict(start_ms=10, end_ms=30, samples=[
            dict(response_ms=10, response_monotonic_ns=10_000_000),
            dict(request_ms=30, request_monotonic_ns=30_000_000),
        ])
        stages = [
            {'stage': 'compiler'},
            stage('build-cli', 10, 14, 10_000_000, 14_000_000),
            stage('unit', 10, 20, 10_000_000, 20_000_000),
            stage('boundary', 20, 30, 20_000_000, 30_000_000),
            stage('boundary', 30, 40, 15_000_000, 25_000_000),
            stage('unit', 20, 30, 30_000_000, 40_000_000),
            stage('boundary', 25, 35, 29_500_000, 39_500_000),
            stage('unit', 30, 40, 30_000_000, 40_000_000),
            stage('unit', 20, 20, 20_000_000, 20_000_000),
        ]
        report = dict(stages=stages)
        base = w.intersections(samples, report)
        explained = w.intersections(samples, report, explain=True)

        # Lock the serialized result from the pre-diagnostic implementation.
        legacy = (
            b'{"builds": {"build-cli": {"monotonic_ns": 4000000, "observed_ms": 4, '
            b'"stage": "build-cli", "stage_index": 1, "utc_ms": 4}}, '
            b'"monotonic_ns": 10000000, "observed_ms": 10, "positive_test_stages": 2, '
            b'"stage": "unit", "stage_index": 2, "test_stages": 7, "utc_ms": 10}'
        )
        self.assertEqual(w.encode(base), legacy)
        self.assertNotIn('zero_tests', base)
        zero_tests = explained.pop('zero_tests')
        self.assertEqual(zero_tests, [
            dict(stage_index=4, stage='boundary', reason='utc_zero'),
            dict(stage_index=5, stage='unit', reason='monotonic_zero'),
            dict(stage_index=6, stage='boundary', reason='sub_ms'),
            dict(stage_index=7, stage='unit', reason='both_zero'),
            dict(stage_index=8, stage='unit', reason='both_zero'),
        ])
        self.assertEqual(len(zero_tests) + base['positive_test_stages'], base['test_stages'])
        self.assertEqual(w.encode(explained), legacy)

        for value in (False, 1, 'yes'):
            with self.subTest(explain=value):
                self.assertEqual(w.encode(w.intersections(samples, report, explain=value)), legacy)

        positive_report = dict(stages=stages[:4])
        positive_explained = w.intersections(samples, positive_report, explain=True)
        self.assertEqual(positive_explained.pop('zero_tests'), [])
        self.assertEqual(positive_explained, w.intersections(samples, positive_report))

    def test_window_cases(self):
        cases = list(w.cases())
        self.assertEqual(len(cases), len({tuple(args) for args, _, _ in cases}))
        self.assertEqual({s for _, rc, s in cases if rc == 1},
                         {'ORDER', 'EMPTY', 'CHANGED', 'INACTIVE'})

    def test_probe_replay_with_simulated_results(self):
        # Only test the recorder, including the successful path, without a window implementation.
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        base = Path(tmp.name)
        bins = {key: base / key for key in d.KEYS}
        for key, path in bins.items():
            path.write_bytes(key.encode())
        files = {k: w.sha(p) for k, p in bins.items()}
        folder = base / 'simulation'
        execute = d.execute

        def simulated(report, cwd, stage, cmd, rc=0, output=None, **kwargs):
            if stage.startswith('build-'):
                cmd[-1].write_bytes(stage.encode())
            if stage == 'unit':
                output = 'test result: ok. 1 passed;'
            reply = SimpleNamespace(returncode=rc, stdout=output or '', stderr='')
            with patch.object(d.subprocess, 'run', return_value=reply):
                return execute(report, cwd, stage, cmd, rc, output if stage != 'unit' else None)

        def action(report, cwd, run):
            (cwd / 'rolling_window.rs').touch(exist_ok=True)
            w.verify(report, cwd, run, b'', files, bins, {'sample': (None, None)})

        def check():
            return w.once(folder, {'fixture': True}, action, lambda: None)

        with patch.object(d, 'execute', simulated):
            report = check()
        with patch.object(d, 'execute', side_effect=AssertionError('unexpected execution')):
            self.assertEqual(check(), report)
            self.assertIn('reason', report['observations']['sample'])
            self.assertEqual(report['stages'][-1]['stdout'], 'PASS')
            path = folder / 'result.json'
            for field in ('stages', 'artifacts', 'observations'):
                edited = deepcopy(report)
                edited[field].clear()
                d.save(path, edited)
                self.assertRaises(c.Blocked, check)

    def test_first_readonly_manual_pin_and_one_recheck(self):
        f = rolling_collect_test.Collector()
        self.addCleanup(f.doCleanups)
        with patch.object(c, 'KEYS', (*d.KEYS, 'window')):
            f.setUp()
        scope = dict(f.scope, jobs={'window': f.scope['jobs'].pop('window')}, commit='e'*40)
        a = SimpleNamespace(first=f.root, root=f.base / 'next', approvals=f.output,
                            home=f.base / 'unused', project=f.base / 'unused-project',
                            manifest=f.base / 'manifest', pins=f.base / 'manual', recheck_first=True)
        d.save(a.manifest, scope)
        for name in ('inbox', 'checks'):
            (a.root / name).mkdir(parents=True)
        for n, key in enumerate(d.KEYS):
            src = rolling_delivery_test.fixture(key) + b'\n'
            item = f.state['items'][n]
            item['candidate'] = '```rust\n' + src.decode() + '```\n'
            raw = f"office/{n+1}/{3*n+1}/candidate\n{item['candidate']}"
            item['binding']['digest'] = list(bytes.fromhex(c.sha(raw)))
            f.ops[9*n + 2]['facts']['digest'] = c.sha(item['candidate'])
        d.save(f.pins, {k: d.digest(rolling_delivery_test.fixture(k) + b'\n') for k in d.KEYS})
        self.assertTrue(f.poll())
        (a.first / 'delivery').mkdir()
        self.assertEqual(d.check(a.first, a.approvals), 0)
        job = f.state['items'][-1]
        running = deepcopy(f.state)
        running['items'][-1].update(state='running', phase='work', run=7)
        del running['team']['command_center']['audit']['operations'][20:]
        agent = dict(id='R7', job=3, source='host', role='worker', run=7, runner=True,
                     activity='running', liveness='fresh')
        running.update(agents=dict(ok=True, rows=[agent]),
                       executor_seat=dict(state='held', run=7, fence=7))

        def poll(state):
            ms, ns = d.now(), time.monotonic_ns()
            return w.poll(a, scope, state, (ms, ms), (ns, ns))

        self.assertEqual(poll(running), 3)
        self.assertFalse((a.root / 'recheck').exists())
        pin = dict(first_sha256=d.load(a.root / 'inbox/first.json')['first_sha256'])
        d.save(a.pins, pin)
        agent['runner'] = False
        self.assertEqual(poll(running), 3)
        self.assertFalse((a.root / 'recheck').exists())
        agent['runner'] = True
        with patch.object(c, 'snapshot', return_value=running) as get:
            self.assertEqual(poll(running), 3)
            self.assertEqual(get.call_count, 2)
        result = a.root / 'recheck/result.json'
        first_result = result.read_bytes()
        self.assertEqual(len(d.load(a.root / 'inbox/work-7.json')['samples']), 4)
        self.assertEqual(len(d.load(result)['stages']), sum(len(list(d.cases(k))) for k in d.KEYS))
        for row in f.ops[20:]:
            row['time'] = d.now() // 1000 + 1
        with patch.object(d, 'execute', side_effect=AssertionError('unexpected execution')):
            self.assertEqual(poll(running), 3)
            job['review'] = 'RETURN\nno'
            self.assertRaises(c.Blocked, poll, f.state)
            # Original work 7 is returned. A new independent review 12 passes work 10.
            prior = dict(job, reason='no')
            rows = deepcopy(f.ops[18:])
            f.ops[26]['facts'].update(digest=c.sha(prior['review']), binding=None, next_state='queued')
            job.update(review='PASS\r\nchecked', run=12, attempt=2, prior=[prior],
                       reviewer='00000000-0000-0000-0000-000000000009',
                       candidate=job['candidate'].replace('window', 'revised'))
            job['binding'] = rows[5]['facts']['binding']
            seal = c.sha('office/3/10/candidate\n' + job['candidate'])
            job['binding'].update(revision=2, reviewer=1011, context=1011, digest=list(bytes.fromhex(seal)))
            for row in rows:
                row.update(id=row['id'] + 9, run=row['run'] + 3, attempt=2)
                if row['facts'].get('session_sha256') and row['phase'] != 'work':
                    row['facts']['session_sha256'] = c.sha(job['reviewer'])
            rows[2]['facts']['digest'] = c.sha(job['candidate'])
            f.ops.extend(rows)
            self.assertEqual(poll(f.state), 3)
            self.assertEqual((a.root / 'checks/rolling_window.rs').read_bytes(), b'//revised\n')
            d.save(a.pins, dict(pin, operation=8, window=c.sha('//window\n')))
            self.assertRaises(c.Blocked, poll, f.state)
            d.save(a.pins, dict(pin, operation=12, window='1'*64))
            self.assertRaises(c.Blocked, poll, f.state)
            d.save(a.pins, dict(pin, operation=12, window=c.sha('//revised\n')))
            prior['candidate'] += 'tampered'
            self.assertRaises(c.Blocked, poll, f.state)
            prior['candidate'] = prior['candidate'].removesuffix('tampered')
            self.assertFalse((a.root / 'verification').exists())
        # This fixture contains only a comment. A valid pin cannot grant a tool PASS.
        self.assertRaises(c.Blocked, poll, f.state)
        verification = d.load(a.root / 'verification/result.json')
        self.assertFalse(verification['passed'])
        self.assertEqual(verification['binding']['proof']['work'], 10)
        self.assertEqual(verification['binding']['measured_work']['run'], 7)
        self.assertEqual(result.read_bytes(), first_result)
        path = a.root / 'inbox/work-7.json'
        raw = path.read_bytes()
        proof = w.work_for_recheck(job, f.ops, d.load(a.root / 'inbox/window.json'), 7)
        observed = w.observations(a.root, proof, 777)
        measured = w.measure(lambda key, args, code, output: output, observed, d.load(result))
        self.assertEqual(measured['work'], '7')
        self.assertGreater(measured['observed_ms'], 0)
        with patch.object(d, 'execute', side_effect=AssertionError('duplicate execution')):
            self.assertRaises(c.Blocked, poll, f.state)
            for k, v in [('fence', 99), ('runner', False), ('pid', 1), ('request_monotonic_ns', 10)]:
                bad = d.load(path)
                bad['samples'][1][k] = v
                d.save(path, bad)
                self.assertRaises(c.Blocked, w.observations, a.root, proof, 777)
                path.write_bytes(raw)
            result.rename(result.with_suffix('.lost'))
            self.assertRaises(c.Blocked, poll, f.state)


if __name__ == '__main__':
    unittest.main()
