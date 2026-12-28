"""Exercise retention against synthetic cold copies in a temporary rollouts tree."""
from hashlib import sha256
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import rollout_retention as retention
from verify_snapshot import decode, verify


def write(path, content):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(content if isinstance(content, bytes) else retention.encoded(content))


def snapshot(config, revision, lineage, paused=False):
    digest = sha256(b'workflow-s2/v1' + lineage + b'workflow-35').digest()
    base = {'revision': 0, 'lineage': list(lineage), 'digest': list(digest)}
    entries = []
    for index in range(1, revision + 1):
        office = {'revision': index, 'paused': paused and index == revision, 'items': []}
        changes = [['office', 'v1', list(retention.encoded(office))]]
        if index == 1:
            changes.append(['office', 'binding', list(sha256(config).digest())])
        payload = retention.encoded(changes)
        digest = sha256(digest + index.to_bytes(8, 'big') + payload).digest()
        entries.append([index, payload.decode()])
    tip = {**base, 'revision': revision, 'digest': list(digest)}
    return tip, {'base': base, 'entries': entries, 'tip': tip}


class RolloutRetentionTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory())) / 'rollouts'
        self.older = self.cut('selfhost51/cut-500', 2)
        self.second = self.cut('s75/cut-75e', 3, partial=True)
        self.latest = self.cut('s79/cut712', 4)

    def cut(self, name, revision, partial=False, config=b'{"synthetic":true}', paused=False):
        cut = self.root / name
        live = cut / 'live'
        lineage = bytes(range(16))
        write(live / 'config.json', config)
        write(live / 'ledger' / 'identity', {'project': 'workflow-35', 'lineage': list(lineage)})
        write(live / 'ledger' / 'ledger-1.sqlite', b'SQLite format 3\0synthetic')
        write(live / 'ledger' / 'other-evidence', b'preserve ledger-adjacent evidence')
        write(live / 'runs' / '7' / 'result.json', {'synthetic': True})
        write(live / 'backups' / 'receipt-synthetic', b'preserve receipt')
        write(cut / 'rollout-note.json', {'outer': True})
        head, records = snapshot(config, revision, lineage, paused)
        write(live / 'ledger' / 'active', {'generation': 1, 'head': head, 'pending': None})
        write(live / f'backups/snapshot-{revision}/head', head)
        write(live / f'backups/snapshot-{revision}/records', records)
        old_head, old_records = snapshot(config, 1, lineage)
        write(live / 'backups/snapshot-1/head', old_head)
        write(live / 'backups/snapshot-1/records', old_records)
        write(cut / 'cold.json', verify(live, revision, None, True))
        original = {name.replace('/', '\\'): retention.file_digest(path)
                    for name, path in retention.physical_files(live)}
        if partial:
            prior = {name: sha for name, sha in original.items() if name.startswith('backups\\snapshot-1\\')}
            write(cut / 'prior-backups.json', {'files': prior, 'locations': {'only': 'external evidence'}})
            for name in ('head', 'records'):
                (live / 'backups' / 'snapshot-1' / name).unlink()
        write(cut / 'files.json', original)
        return cut

    def plan(self):
        completed, active = retention.known_journals(self.root)
        self.assertIsNone(active)
        plan = retention.make_plan(self.root, completed)
        return plan, retention.digest(retention.encoded(plan))

    def test_paused_copy_is_verified_without_resuming(self):
        retained = self.cut('s79/cutpaused', 5, paused=True)
        _, pin = self.plan()
        retention.apply_plan(self.root, pin)
        self.assertTrue(verify(retained / 'live', 5, None, True)['paused'])

    def test_claimed_pause_must_match_snapshot(self):
        path = self.latest / 'cold.json'
        write(path, {**decode(path.read_bytes()), 'paused': True})
        _, pin = self.plan()
        with self.assertRaises(retention.Refused):
            retention.apply_plan(self.root, pin)
        self.assertTrue((self.older / 'live/ledger/active').exists())

    def test_foreign_history_with_matching_lineage_refuses_whole_plan(self):
        self.cut('selfhost51/cut-500', 2, config=b'{"fork":true}')
        _, approved = self.plan()
        with self.assertRaisesRegex(retention.Refused, 'diverges'):
            retention.apply_plan(self.root, approved)
        self.assertTrue((self.older / 'live/ledger/active').exists())
        self.assertFalse((self.latest / 'retention.json').exists())

    def test_original_manifest_cannot_authorize_damaged_historical_records(self):
        name = 'backups/snapshot-1/records'
        write(self.latest / 'live' / name, b'damaged')
        manifest = decode((self.latest / 'files.json').read_bytes())
        manifest[name.replace('/', '\\')] = retention.digest(b'damaged')
        write(self.latest / 'files.json', manifest)
        _, approved = self.plan()
        with self.assertRaisesRegex(retention.Refused, 'diverges'):
            retention.apply_plan(self.root, approved)
        self.assertEqual((self.latest / 'live' / name).read_bytes(), b'damaged')
        self.assertTrue((self.older / 'live/ledger/active').exists())

    def test_duplicate_newest_watermark_cannot_replace_the_previous_point(self):
        self.cut('s79/cut713', 4)
        with self.assertRaisesRegex(retention.Refused, 'Duplicate newest'):
            self.plan()

    def test_subsequent_rollout_reuses_verified_material_as_second_copy(self):
        retention.apply_plan(self.root, self.plan()[1])
        self.cut('s79/cut713', 5)
        with patch.object(retention, 'verify', wraps=verify) as check:
            retention.apply_plan(self.root, self.plan()[1])
            self.assertEqual(check.call_count, 1)
        self.assertTrue((self.latest / 'live/ledger/active').is_file())
        self.assertFalse((self.second / 'live/ledger/active').exists())

    def test_explicit_verification_caches_without_unlink_and_apply_still_hashes(self):
        plan, approved = self.plan()
        with patch.object(retention, 'verify', wraps=verify) as check:
            result = retention.apply_plan(self.root, approved, verify_only=True)
            self.assertTrue(result['verified_only'])
            self.assertEqual(result['removed_files'], 0)
            self.assertEqual(check.call_count, 2)
        self.assertEqual(self.plan()[1], approved)
        self.assertTrue(all((self.root / row['path']).is_file() for row in plan['delete']))
        with patch.object(retention, 'verify', side_effect=AssertionError('must reuse receipt')):
            path = self.latest / 'live/backups/snapshot-4/records'
            original = path.read_bytes()
            write(path, b'x' * len(original))
            with self.assertRaisesRegex(retention.Refused, 'digest mismatch'):
                retention.apply_plan(self.root, approved)
            write(path, original)
            self.assertTrue(retention.apply_plan(self.root, approved)['ok'])

    def test_preview_and_apply_preserve_two_recoverable_watermarks(self):
        with patch.object(retention, 'verify', wraps=verify) as check:
            with patch.object(retention, 'file_digest', side_effect=AssertionError('preview read file body')):
                plan, approved = self.plan()
            check.assert_not_called()
            self.assertEqual([item['revision'] for item in plan['keep']], [4, 3])
            self.assertFalse((self.latest / 'retention.json').exists())
            self.assertTrue((self.older / 'live/ledger/active').exists())
            result = retention.apply_plan(self.root, approved)
            self.assertEqual(check.call_count, 2)
            self.assertEqual(result['removed_files'], len(plan['delete']))
        for cut, revision in ((self.latest, 4), (self.second, 3)):
            live = cut / 'live'
            manifest = decode((cut / 'retention.json').read_bytes())
            self.assertFalse(manifest['prior_backups_required'])
            self.assertTrue(verify(live, revision, None, True)['ok'])
            for name, sha in manifest['files'].items():
                self.assertEqual(retention.file_digest(live / name), sha)
            self.assertFalse((live / 'backups/snapshot-1/records').exists())
        for relative in ('rollout-note.json', 'files.json', 'cold.json', 'live/backups/receipt-synthetic',
                         'live/runs/7/result.json', 'live/config.json', 'live/ledger/other-evidence'):
            self.assertTrue((self.older / relative).is_file(), relative)
        self.assertFalse((self.older / 'live/ledger/active').exists())
        self.assertTrue(retention.apply_plan(self.root, approved)['already_complete'])
        self.assertFalse(self.plan()[0]['delete'])

    def test_wrong_digest_manifest_change_and_unknown_files_prevent_deletion(self):
        _, approved = self.plan()
        with self.assertRaises(retention.Refused):
            retention.apply_plan(self.root, '0' * 64)
        path = self.latest / 'live/backups/snapshot-4/head'
        original = path.read_bytes()
        write(path, b'tampered')
        with self.assertRaises(retention.Refused):
            retention.apply_plan(self.root, approved)
        write(path, original)
        write(self.older / 'live/backups/snapshot-2/unknown', b'preserve unknown')
        with self.assertRaisesRegex(retention.Refused, 'Unmanifested'):
            retention.apply_plan(self.root, approved)
        self.assertTrue((self.older / 'live/ledger/active').exists())
        self.assertFalse((self.latest / 'retention.json').exists())

    def test_manifest_traversal_and_symlink_refused(self):
        for name in ('..\\other', 'ledger/../../external', 'ledger/active:stream', 'ledger/active.'):
            with self.subTest(name=name), self.assertRaises(retention.Refused):
                retention.file_map({name: 'a' * 64})
        with self.assertRaises(retention.Refused):
            retention.file_map({'ledger\\active': 'a' * 64, 'Ledger/active': 'a' * 64})
        away = self.root.parent / 'outside'
        write(away, b'synthetic outside bytes')
        link = self.older / 'live' / 'unexpected-link'
        try:
            link.symlink_to(away)
        except OSError:
            self.skipTest('This host does not permit synthetic symlinks')
        with self.assertRaisesRegex(retention.Refused, 'Reparse point'):
            self.plan()
        self.assertEqual(away.read_bytes(), b'synthetic outside bytes')

    def test_interruption_resumes_exact_plan_without_reverification(self):
        _, approved = self.plan()
        original_remove = retention.remove_file
        interrupted = False

        def interrupt(*args):
            nonlocal interrupted
            original_remove(*args)
            if not interrupted:
                interrupted = True
                raise OSError('synthetic interruption after unlink')

        with patch.object(retention, 'remove_file', interrupt):
            with self.assertRaises(OSError):
                retention.apply_plan(self.root, approved)
        self.assertIsNotNone(retention.known_journals(self.root)[1])
        with patch.object(retention, 'verify', side_effect=AssertionError('already verified')):
            self.assertTrue(retention.apply_plan(self.root, approved)['ok'])
        self.assertFalse((self.older / 'live/ledger/active').exists())
        self.assertIsNone(retention.known_journals(self.root)[1])

    def test_failed_independent_verification_leaves_everything_intact(self):
        _, approved = self.plan()
        with patch.object(retention, 'verify', side_effect=retention.Refused('synthetic verify failure')):
            with self.assertRaises(retention.Refused):
                retention.apply_plan(self.root, approved)
        self.assertTrue((self.older / 'live/ledger/active').exists())
        self.assertTrue((self.latest / 'live/backups/snapshot-1/head').exists())
        self.assertFalse((self.latest / 'retention.json').exists())


if __name__ == '__main__':
    unittest.main()
