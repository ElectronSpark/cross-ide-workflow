"""Pure two-lane recovery planning over verified, ordinary incident snapshots.

Use advance(None, observations, now) only for a confirmed new ledger.
Observations must exclude any protected work and come from a trusted adapter.
No observation, authorization, durable reservation or release takes place here.
An unresolved commitment remains blocked until there is independent evidence.
"""
from copy import deepcopy
from hashlib import sha256
import json
import re

LANES = ("program", "content")
SCHEMA = "flow-recovery-v1"
BACKOFF = 900


def _need(ok):
    if not ok:
        raise ValueError("reconcile")


def _digest(data):
    return sha256(data).hexdigest()


def _seal(data):
    return _digest(json.dumps(data, sort_keys=True, allow_nan=False,
                              separators=(",", ":")).encode())


def _valid(lane, key):
    prefix = "P" if lane == "program" else "C"
    return bool(type(key) is str and re.fullmatch(prefix + "-[0-9]{3,6}", key)
                and key == key[:2] + f"{int(key[2:]):03d}" and int(key[2:]) > 0)


def _pin(value):
    return type(value) is str and re.fullmatch("[a-f0-9]{64}", value) is not None


def _check_state(state):
    _need(state["schema"] == SCHEMA and state["checksum"] == _seal(
        {k: v for k, v in state.items() if k != "checksum"}))


def _action(item):
    return dict(kind="release", **{k: item[k] for k in (
        "lane", "key", "block", "cause", "failure_sha256", "evidence_sha256", "test_sha256")})


def advance(previous, observations, now):
    """Pure. Preserve incomplete cases and intent tombstones across heartbeats."""
    _need(type(now) is int and now > 0)
    if previous is not None:
        _check_state(previous)
        _need(now >= previous["now"])
    previous = previous or dict(incidents={}, through={})
    rows = list(observations.values()) if type(observations) is dict else list(observations)
    _need(len(rows) == 2 and {r["lane"] for r in rows} == set(LANES))
    out = dict(schema=SCHEMA, now=now, through=dict(previous["through"]), incidents={},
               causes={}, actions=[], alerts=[])
    alerts, cases, groups = out["alerts"], out["incidents"], out["causes"]
    blocked = False
    first_fault = {}
    for row in sorted(rows, key=lambda r: r["lane"]):
        lane = row["lane"]
        if row["ok"] is not True or type(row["seq"]) is not int or row["seq"] < out["through"].get(lane, 0):
            alerts.append(dict(lane=lane, reason="snapshot_unknown"))
            blocked = True
            continue
        out["through"][lane] = row["seq"]
        _need(all(type(row[k]) is list for k in ("review_holds", "owner_pending", "incidents")))
        for field in ("review_holds", "owner_pending"):
            for key in row[field]:
                _need(_valid(lane, key))
                alerts.append(dict(lane=lane, key=key, reason=field))
                blocked = True
        for event in row["incidents"]:
            _need(type(event) is dict and not {"reserved_at", "phase", "since"}.intersection(event))
            item = deepcopy(event)
            if "cause" in item:
                _need(_pin(item["cause"]))
            if item["gate"] == "validated":
                _need("cause" in item and "release" not in item and
                      all(_pin(item[k]) for k in ("failure_sha256", "evidence_sha256", "test_sha256")))
            _need(item["lane"] == lane and _valid(lane, item["key"])
                  and type(item["block"]) is int and 0 < item["block"] <= row["seq"]
                  and type(item["blocked_at"]) is int and 0 < item["blocked_at"] <= now)
            name = f"{item['key']}-{item['block']}"
            _need(name not in cases)
            old = previous["incidents"].get(name, {})
            if any(k in old and old[k] != item.get(k) for k in
                   ("blocked_at", "failure_sha256", "cause", "release", "claim", "done", "adjacent")):
                item = dict(old, gate="evidence_changed")
            if old.get("reserved_at"):
                item.update(reserved_at=old["reserved_at"])
                if ("release" not in item or item.get("evidence_sha256") != old["evidence_sha256"]
                        or item.get("test_sha256") != old["test_sha256"]):
                    item = dict(old, gate="release_uncertain")
            if item["gate"] == "evidence_invalid" or "cause" not in item:
                blocked = True
            cases[name] = item
            if "cause" in item:
                fp = item["cause"]
                first_fault[fp] = min(first_fault.get(fp, now), item["blocked_at"])
            if "release" not in item and "cause" in item:
                group = groups.setdefault(item["cause"], dict(members=[], due=0))
                group["members"].append(name)
                group["due"] = max(group["due"], item.get("due", 0))
    for name, old in previous["incidents"].items():
        if name not in cases:
            cases[name] = dict(old, gate="observation_lost")
            blocked = True
    # Only a single verified technical cause can be live in the authoritative ledger.
    for fp, group in groups.items():
        group["due"] = max(group["due"], first_fault[fp] + BACKOFF)
        members = [cases[name] for name in group["members"]]
        receipts = {i.get("test_sha256") for i in members}
        if blocked or len(groups) != 1 or any(i["gate"] not in
                ("await_probe", "await_grant", "health_parent_required", "validated") for i in members):
            group["phase"] = "reconcile"
        elif now < group["due"]:
            group["phase"] = "backoff"
        elif all(i["gate"] == "await_probe" for i in members):
            group["phase"] = "await_probe"
        elif len(receipts) != 1 or not all(map(_pin, receipts)) or any(
                type(i.get("measured_at")) is not int or
                i.get("probe") != "passed" or i["measured_at"] <= i["blocked_at"]
                or not group["due"] <= i["measured_at"] <= now for i in members):
            group["phase"] = "reconcile"
        else:
            group.update(phase="verified", test_sha256=receipts.pop())
    waiting = {"backoff", "await_claim", "await_returns", "await_delivery", "await_adjacent"}
    for name, item in cases.items():
        old = previous["incidents"].get(name, {})
        phase = item["gate"]
        if "release" not in item and phase in ("validated", "await_probe", "await_grant", "health_parent_required"):
            group = groups[item["cause"]]
            if group["phase"] != "verified":
                phase = group["phase"]
            elif phase == "validated":
                out["actions"].append(_action(item))
                item["reserved_at"] = now
                phase = "release_reserved"
        item["phase"] = phase
        item["since"] = old["since"] if phase == old.get("phase") else now
        if phase in waiting and (phase == "backoff" or now - item["since"] < 2 * BACKOFF):
            continue
        if phase not in ("complete", "release_reserved"):
            alerts.append(dict(lane=item["lane"], key=item["key"], block=item["block"],
                               reason="stalled_" + phase if phase in waiting else phase))
    out["checksum"] = _seal(out)
    return out
