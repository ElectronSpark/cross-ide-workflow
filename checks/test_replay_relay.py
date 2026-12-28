"""Offline evidence for one-send replay reporting and exact receipt recovery."""
from copy import deepcopy
from pathlib import Path
import shutil
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import repair_replay_relay as runner
import repair_replay_receipt as receipts


class ReplayRelayTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.repo, self.directory, self.outbox = [root / name for name in ('repo', 'replay', 'replay.relay')]
        for folder in (self.repo, self.directory, self.outbox):
            folder.mkdir()
        self.engine = root / 'workflow-batch'
        self.fields = dict(id='a' * 64, report_sha256='b' * 64, issue=6,
                           next='c' * 64, next_sha256='d' * 64)
        self.source_files = {
            receipts.LOCK: b'',
            receipts.RESERVATION: b'original reservation',
            receipts.OUTCOME: b'original outcome',
        }
        for name, content in self.source_files.items():
            (self.directory / name).write_bytes(content)
        receipts.intent_path(self.directory, self.fields).write_bytes(b'original intent')
        self.failed, self.revised = {'id': self.fields['id']}, {'id': self.fields['next']}
        self.history = dict(**self.fields, source='history', state='matched',
                            observed_sha256=self.fields['next_sha256'])
        self.recovery = self.enterContext(patch.object(runner, 'recover', return_value=self.history))
        self.enterContext(patch.object(runner, 'locations', side_effect=lambda repo, directory: dict(
            repository=repo.stat().st_ino, directory=directory.stat().st_ino,
        )))
        self.unresolved = dict(**self.fields, observed_sha256=None, state='unresolved',
                               source='controller_reported_replay')
        self.terminal = dict(self.unresolved, state='matched', observed_sha256=self.fields['next_sha256'])
        self.cards = [
            dict(id=self.fields['id'], report_sha256=self.fields['report_sha256'], issue=6,
                 replay=deepcopy(self.unresolved)),
            dict(id=self.fields['next'], report_sha256=self.fields['next_sha256'], issue=None,
                 replay=deepcopy(self.unresolved)),
        ]
        self.pilot_root = root / 'pilot-source'
        self.pilot_root.mkdir()
        self.office = dict(mode='pilot', root=str(self.pilot_root), version='5.51.0',
                           team=dict(version=17, integration=self.cards))
        self.sent = []
        self.lookups = []
        self.accepted = True
        self.wrong_request = False
        self.offline = False
        self.found = True
        self.send = Mock(side_effect=self.transmit)
        self.status = Mock(side_effect=lambda: deepcopy(self.office))
        self.advance = 1

    def transmit(self, message):
        self.sent.append(deepcopy(message))
        if self.accepted and self.found:
            self.office['team']['version'] += self.advance
            for card in self.cards:
                card['replay'] = deepcopy(self.terminal)
        raise OSError('response deliberately lost')

    def query(self, message):
        self.assertEqual(message['area'], 'receipt_query')
        original = message['body']
        self.assertEqual(original, self.sent[-1])
        self.lookups.append(deepcopy(original))
        if self.offline:
            raise OSError('query unavailable')
        request = '00000000-0000-4000-8000-000000000000' if self.wrong_request else original['request']
        return dict(request=request, found=self.found, accepted=self.accepted if self.found else None)

    def relay(self, *, outbox=None, allow_send=True):
        return runner.relay(self.repo, self.failed, self.revised, issue=6, query=self.query,
                            engine=self.engine, engine_sha256='e' * 64, directory=self.directory,
                            outbox=self.outbox if outbox is None else outbox,
                            status=self.status, pilot_root=self.pilot_root, send=self.send if allow_send else None)

    def contents(self, path=None):
        return {entry.name: entry.read_bytes() for entry in (path or self.outbox).iterdir()}

    def test_lost_send_response_uses_exact_receipt_and_both_cards(self):
        self.offline = True
        self.found = False
        with self.assertRaises((OSError, ValueError)):
            self.relay()
        self.send.assert_called_once()
        original = self.sent[0]
        self.assertEqual(original['area'], 'integration')
        self.assertEqual(original['expected'], 17)
        self.assertEqual(original['body'], dict(op='report_replay', **self.fields, observation=dict(
            kind='observed', observed_sha256=self.fields['next_sha256'])))
        saved = self.contents()
        self.assertTrue(saved)
        self.offline = False
        self.wrong_request = True
        with self.assertRaises(ValueError):
            self.relay()
        self.wrong_request = False
        self.assertEqual(self.relay(), 'pending')
        self.found = True
        self.office['team']['version'] += 1
        for card in self.cards:
            card['replay'] = deepcopy(self.terminal)
        self.assertEqual(self.relay(allow_send=False), 'confirmed')
        self.assertEqual(self.relay(), 'confirmed')
        self.send.assert_called_once()
        self.assertEqual(self.lookups, [original] * 5)
        self.assertEqual(self.contents(), saved)
        self.assertEqual(self.contents(self.directory), self.source_files)

    def test_exact_rejection_does_not_become_pending_or_get_resent(self):
        self.accepted = False
        self.assertEqual(self.relay(), 'rejected')
        self.assertEqual(self.relay(), 'rejected')
        self.assertEqual(self.lookups, [self.sent[0]] * 2)
        self.send.assert_called_once()

    def test_missing_or_malformed_evidence_never_sends(self):
        initial = deepcopy(self.office)
        unresolved = dict(**self.fields, source='history', state='unresolved')
        for name, modify in (
            ('unresolved', lambda: setattr(self.recovery, 'return_value', unresolved)),
            ('wrong-mode', lambda: self.office.update(mode='selfhost')),
            ('different-pilot', lambda: self.office.update(root=str(self.repo))),
            ('missing-card', lambda: self.office['team']['integration'].pop()),
            ('boolean-issue', lambda: self.office['team']['integration'][0]['replay'].update(issue=True)),
        ):
            with self.subTest(name=name):
                self.office = deepcopy(initial)
                self.recovery.return_value = self.history
                modify()
                try:
                    result = self.relay()
                except ValueError:
                    pass
                else:
                    self.assertEqual(result, 'pending')
                self.send.assert_not_called()
                self.assertEqual(self.lookups, [])
                self.assertEqual(self.contents(), {})

    def test_read_only_missing_outbox_and_disagreeing_cards_are_not_confirmation(self):
        with self.assertRaises(ValueError):
            self.relay(allow_send=False)
        self.assertEqual(self.contents(), {})
        self.send.assert_not_called()
        self.assertEqual(self.relay(), 'confirmed')
        saved = self.contents()
        self.cards[-1]['replay'] = deepcopy(self.unresolved)
        with self.assertRaises(ValueError):
            self.relay(allow_send=False)
        self.assertEqual(self.contents(), saved)
        self.send.assert_called_once()

    def test_copy_or_damage_does_not_replace_outbox_or_resend(self):
        self.assertEqual(self.relay(), 'confirmed')
        original = self.contents()
        empty = self.outbox.with_name('unrelated-empty')
        empty.mkdir()
        with self.assertRaises(ValueError):
            self.relay(outbox=empty)
        self.assertEqual(self.contents(empty), {})
        copied = self.outbox.with_name('copied')
        shutil.copytree(self.outbox, copied)
        with self.assertRaises(ValueError):
            self.relay(outbox=copied)
        self.assertEqual(self.contents(copied), original)
        record = next(entry for entry in self.outbox.iterdir() if entry.suffix == '.json')
        record.write_bytes(b'{broken outbox')
        damaged = self.contents()
        with self.assertRaises(ValueError):
            self.relay()
        self.assertEqual(self.contents(), damaged)
        self.send.assert_called_once()


    def test_successful_receipt_must_advance_office_version_and_never_roll_back(self):
        self.advance = 0
        with self.assertRaises(ValueError):
            self.relay()
        saved = self.contents()
        self.office['team']['version'] = 16
        with self.assertRaises(ValueError):
            self.relay(allow_send=False)
        self.office['team']['version'] = 18
        self.assertEqual(self.relay(allow_send=False), 'confirmed')
        self.assertEqual(self.contents(), saved)
        self.send.assert_called_once()

    def test_source_recovery_failure_during_status_prevents_first_send(self):
        def lose_evidence():
            if self.status.call_count == 2:
                self.recovery.side_effect = ValueError('local source no longer verifies')
            return deepcopy(self.office)

        self.status.side_effect = lose_evidence
        with self.assertRaises(ValueError):
            self.relay()
        self.assertEqual(self.status.call_count, 2)
        self.assertEqual(self.recovery.call_count, 2)
        self.send.assert_not_called()
        self.assertEqual(self.lookups, [])


    def test_outcome_drift_after_outbox_reservation_never_sends(self):
        intent = self.outbox.with_name(self.outbox.name + '.intent')
        outcome = self.directory / receipts.OUTCOME
        damage = b'changed outcome after outbox reservation'
        saved_intent = []

        def status():
            if self.status.call_count == 3:
                self.assertEqual(self.recovery.call_count, 2)
                saved_intent.append(intent.read_bytes())
                outcome.write_bytes(damage)
            return deepcopy(self.office)

        self.status.side_effect = status
        with self.assertRaises(ValueError):
            self.relay()
        self.send.assert_not_called()
        self.assertEqual(self.lookups, [])
        self.assertEqual(outcome.read_bytes(), damage)
        self.assertEqual(saved_intent, [intent.read_bytes()])


    def test_rejected_relay_cannot_send_again_after_same_name_empty_replacement(self):
        self.accepted = False
        self.assertEqual(self.relay(), 'rejected')
        intent = self.outbox.with_name(self.outbox.name + '.intent')
        registered = intent.read_bytes()
        original = self.contents()
        retained = self.outbox.with_name('retained-outbox')
        self.outbox.rename(retained)
        self.outbox.mkdir()

        with self.assertRaises(ValueError):
            self.relay()
        self.send.assert_called_once()
        self.assertEqual(self.contents(), {})
        self.assertEqual(self.contents(retained), original)
        self.assertEqual(intent.read_bytes(), registered)

    def test_missing_or_damaged_intent_never_recreates_registration_or_resends(self):
        self.accepted = False
        self.assertEqual(self.relay(), 'rejected')
        intent = self.outbox.with_name(self.outbox.name + '.intent')
        registered = intent.read_bytes()
        original = self.contents()
        damage = b'{damaged registration'
        intent.write_bytes(damage)
        with self.assertRaises(ValueError):
            self.relay()
        self.assertEqual(intent.read_bytes(), damage)
        self.assertEqual(self.contents(), original)

        intent.write_bytes(registered)
        retained = intent.with_name('retained-registration')
        intent.rename(retained)
        with self.assertRaises(ValueError):
            self.relay()
        self.send.assert_called_once()
        self.assertFalse(intent.exists())
        self.assertEqual(retained.read_bytes(), registered)
        self.assertEqual(self.contents(), original)


    def test_first_status_rejects_wrong_pilot_before_any_query(self):
        def would_query(*args, **kwargs):
            kwargs['query'](dict(area='integration_query', body={'op': 'verification_packet'}))
            return self.history

        self.recovery.side_effect = would_query
        self.query = Mock(side_effect=AssertionError('wrong Pilot must not query'))
        for field, value in [('mode', 'selfhost'), ('root', str(self.repo))]:
            with self.subTest(field=field), patch.dict(self.office, {field: value}):
                with self.assertRaises(ValueError):
                    self.relay()
                self.query.assert_not_called()
                self.recovery.assert_not_called()
                self.send.assert_not_called()
                self.assertEqual(self.contents(), {})


if __name__ == '__main__':
    unittest.main()
