"""Offline tests for bounded, snapshot-bound PR checkpoint audit pages."""
from copy import deepcopy
from hashlib import sha256
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import pr_audit
from pr_audit import PROGRESS_FILE, audit, audit_next, audit_page, audit_saved, page, resume, saved_page
from pr_receipt import CHECKPOINT, LOCK, ReceiptBusy, confirm, exclusive, wire
from test_pr_receipt import INSTANCE, original, reply


class PrPagesTests(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(TemporaryDirectory())).resolve() / 'pages'
        self.directory.mkdir()
        self.originals = [self.item(repo, delivery)
                          for repo in (9, 10) for delivery in range(1, 17)]
        self.originals.append(self.item(10, 100))
        for message in reversed(self.originals):
            self.seed(message, confirmed=message is self.originals[-1])

    def item(self, repo, delivery):
        message = original()
        message['request'] = f'00000000-0000-4000-8000-{repo * 1000 + delivery:012x}'
        message['body']['event'].update(repo_id=repo, delivery=delivery)
        return message

    def seed(self, message, *, confirmed=False):
        send = Mock(side_effect=OSError('isolated disconnect'))
        query = Mock(return_value=reply(request=message['request']))
        self.assertEqual(confirm(self.directory, INSTANCE, message, send=send, query=query), 'pending')
        if confirmed:
            self.assertEqual(confirm(self.directory, INSTANCE, message, send=send, query=query), 'confirmed')
        send.assert_called_once()

    def contents(self):
        return {path.name: path.read_bytes() for path in self.directory.iterdir()}

    def ident(self, message):
        event = message['body']['event']
        return dict(repo_id=event['repo_id'], delivery=event['delivery'])

    def test_first_32_cannot_detect_tail_conflict(self):
        before = self.contents()
        originals = deepcopy(self.originals)
        seen = []

        def query(wrapper):
            current = originals[len(seen)]
            self.assertEqual(wrapper, dict(area='receipt_query', body=current))
            seen.append(current)
            return reply(request=current['request'], accepted=current is not originals[-1])

        old = audit(self.directory, INSTANCE, originals[:32], query=query)
        self.assertEqual([result['conclusion'] for result in old], ['reconcile'] * 32)
        self.assertEqual(seen, originals[:32])
        seen.clear()
        first = page(self.directory, INSTANCE)
        cursor = first['next_cursor']
        self.assertEqual(set(cursor), {'snapshot', 'offset'})
        self.assertEqual(cursor['offset'], 32)
        self.assertEqual(first, dict(total=33, offset=0, ids=list(map(self.ident, originals[:32])),
                                     next_cursor=cursor))
        tail = page(self.directory, INSTANCE, cursor=cursor)
        self.assertEqual(tail, dict(total=33, offset=32, ids=[self.ident(originals[-1])], next_cursor=None))
        self.assertEqual(audit_page(self.directory, INSTANCE, originals[:32], query=query),
                         dict(total=33, offset=0, results=old, next_cursor=cursor))
        self.assertEqual(audit_page(self.directory, INSTANCE, originals[32:], query=query, cursor=cursor),
                         dict(total=33, offset=32, next_cursor=None, results=[
                             dict(repo_id=10, delivery=100, state='confirmed', conclusion='conflict'),
                         ]))
        self.assertEqual(seen, originals)
        self.assertEqual(self.originals, originals)
        self.assertEqual(self.contents(), before)

    def test_bad_page_and_cursor_do_not_query(self):
        before = self.contents()
        query = Mock()
        prefix = self.originals[:32]
        different = deepcopy(prefix)
        different[-1]['expected'] += 1
        for malformed in ([], prefix[:-1], self.originals, different,
                          [prefix[1], prefix[0], *prefix[2:]], [*prefix[:-1], prefix[0]]):
            with self.assertRaises(ValueError):
                audit_page(self.directory, INSTANCE, malformed, query=query)
        cursor = page(self.directory, INSTANCE)['next_cursor']
        for invalid in (dict(cursor, offset=True), dict(cursor, offset=0), dict(cursor, offset=33),
                        dict(cursor, offset=64), dict(cursor, extra=None),
                        dict(cursor, snapshot='0' * 64)):
            with self.assertRaises(ValueError):
                audit_page(self.directory, INSTANCE, self.originals[32:], query=query, cursor=invalid)
        query.assert_not_called()
        self.assertEqual(self.contents(), before)

    def test_append_and_terminal_change_invalidate_issued_cursor(self):
        query = Mock()
        cursor = page(self.directory, INSTANCE)['next_cursor']
        self.seed(self.item(10, 101))
        self.assertEqual(page(self.directory, INSTANCE)['total'], 34)
        with self.assertRaises(ValueError):
            audit_page(self.directory, INSTANCE, self.originals[32:], query=query, cursor=cursor)
        cursor = page(self.directory, INSTANCE)['next_cursor']
        message = self.originals[0]
        lookup = Mock(return_value=reply(request=message['request']))
        self.assertEqual(confirm(self.directory, INSTANCE, message, send=Mock(), query=lookup), 'confirmed')
        with self.assertRaises(ValueError):
            page(self.directory, INSTANCE, cursor=cursor)
        query.assert_not_called()

    def test_checkpoint_change_during_query_refuses_result_without_overwrite(self):
        before = self.contents()
        cursor = page(self.directory, INSTANCE)['next_cursor']
        path = self.directory / CHECKPOINT
        replacement = json.loads(before[CHECKPOINT])
        replacement['receipts']['9/1']['state'] = 'confirmed'
        altered = wire(replacement)
        request = self.originals[-1]['request']

        def query(wrapper):
            self.assertEqual(wrapper, dict(area='receipt_query', body=self.originals[-1]))
            path.write_bytes(altered)
            return reply(request=request)

        callback = Mock(side_effect=query)
        with self.assertRaises(ValueError):
            audit_page(self.directory, INSTANCE, self.originals[32:], query=callback, cursor=cursor)
        callback.assert_called_once()
        self.assertEqual(self.contents(), dict(before, **{CHECKPOINT: altered}))


    def test_checkpoint_change_stops_before_a_later_query_can_restore_it(self):
        before = self.contents()
        path = self.directory / CHECKPOINT
        replacement = json.loads(before[CHECKPOINT])
        replacement['receipts']['9/1']['state'] = 'confirmed'
        altered = wire(replacement)
        first = self.originals[0]
        second = self.originals[1]

        def query(wrapper):
            message = wrapper['body']
            if message == first:
                path.write_bytes(altered)
            elif message == second:
                path.write_bytes(before[CHECKPOINT])
            return reply(request=message['request'])

        callback = Mock(side_effect=query)
        with self.assertRaises(ValueError):
            audit_page(self.directory, INSTANCE, self.originals[:32], query=callback)
        callback.assert_called_once_with(dict(area='receipt_query', body=first))
        self.assertEqual(self.contents(), dict(before, **{CHECKPOINT: altered}))


    def progress(self, *, query=None):
        if query is None:
            def query(wrapper):
                return reply(request=wrapper['body']['request'])
        return audit_next(self.directory, INSTANCE, self.originals[:32], query=query)

    def test_progress_json_round_trip_retains_first_and_last_results(self):
        before = self.contents()
        originals = deepcopy(self.originals)
        seen = []

        def query(wrapper):
            message = originals[len(seen)]
            self.assertEqual(wrapper, dict(area='receipt_query', body=message))
            seen.append(message)
            if message is originals[0]:
                return reply(request=message['request'], found=False, accepted=None)
            return reply(request=message['request'], accepted=message is not originals[-1])

        progress = self.progress(query=query)
        first = page(self.directory, INSTANCE)
        snapshot = sha256(wire(json.loads(before[CHECKPOINT]))).hexdigest()
        expected = [dict(**self.ident(message), state='pending',
                         conclusion='unverified' if message is originals[0] else 'reconcile')
                    for message in originals[:32]]
        self.assertEqual(progress, dict(version=1, snapshot=snapshot, total=33, results=expected,
                                        next_cursor=first['next_cursor']))
        restored = json.loads(json.dumps(progress))
        self.assertEqual(resume(self.directory, INSTANCE, restored),
                         page(self.directory, INSTANCE, cursor=first['next_cursor']))
        finished = audit_next(self.directory, INSTANCE, originals[32:], query=query, progress=restored)
        tail = dict(**self.ident(originals[-1]), state='confirmed', conclusion='conflict')
        self.assertEqual(finished, dict(progress, results=[*expected, tail], next_cursor=None))
        self.assertEqual(restored, progress)
        self.assertEqual(seen, originals)
        self.assertIsNone(resume(self.directory, INSTANCE, json.loads(json.dumps(finished))))
        callback = Mock()
        with self.assertRaises(ValueError):
            audit_next(self.directory, INSTANCE, originals[32:], query=callback, progress=finished)
        callback.assert_not_called()
        self.assertEqual(self.contents(), before)

    def test_bad_progress_never_queries_or_changes_the_checkpoint(self):
        progress = self.progress()
        before = self.contents()
        rows = progress['results']
        wrong_id = dict(rows[0], delivery=True)
        wrong_state = dict(rows[0], state='confirmed')
        wrong_conclusion = dict(rows[0], conclusion='matched')
        for invalid in (
            dict(progress, version=True), dict(progress, total=True),
            dict(progress, snapshot='0' * 64), dict(progress, next_cursor=None),
            dict(progress, next_cursor=dict(progress['next_cursor'], offset=True)),
            dict(progress, results=[rows[1], rows[0], *rows[2:]]),
            dict(progress, results=rows[:-1]), dict(progress, results=[*rows, rows[0]]),
            dict(progress, results=[wrong_id, *rows[1:]]),
            dict(progress, results=[wrong_state, *rows[1:]]),
            dict(progress, results=[wrong_conclusion, *rows[1:]]),
            dict(progress, results=[dict(rows[0], conclusion='invented'), *rows[1:]]),
        ):
            with self.subTest(invalid=invalid):
                query = Mock()
                with self.assertRaises(ValueError):
                    resume(self.directory, INSTANCE, invalid)
                with self.assertRaises(ValueError):
                    audit_next(self.directory, INSTANCE, self.originals[32:], query=query, progress=invalid)
                query.assert_not_called()
        self.assertEqual(self.contents(), before)

    def test_progress_from_another_instance_or_changed_checkpoint_is_refused(self):
        progress = self.progress()
        saved = deepcopy(progress)
        query = Mock()
        before = self.contents()
        with self.assertRaises(ValueError):
            resume(self.directory, 'other-isolated-instance', progress)
        with self.assertRaises(ValueError):
            audit_next(self.directory, 'other-isolated-instance', self.originals[32:],
                       query=query, progress=progress)
        self.assertEqual(self.contents(), before)
        self.seed(self.item(10, 101))
        changed = self.contents()
        with self.assertRaises(ValueError):
            resume(self.directory, INSTANCE, progress)
        with self.assertRaises(ValueError):
            audit_next(self.directory, INSTANCE, self.originals[32:], query=query, progress=progress)
        query.assert_not_called()
        self.assertEqual(progress, saved)
        self.assertEqual(self.contents(), changed)

    def test_resumed_page_stops_at_checkpoint_change_and_preserves_prior_progress(self):
        later = self.item(10, 101)
        self.seed(later)
        progress = self.progress()
        saved = deepcopy(progress)
        before = self.contents()
        path = self.directory / CHECKPOINT
        edited = json.loads(before[CHECKPOINT])
        edited['receipts']['9/1']['state'] = 'confirmed'
        altered = wire(edited)
        tail = self.originals[-1]

        def query(wrapper):
            message = wrapper['body']
            path.write_bytes(altered if message == tail else before[CHECKPOINT])
            return reply(request=message['request'])

        callback = Mock(side_effect=query)
        with self.assertRaises(ValueError):
            audit_next(self.directory, INSTANCE, [tail, later], query=callback, progress=progress)
        callback.assert_called_once_with(dict(area='receipt_query', body=tail))
        self.assertEqual(progress, saved)
        self.assertEqual(self.contents(), dict(before, **{CHECKPOINT: altered}))


    def saved_directory(self, name='progress'):
        target = self.directory.with_name(name)
        target.mkdir()
        return target

    def accepted_receipt(self, wrapper):
        self.assertEqual(wrapper['area'], 'receipt_query')
        return reply(request=wrapper['body']['request'])

    def test_saved_pages_persist_exactly_the_redacted_prefix_and_tail(self):
        target = self.saved_directory()
        checkpoint = self.contents()
        self.assertEqual(saved_page(self.directory, INSTANCE, progress_dir=target),
                         page(self.directory, INSTANCE))
        self.assertEqual(list(target.iterdir()), [])
        query = Mock(side_effect=self.accepted_receipt)
        first = audit_saved(self.directory, INSTANCE, self.originals[:32], query=query,
                            progress_dir=target)
        self.assertEqual((target / PROGRESS_FILE).read_bytes(), wire(first))
        self.assertEqual(saved_page(self.directory, INSTANCE, progress_dir=target),
                         page(self.directory, INSTANCE, cursor=first['next_cursor']))
        final = audit_saved(self.directory, INSTANCE, self.originals[32:], query=query,
                            progress_dir=target)
        self.assertEqual(final['results'], [*first['results'],
                         dict(repo_id=10, delivery=100, state='confirmed', conclusion='matched')])
        self.assertIsNone(saved_page(self.directory, INSTANCE, progress_dir=target))
        self.assertEqual((target / PROGRESS_FILE).read_bytes(), wire(final))
        self.assertEqual([call.args[0] for call in query.call_args_list],
                         [dict(area='receipt_query', body=original) for original in self.originals])
        for payload in self.originals:
            self.assertNotIn(payload['request'].encode('ascii'), wire(final))
        query.reset_mock()
        with self.assertRaises(ValueError):
            audit_saved(self.directory, INSTANCE, self.originals[32:], query=query, progress_dir=target)
        query.assert_not_called()
        self.assertEqual(self.contents(), checkpoint)

    def test_saved_audit_rejects_contention_damage_and_non_dedicated_paths(self):
        target = self.saved_directory()
        checkpoint = self.contents()
        query = Mock(side_effect=AssertionError('unexpected receipt query'))
        with exclusive(self.directory / LOCK, existing=True), self.assertRaises(ReceiptBusy):
            audit_saved(self.directory, INSTANCE, self.originals[:32], query=query, progress_dir=target)
        self.assertEqual(list(target.iterdir()), [])
        with self.assertRaises(ValueError):
            saved_page(self.directory, INSTANCE, progress_dir=self.directory.parent)
        path = target / PROGRESS_FILE
        for raw in (b'{', b'null', b'{"version":1,"version":1}'):
            with self.subTest(raw=raw):
                path.write_bytes(raw)
                with self.assertRaises(ValueError):
                    saved_page(self.directory, INSTANCE, progress_dir=target)
                with self.assertRaises(ValueError):
                    audit_saved(self.directory, INSTANCE, self.originals[:32], query=query, progress_dir=target)
                self.assertEqual(path.read_bytes(), raw)
        foreign = target / 'extra'
        foreign.write_bytes(b'hold')
        with self.assertRaises(ValueError):
            audit_saved(self.directory, INSTANCE, self.originals[:32], query=query, progress_dir=target)
        self.assertEqual(foreign.read_bytes(), b'hold')
        query.assert_not_called()
        self.assertEqual(self.contents(), checkpoint)

    def test_saved_audit_restarts_read_only_after_interruption_before_save(self):
        target = self.saved_directory()
        checkpoint = self.contents()
        query = Mock(side_effect=self.accepted_receipt)
        with (
            patch.object(pr_audit, 'atomic_json', side_effect=OSError('save interrupted')),
            self.assertRaisesRegex(OSError, 'save interrupted'),
        ):
            audit_saved(self.directory, INSTANCE, self.originals[:32], query=query, progress_dir=target)
        self.assertEqual(query.call_count, 32)
        self.assertEqual(list(target.iterdir()), [])
        self.assertEqual(saved_page(self.directory, INSTANCE, progress_dir=target),
                         page(self.directory, INSTANCE))
        query.reset_mock()
        first = audit_saved(self.directory, INSTANCE, self.originals[:32], query=query,
                            progress_dir=target)
        self.assertEqual(query.call_count, 32)
        self.assertEqual((target / PROGRESS_FILE).read_bytes(), wire(first))
        self.assertEqual(self.contents(), checkpoint)

    def test_saved_audit_stops_after_progress_replacement_or_edit_during_query(self):
        later = self.item(10, 101)
        self.seed(later)
        checkpoint = self.contents()
        tail = self.originals[-1]
        for change in ('directory', 'content'):
            with self.subTest(change=change):
                target = self.saved_directory(change)
                first = audit_saved(self.directory, INSTANCE, self.originals[:32],
                                    query=self.accepted_receipt, progress_dir=target)
                retained = target.with_name(change + '-retained')
                edited = deepcopy(first)
                edited['results'][0]['conclusion'] = 'unverified'
                expected = wire(first) if change == 'directory' else wire(edited)

                def drift(wrapper):
                    self.assertEqual(wrapper, dict(area='receipt_query', body=tail))
                    if change == 'directory':
                        target.rename(retained)
                        target.mkdir()
                    (target / PROGRESS_FILE).write_bytes(expected)
                    return self.accepted_receipt(wrapper)

                query = Mock(side_effect=drift)
                with self.assertRaises(ValueError):
                    audit_saved(self.directory, INSTANCE, [tail, later], query=query, progress_dir=target)
                query.assert_called_once_with(dict(area='receipt_query', body=tail))
                self.assertEqual((target / PROGRESS_FILE).read_bytes(), expected)
                if change == 'directory':
                    self.assertEqual((retained / PROGRESS_FILE).read_bytes(), wire(first))
        self.assertEqual(self.contents(), checkpoint)

    def test_saved_audit_rejects_stale_and_out_of_order_originals_without_queries(self):
        later = self.item(10, 101)
        self.seed(later)
        checkpoint = self.contents()
        target = self.saved_directory()
        first = audit_saved(self.directory, INSTANCE, self.originals[:32],
                            query=self.accepted_receipt, progress_dir=target)
        query = Mock(side_effect=AssertionError('unexpected receipt query'))
        for wrong in (self.originals[:32], [later, self.originals[-1]], [later]):
            with self.assertRaises(ValueError):
                audit_saved(self.directory, INSTANCE, wrong, query=query, progress_dir=target)
        query.assert_not_called()
        self.assertEqual((target / PROGRESS_FILE).read_bytes(), wire(first))
        self.assertEqual(self.contents(), checkpoint)


if __name__ == '__main__':
    unittest.main()
