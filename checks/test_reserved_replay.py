"""Offline checks for a first replay guarded by exact unresolved Pilot cards."""
from copy import deepcopy
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import repair_replay_receipt as receipts
from repair_replay_relay import relay, run_reserved


class ReservedReplayTests(unittest.TestCase):
    def setUp(self):
        root = Path(self.enterContext(TemporaryDirectory())).resolve()
        self.repo = root / 'repo'
        self.pilot = root / 'pilot-source'
        self.directory = root / 'replay-parent' / 'receipt'
        for path in (self.repo, self.pilot, self.directory):
            path.mkdir(parents=True)
        self.engine = root / 'workflow-batch'
        self.fields = dict(id='a' * 64, report_sha256='b' * 64, issue=6,
                           next='c' * 64, next_sha256='d' * 64)
        self.proofs = {'id': self.fields['id']}, {'id': self.fields['next'], 'report': {
            'batch': {}, 'suite': 'e' * 64,
        }}
        projection = dict(**self.fields, observed_sha256=None, state='unresolved',
                          source='controller_reported_replay')
        self.state = dict(mode='pilot', root=str(self.pilot), team=dict(version=17, integration=[
            dict(id=self.fields['id'], report_sha256=self.fields['report_sha256'], issue=6,
                 replay=deepcopy(projection)),
            dict(id=self.fields['next'], report_sha256=self.fields['next_sha256'], issue=None,
                 replay=deepcopy(projection)),
        ]))
        self.packet = {'fixture': 'validated verification packet'}
        self.status = Mock(side_effect=lambda: deepcopy(self.state))
        self.query = Mock(return_value=self.packet)
        self.worker = self.enterContext(patch.object(receipts, 'run_worker', return_value=self.fields['next_sha256']))
        self.enterContext(patch('repair_replay_relay.bindings', return_value=(self.fields, self.packet)))
        self.enterContext(patch.object(receipts, 'bindings', return_value=(self.fields, self.packet)))
        self.enterContext(patch.object(receipts, 'validate_engine', return_value=self.engine))
        self.enterContext(patch.object(receipts, 'validate_source'))
        locations = Mock(side_effect=lambda repo, directory: dict(
            repository=receipts.directory_identity(repo), directory=receipts.directory_identity(directory),
        ))
        self.enterContext(patch.object(receipts, 'locations', locations))
        self.enterContext(patch('repair_replay_relay.locations', locations))

    def run_replay(self):
        return run_reserved(self.repo, *self.proofs, issue=6, query=self.query, engine=self.engine,
                            engine_sha256='f' * 64, directory=self.directory, pilot_root=self.pilot,
                            status=self.status)

    def assert_uncreated(self):
        self.assertEqual(set(self.directory.parent.iterdir()), {self.directory})
        self.assertFalse(any(self.directory.iterdir()))
        self.worker.assert_not_called()

    def test_exact_unresolved_cards_allow_one_worker_but_no_history_reentry(self):
        self.assertEqual(self.run_replay(), dict(**self.fields, observed_sha256=self.fields['next_sha256'],
                                                state='matched', source='fresh'))
        self.assertEqual(self.status.call_count, 4)
        self.assertEqual(self.query.call_count, 2)
        self.worker.assert_called_once()
        before = {path.name: path.read_bytes() for path in self.directory.iterdir()}
        self.assertEqual(set(before), receipts.COMPLETE)
        with self.assertRaises(ValueError):
            self.run_replay()
        self.assertEqual({path.name: path.read_bytes() for path in self.directory.iterdir()}, before)
        self.worker.assert_called_once()
        self.assertEqual(self.query.call_count, 2)

    def test_bad_initial_pilot_cards_do_not_query_or_create(self):
        original = deepcopy(self.state)
        for problem in ('mismatched', 'terminal', 'wrong-root', 'duplicate', 'bool-version',
                        'bool-issue', 'wrong-digest', 'empty-card', 'wrong-packet-identity'):
            with self.subTest(problem=problem):
                self.state = deepcopy(original)
                cards = self.state['team']['integration']
                if problem in ('mismatched', 'terminal'):
                    for row in cards[:1 if problem == 'mismatched' else 2]:
                        row['replay'].update(state='matched', observed_sha256=self.fields['next_sha256'])
                elif problem == 'wrong-root':
                    self.state['root'] = str(self.repo)
                elif problem == 'duplicate':
                    cards.append(deepcopy(cards[0]))
                elif problem == 'bool-version':
                    self.state['team']['version'] = True
                elif problem == 'bool-issue':
                    cards[0]['issue'] = True
                elif problem == 'wrong-digest':
                    cards[1]['report_sha256'] = '9' * 64
                elif problem == 'empty-card':
                    cards[1]['replay'] = None
                else:
                    cards[0]['replay']['next'] = '9' * 64
                with self.assertRaises(ValueError):
                    self.run_replay()
                self.query.assert_not_called()
                self.assert_uncreated()

    def test_bad_verification_packet_does_not_create(self):
        self.query.return_value = None
        with self.assertRaises(ValueError):
            self.run_replay()
        self.query.assert_called_once()
        self.assert_uncreated()

    def test_version_rollback_after_reservation_preserves_it_without_a_worker(self):
        def rolled_back():
            current = deepcopy(self.state)
            if self.status.call_count == 3:
                current['team']['version'] -= 1
            return current

        self.status.side_effect = rolled_back
        with self.assertRaises(ValueError):
            self.run_replay()
        self.assertEqual(set(receipts.entries(self.directory)), receipts.RESERVED)
        self.assertTrue(receipts.intent_path(self.directory, self.fields).is_file())
        self.worker.assert_not_called()
        self.query.assert_called_once()
        with self.assertRaises(ValueError):
            self.run_replay()
        self.worker.assert_not_called()

    def test_physical_directory_and_pilot_swaps_cannot_start_worker(self):
        for path in (self.pilot, self.directory):
            with self.subTest(path=path.name):
                retained = path.with_name('retained-original')

                def swap(_):
                    path.rename(retained)
                    path.mkdir()
                    return self.packet

                self.query.side_effect = swap
                try:
                    with self.assertRaises(ValueError):
                        self.run_replay()
                    self.assertFalse(any(path.iterdir()))
                    self.worker.assert_not_called()
                    self.assertFalse(receipts.intent_path(self.directory, self.fields).exists())
                finally:
                    path.rmdir()
                    retained.rename(path)

    def test_change_before_return_preserves_result_and_prevents_rerun(self):
        def advanced():
            current = deepcopy(self.state)
            if self.status.call_count == 4:
                current['team']['version'] += 1
            return current

        self.status.side_effect = advanced
        with self.assertRaises(ValueError):
            self.run_replay()
        self.worker.assert_called_once()
        before = {path.name: path.read_bytes() for path in self.directory.iterdir()}
        self.assertEqual(set(before), receipts.COMPLETE)
        with self.assertRaises(ValueError):
            self.run_replay()
        self.worker.assert_called_once()
        self.assertEqual({path.name: path.read_bytes() for path in self.directory.iterdir()}, before)


    def test_pilot_binding_is_preserved_in_all_records_and_cannot_be_replaced(self):
        self.run_replay()
        intent = receipts.intent_path(self.directory, self.fields)
        paths = [self.directory / receipts.RESERVATION, self.directory / receipts.OUTCOME, intent]
        saved = [path.read_bytes() for path in paths]
        for data in saved:
            binding = receipts.read_json(data)['binding']
            self.assertEqual(binding['pilot_root_sha256'], receipts.directory_identity(self.pilot))
            self.assertEqual(binding['pilot_version'], 17)
        self.assertEqual(receipts.recover(
            self.repo, *self.proofs, issue=6, query=self.query, engine=self.engine,
            engine_sha256='f' * 64, directory=self.directory,
        )['state'], 'matched')
        record = receipts.read_json(saved[0])
        record.pop('digest')
        record['binding']['pilot_root_sha256'] = '9' * 64
        paths[0].write_bytes(receipts.canonical(dict(**record, digest=receipts.sha(receipts.canonical(record)))))
        mutant = paths[0].read_bytes()
        self.query.reset_mock()
        with self.assertRaises(ValueError):
            receipts.recover(self.repo, *self.proofs, issue=6, query=self.query, engine=self.engine,
                             engine_sha256='f' * 64, directory=self.directory)
        self.query.assert_not_called()
        self.assertEqual([path.read_bytes() for path in paths], [mutant, *saved[1:]])
        self.worker.assert_called_once()

    def test_another_pilot_with_identical_cards_cannot_relay_reserved_result(self):
        self.run_replay()
        another = self.pilot.with_name('other-pilot')
        another.mkdir()
        self.state['root'] = str(another)
        outbox = self.directory.with_name(self.directory.name + '.relay')
        outbox.mkdir()
        send = Mock()
        self.query.reset_mock()
        with self.assertRaisesRegex(ValueError, 'different Pilot'):
            relay(self.repo, *self.proofs, issue=6, query=self.query, engine=self.engine,
                  engine_sha256='f' * 64, directory=self.directory, outbox=outbox,
                  pilot_root=another, status=self.status, send=send)
        self.query.assert_not_called()
        send.assert_not_called()
        self.assertFalse(any(outbox.iterdir()))
        self.assertFalse(outbox.with_name(outbox.name + '.intent').exists())
        self.worker.assert_called_once()


    def test_first_status_cannot_replace_the_receipt_directory_or_parent(self):
        for path in (self.directory, self.directory.parent):
            with self.subTest(path=path.name):
                saved = path.with_name('held-original')

                def replace():
                    path.rename(saved)
                    self.directory.mkdir(parents=True)
                    return deepcopy(self.state)

                self.status.side_effect = replace
                try:
                    with self.assertRaises(ValueError):
                        self.run_replay()
                    self.query.assert_not_called()
                    self.worker.assert_not_called()
                    self.assertFalse(any(self.directory.iterdir()))
                    self.assertFalse(receipts.intent_path(self.directory, self.fields).exists())
                finally:
                    self.directory.rmdir()
                    if path != self.directory:
                        path.rmdir()
                    saved.rename(path)

    def test_first_relay_refuses_version_drift_but_plain_recovery_can_read(self):
        self.run_replay()
        self.state['team']['version'] += 1
        outbox = self.directory.with_name(self.directory.name + '.relay')
        outbox.mkdir()
        send = Mock()
        self.query.reset_mock()
        with self.assertRaisesRegex(ValueError, 'different collaboration version'):
            relay(self.repo, *self.proofs, issue=6, query=self.query, engine=self.engine,
                  engine_sha256='f' * 64, directory=self.directory, outbox=outbox,
                  pilot_root=self.pilot, status=self.status, send=send)
        self.query.assert_not_called()
        send.assert_not_called()
        self.assertFalse(any(outbox.iterdir()))
        self.assertFalse(outbox.with_name(outbox.name + '.intent').exists())
        self.assertEqual(receipts.recover(
            self.repo, *self.proofs, issue=6, query=self.query, engine=self.engine,
            engine_sha256='f' * 64, directory=self.directory,
        )['state'], 'matched')
        self.worker.assert_called_once()

        self.state['team']['version'] = 17
        self.status.reset_mock()

        def last_status_changed():
            current = deepcopy(self.state)
            if self.status.call_count == 3:
                current['team']['version'] += 1
                for row in current['team']['integration']:
                    row['replay'].update(state='matched', observed_sha256=self.fields['next_sha256'])
            return current

        self.status.side_effect = last_status_changed
        with self.assertRaisesRegex(ValueError, 'Pilot changed before the original relay send'):
            relay(self.repo, *self.proofs, issue=6, query=self.query, engine=self.engine,
                  engine_sha256='f' * 64, directory=self.directory, outbox=outbox,
                  pilot_root=self.pilot, status=self.status, send=send)
        self.assertEqual(self.status.call_count, 3)
        self.assertEqual(receipts.entries(outbox), receipts.RESERVED)
        send.assert_not_called()
        self.worker.assert_called_once()

    def test_existing_outbox_uses_original_expected_after_pilot_advances(self):
        self.run_replay()
        outbox = self.directory.with_name(self.directory.name + '.relay')
        outbox.mkdir()
        sent = []

        def send_once(original):
            sent.append(deepcopy(original))
            raise OSError('original relay response lost')

        def relay_query(envelope):
            if envelope['area'] != 'receipt_query':
                return self.packet
            self.assertEqual(envelope['body'], sent[0])
            accepted = self.state['team']['version'] > 17
            return dict(request=sent[0]['request'], found=accepted, accepted=True if accepted else None)

        send = Mock(side_effect=send_once)
        options = dict(issue=6, query=relay_query, engine=self.engine, engine_sha256='f' * 64,
                       directory=self.directory, outbox=outbox, pilot_root=self.pilot, status=self.status)
        self.assertEqual(relay(self.repo, *self.proofs, send=send, **options), 'pending')
        self.assertEqual(sent[0]['expected'], 17)
        self.query.reset_mock()
        retained = outbox.with_name('retained-outbox')

        def swap_outbox():
            outbox.rename(retained)
            outbox.mkdir()
            return deepcopy(self.state)

        with patch('repair_replay_relay.read_regular') as read_local:
            try:
                with self.assertRaises(ValueError):
                    relay(self.repo, *self.proofs, **dict(options, status=swap_outbox))
                read_local.assert_not_called()
                self.assertFalse(any(outbox.iterdir()))
                self.assertTrue((retained / receipts.RESERVATION).is_file())
            finally:
                outbox.rmdir()
                retained.rename(outbox)
        send.assert_called_once()
        saved = {path.name: path.read_bytes() for path in outbox.iterdir()}
        self.state['team']['version'] = 18
        for row in self.state['team']['integration']:
            row['replay'].update(state='matched', observed_sha256=self.fields['next_sha256'])
        self.assertEqual(relay(self.repo, *self.proofs, send=send, **options), 'confirmed')
        send.assert_called_once()
        self.assertEqual({path.name: path.read_bytes() for path in outbox.iterdir()}, saved)
        self.worker.assert_called_once()


if __name__ == '__main__':
    unittest.main()
