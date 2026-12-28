"""Offline tests for the repair receipt client's preflight and dispositions."""
from copy import deepcopy
from http.client import IncompleteRead, RemoteDisconnected
import json
from pathlib import Path
import sys
import unittest
from unittest.mock import Mock

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from repair_receipt import reconcile


def original(number=1, *, verify=False):
    body = (dict(op='verify_repair', id=1, ticket=13, passed=False, evidence='synthetic review')
            if verify else dict(op='submit_repair', id=1, grant=9, evidence='synthetic work'))
    return dict(area='resource_center', request=f'00000000-0000-4000-8000-{number:012x}',
                expected=7, body=body)


def reply(command, *, found=True, accepted=True):
    return 200, dict(ok=True, result=dict(request=command['request'], found=found, accepted=accepted))


class RepairReceiptTest(unittest.TestCase):
    def test_query_each_once_in_order_and_keep_other_items_independent(self):
        originals = [original(i, verify=i % 2 == 1) for i in range(1, 15)]
        query = Mock(side_effect=[
            reply(originals[0]),
            reply(originals[1], accepted=False),
            reply(originals[2], found=False, accepted=None),
            TimeoutError(), IncompleteRead(b''), RemoteDisconnected(),
            (503, None), (400, {}), (403, {}), (409, {}),
            reply(originals[0]),
            json.JSONDecodeError('malformed synthetic reply', '', 0),
            (302, reply(originals[12])[1]),
            reply(originals[13]),
        ])
        self.assertEqual(reconcile(originals, query=query), [
            'accepted', 'rejected', 'pending', 'pending', 'pending', 'pending',
            'pending', 'blocked', 'blocked', 'blocked', 'blocked', 'blocked',
            'blocked', 'accepted',
        ])
        self.assertEqual([call.args for call in query.call_args_list],
                         [(dict(area='receipt_query', body=command),) for command in originals])

    def test_whole_batch_is_validated_before_the_first_query(self):
        valid = original()
        review = original(2, verify=True)
        work = original(3)
        invalid = [
            [valid, dict(review, area='inbox')],
            [valid, dict(review, request='short')],
            [valid, dict(review, expected=True)],
            [valid, dict(review, expected=-1)],
            [valid, dict(review, expected=2**64)],
            [valid, dict(review, actor=3)],
            [valid, dict(review, body=dict(review['body'], passed=0))],
            [valid, dict(review, body=dict(review['body'], ticket=-1))],
            [valid, dict(review, body=dict(review['body'], id=False))],
            [valid, dict(review, body=dict(review['body'], evidence=12))],
            [valid, dict(review, body=dict(review['body'], token='synthetic secret'))],
            [valid, dict(work, body=dict(work['body'], op='verify_repair'))],
            [valid, dict(work, body=dict(work['body'], op='repair'))],
            [valid, dict(review, request=valid['request'])],
            [valid, dict(review, body=dict(review['body'], evidence='界' * 22_000))],
            [valid, dict(review, body={key: value for key, value in review['body'].items()
                                       if key != 'ticket'})],
            [valid, dict(work, body=dict(work['body'], evidence='\ud800'))],
        ]
        query = Mock()
        for batch in [[], [original(i) for i in range(17)], 'invalid', *invalid]:
            with self.assertRaises(ValueError):
                reconcile(batch, query=query)
        query.assert_not_called()

    def test_maximum_batch_and_exact_size_boundary(self):
        template = original()
        template['body']['evidence'] = ''
        overhead = len(json.dumps(template, separators=(',', ':')).encode('utf-8'))
        template['body']['evidence'] = 'x' * (64 * 1024 - overhead)
        query = Mock(return_value=reply(template))
        self.assertEqual(reconcile((template,), query=query), ['accepted'])
        template['body']['evidence'] += 'x'
        with self.assertRaises(ValueError):
            reconcile([template], query=query)
        query.assert_called_once()
        originals = [original(i) for i in range(16)]
        query = Mock(return_value=(503, {}))
        self.assertEqual(reconcile(originals, query=query), ['pending'] * 16)
        self.assertEqual(query.call_count, 16)

    def test_query_cannot_change_input_or_leak_mutation_to_the_next_query(self):
        first = original()
        second = dict(first, request=original(2)['request'])
        originals = [first, second]
        untouched = deepcopy(originals)
        next_command = iter(untouched)

        def query(wrapper):
            expected = next(next_command)
            self.assertEqual(wrapper, dict(area='receipt_query', body=expected))
            wrapper['body']['request'] = 'wrong'
            wrapper['body']['body']['evidence'] = 'changed by callback'
            return reply(expected)

        self.assertEqual(reconcile(originals, query=query), ['accepted', 'accepted'])
        self.assertEqual(originals, untouched)

    def test_success_requires_exact_receipt_shape_and_real_booleans(self):
        cmd = original()
        success = reply(cmd)[1]
        result = success['result']
        malformed = [
            [200, success], (True, success), (200, dict(success, ok=1)),
            (200, dict(success, secret='synthetic credential')),
            (200, dict(ok=True, result=dict(result, found=1))),
            (200, dict(ok=True, result=dict(result, accepted=1))),
            (200, dict(ok=True, result=dict(result, found=False))),
            (200, dict(ok=True, result=dict(result, accepted=None))),
            (200, dict(ok=True, result=dict(result, error='synthetic unrelated data'))),
            (200, dict(ok=True, result=dict(request=cmd['request'], found=True))),
        ]
        for index, response in enumerate(malformed):
            with self.subTest(index=index):
                self.assertEqual(reconcile([cmd], query=lambda wrapper: response), ['blocked'])

    def test_unexpected_callback_exception_is_not_misreported_as_a_receipt(self):
        query = Mock(side_effect=RuntimeError('synthetic adapter programming error'))
        with self.assertRaisesRegex(RuntimeError, 'adapter programming error'):
            reconcile([original()], query=query)
        query.assert_called_once()


if __name__ == '__main__':
    unittest.main()
