"""Probe the review connection and the selected task's evidence directory."""
import errno
import os
from pathlib import Path
import secrets
import sqlite3
import tempfile

from . import storage
from .schema import Rejected, require, validate


def state_failure(exc) -> Rejected:
    """Classify even extended SQLite results without exposing exception text."""
    code = getattr(exc, 'sqlite_errorcode', 0) & 0xff
    err = getattr(exc, 'errno', None)
    if (code in (sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED) or err == errno.EBUSY
            or getattr(exc, 'winerror', None) in (32, 33)):
        return Rejected('REVIEW_STATE_BUSY',
                        'Wait for the project database lock to clear before retrying review.')
    if (code in (sqlite3.SQLITE_READONLY, sqlite3.SQLITE_PERM, sqlite3.SQLITE_AUTH)
            or isinstance(exc, PermissionError) or err == errno.EROFS):
        return Rejected('REVIEW_STATE_READONLY',
                        'Check review access to the database and journal files in state/.')
    if code == sqlite3.SQLITE_FULL or err == errno.ENOSPC:
        return Rejected('REVIEW_STATE_FULL',
                        'Check available space and database size limits before retrying review.')
    return Rejected('REVIEW_STATE_UNAVAILABLE',
                    'Check project state, database integrity and storage before retrying review.')


def _probe_receipts(db):
    require(db.in_transaction, 'REVIEW_STATE_UNAVAILABLE',
            'Start the review transaction before checking writes.')
    db.execute('SAVEPOINT km_review_probe')
    try:
        # Leading dot puts the random probe outside the client request ID space.
        key = '.review-' + secrets.token_hex(16)
        result = db.execute('INSERT INTO main.receipts(request_id, fingerprint, response) '
                            'VALUES (?, ?, ?)', (key, '0' * 64, '{}'))
        require(result.rowcount == 1, 'REVIEW_STATE_UNAVAILABLE',
                'Check the project receipts table before retrying review.')
    finally:
        # A failed write can already have rolled back the entire transaction.
        if db.in_transaction:
            db.execute('ROLLBACK TO km_review_probe')
            db.execute('RELEASE km_review_probe')


def check_writable(db, root: Path, task_id: str) -> None:
    """Run after identity and candidate checks, inside the caller's transaction."""
    validate('km_review_packet', {'task_id': task_id})
    try:
        _probe_receipts(db)
    except (sqlite3.Error, OSError) as exc:
        raise state_failure(exc) from None

    directory = root / 'evidence' / task_id
    try:
        for parent in (root, directory.parent, directory):
            storage.guard(parent, directory=True)
        # Exclusive creation, with delete-on-close on Windows even on write failure.
        with tempfile.NamedTemporaryFile(dir=directory, prefix='.review-', suffix='.tmp') as probe:
            storage.guard(Path(probe.name))
            probe.write(b'review')
            probe.flush()
            os.fsync(probe.fileno())
    except OSError:
        raise Rejected('REVIEW_EVIDENCE_WRITE',
                       'Check free space and access to create, write and remove files '
                       'in this task\'s evidence directory.') from None
