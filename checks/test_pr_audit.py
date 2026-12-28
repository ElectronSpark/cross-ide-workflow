"""Offline checks for read-only audit of existing PR checkpoints."""
from copy import deepcopy
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock

sys.dont_write_bytecode = True
sys.path.insert(0, str(Path(__file__).resolve().parent))
from pr_audit import audit
from pr_receipt import confirm
from test_pr_receipt import INSTANCE, original, reply


def item(number, repo=808):
    message = original()
    message['request'] = f'00000000-0000-4000-8000-{number:012x}'
    message['body']['event'].update(repo_id=repo, delivery=number)
    return message


class PrAuditTests(unittest.TestCase):
    def setUp(self):
        self.directory = Path(self.enterContext(TemporaryDirectory())).resolve() / 'receipts'
        self.directory.mkdir()

    def contents(self):
        return {path.name: path.read_bytes() for path in self.directory.iterdir()}

    def seed(self, message, state):
        send = Mock(side_effect=OSError('no response')) if state != 'rejected' else Mock(
            return_value=(409, dict(ok=False, error='isolated rejection')))
        lookup = Mock(return_value=reply(request=message['request'], accepted=False))
        self.assertEqual(confirm(self.directory, INSTANCE, message, query=lookup, send=send),
                         'rejected' if state == 'rejected' else 'pending')
        if state == 'confirmed':
            self.assertEqual(confirm(self.directory, INSTANCE, message,
                                     query=Mock(return_value=reply(request=message['request'])), send=Mock()),
                             'confirmed')

    def test_terminal_and_pending_results_are_read_only_and_do_not_expose_originals(self):
        a, b, c, d = item(1), item(2), item(3, repo=809), item(4)
        for message, state in [(a, 'confirmed'), (b, 'confirmed'), (c, 'pending'), (d, 'rejected')]:
            self.seed(message, state)
        before = self.contents()
        query = Mock(side_effect=[
            reply(request=a['request']), reply(request=b['request'], accepted=False),
            reply(request=c['request'], accepted=False), reply(request=d['request'], found=False, accepted=None),
        ])
        results = audit(self.directory, INSTANCE, [a, b, c, d], query=query)
        self.assertEqual(results, [
            dict(repo_id=808, delivery=1, state='confirmed', conclusion='matched'),
            dict(repo_id=808, delivery=2, state='confirmed', conclusion='conflict'),
            dict(repo_id=809, delivery=3, state='pending', conclusion='reconcile'),
            dict(repo_id=808, delivery=4, state='rejected', conclusion='unverified'),
        ])
        self.assertEqual(query.call_count, 4)
        self.assertEqual(self.contents(), before)

    def test_bad_batch_or_empty_directory_does_not_query_or_create(self):
        a, b = item(1), item(2)
        query = Mock()
        with self.assertRaises(ValueError):
            audit(self.directory, INSTANCE, [a], query=query)
        self.assertFalse(self.contents())
        self.seed(a, 'pending')
        self.seed(b, 'pending')
        before = self.contents()
        for batch in ([], [a] * 33, [a, a], [a, item(3)], [a, dict(b, expected=42)]):
            with self.assertRaises(ValueError):
                audit(self.directory, INSTANCE, batch, query=query)
        query.assert_not_called()
        self.assertEqual(self.contents(), before)

    def test_mutations_wrong_request_forgery_and_disconnect_cannot_cross_results(self):
        originals = [item(i) for i in range(1, 5)]
        for row in originals:
            self.seed(row, 'confirmed')
        frozen = deepcopy(originals)
        before = self.contents()
        seen = []

        def query(wrapper):
            index = len(seen)
            self.assertEqual(wrapper, dict(area='receipt_query', body=frozen[index]))
            seen.append(index)
            if index == 0:
                # Mutate both the current callback argument and a future caller input.
                wrapper['body'].update(originals[1])
                originals[1]['body']['evidence'] = 'caller mutation after batch validation'
                return reply(request=frozen[1]['request'])
            if index == 1:
                return 200, dict(ok=True, result=dict(request=frozen[1]['request'], found=True, accepted=1))
            if index == 2:
                raise OSError('disconnected')
            return reply(request=frozen[3]['request'])

        result = audit(self.directory, INSTANCE, originals, query=query)
        self.assertEqual([row['conclusion'] for row in result],
                         ['unverified', 'unverified', 'unverified', 'matched'])
        self.assertEqual([row['delivery'] for row in result], [1, 2, 3, 4])
        self.assertEqual(self.contents(), before)


if __name__ == '__main__':
    unittest.main()
