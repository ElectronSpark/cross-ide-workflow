"""Offline capacity preview from authenticated inventory and journal snapshots.

No owner resolution, queue access, worker dispatch, durable reservation or
receipt recording is implemented. Proposed assignments cannot authorize work.
"""
from hashlib import sha256
from uuid import UUID
import json
import re

if __package__:
    from .agent_guard import decide
else:
    from agent_guard import decide

HEX = re.compile(r"[0-9a-f]{64}")
PART = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9._-]{0,63}")
FIELDS = {"job", "kind", "role", "target", "basis"}
KINDS = {"author", "gap", "final_review"}
HOLD = "hold_and_reconcile"


def need(ok):
    if not ok:
        raise ValueError(HOLD)


def canonical(obj):
    return json.dumps(obj, sort_keys=True, separators=(",", ":"), allow_nan=False)


def stamp(obj):
    return sha256(canonical(obj).encode()).hexdigest()


def uuid(value):
    code = UUID(value)
    need(str(code) == value and code.version in (4, 7))


def identity(row):
    need(type(row) is dict and PART.fullmatch(row["job"]) and PART.fullmatch(row["role"]))
    need(row["kind"] in KINDS | {"other"} and HEX.fullmatch(row["target"]) and HEX.fullmatch(row["basis"]))
    return {k:row[k] for k in FIELDS}


def _inventories(inv, owner, turn, blocked, now):
    affirm = {"native_complete","receipts_complete","reconciled","clear"}
    need(type(inv) is dict and set(inv) == affirm | {"owner","turn","checked_at","limit","native","receipts"})
    need(all(inv[k] is True for k in affirm) and inv["owner"] == owner)
    uuid(inv["turn"])
    need(turn == inv["turn"])
    need(type(inv["checked_at"]) is int and 0 <= now-inv["checked_at"] <= 60)
    need(type(inv["limit"]) is int and inv["limit"] >= 0)
    native, receipts, pins = {}, {}, set()
    for group, dest in (("native",native),("receipts",receipts)):
        need(type(inv[group]) is list)
        roles, targets = set(), set()
        for row in inv[group]:
            identity(row)
            uid, state = row["id"],row["state"]
            uuid(uid)
            need(uid not in blocked and uid not in dest and row["role"] not in roles
                 and row["target"] not in targets)
            roles.add(row["role"])
            targets.add(row["target"])
            fields = FIELDS | {"id","state"}
            if group == "native":
                need(state in ("completed","running","pending_init","failed","shutdown"))
            else:
                need(uid in native and identity(native[uid]) == identity(row))
                need(state in ("pending","received"))
                if state == "received":
                    fields.add("receipt_sha256")
                    need(native[uid]["state"] == "completed" and HEX.fullmatch(row["receipt_sha256"])
                         and row["receipt_sha256"] not in pins)
                    pins.add(row["receipt_sha256"])
            need(set(row) == fields)
            dest[uid] = row
    return native, receipts


def request(row, scope):
    item = identity(row)
    need(row["job"] in (scope["job"],scope["other"]) and row["kind"] in KINDS)
    need(row["job"] == scope["job"] or row["kind"] == "author")
    need(row["eligible"] is True)
    required = FIELDS | {"eligible"}
    if row["kind"] == "final_review":
        need(row["candidate_frozen"] is True)
        required.add("candidate_frozen")
    if "changed_from" in row:
        need(row["kind"] != "final_review" and HEX.fullmatch(row["changed_from"])
             and row["changed_from"] != row["basis"])
        required.add("changed_from")
    need(set(row) == required)
    return item


def _history(events, head):
    """Reconstruct current rows from an independently verified, ordered history."""
    need(type(events) is list and (head is None or HEX.fullmatch(head)))
    rows, pairs, previous, observed = {}, {}, None, 0
    for event in events:
        need(event["previous"] == previous)
        need(type(event["observed"]) is int and event["observed"] >= observed)
        observed = event["observed"]
        previous = stamp(event)
        reserve = event["action"] == "reserve"
        need(reserve or event["action"] == "record")
        need(type(event["updates"]) is list and event["updates"])
        if reserve:
            claim, pair = event["claim"], event["pair"]
            need(pairs.setdefault(claim, pair) == pair)
        for item in event["updates"]:
            key = item["reservation"]
            need(key == stamp(identity(item)) and (key not in rows) == reserve)
            if reserve:
                need(item["status"] == "reserved")
            else:
                old = rows[key]
                need(old["status"] != "received" and item["status"] in ("dispatched", "received"))
                need(old["agent_id"] in (None, item["agent_id"]))
                uuid(item["agent_id"])
                if item["status"] == "received":
                    need(HEX.fullmatch(item["receipt_sha256"]))
            rows[key] = item
    need(previous == head)
    return rows, pairs, observed


def reconcile(rows, native, receipts):
    """Only a full current join to the fixed assignment may advance its state."""
    updates, unmatched = [], []
    for key, old in rows.items():
        # Never attach an in-flight or previously used worker to another
        # assignment, including when both display labels have changed.
        if old["agent_id"] in native:
            live = native[old["agent_id"]]
            need(all(live[k] == old[k] for k in FIELDS-{"basis"}))
        if old["status"] == "received":
            if old["agent_id"] in native:
                if live["basis"] == old["basis"]:
                    need(receipts.get(old["agent_id"],{}).get("receipt_sha256") == old["receipt_sha256"])
            continue
        matches = [r for r in native.values() if r["role"] == old["role"] or r["target"] == old["target"]]
        if not matches:
            unmatched.append(old)
            continue
        [live] = matches
        if old["action"] == "resume" and live["basis"] == old["changed_from"]:
            need(old["agent_id"] == live["id"] and old["status"] == "reserved")
            unmatched.append(old)
            continue
        need(identity(live) == identity(old) and old["agent_id"] in (None,live["id"]))
        item = dict(old,agent_id=live["id"],status="dispatched")
        receipt = receipts.get(live["id"],{})
        if receipt.get("state") == "received":
            item.update(status="received",receipt_sha256=receipt["receipt_sha256"])
        if old != item:
            updates.append(item)
    return updates,unmatched


def _allocation(scope, inv, requests, rows, head, native, receipts):
    changes, unmatched = reconcile(rows, native, receipts)
    need(type(requests) is list)
    prior = list(rows.values())
    pending = [r for uid,r in native.items() if receipts.get(uid,{}).get("state") != "received"]
    used = len(pending) + len(unmatched) + sum(r["status"] == "received" for r in changes)
    free = max(0,inv["limit"]-used)
    jobs = [scope["job"]] + ([scope["other"]] if scope["other"] else [])
    busy = [*pending,*unmatched,*[r for r in changes if r["status"]=="received"]]
    counts = {job:sum(r["kind"]=="author" and r["job"]==job for r in busy) for job in jobs}
    selected, deferred, todo = [], [], []
    roles, targets = set(),set()
    review = False
    for row in sorted(requests, key=canonical):
        item = request(row,scope)
        role, target, basis = row["role"],row["target"],row["basis"]
        need(role not in roles and target not in targets)
        roles.add(role)
        targets.add(target)
        matches = [x for x in prior if x["target"] == target or x["role"] == role]
        live = [x for x in native.values() if x["target"] == target or x["role"] == role]
        decision = decide(role, target, basis, native=inv["native"], receipts=inv["receipts"],
                          reconciled=True, changed_from=row.get("changed_from"))
        reason, action = decision.reason, decision.action
        if any(any(r[f] != row[f] for f in FIELDS-{"basis"}) for r in matches+live):
            action,reason = "hold","assignment_conflict"
        elif matches and any(x["status"] != "received" for x in matches):
            action,reason = "hold","record_or_reconcile"
        elif matches and (action == "spawn" or decision.agent_id != matches[-1]["agent_id"]):
            action,reason = "hold","original_missing"
        elif any(x["basis"] == basis for x in matches) and action == "resume":
            action,reason = "hold","checkpoint_already_used"
        if action not in ("spawn","resume"):
            deferred.append(dict(item,action=action,reason=reason))
            continue
        if item["kind"] != "gap" and any(r["kind"]=="final_review" and r["job"]==item["job"] for r in busy):
            deferred.append(dict(item,action="hold",reason="review_in_flight"))
            continue
        if item["kind"] != "gap" and any(r["kind"]=="final_review" and r["job"]==item["job"]
                                        for r in [*prior,*native.values()]):
            deferred.append(dict(item,action="hold",reason="use_original_review"))
            continue
        if item["kind"] == "final_review":
            need(not review and action == "spawn")
            review = True
            if counts[item["job"]] or any(x["job"] == item["job"] and x["kind"] == "author" for x in changes):
                deferred.append(dict(item,action="hold",reason="authors_outstanding"))
                continue
        todo.append(dict(item,action=action,agent_id=decision.agent_id,
                         changed_from=row.get("changed_from"),reservation=stamp(item),
                         mode="memory_only" if row["job"] != scope["job"] else "primary"))
    if review:
        need(not any(x["kind"]=="author" and x["job"]==scope["job"] for x in todo))
    def priority(row):
        rank = {"final_review":0,"author":1,"gap":2}[row["kind"]]
        return rank, counts[row["job"]], jobs.index(row["job"]), row["role"], row["target"]
    while todo:
        item = min(todo,key=priority)
        todo.remove(item)
        if len(selected) < free:
            selected.append(item)
            if item["kind"] == "author":
                counts[item["job"]] += 1
        else:
            deferred.append(dict(identity(item),action="wait",reason="capacity"))
    # A recheck can have a newer timestamp or list order without a new event.
    checked = dict(inv, checked_at=None, native=sorted(inv["native"],key=canonical),
                   receipts=sorted(inv["receipts"],key=canonical))
    digest = stamp([scope,head,checked,selected,deferred])
    return dict(action="plan",assignments=selected,deferred=deferred,plan_sha256=digest,
                capacity=dict(limit=inv["limit"],occupied=used,available=free),
                record_due=len(changes),unmatched=len(unmatched))


def plan(scope, inventory, requests, *, owner, turn, blocked_ids, now, events, head,
         verified=False):
    """Preview one authenticated assignment using full, independently bound inputs.

    verified=True requires prior checks of ownership, ticket, stops, scope,
    frozen pair, inventory provenance, journal coverage and change evidence.
    blocked_ids must contain the owner and all identities excluded from work.
    events contains ordered event payloads. head is their trusted final digest
    or None with an explicitly verified empty history. A plan is advisory only.
    """
    try:
        need(verified is True and type(now) is int and now > 0)
        need(type(blocked_ids) in (set, frozenset, list, tuple) and owner in blocked_ids)
        uuid(turn)
        for uid in blocked_ids:
            uuid(uid)
        need(turn not in blocked_ids)
        need(type(scope) is dict and set(scope) == {"job", "other", "claim", "pair", "source"})
        need(PART.fullmatch(scope["job"]) and type(scope["claim"]) is int and scope["claim"] > 0)
        need(HEX.fullmatch(scope["source"]) and HEX.fullmatch(scope["pair"]))
        other = scope["other"]
        need(other is None or (PART.fullmatch(other) and other != scope["job"]))
        rows, pairs, observed = _history(events, head)
        need(pairs.get(scope["claim"], scope["pair"]) == scope["pair"])
        need(inventory["checked_at"] >= observed)
        native, receipts = _inventories(inventory, owner, turn, {*blocked_ids, turn}, now)
        return _allocation(scope, inventory, requests, rows, head, native, receipts)
    except (ValueError, TypeError, IndexError, KeyError, AttributeError, OverflowError, RecursionError):
        return dict(action=HOLD, assignments=[])
