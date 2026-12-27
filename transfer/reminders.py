"""Pure scheduling decisions. The caller stores the watch before using a hint."""

from dataclasses import dataclass, replace
from hashlib import sha256
import json

from .policy import Status, _require, _text


@dataclass(frozen=True)
class Watch:
    key: str
    lane: str
    claim: str
    at: int
    since: int | None = None
    basis: str | None = None
    version: str | None = None
    interval: int | None = None
    notified: bool = False
    pending: bool = False


def observe(previous: Watch | None, row: Status, *, now: int, interval: int,
            basis: str | None, scheduled: bool, idle: bool, pending: bool,
            stopped: bool, channel_ok: bool) -> tuple[Watch | None, str | None]:
    """Return a checkpoint and optional deduplication key. All times are seconds."""
    _require(type(now) is int and now >= 0 and type(interval) is int and interval > 0,
             "invalid clock or interval")
    _require(all(type(flag) is bool for flag in (scheduled, idle, pending, stopped, channel_ok)),
             "missing observation")
    if previous is not None:
        _require((previous.key, previous.lane, previous.claim) == (row.key, row.lane, row.claim)
                 and type(previous.at) is int and 0 <= previous.at <= now
                 and (previous.since is None or type(previous.since) is int
                      and 0 <= previous.since <= previous.at and _text(previous.basis)
                      and type(previous.interval) is int and previous.interval > 0)
                 and (previous.version is None or _text(previous.version))
                 and type(previous.pending) is bool and type(previous.notified) is bool,
                 "checkpoint mismatch")
    if not scheduled or not row.claim:
        return previous, None
    watch = previous or Watch(row.key, row.lane, row.claim, now)
    watch = replace(watch, at=now, pending=watch.pending or pending)
    eligible = (idle and channel_ok and not stopped and not watch.pending
                and not watch.notified and _text(basis) and not row.blocked_by
                and ((row.state == "received" and row.version is None)
                     or (row.state == "landed" and _text(row.version))))
    if not eligible:
        return replace(watch, since=None), None
    if (watch.since is None or watch.basis != basis or watch.version != row.version
            or watch.interval != interval):
        return replace(watch, since=now, version=row.version, basis=basis, interval=interval), None
    if now - watch.since < 2 * interval:
        return watch, None
    token = json.dumps(["check_original", row.key, row.lane, row.claim], separators=(",", ":"))
    return replace(watch, notified=True), sha256(token.encode()).hexdigest()
