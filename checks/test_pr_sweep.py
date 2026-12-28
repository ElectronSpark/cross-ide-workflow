"""Offline tests for bounded, query-only PR receipt recovery."""
from copy import deepcopy
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, call, patch

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_receipt


INSTANCE = 'sweep-pilot'


def original(delivery, request_id=None, repo_id=808):
    request_id = delivery if request_id is None else request_id
    return dict(area='integration', request=f'00000000-0000-4000-8000-{request_id:012x}', expected=7,
                body=dict(op='observe_pr', binding='c' * 64,
                          event=dict(delivery=delivery, repo_id=repo_id, target_ref='refs/heads/main',
                                     remote_pr=201, base='a' * 40, head='b' * 40,
                                     merge=None, merge_parents=[])))


def query_result(original, accepted):
    return 200, dict(ok=True, result=dict(request=original['request'], found=accepted is not None,
                                         accepted=accepted))


def query_call(original):
    return call(dict(area='receipt_query', body=original))


class ReceiptSweepTests(unittest.TestCase):
    def setUp(self):
        temp = self.enterContext(TemporaryDirectory())
        self.directory = Path(temp).resolve() / 'receipts'
        self.directory.mkdir()
        self.checkpoint = self.directory / pr_receipt.CHECKPOINT

    def seed(self, *originals):
        for record in originals:
            self.assertEqual(pr_receipt.confirm(
                self.directory, INSTANCE, record, query=Mock(side_effect=AssertionError('unexpected lookup')),
                send=Mock(side_effect=OSError('lost reply')),
            ), 'pending')

    def test_empty_and_damaged_checkpoint_create_nothing(self):
        payload = original(1)
        query = Mock()
        for missing in (False, True):
            if missing:
                (self.directory / pr_receipt.LOCK).write_bytes(b'1')
            before = {file.name: file.read_bytes() for file in self.directory.iterdir()}
            with self.assertRaises(ValueError):
                pr_receipt.summary(self.directory, INSTANCE)
            with self.assertRaises(ValueError):
                pr_receipt.sweep(self.directory, INSTANCE, [payload], query=query)
            self.assertEqual({file.name: file.read_bytes() for file in self.directory.iterdir()}, before)
        query.assert_not_called()

    def test_batch_preflight_rejects_any_invalid_original_before_query(self):
        valid, second = original(10), original(11)
        self.seed(valid, second)
        before = self.checkpoint.read_bytes()
        wrong_digest = deepcopy(second)
        wrong_digest['expected'] += 1
        wrong_request = dict(second, request=original(99)['request'])
        wrong_repository = original(11, repo_id=809)
        bad_shape = dict(second, token='private')
        for batch in [[], [valid] * 33, [valid, second, second], [valid, original(12)],
                      [valid, wrong_digest], [valid, wrong_request], [valid, wrong_repository],
                      [valid, bad_shape]]:
            with self.subTest(batch_size=len(batch)):
                query = Mock()
                with self.assertRaises(ValueError):
                    pr_receipt.sweep(self.directory, INSTANCE, batch, query=query)
                query.assert_not_called()
                self.assertEqual(self.checkpoint.read_bytes(), before)
        with self.assertRaises(pr_receipt.ReceiptConflict):
            pr_receipt.summary(self.directory, 'another-instance')

    def test_counts_cover_all_records_and_only_selected_pending_are_queried(self):
        accepted, refused, missing, dropped, omitted = [
            original(10), original(9), original(73), original(2), original(9, request_id=91, repo_id=900),
        ]
        self.seed(accepted, refused, missing, dropped, omitted)
        lookup = Mock(side_effect=[query_result(refused, False), OSError('offline'),
                                   query_result(accepted, True), query_result(missing, None)])
        expected = dict(total=5, confirmed=1, rejected=1, pending=3, pending_ids=[
            dict(repo_id=808, delivery=2), dict(repo_id=808, delivery=73), dict(repo_id=900, delivery=9),
        ])
        self.assertEqual(pr_receipt.sweep(self.directory, INSTANCE, [refused, dropped, accepted, missing],
                                          query=lookup), expected)
        self.assertEqual(lookup.call_args_list, [query_call(item) for item in (refused, dropped, accepted, missing)])
        before = self.checkpoint.read_bytes()
        self.assertEqual(pr_receipt.summary(self.directory, INSTANCE), expected)
        terminal_query = Mock()
        self.assertEqual(pr_receipt.sweep(self.directory, INSTANCE, [accepted, refused],
                                          query=terminal_query), expected)
        self.assertEqual(self.checkpoint.read_bytes(), before)
        terminal_query.assert_not_called()
        self.assertNotIn('observe_pr', self.checkpoint.read_text(encoding='utf8'))

    def test_first_pending_requires_terminal_space_before_marking_or_sending(self):
        payload = original(1)
        self.seed(payload)
        pending_size = self.checkpoint.stat().st_size
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.directory = root / 'capacity'
        self.directory.mkdir()
        self.checkpoint = self.directory / pr_receipt.CHECKPOINT
        lock = self.directory / pr_receipt.LOCK
        send, query = Mock(side_effect=OSError('lost reply')), Mock()
        with patch.object(pr_receipt, 'MAX_SIZE', pending_size + 1):
            with self.assertRaises(ValueError):
                pr_receipt.confirm(self.directory, INSTANCE, payload, query=query, send=send)
        send.assert_not_called()
        query.assert_not_called()
        self.assertFalse(self.checkpoint.exists())
        self.assertEqual(lock.read_bytes(), b'')
        with patch.object(pr_receipt, 'MAX_SIZE', pending_size + 2):
            self.assertEqual(pr_receipt.confirm(self.directory, INSTANCE, payload, query=query, send=send),
                             'pending')
            query.return_value = query_result(payload, True)
            self.assertEqual(pr_receipt.confirm(self.directory, INSTANCE, payload, query=query, send=send),
                             'confirmed')
            self.assertEqual(self.checkpoint.stat().st_size, pending_size + 2)
        send.assert_called_once_with(payload)
        query.assert_called_once_with(query_call(payload).args[0])

    def test_existing_pending_reserve_before_query_or_admitting_another(self):
        first, second = original(1), original(2)
        self.seed(first, second)
        before = self.checkpoint.read_bytes()
        size = len(before)
        query, send = Mock(), Mock()
        with patch.object(pr_receipt, 'MAX_SIZE', size + 1):
            with self.assertRaises(ValueError):
                pr_receipt.confirm(self.directory, INSTANCE, first, query=query, send=send)
        with patch.object(pr_receipt, 'MAX_SIZE', size + 3):
            with self.assertRaises(ValueError):
                pr_receipt.sweep(self.directory, INSTANCE, [first, second], query=query)
        saved = json.loads(before)
        third = original(3)
        event = third['body']['event']
        saved['receipts'][f"{event['repo_id']}/{event['delivery']}"] = dict(
            request=third['request'], envelope_sha256='a' * 64, state='pending',
        )
        pending_three = len(pr_receipt.wire(saved))
        with patch.object(pr_receipt, 'MAX_SIZE', pending_three + 5):
            with self.assertRaises(ValueError):
                pr_receipt.confirm(self.directory, INSTANCE, third, query=query, send=send)
        self.assertEqual(self.checkpoint.read_bytes(), before)
        query.assert_not_called()
        send.assert_not_called()

        with patch.object(pr_receipt, 'MAX_SIZE', size + 4):
            query.side_effect = [query_result(first, True), query_result(second, True)]
            self.assertEqual(pr_receipt.sweep(self.directory, INSTANCE, [first, second], query=query),
                             dict(total=2, confirmed=2, rejected=0, pending=0, pending_ids=[]))
            self.assertEqual(self.checkpoint.stat().st_size, size + 4)
        self.assertEqual(query.call_args_list, [query_call(first), query_call(second)])
        send.assert_not_called()

    def test_callback_cannot_substitute_another_original_receipt(self):
        first, second = original(41), original(42)
        self.seed(first, second)
        before = json.loads(self.checkpoint.read_bytes())
        frozen = deepcopy([first, second])
        requests = []

        def query(envelope):
            requests.append(envelope['body']['request'])
            if len(requests) == 1:
                self.assertEqual(envelope['body'], frozen[0])
                envelope['body'].update(second)
                return query_result(second, True)
            self.assertEqual(envelope['body'], frozen[1])
            return query_result(second, False)

        self.assertEqual(pr_receipt.sweep(self.directory, INSTANCE, [first, second], query=query),
                         dict(total=2, confirmed=0, rejected=1, pending=1,
                              pending_ids=[dict(repo_id=808, delivery=41)]))
        self.assertEqual(requests, [first['request'], second['request']])
        self.assertEqual([first, second], frozen)
        after = json.loads(self.checkpoint.read_bytes())
        before['receipts']['808/42']['state'] = 'rejected'
        self.assertEqual(after, before)

    def test_interrupted_sweep_resumes_only_the_remaining_original(self):
        first, second = original(1), original(2)
        self.seed(first, second)
        lookup = Mock(side_effect=[query_result(first, True), RuntimeError('interrupted')])
        with self.assertRaises(RuntimeError):
            pr_receipt.sweep(self.directory, INSTANCE, [first, second], query=lookup)
        self.assertEqual(pr_receipt.summary(self.directory, INSTANCE), dict(
            total=2, confirmed=1, rejected=0, pending=1,
            pending_ids=[dict(repo_id=808, delivery=2)],
        ))
        next_query = Mock(return_value=query_result(second, False))
        self.assertEqual(pr_receipt.sweep(self.directory, INSTANCE, [first, second], query=next_query),
                         dict(total=2, confirmed=1, rejected=1, pending=0, pending_ids=[]))
        next_query.assert_called_once_with(query_call(second).args[0])


    def test_sweep_preserves_committed_progress_and_stops_after_external_replacement(self):
        first, second, third = [original(number) for number in (1, 2, 3)]
        self.seed(first, second, third)
        replacement = self.directory / 'incoming'
        evidence = []

        def drift(_):
            data = json.loads(self.checkpoint.read_bytes())
            self.assertEqual(data['receipts']['808/1']['state'], 'confirmed')
            data['receipts']['808/3']['state'] = 'rejected'
            evidence.append(pr_receipt.wire(data))
            replacement.write_bytes(evidence[0])
            replacement.replace(self.checkpoint)
            return query_result(second, True)

        # Use a callback for the second observation so it changes the actual
        # checkpoint after the first observation was saved.
        def lookup(wrapper):
            if wrapper['body'] == first:
                return query_result(first, True)
            return drift(wrapper)

        query = Mock(side_effect=lookup)
        with self.assertRaises(ValueError):
            pr_receipt.sweep(self.directory, INSTANCE, [first, second, third], query=query)
        self.assertEqual(query.call_args_list, [query_call(first), query_call(second)])
        self.assertEqual(self.checkpoint.read_bytes(), evidence[0])
        rows = json.loads(evidence[0])['receipts']
        self.assertEqual([rows[f'808/{i}']['state'] for i in (1, 2, 3)],
                         ['confirmed', 'pending', 'rejected'])

    def test_sweep_stops_on_checkpoint_drift_even_after_query_disconnect(self):
        first, second = original(1), original(2)
        self.seed(first, second)
        data = json.loads(self.checkpoint.read_bytes())
        data['receipts']['808/2']['state'] = 'rejected'
        replacement = pr_receipt.wire(data)

        def drift(_):
            self.checkpoint.write_bytes(replacement)
            raise OSError('receipt connection lost during checkpoint replacement')

        query = Mock(side_effect=drift)
        with self.assertRaises(ValueError):
            pr_receipt.sweep(self.directory, INSTANCE, [first, second], query=query)
        query.assert_called_once_with(dict(area='receipt_query', body=first))
        self.assertEqual(self.checkpoint.read_bytes(), replacement)


    def test_windows_skip_a_missing_prefix_and_hold_the_round_upper_bound(self):
        records = [original(i) for i in range(1, 33)]
        final = original(1, request_id=70, repo_id=900)
        self.seed(final, *reversed(records))
        load = Mock(return_value=None)
        query = Mock()
        first = pr_receipt.sweep_window(self.directory, INSTANCE, load_original=load, query=query)
        self.assertEqual(load.call_args_list, [call(808, i) for i in range(1, 33)])
        self.assertEqual(first['missing'], [dict(repo_id=808, delivery=i) for i in range(1, 33)])
        self.assertEqual(first['summary']['pending'], 33)
        query.assert_not_called()
        cursor = json.loads(pr_receipt.wire(first['next_cursor']))

        late = original(2, request_id=71, repo_id=900)
        self.seed(late)
        load.reset_mock(return_value=True)
        load.return_value = final
        query.return_value = query_result(final, True)
        second = pr_receipt.sweep_window(
            self.directory, INSTANCE, load_original=load, query=query, cursor=cursor)
        load.assert_called_once_with(900, 1)
        query.assert_called_once_with(query_call(final).args[0])
        self.assertEqual(second['summary']['confirmed'], 1)
        self.assertIn(dict(repo_id=900, delivery=2), second['summary']['pending_ids'])
        self.assertEqual(second['missing'], [])
        self.assertIsNone(second['next_cursor'])

    def test_window_rejects_wrong_instance_keys_and_changed_immutable_anchor(self):
        records = [original(i) for i in range(1, 34)]
        self.seed(*records)
        load = Mock(return_value=None)
        query = Mock()
        first = pr_receipt.sweep_window(self.directory, INSTANCE, load_original=load, query=query)
        cursor = first['next_cursor']
        load.reset_mock()
        for instance, altered in [
            ('another-instance', cursor), (INSTANCE, dict(cursor, last=[808, True])),
            (INSTANCE, dict(cursor, last=[808, 31])), (INSTANCE, dict(cursor, upper=[808, 34])),
            (INSTANCE, dict(cursor, extra=True)),
        ]:
            with self.subTest(instance=instance, cursor=altered), self.assertRaises(ValueError):
                pr_receipt.sweep_window(
                    self.directory, instance, load_original=load, query=query, cursor=altered)
        data = json.loads(self.checkpoint.read_bytes())
        data['receipts']['808/32']['envelope_sha256'] = '0' * 64
        changed = pr_receipt.wire(data)
        self.checkpoint.write_bytes(changed)
        with self.assertRaises(ValueError):
            pr_receipt.sweep_window(
                self.directory, INSTANCE, load_original=load, query=query, cursor=cursor)
        load.assert_not_called()
        query.assert_not_called()
        self.assertEqual(self.checkpoint.read_bytes(), changed)

    def test_window_verifies_all_loaded_originals_before_starting_queries(self):
        first, second = original(1), original(2)
        self.seed(first, second)
        before = self.checkpoint.read_bytes()
        for invalid in (first, original(3), dict(second, expected=8)):
            with self.subTest(invalid=invalid):
                load, query = Mock(side_effect=[first, invalid]), Mock()
                with self.assertRaises(ValueError):
                    pr_receipt.sweep_window(self.directory, INSTANCE, load_original=load, query=query)
                query.assert_not_called()
                self.assertEqual(self.checkpoint.read_bytes(), before)

    def test_window_preserves_external_drift_during_load_and_stops(self):
        first, second, third = (original(i) for i in range(1, 4))
        self.seed(first, second, third)
        data = json.loads(self.checkpoint.read_bytes())
        data['receipts']['808/3']['state'] = 'rejected'
        changed = pr_receipt.wire(data)

        def drift(_, delivery):
            if delivery == 1:
                return first
            self.checkpoint.write_bytes(changed)
            return second

        load, query = Mock(side_effect=drift), Mock()
        with self.assertRaises(ValueError):
            pr_receipt.sweep_window(self.directory, INSTANCE, load_original=load, query=query)
        self.assertEqual(load.call_args_list, [call(808, 1), call(808, 2)])
        query.assert_not_called()
        self.assertEqual(self.checkpoint.read_bytes(), changed)

    def test_window_preserves_written_results_after_query_failure(self):
        first, second, third = (original(i) for i in range(1, 4))
        self.seed(first, second, third)
        load = Mock(side_effect=lambda _, delivery: original(delivery))
        query = Mock(side_effect=[query_result(first, True), RuntimeError('interrupted')])
        with self.assertRaises(RuntimeError):
            pr_receipt.sweep_window(self.directory, INSTANCE, load_original=load, query=query)
        self.assertEqual(query.call_args_list, [query_call(first), query_call(second)])
        load.reset_mock()
        query = Mock(side_effect=[query_result(second, False), query_result(third, None)])
        result = pr_receipt.sweep_window(self.directory, INSTANCE, load_original=load, query=query)
        self.assertEqual(load.call_args_list, [call(808, 2), call(808, 3)])
        self.assertEqual(result, dict(
            summary=dict(total=3, confirmed=1, rejected=1, pending=1,
                         pending_ids=[dict(repo_id=808, delivery=3)]),
            missing=[], next_cursor=None,
        ))


    def make_progress_dir(self):
        directory = self.directory.with_name('progress')
        directory.mkdir()
        return directory, directory / 'sweep-progress.json'

    def test_saved_sweep_resumes_the_round_and_replaces_the_missing_window(self):
        progress_dir, progress = self.make_progress_dir()
        records = [original(i) for i in range(1, 34)]
        self.seed(*reversed(records))
        missing = {1, 33}
        def load_original(_, delivery):
            with self.assertRaises(pr_receipt.ReceiptBusy):
                pr_receipt.summary(self.directory, INSTANCE)
            return None if delivery in missing else original(delivery)

        load = Mock(side_effect=load_original)
        query = Mock(side_effect=lambda wrapper: query_result(wrapper['body'], True))

        first = pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                       load_original=load, query=query)
        self.assertEqual(load.call_args_list, [call(808, i) for i in range(1, 33)])
        self.assertEqual(query.call_args_list, [query_call(original(i)) for i in range(2, 33)])
        self.assertIsNotNone(first['next_cursor'])
        self.assertEqual(first['missing'], [dict(repo_id=808, delivery=1)])
        self.assertEqual(first['summary'], pr_receipt.summary(self.directory, INSTANCE))
        instance_sha256 = json.loads(self.checkpoint.read_bytes())['instance_sha256']
        self.assertEqual(json.loads(progress.read_bytes()), dict(
            instance_sha256=instance_sha256, next_cursor=first['next_cursor'], missing=first['missing'],
        ))

        self.seed(original(34))
        load.reset_mock()
        query.reset_mock()
        second = pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                        load_original=load, query=query)
        load.assert_called_once_with(808, 33)
        query.assert_not_called()
        self.assertEqual(second, dict(
            summary=pr_receipt.summary(self.directory, INSTANCE),
            missing=[dict(repo_id=808, delivery=33)], next_cursor=None,
        ))
        self.assertEqual(json.loads(progress.read_bytes()), dict(
            instance_sha256=instance_sha256, next_cursor=None, missing=second['missing'],
        ))

        missing.clear()
        load.reset_mock()
        third = pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                       load_original=load, query=query)
        self.assertEqual(load.call_args_list, [call(808, i) for i in (1, 33, 34)])
        self.assertEqual(query.call_args_list, [query_call(original(i)) for i in (1, 33, 34)])
        self.assertEqual(third, dict(
            summary=dict(total=34, confirmed=34, rejected=0, pending=0, pending_ids=[]),
            missing=[], next_cursor=None,
        ))
        self.assertEqual(json.loads(progress.read_bytes()), dict(
            instance_sha256=instance_sha256, next_cursor=None, missing=[],
        ))
        self.assertEqual(set(progress_dir.iterdir()), {progress})

    def test_saved_sweep_rejects_bad_cursor_wrong_instance_or_unknown_file_before_callbacks(self):
        progress_dir, progress = self.make_progress_dir()
        self.seed(*(original(i) for i in range(1, 34)))
        pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                              load_original=Mock(return_value=None), query=Mock())
        saved = json.loads(progress.read_bytes())
        cursor = saved['next_cursor']
        self.assertIsNotNone(cursor)
        before = self.checkpoint.read_bytes()
        unknown = progress_dir / 'unknown'
        for label, instance, data in (
            ('invalid cursor', INSTANCE, dict(saved, next_cursor=dict(cursor, last=[808, True]))),
            ('wrong progress instance', INSTANCE, dict(saved, instance_sha256='0' * 64)),
            ('wrong checkpoint instance', 'another-instance', saved),
            ('unknown file', INSTANCE, saved),
        ):
            with self.subTest(label=label):
                payload = pr_receipt.wire(data)
                progress.write_bytes(payload)
                if label == 'unknown file':
                    unknown.write_bytes(b'keep')
                load, query = Mock(), Mock()
                with self.assertRaises(ValueError):
                    pr_receipt.sweep_saved(self.directory, instance, progress_dir=progress_dir,
                                          load_original=load, query=query)
                load.assert_not_called()
                query.assert_not_called()
                self.assertEqual(self.checkpoint.read_bytes(), before)
                self.assertEqual(progress.read_bytes(), payload)
                if label == 'unknown file':
                    self.assertEqual(unknown.read_bytes(), b'keep')

    def test_saved_sweep_rejects_progress_directories_nested_either_way(self):
        self.seed(original(1))
        inner = self.directory / 'progress'
        inner.mkdir()
        for progress_dir in (self.directory, self.directory.parent, inner):
            with self.subTest(progress_dir=progress_dir):
                load, query = Mock(), Mock()
                with self.assertRaises(ValueError):
                    pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                          load_original=load, query=query)
                load.assert_not_called()
                query.assert_not_called()
                self.assertFalse((progress_dir / 'sweep-progress.json').exists())

    def test_saved_sweep_stops_on_progress_drift_without_undoing_prior_confirmation(self):
        progress_dir, progress = self.make_progress_dir()
        first, second, third = [original(i) for i in range(1, 4)]
        self.seed(first, second, third)
        pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                              load_original=Mock(return_value=None), query=Mock())
        saved = progress.read_bytes()
        changed = pr_receipt.wire(dict(json.loads(saved), missing=[]))

        def drift_during_load(_, delivery):
            if delivery == 2:
                progress.write_bytes(changed)
            return original(delivery)

        load, query = Mock(side_effect=drift_during_load), Mock()
        with self.assertRaises(ValueError):
            pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                  load_original=load, query=query)
        self.assertEqual(load.call_args_list, [call(808, 1), call(808, 2)])
        query.assert_not_called()
        self.assertEqual(progress.read_bytes(), changed)
        self.assertEqual(pr_receipt.summary(self.directory, INSTANCE)['confirmed'], 0)
        progress.write_bytes(saved)

        def drift_during_query(wrapper):
            if wrapper['body'] == second:
                progress.write_bytes(changed)
            return query_result(wrapper['body'], True)

        load = Mock(side_effect=lambda _, delivery: original(delivery))
        query = Mock(side_effect=drift_during_query)
        with self.assertRaises(ValueError):
            pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                  load_original=load, query=query)
        self.assertEqual(query.call_args_list, [query_call(first), query_call(second)])
        self.assertEqual(progress.read_bytes(), changed)
        self.assertEqual(pr_receipt.summary(self.directory, INSTANCE), dict(
            total=3, confirmed=1, rejected=0, pending=2,
            pending_ids=[dict(repo_id=808, delivery=i) for i in (2, 3)],
        ))

        query = Mock(side_effect=[query_result(second, True), query_result(third, True)])
        result = pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                        load_original=load, query=query)
        self.assertEqual(query.call_args_list, [query_call(second), query_call(third)])
        self.assertEqual(result['summary']['confirmed'], 3)

    def test_saved_sweep_rejects_callback_replacing_progress_directory(self):
        progress_dir, progress = self.make_progress_dir()
        displaced = progress_dir.with_name('original-progress')
        first, second = original(1), original(2)
        self.seed(first, second)
        pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                              load_original=Mock(return_value=None), query=Mock())
        before = progress.read_bytes()
        checkpoint_before = self.checkpoint.read_bytes()

        def replace(_):
            progress_dir.rename(displaced)
            progress_dir.mkdir()
            progress.write_bytes(before)
            return query_result(first, True)

        load = Mock(side_effect=[first, second])
        query = Mock(side_effect=replace)
        with self.assertRaises(ValueError):
            pr_receipt.sweep_saved(self.directory, INSTANCE, progress_dir=progress_dir,
                                  load_original=load, query=query)
        query.assert_called_once_with(query_call(first).args[0])
        self.assertEqual(self.checkpoint.read_bytes(), checkpoint_before)
        self.assertEqual(progress.read_bytes(), before)
        self.assertEqual((displaced / progress.name).read_bytes(), before)


if __name__ == '__main__':
    unittest.main()
