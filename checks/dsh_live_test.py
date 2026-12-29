"""Offline tests. Only import the two reviewed candidate modules when present."""
from contextlib import redirect_stderr, redirect_stdout
from copy import deepcopy
from io import StringIO
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock, patch

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import dsh_live_report as live


def chain(job=1, run=100, engine='deepseek-harness', phase='work', attempt=1,
          outcome='received'):
    reserve = {'executor': engine, 'selection': {'executor': engine}} if engine else {}
    entries = [('reserved', 0, reserve), ('launched', 1, {'wrapper': True})]
    if outcome == 'reserved':
        entries.pop()
    elif outcome in ('uncertain', 'cost_pending'):
        origin = dict(epoch='test', fence=1, input_sha256='a'*64)
        reserve.update(origin)
        entries[1][2]['started_sha256'] = 'b'*64
        missing = dict(origin, started_sha256='b'*64, owns_ticket=True, input_matches=True,
                       marker=True, legacy=False, present=False, result_sha256=None)
        entries.append(('uncertain', 251, dict(missing, same_epoch=True)))
        if outcome == 'cost_pending':
            provider = dict(model='deepseek-v4-pro', provider='deepseek-account', charge='pending')
            entries.append(('cost_pending', 373, dict(missing, process_exited=True, actor=1,
                                                      observed_until=371, provider=provider)))
    elif outcome != 'launched':
        state = 'acceptance' if phase == 'review' else 'queued'
        if outcome == 'blocked':
            state = 'blocked'
        entries.append(('receipt', 9, {'valid': outcome != 'blocked',
                                       'transport_ok': outcome != 'blocked', 'next_state': state}))
        if state == 'acceptance':
            entries.append(('accepted', 10, {}))
    return [dict(id=run*10+i, job=job, group=job, run=run, permit=1, attempt=attempt,
                 phase=phase, event=event, time=t, facts=facts)
            for i, (event, t, facts) in enumerate(entries)]


def fixture(*groups):
    audit = dict(ok=True, legacy=[{'job': 99}], operations=sum(groups, []))
    return dict(team=dict(version=7, command_center=dict(audit=audit)))


class ProjectionTests(unittest.TestCase):
    def setUp(self):
        self.summary = Mock(return_value=(0, 0, 0, None))
        self.diagnose = Mock(return_value=('received', 8, None))

    def check(self, *groups):
        return live.report(fixture(*groups), self.summary, self.diagnose)

    def test_deidentify_and_deduplicate(self):
        sample = chain()
        sample[0]['facts']['private'] = 'NEVER-PRINT'
        result = self.check(sample, chain(2, 102, None), deepcopy(sample))
        self.assertEqual(result['replayed_events'], 3)
        self.assertEqual(result['legacy_items'], 1)
        self.summary.assert_called_once_with([(1, 100, 'work', 1, 'deepseek'),
                                              (2, 102, 'work', 1, 'unknown')])
        self.assertEqual(self.diagnose.call_args_list[0].args[0],
                         [(100, 'reserved', 0), (100, 'launched', 1), (100, 'received', 9)])
        self.assertNotIn('NEVER-PRINT', json.dumps(result))

    def test_reject_bad_audit_and_id_alias(self):
        data = fixture(chain())
        data['team']['command_center']['audit']['ok'] = False
        with self.assertRaises(ValueError):
            live.report(data, self.summary, self.diagnose)
        row = chain()[0]
        with self.assertRaises(ValueError):
            self.check([row, dict(row, job=True)])
        self.summary.assert_not_called()

    def test_no_launch_and_conflicting_selection(self):
        other = chain(2, 201)
        other[0]['facts']['selection']['executor'] = 'codex'
        result = self.check(chain(outcome='reserved'), other, chain(3, 302)[1:])
        self.assertEqual(result['reserved_only'], [100])
        self.assertEqual([r['run'] for r in result['excluded']], [201, 302])
        self.summary.assert_called_once_with([])

    def test_binding_and_transport(self):
        for bad in (dict(input_sha256='X'), dict(started_sha256='X'), dict(valid=False),
                    dict(next_state='untrusted'), dict(transport_ok=False)):
            sample = chain()
            sample[0]['facts']['input_sha256'] = 'A'
            sample[1]['facts']['started_sha256'] = 'B'
            sample[2]['facts'].update(bad)
            self.assertEqual(len(self.check(sample)['excluded']), 1)
        self.diagnose.assert_not_called()

    def test_first_work_conflict_excludes_all_sides(self):
        other = chain(1, 101, 'codex')
        other[-1]['facts']['valid'] = False
        result = self.check(chain(), other)
        self.assertEqual([r['run'] for r in result['excluded']], [100, 101])
        self.summary.assert_called_once_with([])

    def test_malformed_identity_and_order(self):
        for bad in (dict(permit=2), dict(group=2), dict(phase='review'),
                    dict(attempt=True), dict(job=0), dict(time=0)):
            sample = chain()
            sample[-1].update(bad)
            self.assertEqual(len(self.check(sample)['excluded']), 1)
        self.diagnose.assert_not_called()

    def test_blocked_separate_from_received(self):
        self.check(chain(outcome='blocked'))
        self.assertEqual(self.diagnose.call_args.args[0][-1], (100, 'blocked', 9))

    def test_closed_diagnostic_vocabulary_and_unknown_history(self):
        pending = chain(outcome='cost_pending')
        self.assertIsNone(self.check(pending)['deepseek_runs'][0]['maker_fault'])
        fault = dict(generation='unconfirmed', cause='token_limit', diagnostic_sha256='a'*64)
        pending[-2]['facts']['maker_fault'] = fault
        pending[-1]['facts']['maker_fault'] = fault
        result = self.check(pending)['deepseek_runs'][0]
        self.assertEqual(result['maker_fault'], dict(generation='unconfirmed', cause='token_limit'))
        self.assertNotIn('a'*64, json.dumps(result))
        for wrong in (dict(cause='NEVER-PRINT'), dict(generation='not_started'), dict(extra='x'),
                      dict(diagnostic_sha256='bad'), dict(diagnostic_sha256='b'*64)):
            pending[-1]['facts']['maker_fault'] = dict(fault, **wrong)
            result = self.check(pending)['deepseek_runs'][0]
            self.assertEqual(result['maker_fault'], {'status': 'invalid'})
            self.assertNotIn('NEVER-PRINT', json.dumps(result))

    def test_preflight_receipt_requires_bound_fault(self):
        sample = chain(outcome='blocked')
        fault = dict(generation='not_started', cause='preflight_model', diagnostic_sha256='c'*64)
        sample[-1]['facts']['provider'] = dict(maker_fault=fault)
        result = self.check(sample)['deepseek_runs'][0]
        self.assertEqual(result['maker_fault'], dict(generation='not_started', cause='preflight_model'))
        fault['cause'] = 'rate_limited'
        self.assertEqual(self.check(sample)['deepseek_runs'][0]['maker_fault'], {'status': 'invalid'})

    def test_generation_and_usage_cannot_be_relabelled_preflight(self):
        note = dict(generation='not_started', cause='setup', diagnostic_sha256='c'*64)
        escalation = chain(115, 850, outcome='blocked')
        provider = dict(model='deepseek-v4-pro', provider='deepseek-account',
                        input_tokens=11, output_tokens=2)
        escalation[-1]['facts'].update(transport_ok=True, valid=True, provider=provider)
        self.assertIsNone(self.check(escalation)['deepseek_runs'][0]['maker_fault'])
        self.assertEqual(self.diagnose.call_args.args[0][-1], (850, 'blocked', 9))
        for bad in (dict(transport_ok=True), dict(transport_ok=True, valid=True),
                    dict(session_sha256='d'*64), dict(meter={'output_tokens': 2}),
                    dict(maker_fault=note), dict(provider=dict(provider, maker_fault=note)),
                    dict(maker_fault=note, provider=provider),
                    dict(transport_ok=True, valid=True, provider=dict(provider, maker_fault=note))):
            sample = chain(outcome='blocked')
            sample[-1]['facts']['provider'] = dict(maker_fault=note)
            sample[-1]['facts'].update(bad)
            self.assertEqual(self.check(sample)['deepseek_runs'][0]['maker_fault'],
                             {'status': 'invalid'})
        pending = chain(outcome='uncertain')
        pending[-1]['facts']['provider'] = dict(maker_fault=note)
        self.assertEqual(self.check(pending)['deepseek_runs'][0]['maker_fault'], {'status': 'invalid'})

    def test_hold_requires_process_exit_and_pending_provider(self):
        for bad in (dict(process_exited=False), dict(process_exited=1), dict(actor=True),
                    dict(provider=None), dict(provider={'charge': 'pending'}),
                    dict(observed_until=250), dict(observed_until=374), dict(observed_until=True)):
            sample = chain(outcome='cost_pending')
            sample[-1]['facts'].update(bad)
            self.assertEqual(len(self.check(sample)['excluded']), 1)
        for key in ('provider', 'model', 'charge'):
            sample = chain(outcome='cost_pending')
            sample[-1]['facts']['provider'][key] = 'settled'
            self.assertEqual(len(self.check(sample)['excluded']), 1)
        self.diagnose.assert_not_called()

    def test_hold_requires_both_bound_absent_observations(self):
        for index in (2, 3):
            for key, value in [('present', True), ('result_sha256', 'f'*64),
                               ('owns_ticket', False), ('input_matches', False), ('marker', False),
                               ('legacy', True), ('epoch', 'other'), ('fence', True),
                               ('input_sha256', 'c'*64), ('started_sha256', 'd'*64)]:
                with self.subTest(index=index, key=key):
                    sample = chain(outcome='cost_pending')
                    sample[index]['facts'][key] = value
                    self.assertEqual(len(self.check(sample)['excluded']), 1)
                    del sample[index]['facts'][key]
                    self.assertEqual(len(self.check(sample)['excluded']), 1)
        sample = chain(outcome='cost_pending')
        sample[2]['facts']['same_epoch'] = False
        self.assertEqual(len(self.check(sample)['excluded']), 1)
        self.diagnose.assert_not_called()

    def test_invalid_phase_and_role(self):
        for phase in ('work', 'check'):
            for state in ('acceptance', 'returned'):
                sample = chain(engine='codex', phase=phase)
                sample[-1]['facts']['next_state'] = state
                self.assertTrue(self.check(sample)['excluded'])
        for sample in (chain(phase='check'), chain(phase='review'), chain(attempt=2),
                       chain(engine='codex', outcome='cost_pending'),
                       chain(engine=None, outcome='cost_pending')):
            self.assertTrue(self.check(sample)['excluded'])
        self.diagnose.assert_not_called()

    def test_review_return_paths_and_typed_fences(self):
        for state in ('returned', 'queued'):
            sample = chain(engine='codex', phase='review')[:-1]
            sample[-1]['facts']['next_state'] = state
            self.assertFalse(self.check(sample)['excluded'])
        for reserve, seen in ((1, True), (True, 1), (True, True), (1, 1.0)):
            sample = chain()
            sample[0]['facts']['fence'] = reserve
            sample[-1]['facts']['fence'] = seen
            self.assertTrue(self.check(sample)['excluded'])
        self.assertFalse(self.check(chain(engine=None))['excluded'])

    def test_prior_holds_without_diagnostics_remain_unknown(self):
        old = chain(101, 810, outcome='cost_pending')
        old[1]['time'], old[3]['time'] = 0, 2497
        other = chain(125, 884, outcome='cost_pending')
        result = self.check(old, other)
        self.assertFalse(result['excluded'])
        self.assertEqual([(item['run'], item['maker_fault']) for item in result['deepseek_runs']],
                         [(810, None), (884, None)])
        self.assertEqual(self.diagnose.call_args_list[0].args[0][-1], (810, 'cost_pending', 2497))
        self.assertEqual(self.diagnose.call_args_list[1].args[0][-1], (884, 'cost_pending', 373))

    def test_acceptance_is_not_a_second_receipt(self):
        self.check(chain(2, 102, 'codex', 'review'))
        self.assertEqual(len(self.diagnose.call_args.args[0]), 3)
        self.summary.assert_called_once_with([(2, 102, 'review', 1, 'codex')])

    def test_cli_fails_closed_without_echo(self):
        out, err = StringIO(), StringIO()
        modules = dict(dsh_first_pass=Mock(summarize=self.summary),
                       dsh_outcome=Mock(diagnose=self.diagnose))
        with patch.dict(sys.modules, modules), redirect_stdout(out), redirect_stderr(err):
            with patch.object(live, 'snapshot', side_effect=OSError('NEVER-PRINT')) as reader:
                self.assertEqual(live.main(['--home', 'unused']), 2)
                reader.assert_called_once()
        self.assertEqual(out.getvalue(), '')
        self.assertNotIn('NEVER-PRINT', err.getvalue())


@unittest.skipUnless((HERE / 'dsh_first_pass.py').is_file(), 'awaiting first-work candidate')
class FirstWorkScalarTests(unittest.TestCase):
    def test_rejects_mocks_spoofing_builtin_types(self):
        from dsh_first_pass import summarize

        for field, rows in (
            ('rows', Mock(spec=list)),
            ('row', [Mock(spec=tuple)]),
            ('job', [(Mock(spec=int), 100, 'work', 1, 'deepseek')]),
            ('run', [(1, Mock(spec=int), 'work', 1, 'deepseek')]),
            ('phase', [(1, 100, Mock(spec=str), 1, 'deepseek')]),
            ('attempt', [(1, 100, 'work', Mock(spec=int), 'deepseek')]),
            ('engine', [(1, 100, 'work', 1, Mock(spec=str))]),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError):
                summarize(rows)

    def test_unhashable_scalar_subclasses_use_their_values(self):
        from dsh_first_pass import summarize

        class RowList(list):
            pass

        class Record(tuple):
            pass

        class UnhashableText(str):
            __hash__ = None

        class UnhashableInteger(int):
            __hash__ = None

        row = (1, 100, 'work', 1, 'deepseek')
        subclass_row = Record((UnhashableInteger(1), UnhashableInteger(100), UnhashableText('work'),
                               UnhashableInteger(1), UnhashableText('deepseek')))
        self.assertEqual(summarize(RowList([subclass_row, row, (2, 101, 'work', 1, 'codex')])),
                         (1, 1, 0, 5000))
        for bad in (
            (1, UnhashableInteger(100), 'work', 1, UnhashableText('codex')),
            (UnhashableInteger(1), 102, 'work', 1, 'deepseek'),
            (UnhashableInteger(0), 103, 'work', 1, 'codex'),
            (1, 103, 'work', 1, UnhashableText('unsupported')),
        ):
            with self.subTest(row=bad), self.assertRaises(ValueError):
                summarize([subclass_row, bad])


@unittest.skipUnless(all((HERE / name).is_file()
                         for name in ('dsh_first_pass.py', 'dsh_outcome.py')),
                     'awaiting both reviewed tools')
class CandidateTests(unittest.TestCase):
    def setUp(self):
        from dsh_first_pass import summarize
        from dsh_outcome import diagnose
        self.summary, self.diagnose = summarize, diagnose

    def test_first_work_contract(self):
        row = (1, 100, 'work', 1, 'deepseek')
        self.assertEqual(self.summary([]), (0, 0, 0, None))
        self.assertEqual(self.summary([row, row, (1, 101, 'work', 2, 'codex'),
                                       (2, 102, 'check', 1, 'codex'),
                                       (3, 103, 'review', 1, 'codex'),
                                       (4, 104, 'work', 1, 'unknown'),
                                       (5, 105, 'work', 1, 'codex'),
                                       (6, 106, 'work', 1, 'codex')]), (1, 2, 1, 3333))
        for bad in [(1, 101, 'work', 1, 'deepseek'), (2, 100, 'work', 1, 'codex'),
                    (1, 100, 'work', 1, 'codex'), (0, 102, 'work', 1, 'codex'),
                    (1, 102, 'work', True, 'codex'), (False, 103, 'work', 1, 'codex'),
                    (1, True, 'review', 1, 'codex'), (3, 102, 'other', 1, 'codex'),
                    (1, 105, 'work', 1, 'other'), (1, 105)]:
            with self.assertRaises(ValueError):
                self.summary([row, bad])

    def test_outcome_contract(self):
        rows = [(7, 'reserved', 0), (7, 'launched', 0),
                (7, 'uncertain', 250), (7, 'cost_pending', 372)]
        for n, expected in enumerate([('reserved', None, None), ('launched', None, None),
                                      ('uncertain', 250, None), ('cost_pending', 250, 122)], 1):
            self.assertEqual(self.diagnose(rows[:n]), expected)
        for event in ('received', 'blocked'):
            self.assertEqual(self.diagnose(rows[:2] + [(7, event, 0)]), (event, 0, None))
        for bad in [[], rows[1:], rows + rows[-1:], rows[:1] + rows[2:],
                    rows[:3] + [(7, 'cost_pending', 249)], [(True, 'reserved', 1)],
                    [(7, 'reserved', False)], rows[:1] + [(8, 'launched', 1)],
                    [(1, 'reserved', -1)], [(0, 'reserved', 0)], [(1, 'other', 1)]]:
            with self.assertRaises(ValueError):
                self.diagnose(bad)

    def test_combined_synthetic(self):
        groups = [chain(n, n, None) for n in range(1, 57)]
        groups += [chain(n, n, 'codex') for n in range(57, 62)]
        groups += [chain(n, n) for n in range(62, 70)]
        groups += [chain(70, 70, outcome='blocked'), chain(71, 71, outcome='cost_pending'),
                   chain(72, 72, outcome='cost_pending'), chain(72, 73, 'codex', attempt=2),
                   chain(72, 74, 'codex', 'check', 2), chain(72, 75, 'codex', 'review', 2)]
        result = live.report(fixture(*groups), self.summary, self.diagnose)
        self.assertFalse(result['excluded'])
        self.assertEqual(result['first_work']['deepseek_basis_points'], 6875)
        self.assertEqual(result['first_work']['unknown'], 56)
        self.assertEqual(result['deepseek_outcomes'], dict(received=8, blocked=1, cost_pending=2))
        self.assertEqual(result['deepseek_runs'][-1]['uncertain_to_hold_s'], 122)

    def test_cli_rejects_mixed_history(self):
        bad = chain()
        bad.append(dict(bad[-1], id=1003))
        out = StringIO()
        with patch.object(live, 'load', return_value=fixture(bad)), redirect_stdout(out):
            self.assertEqual(live.main(['--snapshot', 'unused']), 3)
        self.assertEqual(json.loads(out.getvalue())['first_work']['known_started'], 0)


if __name__ == '__main__':
    unittest.main()
