"""Offline acceptance checks for the initial unresolved replay reservation."""
from copy import deepcopy
from http.client import RemoteDisconnected
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from batch_git import git
import repair_replay_start as runner


class ReplayStartTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.directory = root / 'start' / 'receipt'
        self.directory.mkdir(parents=True)
        self.repo = root / 'repo'
        self.pilot = root / 'pilot'
        self.repo.mkdir()
        git(self.repo, 'init', '-q', '-b', 'main')
        self.pilot.mkdir()
        self.fields = dict(id='a' * 64, report_sha256='b' * 64, issue=6,
                           next='c' * 64, next_sha256='d' * 64)
        self.packet = dict(fixture='verified')
        self.enterContext(patch.object(runner, 'bindings', return_value=(self.fields, self.packet)))
        self.source = self.enterContext(patch.object(runner, 'validate_source'))
        self.cards = [dict(id=self.fields['id'], report_sha256=self.fields['report_sha256'], issue=6),
                      dict(id=self.fields['next'], report_sha256=self.fields['next_sha256'], issue=None)]
        self.office = dict(mode='pilot', root=str(self.pilot), version='5.51.0',
                           team=dict(version=17, integration=self.cards))
        self.sent = []
        self.commit = False
        self.offline = False
        self.override = {}
        self.send = Mock(side_effect=self.transmit)

    def transmit(self, frame):
        self.sent.append(deepcopy(frame))
        if self.commit:
            unresolved = dict(**self.fields, observed_sha256=None, state='unresolved', source=runner.SOURCE)
            self.office['team']['version'] += 1
            for card in self.cards:
                card['replay'] = deepcopy(unresolved)
        raise RemoteDisconnected('lost response')

    def query(self, frame):
        if frame['area'] == 'integration_query':
            self.assertEqual(frame['body'], dict(op='verification_packet', **self.fields))
            return deepcopy(self.packet)
        self.assertEqual(frame, dict(area='receipt_query', body=self.sent[0]))
        if self.offline:
            raise RemoteDisconnected('receipt offline')
        result = dict(request=self.sent[0]['request'], found=self.commit,
                      accepted=True if self.commit else None)
        return dict(result, **self.override)

    def arm(self, *, send=True, pilot=None, status=None):
        return runner.arm_replay(
            self.repo, {}, {}, issue=6, query=self.query, directory=self.directory,
            pilot_root=pilot or self.pilot, send=self.send if send else None,
            status=status or (lambda: deepcopy(self.office)))

    def test_query_interruption_and_cold_lookup(self):
        self.commit = self.offline = True
        self.assertEqual(self.arm(), 'pending')
        self.offline = False
        self.assertEqual(self.arm(send=False), 'confirmed')
        self.assertEqual(self.arm(), 'confirmed')
        self.send.assert_called_once()
        self.source.assert_called_with(self.repo, self.packet)

    def test_mismatched_cards_reject_confirmation(self):
        self.commit = True
        self.assertEqual(self.arm(), 'confirmed')
        del self.cards[-1]['replay']
        with self.assertRaises(ValueError):
            self.arm()
        self.send.assert_called_once()

    def test_version_drift_after_reservation_does_not_send(self):
        def status():
            if (self.directory / runner.RESERVATION).exists():
                self.office['team']['version'] = 18
            return deepcopy(self.office)

        with self.assertRaises(ValueError):
            self.arm(status=status)
        self.assertTrue((self.directory / runner.RESERVATION).is_file())
        self.send.assert_not_called()

    def test_invalid_original_receipts_are_rejected(self):
        self.assertEqual(self.arm(), 'pending')
        for override in (dict(request='00000000-0000-4000-8000-000000000000'),
                         dict(found=True, accepted=1)):
            with self.subTest(override=override), self.assertRaises(ValueError):
                self.override = override
                self.arm()
        self.send.assert_called_once()

    def test_swapped_directory_and_other_pilot_are_rejected(self):
        self.assertEqual(self.arm(), 'pending')
        other = self.pilot.with_name('other')
        other.mkdir()
        with self.assertRaises(ValueError):
            self.arm(pilot=other, status=lambda: dict(deepcopy(self.office), root=str(other)))
        moved = self.directory.with_name('moved')
        self.directory.rename(moved)
        self.directory.mkdir()
        for entry in moved.iterdir():
            (self.directory / entry.name).write_bytes(entry.read_bytes())
        with self.assertRaises(ValueError):
            self.arm()
        self.send.assert_called_once()

    def test_missing_child_lock_and_damaged_intent_are_rejected(self):
        self.assertEqual(self.arm(), 'pending')
        lock = self.directory / runner.LOCK
        lock.unlink()
        with self.assertRaises(ValueError):
            self.arm()
        lock.touch()
        intent, = self.directory.parent.glob('replay-start-*.intent')
        intent.write_bytes(b'{')
        with self.assertRaises(ValueError):
            self.arm()
        self.send.assert_called_once()


if __name__ == '__main__':
    unittest.main()
