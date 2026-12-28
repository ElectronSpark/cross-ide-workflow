"""Synthetic unit cases for the projection, without Git or Pilot execution."""

from copy import deepcopy
import unittest

from batch_git import MissingRevision, batch_id, normalized_batch, report_sha256
from repair_handoff import handoff, reconcile


def fixture():
    base, tip, suite = 'a' * 40, 'b' * 40, 'c' * 64
    batch = dict(base=base, changes=[
        dict(pr=pr, jobs=jobs, needs=needs, head=str(pr) * 40)
        for pr, jobs, needs in [(1, [9], []), (2, [8], []), (3, [7], []), (4, [9, 6], [1, 3])]
    ])
    report = dict(batch=batch, suite=suite, passed=[3], excluded=[1, 2, 4],
                  diagnosis=[[1, 2]], tip=tip, attempts=[
        dict(prs=prs, outcome=outcome, commit=commit, proof='d' * 64)
        for prs, outcome, commit in [
            ([], 'passed', base), ([1, 2, 3, 4], 'regression', 'e' * 40),
            ([1, 2], 'regression', 'f' * 40), ([3], 'passed', tip), ([3], 'passed', tip),
        ]
    ])
    identity = batch_id(normalized_batch(batch), suite)
    keys = dict(id=identity, report_sha256=report_sha256(report), tip=tip)
    proof = dict(id=identity, report=report)
    plan = dict(**keys, issue=10, suite=suite, passed=[3], diagnosis=[[1, 2]],
                affected=[8, 9], dependency_only=[6], linked=None, changes=[
        dict(pr=1, head='1' * 40, jobs=[9], needs=[], role='reproduce'),
        dict(pr=2, head='2' * 40, jobs=[8], needs=[], role='reproduce'),
        dict(pr=4, head='4' * 40, jobs=[9, 6], needs=[1], role='wait_dependency'),
    ])
    return proof, plan, dict(**keys, pr=1, state='baseline')


class HandoffTests(unittest.TestCase):
    def setUp(self):
        self.proof, self.plan, self.row = fixture()

    def actions(self, *records):
        result = handoff(self.proof, self.plan, list(records), issue=10)
        self.assertEqual([row['pr'] for row in result['changes']], [1, 2, 4])
        self.assertEqual(result['changes'][2]['needs'], [1])
        return [row['action'] for row in result['changes']]

    def test_actions_and_precedence(self):
        self.assertEqual(self.actions(), ['inspect', 'inspect', 'wait_dependency'])
        for state, action in [
            ('baseline', 'check_delta'), ('staged', 'review_staged'),
            ('conflict', 'resolve_conflict'), ('preserve', 'preserve'),
        ]:
            self.assertEqual(self.actions(dict(self.row, pr=4, state=state),
                                          dict(self.row, state=state)),
                             [action, 'inspect', 'preserve'])
        self.plan['linked'] = dict(next='e' * 64, source='controller_linked_evidence')
        self.assertEqual(self.actions(self.row), ['history'] * 3)

    def test_retains_grouping_and_shared_job_scope(self):
        for groups in ([[1, 2]], [[1], [2]]):
            with self.subTest(groups=groups):
                proof = deepcopy(self.proof)
                report = proof['report']
                report['diagnosis'] = groups
                report['attempts'][2:3] = [
                    dict(report['attempts'][2], prs=group) for group in groups
                ]
                plan = dict(self.plan, diagnosis=groups, report_sha256=report_sha256(report))
                result = handoff(proof, plan, [], issue=10)
                for key in ('diagnosis', 'affected', 'dependency_only', 'passed', 'tip'):
                    self.assertEqual(result[key], plan[key])
                self.assertEqual(result['affected'], [8, 9])
                self.assertEqual(result['dependency_only'], [6])
                self.assertEqual(result['changes'][2]['jobs'], [9, 6])
                self.assertEqual([row['role'] for row in result['changes']],
                                 ['reproduce', 'reproduce', 'wait_dependency'])

    def test_rejects_unbound_inspections(self):
        for records in [
            [self.row, self.row], [dict(self.row, pr=True)], [dict(self.row, pr=3)],
            [dict(self.row, pr=99)], [dict(self.row, id=self.row['id'][:12])],
            [dict(self.row, report_sha256='e' * 64)], [dict(self.row, tip='a' * 40)],
            [dict(self.row, state='replay')], [dict(self.row, extra=True)],
        ]:
            with self.subTest(records=records), self.assertRaises(ValueError):
                handoff(self.proof, self.plan, records, issue=10)

    def test_rejects_altered_plan(self):
        for key, value in [
            ('issue', 11), ('issue', 10.0), ('diagnosis', [[True, 2]]),
            ('diagnosis', [[1], [2]]), ('dependency_only', [6, 9]), ('extra', False),
            ('linked', dict(next=self.proof['id'], source='controller_linked_evidence')),
            ('linked', dict(next='e' * 64, source='unverified')),
            ('changes', [*self.plan['changes'][:2], dict(self.plan['changes'][2], needs=[1, 3])]),
            ('changes', [dict(self.plan['changes'][0], role='wait_dependency'),
                         *self.plan['changes'][1:]]),
        ]:
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                handoff(self.proof, dict(self.plan, **{key: value}), [], issue=10)

    def test_rejects_changed_same_batch_and_detaches_result(self):
        changed = deepcopy(self.proof)
        changed['report']['attempts'][1]['proof'] = 'e' * 64
        with self.assertRaises(ValueError):
            handoff(changed, self.plan, [], issue=10)
        result = handoff(self.proof, self.plan, [], issue=10)
        result['changes'][0]['jobs'].clear()
        self.assertEqual(self.plan['changes'][0]['jobs'], [9])
        self.assertEqual(self.proof['report']['batch']['changes'][0]['jobs'], [9])


    def test_reconcile_rechecks_after_inspecting_only_direct_prs(self):
        requests, inspected = [], []

        def read(request):
            requests.append(deepcopy(request))
            request['body']['issue'] = 0
            if len(requests) == 2:
                return dict(self.plan, linked=dict(next='e' * 64, source='controller_linked_evidence'))
            return self.plan

        def inspect(pr):
            inspected.append(pr)
            return self.row if pr == 1 else None

        result = reconcile(self.proof, issue=10, query=read, inspect=inspect)
        keys = {key: self.plan[key] for key in ('id', 'report_sha256', 'issue')}
        expected = dict(area='integration_query', body=dict(op='repair_plan', **keys))
        self.assertEqual(requests, [expected, expected])
        self.assertEqual(inspected, [1, 2])
        self.assertEqual([row['action'] for row in result['changes']], ['history'] * 3)

    def test_reconcile_short_circuits_bad_evidence_and_linked_history(self):
        def unexpected(_):
            self.fail('unexpected callback')

        with self.assertRaises(ValueError):
            reconcile(self.proof, issue=True, query=unexpected, inspect=unexpected)
        with self.assertRaises(ValueError):
            reconcile(self.proof, issue=10, query=lambda _: dict(self.plan, issue=11),
                      inspect=unexpected)
        with self.assertRaises(ValueError):
            reconcile(self.proof, issue=10, query=lambda _: self.plan,
                      inspect=lambda _: dict(self.row, pr=2))
        replies = iter([self.plan, dict(self.plan, issue=11)])
        with self.assertRaises(ValueError):
            reconcile(self.proof, issue=10, query=lambda _: next(replies), inspect=lambda _: None)
        self.plan['linked'] = dict(next='e' * 64, source='controller_linked_evidence')
        replies = iter([self.plan])
        result = reconcile(self.proof, issue=10, query=lambda _: next(replies), inspect=unexpected)
        self.assertEqual([row['action'] for row in result['changes']], ['history'] * 3)


    def test_missing_revision_preserves_only_its_own_pr(self):
        reads, checked = [], []

        def query(message):
            reads.append(deepcopy(message))
            return self.plan

        def inspect(pr):
            checked.append(pr)
            if pr == 1:
                raise MissingRevision(dict(self.row, state='preserve'))
            return dict(self.row, pr=2, state='staged')

        result = reconcile(self.proof, issue=10, query=query, inspect=inspect)
        self.assertEqual(checked, [1, 2])
        self.assertEqual(len(reads), 2)
        self.assertEqual(reads[0], reads[1])
        self.assertEqual([row['action'] for row in result['changes']],
                         ['preserve', 'review_staged', 'wait_dependency'])

    def test_only_inspection_missing_is_local_to_one_pr(self):
        def missing(pr):
            raise MissingRevision(dict(self.row, pr=pr, state='preserve'))

        errors = (ValueError('wrong identity'), ValueError('wrong PR'), ValueError('wrong digest'),
                  FileNotFoundError('wrong path'), PermissionError('denied path'))
        for error in errors:
            def inspect(pr):
                if pr == 1:
                    return missing(pr)
                raise error

            with self.subTest(error=str(error)), self.assertRaises(type(error)) as caught:
                reconcile(self.proof, issue=10, query=lambda _: self.plan, inspect=inspect)
            self.assertIs(caught.exception, error)

        for wrong in (dict(self.row, pr=2), dict(self.row, pr=True), dict(self.row, id='e' * 64),
                      dict(self.row, report_sha256='f' * 64)):
            def unbound(_):
                raise MissingRevision(dict(wrong, state='preserve'))

            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                reconcile(self.proof, issue=10, query=lambda _: self.plan, inspect=unbound)

        for outage in (0, 1):
            calls = []

            def query(message):
                calls.append(message)
                if len(calls) == outage + 1:
                    return missing(1)
                return self.plan

            with self.subTest(outage=outage), self.assertRaises(MissingRevision):
                reconcile(self.proof, issue=10, query=query, inspect=missing)
            self.assertEqual(len(calls), outage + 1)


if __name__ == '__main__':
    unittest.main()
