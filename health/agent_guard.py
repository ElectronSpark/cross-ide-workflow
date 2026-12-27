"""Read-only decision for one stable role and target.

Parent verifies the trigger and turn reservation, handback, permissions,
identity/parentage, eligibility and completeness of BOTH inventories before
setting reconciled=True. Join native status to its original assignment by ID.
Normalize only a verified, accepted receipt to state='received'. Historical
records must be reconciled to the current assignment per ID. Never infer a
vacancy from missing metadata. Names, wake times and counts are irrelevant.
"""
from typing import NamedTuple
from collections.abc import Mapping


class Decision(NamedTuple):
    action: str
    agent_id: str | None
    reason: str


def _valid(value):
    return isinstance(value, str) and bool(value) and value.strip() == value


def decide(role, target, basis, *, native, receipts, reconciled=False,
           changed_from=None):
    """Use stable IDs, not display labels. basis is a substantive checkpoint.

    Supply changed_from=previous_basis ONLY after verifying a real delta
    against the accepted checkpoint. A mere basis string change never suffices.
    A role or target collision needs explicit reconciliation by the parent.
    """
    if reconciled is not True or not all(map(_valid, (role, target, basis))):
        return Decision("hold", None, "unverified")
    matches = []
    for rows in (native, receipts):
        if not isinstance(rows, (list, tuple)):
            return Decision("hold", None, "inventory_missing")
        found = None
        seen = set()
        for row in rows:
            if not isinstance(row, Mapping) or not all(
                _valid(row.get(k)) for k in ("id", "role", "target")
            ):
                return Decision("hold", None, "identity_unknown")
            if row["id"] in seen:
                return Decision("hold", None, "duplicate_id")
            seen.add(row["id"])
            if role != row["role"] and target != row["target"]:
                continue
            if (row["role"], row["target"]) != (role, target) or found is not None:
                return Decision("hold", None, "assignment_conflict")
            found = row
        matches.append(found)

    live, receipt = matches
    if live is None:
        if receipt is not None or changed_from is not None:
            return Decision("hold", None, "original_missing")
        return Decision("spawn", None, "vacant")
    agent = live["id"]
    if live.get("state") != "completed":
        return Decision("hold", agent, "running_failed_or_unknown")
    old = live.get("basis")
    if not _valid(old):
        return Decision("hold", agent, "basis_unknown")
    if receipt is None:
        return Decision("collect", agent, "no_receipt")
    if (receipt["id"], receipt.get("basis")) != (agent, old):
        return Decision("hold", agent, "receipt_conflict")
    if receipt.get("state") == "pending":
        return Decision("collect", agent, "pending_receipt")
    if receipt.get("state") != "received":
        return Decision("hold", agent, "receipt_unverified")
    if old == basis:
        return Decision("reuse", agent, "already_received")
    if changed_from != old:
        return Decision("hold", agent, "delta_unverified")
    return Decision("resume", agent, "verified_delta")
