"""Offline input boundaries for the synthetic replay fixture."""

from pathlib import Path
import tempfile
import time
import unittest
from unittest.mock import patch

import repair_replay as replay


class ReplayInputs(unittest.TestCase):
    def setUp(self):
        root = tempfile.TemporaryDirectory(prefix='km-replay-input-')
        self.addCleanup(root.cleanup)
        self.root = Path(root.name).resolve()
        self.repo = self.init('repo')
        self.commit()
        (self.repo / 'x').write_bytes(b'1')
        self.commit()

    def init(self, name):
        repo = self.root / name
        repo.mkdir()
        replay.batch.git(repo, 'init', '--template=')
        return repo

    def commit(self):
        replay.batch.git(self.repo, 'add', '-A')
        replay.batch.git(self.repo, 'commit', '--allow-empty', '-m', 'fixture')
        return replay.batch.git(self.repo, 'rev-parse', 'HEAD')

    def inputs(self):
        for name, value in zip('xyzt', b'1234'):
            (self.repo / name).write_bytes(bytes((value,)))
        base = self.commit()
        (self.repo / 't').write_bytes(b'5')
        head = self.commit()
        return dict(base=base, changes=[dict(pr=1, jobs=[1], needs=[], head=head)])

    def pack(self):
        return replay._pack(self.repo, self.inputs(), None, time.monotonic() + 30)

    def test_empty_and_partial_ancestors_with_full_inputs(self):
        self.assertTrue(self.pack().startswith(b'PACK'))

    def test_rejects_deleted_nonfixture_file(self):
        extra = self.repo / 'outside'
        extra.write_bytes(b'1')
        self.commit()
        extra.unlink()
        with self.assertRaisesRegex(ValueError, 'regular fixture files'):
            self.pack()

    def test_rejects_historical_nondigit_blob(self):
        (self.repo / 'x').write_bytes(b'invalid')
        self.commit()
        with self.assertRaisesRegex(ValueError, 'decimal bytes'):
            self.pack()

    def test_rejects_temporary_parent_within_separate_checkout_before_creation(self):
        spec = self.inputs()
        foreign = self.init('foreign')
        child = foreign / 'existing'
        child.mkdir()
        suite = replay.batch.sha(replay._CHECKER)
        with (
            patch.object(replay, 'validate_engine'),
            patch.object(replay.batch, 'direct_ref', return_value='a' * 40),
            patch.object(replay, '_scratch_parent', return_value=child),
            patch.object(replay.tempfile, 'TemporaryDirectory',
                         side_effect=AssertionError('attempted temporary creation')),
        ):
            with self.assertRaisesRegex(ValueError, 'overlaps a Git checkout'):
                replay.run_worker(self.repo, spec, suite, self.root / 'engine', 'b' * 64)
        self.assertEqual(list(child.iterdir()), [])


if __name__ == '__main__':
    unittest.main()
