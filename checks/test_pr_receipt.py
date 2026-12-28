"""Offline tests for confirming one PR observation without a second send.

python -I -B -X utf8 checks/test_pr_receipt.py
"""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from http.client import IncompleteRead, RemoteDisconnected
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
from threading import Event
import unittest
from unittest.mock import Mock

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_receipt


REQUEST = '00000000-0000-4000-8000-000000000001'
OTHER_REQUEST = '00000000-0000-4000-8000-000000000002'
INSTANCE = 'pilot-alpha'


def original():
    event = dict(delivery=701, repo_id=808, target_ref='refs/heads/main', remote_pr=201,
                 base='a' * 40, head='b' * 40, merge=None, merge_parents=[])
    return dict(area='integration', request=REQUEST, expected=7,
                body=dict(op='observe_pr', binding='c' * 64, event=event))


def reply(*, found=True, accepted=True, request=REQUEST):
    return 200, dict(ok=True, result=dict(request=request, found=found, accepted=accepted))


class PrReceiptTest(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.directory = root / 'observer'
        self.directory.mkdir()
        self.checkpoint = self.directory / 'pr-receipts.json'
        self.send = Mock(side_effect=RemoteDisconnected('synthetic response lost'))
        self.query = Mock(side_effect=AssertionError('unexpected receipt query'))

    def confirm(self, payload=None, *, instance=INSTANCE, query=None, send=None):
        return pr_receipt.confirm(
            self.directory, instance, original() if payload is None else payload,
            query=self.query if query is None else query, send=self.send if send is None else send,
        )

    def entry(self, state):
        saved = json.loads(self.checkpoint.read_bytes())
        self.assertEqual(set(saved), {'version', 'instance_sha256', 'receipts'})
        self.assertEqual(saved['version'], 1)
        self.assertRegex(saved['instance_sha256'], r'\A[0-9a-f]{64}\Z')
        self.assertEqual(set(saved['receipts']), {'808/701'})
        entry = saved['receipts']['808/701']
        self.assertEqual(set(entry), {'request', 'envelope_sha256', 'state'})
        self.assertEqual(entry['state'], state)
        self.assertEqual(entry['request'], REQUEST)
        self.assertRegex(entry['envelope_sha256'], r'\A[0-9a-f]{64}\Z')
        return saved

    def test_response_loss_is_persisted_before_send_and_reconciled_without_resend(self):
        def dropped(payload):
            self.assertEqual(payload, original())
            self.entry('pending')
            raise RemoteDisconnected('synthetic response lost after delivery')

        self.send.side_effect = dropped
        self.assertEqual(self.confirm(), 'pending')
        self.query.assert_not_called()
        pending = self.checkpoint.read_bytes()

        # Independent invocations use the same directory and a fresh transport.
        no_resend = Mock(side_effect=AssertionError('transport must not resend'))
        query = Mock(side_effect=[reply(found=False, accepted=None), reply(), reply()])
        self.assertEqual(self.confirm(query=query, send=no_resend), 'pending')
        self.assertEqual(self.checkpoint.read_bytes(), pending)
        self.assertEqual(self.confirm(query=query, send=no_resend), 'confirmed')
        self.entry('confirmed')
        confirmed = self.checkpoint.read_bytes()
        self.assertEqual(self.confirm(query=query, send=no_resend), 'confirmed')
        self.assertEqual(self.checkpoint.read_bytes(), confirmed)
        self.assertEqual([call.args for call in query.call_args_list],
                         [(dict(area='receipt_query', body=original()),)] * 3)
        self.send.assert_called_once_with(original())
        no_resend.assert_not_called()

    def test_query_failures_and_untrusted_results_leave_the_original_pending(self):
        self.assertEqual(self.confirm(), 'pending')
        pending = self.checkpoint.read_bytes()
        secret = 'synthetic-secret-never-persist'
        hostile = [
            reply(request=OTHER_REQUEST), reply(found=1), reply(accepted='true'),
            reply(accepted=1), reply(found=False, accepted=True),
            (503, reply()[1]), (200, dict(reply()[1], ok=1)),
            (200, dict(reply()[1], credential=secret)),
            (200, dict(ok=True, result=dict(reply()[1]['result'], credential=secret))),
        ]
        transport_errors = [TimeoutError(secret), IncompleteRead(secret.encode()),
                            json.JSONDecodeError('synthetic truncated response', secret, 0)]
        query = Mock(side_effect=[*transport_errors, *hostile])
        for index in range(len(transport_errors) + len(hostile)):
            with self.subTest(index=index):
                self.assertEqual(self.confirm(query=query), 'pending')
                self.assertEqual(self.checkpoint.read_bytes(), pending)
        self.assertNotIn(secret.encode(), pending)
        self.send.assert_called_once_with(original())

    def test_denial_is_terminal_and_duplicate_delivery_cannot_post_again(self):
        self.assertEqual(self.confirm(), 'pending')
        query = Mock(side_effect=[reply(accepted=False), reply(found=False, accepted=None),
                                  reply(accepted=False), reply()])
        self.assertEqual(self.confirm(query=query), 'rejected')
        self.entry('rejected')
        saved = self.checkpoint.read_bytes()
        self.assertEqual(self.confirm(query=query), 'pending')
        self.assertEqual(self.confirm(query=query), 'rejected')
        with self.assertRaises(pr_receipt.ReceiptConflict):
            self.confirm(query=query)
        self.assertEqual(self.checkpoint.read_bytes(), saved)
        self.send.assert_called_once_with(original())
        self.assertEqual([call.args for call in query.call_args_list],
                         [(dict(area='receipt_query', body=original()),)] * 4)

    def test_delivery_and_request_number_collisions_do_not_call_either_transport(self):
        self.assertEqual(self.confirm(), 'pending')
        pending = self.checkpoint.read_bytes()
        altered = original()
        altered['body']['event']['head'] = 'd' * 40
        new_number = dict(original(), request=OTHER_REQUEST)
        reused_number = original()
        reused_number['body']['event']['delivery'] = 702
        for payload in (altered, new_number, reused_number):
            with self.assertRaises(pr_receipt.ReceiptConflict):
                self.confirm(payload)
            self.assertEqual(self.checkpoint.read_bytes(), pending)
        self.send.assert_called_once_with(original())
        self.query.assert_not_called()

    def test_delivery_numbers_are_scoped_by_repository_but_request_numbers_are_not(self):
        self.assertEqual(self.confirm(), 'pending')
        self.assertEqual(self.confirm(query=Mock(return_value=reply())), 'confirmed')
        saved = self.checkpoint.read_bytes()

        foreign = original()
        foreign['body']['binding'] = 'd' * 64
        foreign['body']['event']['repo_id'] = 809
        with self.assertRaises(pr_receipt.ReceiptConflict):
            self.confirm(foreign)
        self.assertEqual(self.checkpoint.read_bytes(), saved)
        self.send.assert_called_once_with(original())
        self.query.assert_not_called()

        foreign['request'] = OTHER_REQUEST
        self.assertEqual(self.confirm(foreign), 'pending')
        self.assertEqual(self.confirm(foreign, query=Mock(return_value=reply(request=OTHER_REQUEST))),
                         'confirmed')
        entries = json.loads(self.checkpoint.read_bytes())['receipts']
        self.assertEqual({key: (record['request'], record['state']) for key, record in entries.items()},
                         {'808/701': (REQUEST, 'confirmed'), '809/701': (OTHER_REQUEST, 'confirmed')})
        self.assertEqual([call.args for call in self.send.call_args_list], [(original(),), (foreign,)])

    def test_unknown_fields_and_credentials_are_rejected_before_writing(self):
        for level in ('root', 'body', 'event'):
            payload = original()
            target = {'root': payload, 'body': payload['body'], 'event': payload['body']['event']}[level]
            target['access_token'] = 'synthetic-secret-never-persist'
            with self.subTest(level=level), self.assertRaises(ValueError):
                self.confirm(payload)
            self.assertFalse(self.checkpoint.exists())
        self.send.assert_not_called()
        self.query.assert_not_called()

    def test_checkpoint_cannot_be_reused_by_another_instance(self):
        self.assertEqual(self.confirm(), 'pending')
        saved = self.checkpoint.read_bytes()
        with self.assertRaises(pr_receipt.ReceiptConflict):
            self.confirm(instance='pilot-beta')
        self.assertEqual(self.checkpoint.read_bytes(), saved)
        self.send.assert_called_once_with(original())
        self.query.assert_not_called()

    def test_damaged_checkpoint_is_not_recreated_or_sent_again(self):
        self.assertEqual(self.confirm(), 'pending')
        valid = self.entry('pending')
        unknown_state = deepcopy(valid)
        unknown_state['receipts']['808/701']['state'] = 'approximate'
        unexpected_data = deepcopy(valid)
        unexpected_data['receipts']['808/701']['credential'] = 'synthetic-secret-never-persist'
        duplicate = b'{"version":1,' + json.dumps(valid).encode()[1:]
        for raw in (b'{', duplicate, json.dumps(unknown_state).encode(),
                    json.dumps(unexpected_data).encode()):
            self.checkpoint.write_bytes(raw)
            with self.assertRaises(ValueError):
                self.confirm()
            self.assertEqual(self.checkpoint.read_bytes(), raw)
        self.checkpoint.unlink()
        with self.assertRaises(ValueError):
            self.confirm()
        self.assertFalse(self.checkpoint.exists())
        self.send.assert_called_once_with(original())
        self.query.assert_not_called()

    def test_concurrent_claim_cannot_post_or_query_during_the_first_send(self):
        entered, release = Event(), Event()

        def stalled_send(_original):
            entered.set()
            if not release.wait(5):
                raise AssertionError('test did not release the synthetic send')
            raise RemoteDisconnected('synthetic response lost')

        with ThreadPoolExecutor(max_workers=2) as pool:
            owner = pool.submit(self.confirm, send=stalled_send)
            try:
                self.assertTrue(entered.wait(3), 'first caller did not reach the transport')
                competing = pool.submit(self.confirm)
                with self.assertRaises(pr_receipt.ReceiptBusy):
                    competing.result(timeout=3)
                self.entry('pending')
                self.send.assert_not_called()
                self.query.assert_not_called()
            finally:
                release.set()
            self.assertEqual(owner.result(timeout=5), 'pending')


if __name__ == '__main__':
    unittest.main()
