"""Preview and apply retention for a dedicated Workflow35 rollouts directory."""
import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import sys
import uuid

from verify_snapshot import decode, verify


STAGE = re.compile(r'(?:selfhost[0-9]+|s[0-9]+)\Z')
CUT = re.compile(r'cut-?[a-z0-9]+\Z')
SNAPSHOT = re.compile(r'backups/snapshot-([1-9][0-9]*)/(?:head|records)\Z')
LEDGER_COPY = re.compile(r'ledger/(?:active|identity|ledger-[1-9][0-9]*\.sqlite)\Z')
SHA = re.compile(r'[a-f0-9]{64}\Z')
JOURNAL = re.compile(r'\.retention-([a-f0-9]{64})\.json\Z')
FORMAT = 'workflow35-rollout-retention/v1'
BATCH = 24


class Refused(ValueError):
    pass


def need(condition, message):
    if not condition:
        raise Refused(message)


def progress(message):
    print(message, file=sys.stderr, flush=True)


def encoded(value):
    return (json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(',', ':')) + '\n').encode('utf-8')


def digest(data):
    return hashlib.sha256(data).hexdigest()


def checked(path, kind, missing=False):
    try:
        info = path.lstat()
    except FileNotFoundError:
        if missing:
            return None
        raise
    need(not stat.S_ISLNK(info.st_mode) and not getattr(info, 'st_file_attributes', 0)
         & stat.FILE_ATTRIBUTE_REPARSE_POINT, f'Reparse point: {path.name}')
    need(kind(info.st_mode), f'Unexpected filesystem object: {path.name}')
    return info


def safe_root(root):
    need(root.is_absolute() and root.name.casefold() == 'rollouts' and '..' not in root.parts,
         'Supply the absolute path of the dedicated rollouts directory')
    for ancestor in (*reversed(root.parents), root):
        checked(ancestor, stat.S_ISDIR)
    return root


def read_file(path):
    checked(path, stat.S_ISREG)
    return path.read_bytes()


def decode_manifest(data):
    return decode(data.decode('utf-8-sig'))


def file_digest(path):
    before = checked(path, stat.S_ISREG)
    with path.open('rb') as stream:
        opened = os.fstat(stream.fileno())
        need(same_file(before, opened), f'File changed during open: {path.name}')
        result = hashlib.file_digest(stream, 'sha256').hexdigest()
        need(same_file(opened, os.fstat(stream.fileno())), f'File changed during hashing: {path.name}')
    need(same_file(before, checked(path, stat.S_ISREG)), f'File changed during hashing: {path.name}')
    return result


def same_file(left, right):
    return (left.st_dev, left.st_ino, left.st_size, left.st_mtime_ns) == (
        right.st_dev, right.st_ino, right.st_size, right.st_mtime_ns)


def relative(raw):
    need(isinstance(raw, str), 'Invalid relative path')
    parts = raw.replace('\\', '/').split('/')
    for part in parts:
        need(part and part not in {'.', '..'} and not part.endswith((' ', '.'))
             and not any(c in ':*?"<>|' or ord(c) < 32 for c in part), 'Invalid relative path')
        prefix = part.split('.')[0].upper()
        need(prefix not in {'CON', 'PRN', 'AUX', 'NUL'} and not re.fullmatch(r'(?:COM|LPT)[0-9¹²³]', prefix),
             'Reserved Windows path')
    return '/'.join(parts)


def file_map(value):
    need(isinstance(value, dict), 'Invalid file manifest')
    result = {}
    names = set()
    for key, sha in value.items():
        name = relative(key)
        need(name.casefold() not in names and isinstance(sha, str) and SHA.fullmatch(sha.lower()),
             'Duplicate path or invalid file digest')
        result[name] = sha.lower()
        names.add(name.casefold())
    return result


def checked_path(root, name, kind, missing=False):
    parts = relative(name).split('/')
    parent = root
    for part in parts[:-1]:
        parent = parent / part
        if checked(parent, stat.S_ISDIR, missing) is None:
            return None
    path = parent / parts[-1]
    return path if checked(path, kind, missing) is not None else None


def physical_files(directory):
    checked(directory, stat.S_ISDIR)
    stack = [directory]
    while stack:
        parent = stack.pop()
        checked(parent, stat.S_ISDIR)
        for path in sorted(parent.iterdir()):
            info = checked(path, lambda mode: stat.S_ISDIR(mode) or stat.S_ISREG(mode))
            if stat.S_ISDIR(info.st_mode):
                stack.append(path)
            else:
                yield path.relative_to(directory).as_posix(), path


def read_cut(root, name, ignored, verified=None):
    cut = checked_path(root, name, stat.S_ISDIR)
    live = checked_path(cut, 'live', stat.S_ISDIR)
    raw_files = read_file(cut / 'files.json')
    raw_cold = read_file(cut / 'cold.json')
    original = file_map(decode_manifest(raw_files))
    cold = decode_manifest(raw_cold)
    revision = cold.get('revision')
    need(type(revision) is int and 0 < revision < 2**64 and cold.get('ok') is True
         and cold.get('offline_tip_checked') is True and type(cold.get('paused')) is bool
         and cold.get('pending') is False, f'No clean cold verification: {name}')
    prior_path = cut / 'prior-backups.json'
    prior_bytes = read_file(prior_path) if checked(prior_path, stat.S_ISREG, True) else None
    prior = file_map(decode_manifest(prior_bytes)['files']) if prior_bytes is not None else {}
    progress(f'{"Hashing" if verified is not None else "Inventorying"} {name} at revision {revision}')
    physical = {}
    sizes = {}
    for relative_name, path in physical_files(live):
        need(relative_name in original, f'Unmanifested file in {name}: {relative_name}')
        expected = original[relative_name]
        info = checked(path, stat.S_ISREG)
        if verified is not None:
            need(file_digest(path) == expected and same_file(info, checked(path, stat.S_ISREG)),
                 f'File digest mismatch or changed while verifying in {name}: {relative_name}')
            verified[f'{name}/live/{relative_name}'] = info
            if len(physical) % 32 == 31:
                progress(f'Hashed {len(physical) + 1} files in {name}')
        physical[relative_name] = expected
        sizes[relative_name] = info.st_size
    for relative_name, sha in original.items():
        own_snapshot = relative_name.startswith(f'backups/snapshot-{revision}/')
        exempt = relative_name.startswith('backups/') and not own_snapshot and prior.get(relative_name) == sha
        removed = ignored.get(f'{name}/live/{relative_name}') == sha
        need(relative_name in physical or exempt or removed,
             f'Manifested local file missing in {name}: {relative_name}')
    cut_meta = {'name': name, 'revision': revision, 'files_sha256': digest(raw_files),
                'cold_sha256': digest(raw_cold), 'prior_sha256': digest(prior_bytes) if prior_bytes else None}
    return cut_meta, physical, original, cold, sizes


def ledger_requirements(root, meta, physical):
    revision = meta['revision']
    live = checked_path(root, meta['name'] + '/live', stat.S_ISDIR)
    active = decode(read_file(checked_path(live, 'ledger/active', stat.S_ISREG)))
    identity = decode(read_file(checked_path(live, 'ledger/identity', stat.S_ISREG)))
    generation = active.get('generation')
    head = active['head']
    need(type(generation) is int and generation > 0 and 'pending' in active and active['pending'] is None
         and head.get('revision') == revision and identity.get('project') == 'workflow-35'
         and type(identity.get('lineage')) is list and len(identity['lineage']) == 16
         and all(type(byte) is int and 0 <= byte < 256 for byte in identity['lineage'])
         and identity['lineage'] == head.get('lineage'), f'Ledger identity or head mismatch: {meta["name"]}')
    db = f'ledger/ledger-{generation}.sqlite'
    need(all(db + suffix not in physical for suffix in ('-wal', '-shm', '-journal')),
         f'Current ledger has SQLite sidecars: {meta["name"]}')
    ledger = ['ledger/active', 'ledger/identity', db]
    required = [*ledger, 'config.json', f'backups/snapshot-{revision}/head', f'backups/snapshot-{revision}/records']
    need(all(name in physical for name in required), f'Current recovery files missing: {meta["name"]}')
    head_bytes = read_file(checked_path(live, required[-2], stat.S_ISREG))
    need(digest(head_bytes) == physical[required[-2]], f'Snapshot head digest mismatch: {meta["name"]}')
    snapshot_head = decode(head_bytes)
    need(encoded(snapshot_head) == encoded(head), f'Active and snapshot head differ: {meta["name"]}')
    with checked_path(live, db, stat.S_ISREG).open('rb') as stream:
        need(stream.read(16) == b'SQLite format 3\0', f'Invalid SQLite file: {meta["name"]}')
    return live, ledger, required, bytes(identity['lineage']).hex()


def known_journals(root, proofs=None):
    completed = {}
    active = None
    for path in sorted(root.iterdir()):
        match = JOURNAL.fullmatch(path.name)
        if not match:
            continue
        document = decode(read_file(path))
        manifest = document['manifest']
        need(digest(encoded(manifest)) == match[1] and manifest.get('format') == FORMAT,
             'Invalid saved retention plan')
        count = document.get('prepared')
        files = manifest['delete']
        need(type(count) is int and 0 <= count <= len(files) and type(document.get('complete')) is bool,
             'Invalid saved retention progress')
        if proofs is not None:
            for row in manifest['keep']:
                name = row['cut']
                proof = document['proofs'][name]
                need(SHA.fullmatch(proof) and proofs.setdefault(name, proof) == proof,
                     'Conflicting independent verification receipts')
        if document['complete']:
            need(count == len(files), 'Incomplete saved retention progress')
            completed.update((entry['path'], entry['sha256']) for entry in files)
        else:
            need(active is None, 'Multiple unfinished retention plans')
            active = (match[1], document)
    return completed, active


def cut_names(root):
    for stage in sorted(root.iterdir()):
        if not STAGE.fullmatch(stage.name):
            continue
        checked(stage, stat.S_ISDIR)
        for cut in sorted(stage.iterdir()):
            if not CUT.fullmatch(cut.name):
                continue
            checked(cut, stat.S_ISDIR)
            if (checked(cut / 'files.json', stat.S_ISREG, True)
                    and checked(cut / 'cold.json', stat.S_ISREG, True)
                    and checked_path(cut, 'live/ledger/active', stat.S_ISREG, True)):
                yield f'{stage.name}/{cut.name}'


def make_plan(root, completed, verified=None):
    cuts = sorted((read_cut(root, name, completed, verified) for name in cut_names(root)),
                  key=lambda cut: (-cut[0]['revision'], cut[0]['name']))
    need(len(cuts) >= 2, 'Two completed cold copies are required')
    need(cuts[0][0]['revision'] != cuts[1][0]['revision'], 'Duplicate newest cold watermark')
    kept, deletions = [], []
    lineage = None
    for index, (meta, physical, _, cold, sizes) in enumerate(cuts):
        name, revision = meta['name'], meta['revision']
        _, ledger, required, current_lineage = ledger_requirements(root, meta, physical)
        need(lineage is None or lineage == current_lineage, f'Different ledger lineage: {name}')
        lineage = current_lineage
        snapshot = f'backups/snapshot-{revision}/'
        fingerprint = digest(bytes.fromhex(physical[snapshot + 'head']) + bytes.fromhex(physical[snapshot + 'records']))
        need(cold.get('snapshot_sha256') == fingerprint, f'Cold snapshot fingerprint mismatch: {name}')
        for key in physical:
            if match := SNAPSHOT.fullmatch(key):
                prefix = key.rsplit('/', 1)[0]
                need(int(match[1]) <= revision and all(f'{prefix}/{leaf}' in physical for leaf in ('head', 'records')),
                     f'Unpaired or future snapshot in {name}: {key}')
        if index < 2:
            kept.append({'cut': name, 'revision': revision, 'snapshot_sha256': fingerprint,
                         'files': {key: physical[key] for key in required}})
        else:
            need(revision < kept[-1]['revision'], 'A cold copy ties the retention cutoff revision')
        expired = [key for key in physical if (match := SNAPSHOT.fullmatch(key))
                   and (int(match[1]) < revision or (index >= 2 and int(match[1]) == revision))]
        if index >= 2:
            expired.extend(reversed(ledger))  # Active is removed after the other ledger objects.
        deletions.extend({'path': f'{name}/live/{key}', 'sha256': physical[key], 'bytes': sizes[key]} for key in expired)
    return {'format': FORMAT, 'keep': kept, 'cuts': [cut[0] for cut in cuts], 'delete': deletions}


def atomic_save(path, value):
    temporary = path.with_name('.retention-write-' + uuid.uuid4().hex)
    with temporary.open('xb') as stream:
        stream.write(encoded(value))
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(temporary, path)
    if os.name != 'nt':
        descriptor = os.open(path.parent, os.O_RDONLY)
        try:
            os.fsync(descriptor)
        finally:
            os.close(descriptor)


@contextmanager
def exclusive(root):
    path = root / '.rollout-retention.lock'
    checked(path, stat.S_ISREG, True)
    with path.open('a+b') as stream:
        stream.seek(0)
        if os.name == 'nt':
            import msvcrt
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def require_prefixes(root, manifest, prefixes):
    # Includes the active heads of expired cuts and each historical pair to
    # remove. During resume deleted files are still bound by the saved plan.
    for meta in manifest['cuts']:
        name, revision = meta['name'], meta['revision']
        cut = checked_path(root, name, stat.S_ISDIR)
        data = read_file(cut / 'files.json')
        need(digest(data) == meta['files_sha256'], f'Original manifest changed: {name}')
        files = file_map(decode_manifest(data))
        for leaf in ('head', 'records'):
            need(files[f'backups/snapshot-{revision}/{leaf}'] == prefixes[str(revision)][leaf],
                 f'Cold copy diverges from current history: {name}')
    for entry in manifest['delete']:
        local = entry['path'].split('/live/', 1)[1]
        if match := SNAPSHOT.fullmatch(local):
            need(entry['sha256'] == prefixes[match[1]][local.rsplit('/', 1)[1]],
                 f'Historical snapshot diverges from current history: {entry["path"]}')


def restore_manifests(root, manifest, proofs):
    checked_copies = []
    receipts = {}
    for index, item in enumerate(manifest['keep']):
        cut = checked_path(root, item['cut'], stat.S_ISDIR)
        path = cut / 'retention.json'
        document = {'format': FORMAT, **item, 'archives': 'only current watermark required',
                    'prior_backups_required': False, 'offline_tip_checked': True}
        prior = read_file(path) if checked(path, stat.S_ISREG, True) else None
        if prior is not None and item['cut'] in proofs:
            need(digest(prior) == proofs[item['cut']], 'Independent verification receipt changed')
            cached = decode(prior)
            if 'prefixes' in cached:
                document['prefixes'] = cached['prefixes']
            need(prior == encoded(document), 'Existing retention.json differs; retain the original')
        else:
            progress(f'Verifying independent recovery for {item["cut"]} at revision {item["revision"]}')
            live = checked_path(cut, 'live', stat.S_ISDIR)
            requested = range(1, item['revision'] + 1) if index == 0 else ()
            result = verify(live, item['revision'], None, True, prefix_revisions=requested)
            recorded = decode_manifest(read_file(cut / 'cold.json'))
            need(result['ok'] is True and result['offline_tip_checked'] is True
                 and type(result['paused']) is bool and result['paused'] is recorded.get('paused')
                 and result['pending'] is False and result['snapshot_sha256'] == item['snapshot_sha256'],
                 f'Independent recovery failed: {item["cut"]}')
            if index == 0:
                document['prefixes'] = result['prefixes']
            if prior is None:
                checked_copies.append((path, document))
            else:
                need(prior == encoded(document), 'Existing retention.json differs; retain the original')
        if index == 0:
            require_prefixes(root, manifest, document['prefixes'])
        receipts[item['cut']] = digest(encoded(document))
    for path, document in checked_copies:
        need(checked(path, stat.S_ISREG, True) is None, 'New retention.json appeared; retain the original')
        atomic_save(path, document)
        need(read_file(path) == encoded(document), 'Recovery manifest write verification failed')
    return receipts


def recheck_resume(root, manifest, completed, prepared, verified):
    authorized_missing = {**completed, **{entry['path']: entry['sha256'] for entry in manifest['delete'][:prepared]}}
    kept = {row['cut']: row for row in manifest['keep']}
    names = {row['name'] for row in manifest['cuts']}
    need(not (set(cut_names(root)) - names), 'New completed cut appeared during retention')
    boundary = min(row['revision'] for row in kept.values())
    verified_deletions = 0
    for meta in manifest['cuts']:
        actual, physical, original, _, sizes = read_cut(root, meta['name'], authorized_missing, verified)
        need(actual == meta, f'Original manifest changed: {meta["name"]}')
        prefix = meta['name'] + '/live/'
        for entry in manifest['delete']:
            if entry['path'].startswith(prefix):
                name = entry['path'][len(prefix):]
                snapshot = SNAPSHOT.fullmatch(name)
                old_cut = meta['revision'] < boundary and meta['name'] not in kept
                eligible = (snapshot and (int(snapshot[1]) < meta['revision']
                            or (old_cut and int(snapshot[1]) == meta['revision']))) or (old_cut and LEDGER_COPY.fullmatch(name))
                need(eligible and original.get(name) == entry['sha256']
                     and (name not in sizes or sizes[name] == entry['bytes']), 'Deletion proof changed')
                verified_deletions += 1
        if meta['name'] in kept:
            retention = kept[meta['name']]
            _, _, required, _ = ledger_requirements(root, meta, physical)
            need({key: physical[key] for key in required} == retention['files'], 'Kept recovery files changed')
    need(verified_deletions == len(manifest['delete']), 'Saved plan points outside its verified cuts')


def remove_file(root, entry, verified, allow_absent):
    name = entry['path']
    path = checked_path(root, name, stat.S_ISREG, allow_absent)
    if path is None:
        return
    before = verified.get(name)
    need(before is not None and before.st_size == entry['bytes'] and same_file(before, checked(path, stat.S_ISREG)),
         f'File changed after verification: {name}')
    path.unlink()


def unchanged_recovery(root, manifest, verified):
    safe_root(root)
    for item in manifest['keep']:
        for name in item['files']:
            relative_name = f'{item["cut"]}/live/{name}'
            path = checked_path(root, relative_name, stat.S_ISREG)
            need(relative_name in verified and same_file(verified[relative_name], checked(path, stat.S_ISREG)),
                 f'Kept recovery file changed after verification: {relative_name}')


def remove_empty(root, entries):
    directories = {entry['path'].rsplit('/', 1)[0] for entry in entries}
    for name in sorted(directories):
        path = checked_path(root, name, stat.S_ISDIR, True)
        if path is not None and not any(path.iterdir()):
            path.rmdir()


def apply_plan(root, approved, verify_only=False):
    with exclusive(root):
        proofs = {}
        completed, active = known_journals(root, proofs)
        verified = {}
        if active is not None:
            need(not verify_only, 'Resume the unfinished retention plan using its original digest')
            sha, journal = active
            need(approved == sha, 'Resume the unfinished retention plan using its original digest')
            manifest, prepared = journal['manifest'], journal['prepared']
            recheck_resume(root, manifest, completed, prepared, verified)
        else:
            existing = root / f'.retention-{approved}.json'
            if checked(existing, stat.S_ISREG, True):
                return {'ok': True, 'plan_sha256': approved, 'already_complete': True}
            manifest = make_plan(root, completed)
            need(digest(encoded(manifest)) == approved, 'Approved digest does not match the current preview')
            receipt = root / f'.retention-verification-{approved}.json'
            cached = checked(receipt, stat.S_ISREG, True)
            if cached:
                saved = decode(read_file(receipt))
                need(saved.get('format') == FORMAT and saved.get('plan_sha256') == approved,
                     'Incorrect verification receipt')
                for cut in manifest['keep']:
                    name = cut['cut']
                    proof = saved['proofs'][name]
                    need(SHA.fullmatch(proof) and proofs.setdefault(name, proof) == proof,
                         'Conflicting verification receipt')
            if verify_only:
                # This pass checks the two complete snapshots and their trusted
                # prefixes only. Apply always hashes every physical file again.
                result = {'format': FORMAT, 'plan_sha256': approved,
                          'proofs': restore_manifests(root, manifest, proofs)}
                if cached is None:
                    atomic_save(receipt, result)
                need(read_file(receipt) == encoded(result), 'Verification receipt differs')
                return {'ok': True, 'verified_only': True, 'removed_files': 0, **result}
            need(make_plan(root, completed, verified) == manifest, 'Physical inventory changed after preview')
            prepared = 0
            journal = {'manifest': manifest, 'prepared': prepared, 'complete': False}
        journal_path = root / f'.retention-{approved}.json'
        journal['proofs'] = restore_manifests(root, manifest, proofs)
        files = manifest['delete']
        for start in range(0, len(files), BATCH):
            unchanged_recovery(root, manifest, verified)
            stop = min(start + BATCH, len(files))
            journal['prepared'] = max(stop, prepared)
            atomic_save(journal_path, journal)
            progress(f'Applying files {start + 1}-{stop} of {len(files)}')
            for index in range(start, stop):
                remove_file(root, files[index], verified, index < prepared)
        remove_empty(root, files)
        journal['complete'] = True
        atomic_save(journal_path, journal)
        return {'ok': True, 'plan_sha256': approved, 'preserved': manifest['keep'], 'removed_files': len(files)}


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', required=True, type=Path, help='absolute path to dedicated rollouts directory')
    parser.add_argument('--keep', type=int, choices=[2], default=2)
    method = parser.add_mutually_exclusive_group()
    method.add_argument('--apply', metavar='PLAN_SHA256', help='apply only this exact preview digest')
    method.add_argument('--verify-keep', metavar='PLAN_SHA256',
                        help='verify the two recovery snapshots and cache the evidence without deleting files')
    args = parser.parse_args(argv)
    try:
        root = safe_root(args.root)
        if args.apply is not None or args.verify_keep is not None:
            approved = args.apply if args.apply is not None else args.verify_keep
            need(SHA.fullmatch(approved), 'Invalid approved plan digest')
            result = apply_plan(root, approved, verify_only=args.verify_keep is not None)
        else:
            completed, active = known_journals(root)
            if active is None:
                manifest = make_plan(root, completed)
                approved = digest(encoded(manifest))
            else:
                approved, journal = active
                manifest = journal['manifest']
            result = {'ok': True, 'dry_run': True, 'resume': active is not None,
                      'plan_sha256': approved, 'delete_bytes': sum(entry['bytes'] for entry in manifest['delete']),
                      'manifest': manifest}
    except (OSError, ValueError, LookupError, TypeError, AttributeError, OverflowError, RecursionError) as exc:
        reason = str(exc) if isinstance(exc, Refused) else 'Unreadable or invalid cold-copy data or retention lock'
        print(json.dumps({'ok': False, 'reason': reason}), file=sys.stderr)
        return 1
    print(json.dumps(result, ensure_ascii=True))
    return 0


if __name__ == '__main__':
    sys.exit(main())
