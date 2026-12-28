"""Git for Windows worktree path protection in a disposable local repository."""

import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

from batch_git import check_worktree_creation, git, provision, revise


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

    def test_admin_boundary_uses_utf16_and_accounts_for_name_collision(self):
        deep = self.root / ('r' * 35)
        self.repo.rename(deep)
        self.repo = deep
        first_parent = self.root / 'aa'
        next_parent = self.root / 'bb'
        first_parent.mkdir()
        next_parent.mkdir()
        admin_root = self.repo / '.git' / 'worktrees'
        leaf_size = 249 - len(str(admin_root)) - 1
        leaf = '中' + 'w' * (leaf_size - 1)
        first = first_parent / leaf
        duplicate = next_parent / leaf
        self.assertLessEqual(len(str(first).encode('utf-8')), 215)
        self.assertGreater(len(str(admin_root / leaf).encode('utf-8')), 249)
        check_worktree_creation(self.repo, first)
        git(self.repo, 'worktree', 'add', '-b', 'first', str(first), self.tip)
        self.assertTrue((admin_root / leaf).is_dir())
        original = self.snapshot()
        with patch('batch_git.revision_original',
                   return_value=('id', 'digest', self.tip, self.tip, self.tip)):
            with self.assertRaisesRegex(ValueError, '249 UTF-16 units'):
                revise(self.repo, {}, 1, duplicate)
        self.assertEqual(self.snapshot(), original)
        self.assertFalse(duplicate.exists())
        git(self.repo, 'worktree', 'remove', str(first))
        check_worktree_creation(self.repo, duplicate)

    def test_admin_guard_accepts_215_utf8_byte_checkout_with_short_leaf(self):
        target = self.path_at(215)
        parent = Path(str(target)[:-5])
        parent.mkdir()
        destination = parent / 'leaf'
        self.assertEqual(len(str(destination).encode('utf-8')), 215)
        check_worktree_creation(self.repo, destination)
        git(self.repo, 'worktree', 'add', '-b', 'boundary', str(destination), self.tip)
        self.assertEqual(git(destination, 'rev-parse', 'HEAD'), self.tip)

    def test_provision_checks_second_worktree_before_writing_anything(self):
        destination = self.path_at(213)
        original = self.snapshot()
        with self.assertRaisesRegex(ValueError, '215 UTF-8 bytes'):
            provision(self.repo, destination, self.tip, [1, 10])
        self.assertFalse(destination.exists())
        self.assertEqual(self.snapshot(), original)


if __name__ == '__main__':
    unittest.main()
