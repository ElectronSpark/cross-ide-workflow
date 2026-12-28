"""Offline tests for confirming one PR observation without a second send.

python -I -B -X utf8 checks/test_pr_receipt.py
"""
from concurrent.futures import ThreadPoolExecutor
from copy import deepcopy
from contextlib import contextmanager
from hashlib import sha256
from http.client import IncompleteRead, RemoteDisconnected
import json
from pathlib import Path
from os.path import samestat
import sys
from tempfile import TemporaryDirectory
from threading import Event
import unittest
from unittest.mock import Mock, patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_receipt
from pr_audit import audit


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


def observation(accepted=True):
    if not accepted:
        return 409, dict(ok=False, error='synthetic binding refusal')
    return 200, dict(ok=True, result=dict(synthetic=True, id='d' * 64, binding='c' * 64,
                     repo_id=808, target_ref='refs/heads/main', local_pr=1, remote_pr=201,
                     jobs=[1], opened=True, merged=None, unique=1, state='opened', deliveries=1))


class PrReceiptTest(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.directory = root / 'observer'
        self.directory.mkdir()
        self.checkpoint = self.directory / 'pr-receipts.json'
        self.send = Mock(side_effect=RemoteDisconnected('synthetic response lost'))
        self.query = Mock(side_effect=AssertionError('unexpected receipt query'))

    def fresh_case(self, label):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.directory = root / str(label)
        self.directory.mkdir()
        self.checkpoint = self.directory / 'pr-receipts.json'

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

    def test_first_send_records_terminal_only_after_the_exact_disposition_read(self):
        for accepted, state in ((True, 'confirmed'), (False, 'rejected')):
            with self.subTest(state=state):
                self.fresh_case(state)
                send = Mock(return_value=observation(accepted))

                def lookup(payload):
                    send.assert_called_once_with(original())
                    self.assertEqual(payload, dict(area='receipt_query', body=original()))
                    self.entry('pending')
                    return reply(accepted=accepted)

                query = Mock(side_effect=lookup)
                self.assertEqual(self.confirm(send=send, query=query), state)
                self.entry(state)
                query.assert_called_once_with(dict(area='receipt_query', body=original()))

    def test_first_candidate_with_unresolved_receipt_can_only_be_queried_again(self):
        for index, response in enumerate((reply(found=False, accepted=None), reply(request=OTHER_REQUEST),
                                         reply(accepted=1), (409, dict(ok=False, error='receipt conflict')),
                                         RemoteDisconnected('query disconnected'))):
            with self.subTest(index=index):
                self.fresh_case(index)
                send = Mock(return_value=observation(index % 2 == 0))
                query = Mock(side_effect=[response, reply()])
                self.assertEqual(self.confirm(send=send, query=query), 'pending')
                self.entry('pending')
                self.assertEqual(query.call_count, 1)
                self.assertEqual(self.confirm(send=send, query=query), 'confirmed')
                self.entry('confirmed')
                send.assert_called_once_with(original())
                self.assertEqual([call.args for call in query.call_args_list],
                                 [(dict(area='receipt_query', body=original()),)] * 2)

    def test_first_exact_contradiction_raises_and_keeps_the_pending_checkpoint(self):
        for accepted in (True, False):
            with self.subTest(accepted=accepted):
                self.fresh_case(accepted)
                send = Mock(return_value=observation(accepted))
                exact = reply(accepted=not accepted)
                query = Mock(return_value=exact)
                with self.assertRaises(pr_receipt.ReceiptConflict):
                    self.confirm(send=send, query=query)
                self.entry('pending')
                query.assert_called_once_with(dict(area='receipt_query', body=original()))
                self.assertEqual(self.confirm(send=send, query=query), 'rejected' if accepted else 'confirmed')
                send.assert_called_once_with(original())

    def test_unrecognizable_first_send_does_not_trigger_a_query(self):
        for index, response in enumerate(((200, dict(ok=True, result={})), (503, observation()[1]),
                                         (True, observation()[1]), IncompleteRead(b'synthetic truncated reply'))):
            with self.subTest(index=index):
                self.fresh_case(index)
                send = Mock(side_effect=[response])
                self.assertEqual(self.confirm(send=send), 'pending')
                self.entry('pending')
                send.assert_called_once_with(original())
                self.query.assert_not_called()

    def test_first_callbacks_cannot_modify_the_original_or_its_receipt_fingerprint(self):
        payload = original()

        def send(message):
            self.assertEqual(message, payload)
            message['body']['event']['delivery'] = 999
            return observation()

        def query(message):
            self.assertEqual(message, dict(area='receipt_query', body=original()))
            message['body']['body']['event']['head'] = 'e' * 40
            message['body']['request'] = OTHER_REQUEST
            return reply()

        self.assertEqual(self.confirm(payload, send=send, query=query), 'confirmed')
        self.assertEqual(payload, original())
        self.entry('confirmed')
        self.assertEqual(self.confirm(payload, query=Mock(return_value=reply())), 'confirmed')
        self.send.assert_not_called()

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


    def test_initial_send_checkpoint_replacement_blocks_lookup_even_after_disconnect(self):
        for disconnected in (False, True):
            with self.subTest(disconnected=disconnected):
                self.fresh_case(f'send-{disconnected}')
                replacement = self.directory / 'incoming'
                evidence = []

                def send(payload):
                    self.assertEqual(payload, original())
                    data = self.entry('pending')
                    data['receipts']['808/701']['state'] = 'rejected'
                    evidence.append(pr_receipt.wire(data))
                    replacement.write_bytes(evidence[0])
                    replacement.replace(self.checkpoint)
                    if disconnected:
                        raise RemoteDisconnected('lost first response')
                    return observation()

                transport = Mock(side_effect=send)
                query = Mock(return_value=reply())
                with self.assertRaises(ValueError):
                    self.confirm(query=query, send=transport)
                transport.assert_called_once_with(original())
                query.assert_not_called()
                self.assertEqual(self.checkpoint.read_bytes(), evidence[0])

    def test_pending_and_terminal_lookup_do_not_accept_checkpoint_drift(self):
        for state in ('pending', 'confirmed'):
            with self.subTest(state=state):
                self.fresh_case(f'query-{state}')
                self.assertEqual(self.confirm(), 'pending')
                if state == 'confirmed':
                    self.assertEqual(self.confirm(query=Mock(return_value=reply())), 'confirmed')
                other = deepcopy(original())
                other['request'] = OTHER_REQUEST
                other['body']['event']['delivery'] = 702
                self.assertEqual(self.confirm(other), 'pending')
                data = json.loads(self.checkpoint.read_bytes())
                data['receipts']['808/702']['state'] = 'rejected'
                replacement = pr_receipt.wire(data)

                def lookup(_):
                    self.checkpoint.write_bytes(replacement)
                    return reply()

                query = Mock(side_effect=lookup)
                no_send = Mock()
                with self.assertRaises(ValueError):
                    self.confirm(query=query, send=no_send)
                query.assert_called_once_with(dict(area='receipt_query', body=original()))
                no_send.assert_not_called()
                self.assertEqual(self.checkpoint.read_bytes(), replacement)

    def test_invalid_lock_marker_after_query_is_not_repaired(self):
        self.assertEqual(self.confirm(), 'pending')
        checkpoint = self.checkpoint.read_bytes()
        lock_path = self.directory / pr_receipt.LOCK
        original_exclusive = pr_receipt.exclusive
        held = []

        @contextmanager
        def watch_lock(*args, **kwargs):
            with original_exclusive(*args, **kwargs) as lock:
                held.append(lock)
                yield lock

        def invalidate(_):
            try:
                lock_path.rename(lock_path.with_name('retained-lock'))
            except PermissionError:
                # Windows may disallow renaming an open lock. Invalidate its
                # marker using the held descriptor instead.
                held[0].seek(0)
                held[0].truncate(0)
                held[0].flush()
            else:
                lock_path.write_bytes(b'2')
            return reply()

        query = Mock(side_effect=invalidate)
        with patch.object(pr_receipt, 'exclusive', side_effect=watch_lock), self.assertRaises(ValueError):
            self.confirm(query=query, send=Mock())
        query.assert_called_once_with(dict(area='receipt_query', body=original()))
        self.assertEqual(self.checkpoint.read_bytes(), checkpoint)
        displaced = lock_path.with_name('retained-lock')
        self.assertEqual(lock_path.read_bytes(), b'2' if displaced.exists() else b'')
        if displaced.exists():
            self.assertEqual(displaced.read_bytes(), b'2')

        with self.subTest(marker='trailing byte on the same inode'):
            self.fresh_case('lock-trailing-byte')
            self.assertEqual(self.confirm(), 'pending')
            before = self.checkpoint.read_bytes()
            lock_path = self.directory / pr_receipt.LOCK
            identity = lock_path.stat()

            def append_marker(_):
                with lock_path.open('r+b', buffering=0) as independent:
                    independent.seek(1)
                    self.assertEqual(independent.write(b'X'), 1)
                return reply()

            query = Mock(side_effect=append_marker)
            no_send = Mock()
            with self.assertRaises(ValueError):
                self.confirm(query=query, send=no_send)
            query.assert_called_once_with(dict(area='receipt_query', body=original()))
            no_send.assert_not_called()
            self.assertTrue(samestat(identity, lock_path.stat()))
            self.assertEqual(lock_path.read_bytes(), b'2X')
            self.assertEqual(self.checkpoint.read_bytes(), before)


    def intent(self):
        digest = sha256(INSTANCE.encode('ascii')).hexdigest()
        return self.directory.parent / f'.pr-{digest}.intent'

    def next_delivery(self):
        message = original()
        message['request'] = OTHER_REQUEST
        message['body']['event']['delivery'] += 1
        return message

    def test_directory_replacement_and_sibling_cannot_restart_send(self):
        self.assertEqual(self.confirm(), 'pending')
        directory = self.directory
        original_bytes = self.checkpoint.read_bytes()
        intent = self.intent()
        saved_intent = intent.read_bytes()
        retained = directory.with_name('retained')
        directory.rename(retained)
        directory.mkdir()
        sibling = directory.with_name('sibling')
        sibling.mkdir()
        send, query = Mock(), Mock()
        for wrong in (directory, sibling):
            with self.subTest(wrong=wrong.name), self.assertRaises(ValueError):
                pr_receipt.confirm(wrong, INSTANCE, self.next_delivery(), query=query, send=send)
            self.assertEqual(list(wrong.iterdir()), [])
        query.assert_not_called()
        send.assert_not_called()
        self.assertEqual((retained / self.checkpoint.name).read_bytes(), original_bytes)
        self.assertEqual(intent.read_bytes(), saved_intent)
        directory.rmdir()
        retained.rename(directory)
        query.return_value = reply()
        self.assertEqual(self.confirm(query=query, send=send), 'confirmed')
        query.assert_called_once_with(dict(area='receipt_query', body=original()))
        send.assert_not_called()

    def test_missing_or_damaged_intent_cannot_be_recreated(self):
        malformed = b'{"broken":true}'
        for damage in ('missing', 'damaged'):
            with self.subTest(damage=damage):
                self.fresh_case(damage)
                self.assertEqual(self.confirm(), 'pending')
                before = self.checkpoint.read_bytes()
                lock = self.directory / pr_receipt.LOCK
                self.assertEqual(lock.read_bytes(), b'2')
                intent = self.intent()
                if damage == 'missing':
                    intent.unlink()
                else:
                    intent.write_bytes(malformed)
                query, send = Mock(), Mock()
                for payload in (original(), self.next_delivery()):
                    with self.assertRaises(ValueError):
                        self.confirm(payload, query=query, send=send)
                self.assertEqual(self.checkpoint.read_bytes(), before)
                self.assertEqual(lock.read_bytes(), b'2')
                if damage == 'missing':
                    self.assertFalse(intent.exists())
                else:
                    self.assertEqual(intent.read_bytes(), malformed)
                query.assert_not_called()
                send.assert_not_called()

        with self.subTest(damage='downgraded v2 lock'):
            self.fresh_case('downgraded')
            self.assertEqual(self.confirm(), 'pending')
            before = self.checkpoint.read_bytes()
            intent = self.intent().read_bytes()
            lock = self.directory / pr_receipt.LOCK
            lock.write_bytes(b'1')
            query, send = Mock(), Mock()
            for payload in (original(), self.next_delivery()):
                with self.assertRaises(ValueError):
                    self.confirm(payload, query=query, send=send)
            with self.assertRaises(ValueError):
                audit(self.directory, INSTANCE, [original()], query=query)
            query.assert_not_called()
            send.assert_not_called()
            self.assertEqual(self.checkpoint.read_bytes(), before)
            self.assertEqual(self.intent().read_bytes(), intent)
            self.assertEqual(lock.read_bytes(), b'1')

    def test_legacy_v1_pending_can_be_queried_but_cannot_send_new_delivery(self):
        fingerprint = sha256(INSTANCE.encode('ascii')).hexdigest()
        original_digest = sha256(pr_receipt.envelope(original())).hexdigest()
        record = dict(version=1, instance_sha256=fingerprint, receipts={
            '808/701': dict(request=REQUEST, envelope_sha256=original_digest, state='pending'),
        })
        self.checkpoint.write_bytes(pr_receipt.wire(record))
        lock = self.directory / pr_receipt.LOCK
        lock.write_bytes(b'1')
        before = self.checkpoint.read_bytes()
        read_only = Mock(return_value=reply())
        self.assertEqual(audit(self.directory, INSTANCE, [original()], query=read_only), [
            dict(repo_id=808, delivery=701, state='pending', conclusion='reconcile'),
        ])
        read_only.assert_called_once_with(dict(area='receipt_query', body=original()))
        self.assertEqual(self.checkpoint.read_bytes(), before)
        self.assertFalse(self.intent().exists())

        send = Mock()
        query = Mock(return_value=reply())
        self.assertEqual(self.confirm(query=query, send=send), 'confirmed')
        self.entry('confirmed')
        confirmed = self.checkpoint.read_bytes()
        intent = self.intent().read_bytes()
        sibling = self.directory.with_name('legacy-sibling')
        sibling.mkdir()
        with self.assertRaises(ValueError):
            pr_receipt.confirm(sibling, INSTANCE, original(), query=query, send=send)
        self.assertEqual(list(sibling.iterdir()), [])
        query.assert_called_once_with(dict(area='receipt_query', body=original()))

        self.assertEqual(self.confirm(query=query, send=send), 'confirmed')
        with self.assertRaises(ValueError):
            self.confirm(self.next_delivery(), query=query, send=send)
        self.assertEqual(self.checkpoint.read_bytes(), confirmed)
        self.assertEqual(lock.read_bytes(), b'1')
        self.assertEqual(self.intent().read_bytes(), intent)
        self.assertEqual([call.args for call in query.call_args_list],
                         [(dict(area='receipt_query', body=original()),)] * 2)
        send.assert_not_called()


if __name__ == '__main__':
    unittest.main()
