"""Replay an ordered handoff log against the caller's current evidence."""

from dataclasses import dataclass, replace
from typing import Iterable


NEXT = {
    "waiting": "offer", "ready": "claim", "received": "land",
    "landed": "restore", "restored": "review", "observed": "accept",
    "review_hold": "repair",
}
TO = {
    "offer": "ready", "claim": "received", "land": "landed",
    "restore": "restored", "review": "observed", "accept": "accepted",
    "repair": "landed", "return": "review_hold",
}


def _require(condition, reason):
    if not condition:
        raise ValueError(reason)


def _text(value):
    return type(value) is str and bool(value.strip())


@dataclass(frozen=True)
class Item:
    key: str
    lane: str
    depends: tuple[str, ...] = ()


@dataclass(frozen=True)
class Event:
    key: str
    action: str
    actor: str
    receipt: str
    version: str | None = None


@dataclass(frozen=True)
class Status:
    key: str
    lane: str
    state: str = "waiting"
    version: str | None = None
    claim: str | None = None
    blocked_by: tuple[str, ...] = ()
    next_action: str | None = None


class Policy:
    """A fixed catalog in dependency order. Pass fresh verified events on each read."""

    def __init__(self, items: Iterable[Item], *, coordinator: str, owners: dict[str, str]):
        self._items = {}
        self._coordinator = coordinator
        self._owners = dict(owners)
        _require(_text(coordinator), "missing coordinator")
        for item in items:
            _require(_text(item.key) and item.key not in self._items, "missing or duplicate key")
            _require(_text(item.lane) and _text(self._owners.get(item.lane)), "missing owner")
            _require(type(item.depends) is tuple and all(d in self._items for d in item.depends)
                     and len(set(item.depends)) == len(item.depends), "invalid dependency order")
            self._items[item.key] = item

    def _apply(self, rows, event, versions):
        _require(event.key in rows and event.action in TO, "unknown key or action")
        row = rows[event.key]
        action = event.action
        _require(action == NEXT.get(row.state) or
                 (action == "return" and row.state in ("restored", "observed")), "wrong step")
        _require(all(rows[d].state == "accepted" for d in self._items[row.key].depends),
                 "predecessor has no signoff")
        if action == "review":
            _require(_text(event.actor) and event.actor != self._coordinator
                     and event.actor not in self._owners.values(), "reviewer is not independent")
        else:
            required = self._coordinator if action in ("offer", "accept") else self._owners[row.lane]
            _require(event.actor == required, "wrong role")
        if action in ("offer", "claim"):
            _require(event.version is None, "unexpected version")
            others = (r for r in rows.values() if r.lane == row.lane and r.key != row.key)
            if action == "offer":
                _require(not any(r.state == "ready" for r in others), "offer pending")
            else:
                _require(not any(r.claim and r.state != "accepted" for r in others), "lane busy")
        elif action in ("land", "repair"):
            _require(_text(event.version) and event.version not in versions, "new version required")
            versions.add(event.version)
        else:
            _require(event.version == row.version, "version mismatch")
        rows[row.key] = replace(row, state=TO[action], version=event.version,
                                claim=event.receipt if action == "claim" else row.claim)

    def plan(self, history: Iterable[Event], verified: Iterable[Event]) -> dict[str, Status]:
        """Replay structural checks first, then reconcile missing or revoked evidence."""
        valid = set(verified)
        rows = {k: Status(k, item.lane) for k, item in self._items.items()}
        versions = {k: set() for k in rows}
        receipts, invalid = set(), set()
        for event in history:
            _require(_text(event.receipt) and event.receipt not in receipts, "invalid receipt")
            receipts.add(event.receipt)
            _require(event.key in rows, "unknown key")
            self._apply(rows, event, versions[event.key])
            if event not in valid:
                invalid.add(event.key)

        # Never erase a successor's original receipt or version during reconciliation.
        for key, item in self._items.items():
            row = rows[key]
            blocked = tuple(d for d in item.depends if rows[d].state != "accepted")
            if key in invalid or (blocked and row.claim):
                row = replace(row, state="conflict")
            rows[key] = replace(row, blocked_by=blocked)

        occupied = {r.lane for r in rows.values() if r.state == "conflict"
                    or (r.claim and r.state != "accepted")}
        offered = {r.lane for r in rows.values() if r.state == "ready"}
        for key, row in rows.items():
            action = NEXT.get(row.state)
            if row.blocked_by or (action == "claim" and row.lane in occupied):
                continue
            if action == "offer":
                if row.lane in offered:
                    continue
                offered.add(row.lane)
            rows[key] = replace(row, next_action=action)
        return rows

    def append(self, history: Iterable[Event], event: Event, verified: Iterable[Event]) -> tuple[Event, ...]:
        """Return a proposed new history. The caller owns serialization and authority."""
        history, valid = tuple(history), set(verified)
        before = self.plan(history, valid)
        _require(event in valid and event.key in before, "unverified event")
        row = before[event.key]
        _require(event.action == row.next_action or
                 (event.action == "return" and row.state in ("restored", "observed")),
                 "action unavailable")
        proposed = (*history, event)
        self.plan(proposed, valid)
        return proposed
