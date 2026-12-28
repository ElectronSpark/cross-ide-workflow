"""Offline tests for bounded, snapshot-bound PR checkpoint audit pages."""
from copy import deepcopy
import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from pr_audit import audit, audit_page, page
from pr_receipt import CHECKPOINT, confirm, wire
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


if __name__ == '__main__':
    unittest.main()
