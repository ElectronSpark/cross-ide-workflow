"""Git for Windows worktree path protection in a disposable local repository."""

import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from batch_git import git, provision, revise


@unittest.skipUnless(os.name == 'nt', 'Git for Windows path boundary')
class RevisionLengthTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix='km-worktree-')
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name).resolve()
        self.repo = self.root / 'r'
        self.repo.mkdir()
        git(self.repo, 'init', '--template=')
        git(self.repo, 'config', 'core.longpaths', 'true')
        git(self.repo, 'commit', '--allow-empty', '-m', 'baseline')
        self.tip = git(self.repo, 'rev-parse', 'HEAD')

    def path_at(self, size, *, unicode=False):
        prefix = '\u4e2d' if unicode else 'x'
        size_left = size - len(str(self.root / prefix).encode('utf-8'))
        self.assertGreaterEqual(size_left, 0)
        path = self.root / (prefix + 'a' * size_left)
        self.assertEqual(len(str(path).encode('utf-8')), size)
        return path

    def snapshot(self):
        return (git(self.repo, 'show-ref', '--head', binary=True),
                git(self.repo, 'worktree', 'list', '--porcelain', '-z', binary=True),
                (self.repo / '.git' / 'worktrees').exists())

    def test_revise_rejects_long_unicode_path_without_residue_and_can_retry(self):
        bad = self.path_at(216, unicode=True)
        self.assertLess(len(str(bad)), 216)
        original = self.snapshot()
        # Bind the fixture's original material; the worktree and Git writes are real.
        with patch('batch_git.revision_original',
                   return_value=('id', 'digest', self.tip, self.tip, self.tip)):
            with self.assertRaisesRegex(ValueError, '215 UTF-8 bytes'):
                revise(self.repo, {}, 1, bad)
            self.assertFalse(bad.exists())
            self.assertEqual(self.snapshot(), original)
            short = self.root / 'short'
            self.assertEqual(revise(self.repo, {}, 1, short), '')
            self.assertEqual(git(short, 'rev-parse', 'HEAD'), self.tip)

    def test_provision_checks_second_worktree_before_writing_anything(self):
        destination = self.path_at(213)
        original = self.snapshot()
        with self.assertRaisesRegex(ValueError, '215 UTF-8 bytes'):
            provision(self.repo, destination, self.tip, [1, 10])
        self.assertFalse(destination.exists())
        self.assertEqual(self.snapshot(), original)


if __name__ == '__main__':
    unittest.main()
