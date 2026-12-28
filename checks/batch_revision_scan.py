"""Read-only Git and file inspection for one registered revision checkout."""
import hashlib
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile


_MAX_FILES = 4096
_MAX_BYTES = 64 * 1024 * 1024
_FILE_MODES = {'100644', '100755'}


def _safe(condition, message):
    if not condition:
        raise ValueError(message)


def _plain(path, directory=False):
    info = path.lstat()
    kind = stat.S_ISDIR if directory else stat.S_ISREG
    _safe(kind(info.st_mode) and not getattr(info, 'st_file_attributes', 0)
          & stat.FILE_ATTRIBUTE_REPARSE_POINT and (directory or info.st_nlink == 1),
          'unsupported revision filesystem entry')
    return info


def _stamp(info):
    return info.st_dev, info.st_ino, info.st_mode, info.st_size, info.st_mtime_ns, info.st_ctime_ns


def _read(path, limit):
    info = _plain(path)
    _safe(info.st_size <= limit, 'oversized revision evidence')
    flags = os.O_RDONLY | getattr(os, 'O_BINARY', 0) | getattr(os, 'O_NOFOLLOW', 0)
    with os.fdopen(os.open(path, flags), 'rb') as stream:
        opened = _stamp(os.fstat(stream.fileno()))
        # Windows fstat and lstat can report different change times for the same file.
        identity = slice(None, -1 if os.name == 'nt' else None)
        _safe(opened[identity] == _stamp(info)[identity], 'revision file moved before read')
        data = stream.read(limit + 1)
        _safe(_stamp(os.fstat(stream.fileno())) == opened and len(data) == info.st_size,
              'revision file changed while reading')
    _safe(_stamp(_plain(path)) == _stamp(info), 'revision file changed after reading')
    return data


def _linked_path(base, data):
    value = data.rstrip(b'\r\n')
    _safe(value and not any(char in value for char in (b'\0', b'\r', b'\n')), 'invalid Git registration path')
    return base / Path(os.fsdecode(value))


def _layout(run, repo, destination, branch, tip):
    _safe(destination.resolve(strict=True) == destination and not destination.is_relative_to(repo),
          'revision checkout must be an independent physical directory')
    tree_info = _plain(destination, directory=True)
    common = repo / '.git'
    directory = common / 'worktrees'
    _plain(common, directory=True)
    _plain(directory, directory=True)
    link = _read(destination / '.git', 4096)
    _safe(link.startswith(b'gitdir: '), 'destination is missing its registration')
    admin = _linked_path(destination, link[8:])
    _safe(admin.parent == directory and admin.resolve(strict=True) == admin, 'wrong worktree administration directory')
    admin_info = _plain(admin, directory=True)
    back, shared, head = (_read(admin / name, 4096) for name in ('gitdir', 'commondir', 'HEAD'))
    _safe(_linked_path(admin, back).resolve(strict=True) == destination / '.git'
          and _linked_path(admin, shared).resolve(strict=True) == common, 'worktree registration changed')
    target = 'refs/heads/' + branch
    _safe(head == f'ref: {target}\n'.encode('ascii')
          and run(repo, 'symbolic-ref', '-q', '--no-recurse', target, conflict=True) is None
          and run(repo, 'rev-parse', '--verify', target) == tip, 'revision branch or HEAD changed')
    rows = run(repo, 'worktree', 'list', '--porcelain', '-z', binary=True).split(b'\0\0')
    expected = [b'worktree ' + os.fsencode(destination), f'HEAD {tip}'.encode('ascii'),
                f'branch {target}'.encode('ascii')]
    indexes = [row.split(b'\0') for row in rows if row.startswith(b'worktree ')]
    # Git spells Windows paths with forward slashes.
    matches = [row for row in indexes
               if Path(os.fsdecode(row[0][9:])) == destination or expected[2] in row]
    _safe(len(matches) == 1 and matches[0][1:] == expected[1:]
          and Path(os.fsdecode(matches[0][0][9:])) == destination, 'revision checkout registration differs')
    return admin, (_stamp(tree_info), _stamp(admin_info), link, back, shared, head, rows)


def _path(raw):
    name = raw.decode('utf-8')
    _safe(not any(char in name for char in '\\:\r\n\t')
          and all(part and part not in ('.', '..') and not part.endswith(('.', ' '))
                  and part.casefold() not in ('.git', '.gitattributes', '.gitmodules')
                  for part in name.split('/')), 'unsupported revision path or attributes')
    _safe(not any(Path(part).is_reserved() for part in name.split('/')), 'reserved revision path')
    return name


def _entries(raw, length, *, index=False):
    entries, conflicts = {}, False
    objects = set()
    for row in raw.split(b'\0')[:-1]:
        header, name = row.split(b'\t', 1)
        fields = header.decode('ascii').split(' ')
        if index:
            flag, mode, oid, stage = fields
            _safe(flag in ('H', 'M') and stage in ('0', '1', '2', '3'), 'unsupported revision index flags')
            conflicts |= stage != '0'
            kind = 'blob'
        else:
            mode, kind, oid = fields
            stage = '0'
        _safe(len(oid) == length and re.fullmatch('[0-9a-f]+', oid) and int(oid, 16), 'invalid revision object')
        name = _path(name)
        if not index and kind == 'tree':
            _safe(mode == '040000', 'invalid revision subtree')
        else:
            _safe(kind == 'blob' and mode in _FILE_MODES, 'unsupported revision file mode')
            key = name if stage == '0' else (name, stage)
            _safe(key not in entries and len(entries) < _MAX_FILES, 'invalid revision entry set')
            entries[key] = (mode, oid)
        objects.add(oid)
    return entries, conflicts, objects


def _files(destination, length):
    files, directories = {}, set()
    size_left = _MAX_BYTES
    pending = [destination]
    while pending:
        directory = pending.pop()
        _plain(directory, directory=True)
        with os.scandir(directory) as children:
            for entry in children:
                path = Path(entry.path)
                if path == destination / '.git':
                    continue
                name = _path(path.relative_to(destination).as_posix().encode('utf-8'))
                _safe(len(files) + len(directories) < _MAX_FILES, 'too many revision files')
                if entry.is_dir(follow_symlinks=False):
                    directories.add(name)
                    pending.append(path)
                    continue
                data = _read(path, size_left)
                size_left -= len(data)
                oid = hashlib.new('sha1' if length == 40 else 'sha256',
                                  f'blob {len(data)}\0'.encode('ascii') + data).hexdigest()
                mode = None if os.name == 'nt' else ('100755' if _plain(path).st_mode & stat.S_IXUSR else '100644')
                files[name] = (mode, oid)
    return directories, files


def _snapshot(run, repo, destination, branch, tip):
    admin, identity = _layout(run, repo, destination, branch, tip)
    index = _read(admin / 'index', _MAX_BYTES)
    location = (f'--git-dir={admin}', f'--work-tree={destination}')
    rows = run(repo, *location, 'ls-files', '-v', '--stage', '-z', binary=True)
    entries, conflicts, _ = _entries(rows, len(tip), index=True)
    if not conflicts:
        diff = ('diff-index', '--cached', '--raw', '-z', '--no-abbrev', '--no-renames',
                '--no-ext-diff', '--no-textconv')
        visible = run(repo, *location, *diff, '--ita-visible-in-index', tip, '--', binary=True)
        hidden = run(repo, *location, *diff, '--ita-invisible-in-index', tip, '--', binary=True)
        _safe(visible == hidden, 'revision index contains intent-to-add entries')
    directories, files = _files(destination, len(tip))
    _safe(_read(admin / 'index', _MAX_BYTES) == index, 'revision index changed while reading')
    return admin, identity, index, entries, conflicts, directories, files


def _no_local_conversion(run, common, admin):
    config = _read(common / 'config', 64 * 1024)
    names = run(common.parent, 'config', '--no-includes', '--file', '-', '--name-only',
                '--null', '--list', data=config, binary=True).lower().split(b'\0')
    _safe(not any(name.startswith((b'include.', b'includeif.', b'filter.'))
                  or name in (b'core.attributesfile', b'extensions.worktreeconfig', b'core.sparsecheckout')
                  for name in names), 'unsupported revision Git configuration')
    _safe(not any(os.path.lexists(path) for path in (
        common / 'info/attributes', common / 'objects/info/alternates', admin / 'info/attributes',
        admin / 'index.lock', admin / 'HEAD.lock', admin / 'MERGE_HEAD', admin / 'rebase-merge',
        admin / 'rebase-apply', admin / 'sequencer', admin / 'CHERRY_PICK_HEAD', admin / 'REVERT_HEAD',
    )), 'unsupported revision Git metadata')
    return config


def _scratch_parent(repo, rows):
    registered = {repo}
    for row in rows:
        if row.startswith(b'worktree '):
            path = Path(os.fsdecode(row.split(b'\0', 1)[0][9:]))
            _safe(path.is_absolute(), 'invalid registered worktree path')
            registered.add(path.resolve(strict=True))
    for value in (os.environ.get('TMPDIR'), os.environ.get('TEMP'), os.environ.get('TMP'), '/tmp' if os.name != 'nt' else None):
        if not value:
            continue
        candidate = Path(value)
        if not candidate.is_absolute():
            continue
        try:
            if (candidate.resolve(strict=True) != candidate
                    or any(candidate.is_relative_to(path) for path in registered)):
                continue
            for path in (candidate, *candidate.parents):
                _plain(path, directory=True)
            return candidate
        except (OSError, ValueError):
            continue
    raise ValueError('no independent directory for revision inspection')


def _expected(run, repo, base, head, tip, scratch_parent):
    kind = 'sha1' if len(tip) == 40 else 'sha256'
    objects = {base, head, tip}
    for commit in (base, head, tip):
        tree = run(repo, 'rev-parse', '--verify', commit + '^{tree}')
        _, _, children = _entries(run(repo, 'ls-tree', '-r', '-t', '-z', tree, binary=True), len(tip))
        objects.update(children)
        objects.add(tree)
    names = ('\n'.join(sorted(objects)) + '\n').encode('ascii')
    lengths = run(repo, 'cat-file', '--batch-check=%(objectsize)', data=names).splitlines()
    _safe(len(lengths) == len(objects) and all(item.isdecimal() for item in lengths)
          and sum(map(int, lengths)) <= _MAX_BYTES, 'oversized or incomplete revision object set')
    pack = run(repo, 'pack-objects', '--stdout', '--no-reuse-delta', '--no-reuse-object', data=names, binary=True)

    with tempfile.TemporaryDirectory(prefix='workflow-revision-scan-', dir=scratch_parent) as tmp:
        scratch = Path(tmp).resolve(strict=True)
        run(scratch, 'init', '--quiet', '--template=', f'--object-format={kind}')
        run(scratch, 'index-pack', '--stdin', data=pack)
        run(scratch, 'read-tree', tip)
        before, _, _ = _entries(run(scratch, 'ls-files', '-v', '--stage', '-z', binary=True), len(tip), index=True)
        run(scratch, 'checkout-index', '--all', '-u')
        patch = run(scratch, 'diff', '--no-ext-diff', '--no-textconv', '--binary', base, head, binary=True)
        _safe(patch, 'empty revision patch')
        _safe(run(scratch, 'apply', '--3way', '--index', '-', data=patch, conflict=True) is not None,
              'cannot prove a clean expected application')
        after, conflicts, _ = _entries(run(scratch, 'ls-files', '-v', '--stage', '-z', binary=True), len(tip), index=True)
        _safe(not conflicts and before != after, 'empty or unresolved expected revision')
        return before, after


def _matches(entries, actual, directories):
    if entries.keys() != actual.keys():
        return False
    parents = {str(parent).replace('\\', '/') for name in entries
               for parent in Path(name).parents if str(parent) != '.'}
    return directories == parents and all(actual[name][1] == oid and actual[name][0] in (None, mode)
                                          for name, (mode, oid) in entries.items())


def _blobs_present(run, repo, entries):
    oids = sorted({oid for _, oid in entries.values()})
    if oids:
        query = ('\n'.join(oids) + '\n').encode('ascii')
        found = run(repo, 'cat-file', '--batch-check=%(objectname) %(objecttype)', data=query).splitlines()
        return found == [f'{oid} blob' for oid in oids]
    return True


def classify(git, repo, destination, branch, base, head, tip):
    def run(root, *args, **kwargs):
        return git(root, *args, isolated=True, **kwargs)

    # An initially wrong checkout is a bad input, rather than evidence about this revision.
    try:
        _layout(run, repo, destination, branch, tip)
    except (OSError, subprocess.SubprocessError):
        raise ValueError('unknown revision checkout') from None
    try:
        before = _snapshot(run, repo, destination, branch, tip)
        admin, identity, _, index, conflicts, directories, files = before
        if conflicts:
            state = 'conflict'
        else:
            config = _no_local_conversion(run, repo / '.git', admin)
            baseline, staged = _expected(run, repo, base, head, tip, _scratch_parent(repo, identity[-1]))
            state = 'preserve'
            if index == baseline and _matches(index, files, directories):
                state = 'baseline'
            if index == staged and _matches(index, files, directories) and _blobs_present(run, repo, index):
                state = 'staged'
            _safe(_no_local_conversion(run, repo / '.git', admin) == config, 'revision configuration changed')
        return state if _snapshot(run, repo, destination, branch, tip) == before else 'preserve'
    except (OSError, ValueError, subprocess.SubprocessError):
        return 'preserve'
