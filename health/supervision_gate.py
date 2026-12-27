"""Pure checkpoint evaluation. A due result only asks for new independent checks."""
from datetime import datetime
from hashlib import sha256
import json
import re
from uuid import UUID

SCHEMA = "supervision-v1"
TTL = 60_000


def need(ok):
    if not ok:
        raise ValueError("reconcile")


def digest(raw):
    return sha256(raw).hexdigest()


def encode(value):
    return json.dumps(value,sort_keys=True,separators=(",",":"),allow_nan=False).encode()


def when(value):
    dt=datetime.fromisoformat(value)
    need(dt.utcoffset() is not None)
    return dt.timestamp()*1000


def observe(snapshot, *, owner, now_ms, config_sha256, acknowledged, pending,
            stopped, verified=False, stamp=None):
    """Check a trusted checkpoint and a complete, verified single-owner ledger.

    acknowledged is a list of completed event digests. pending is the one
    unacknowledged event digest, or None when verified empty. To repeat a
    check pass the original millisecond stamp and compare the entire result.
    Missing or inconsistent evidence requires reconciliation.
    """
    try:
        need(verified is True and type(stopped) is bool)
        need(type(owner) is str and UUID(owner).int and str(UUID(owner)) == owner)
        need(type(now_ms) is int and now_ms > 0)
        need(re.fullmatch("[0-9a-f]{64}", config_sha256))
        need(type(acknowledged) is list and len(set(acknowledged)) == len(acknowledged))
        need(all(re.fullmatch("[0-9a-f]{64}", event) for event in acknowledged))
        if pending is not None:
            need(re.fullmatch("[0-9a-f]{64}", pending) and pending not in acknowledged)
            return dict(action="reconcile", event=pending, target=owner)
        if stopped:
            return dict(action="stopped")
        need(snapshot["schema"] == SCHEMA and snapshot["owner_thread_id"] == owner)
        key = snapshot["checkpoint_id"]
        need(type(key) is str and key and key == key.strip())
        need(type(snapshot["monitoring_required"]) is bool)
        need(snapshot["state"] in ("running", "attention", "paused", "complete"))
        checked, due = when(snapshot["checked_at"]), when(snapshot["next_check_at"])
        need(checked <= now_ms)
        event = digest(encode([owner, key]))
        if event in acknowledged:
            return dict(action="already_acknowledged", event=event)
        if (not snapshot["monitoring_required"] or snapshot["state"] in ("paused", "complete")
                or due > now_ms):
            return dict(action="observe_only")
        stamp = now_ms if stamp is None else stamp
        need(type(stamp) is int and 0 <= now_ms - stamp <= TTL and max(checked, due) <= stamp)
        seq = len(acknowledged)
        pin = digest(encode(snapshot))
        probe = digest(encode([owner, event, pin, config_sha256, seq, stamp]))
        return dict(action="verify_native_idle", target=owner, event=event, seq=seq+1,
                    idle_probe=f"{stamp}.{probe}")
    except (TypeError, ValueError, KeyError, AttributeError, OSError, OverflowError, RecursionError):
        return dict(action="hold_and_reconcile")
