"""Pure validation of redacted two-round native metadata. Never wakes or releases."""
import re
from uuid import UUID
from pathlib import PurePosixPath, PureWindowsPath

GUARD = frozenset(("bound","no_stops","no_inflight","no_pending","reservations_checked","no_duplicate"))
FIELDS = frozenset(("method","at","owner","receipt_sha256"))
LIST = FIELDS | {"host","root","archived","status"}
WAIT = FIELDS | {"status","turn","turn_status","unresolved","error","last_tool_status"}
AGE = 60

def _exact(obj, names):
    return type(obj) is dict and obj.keys()==names

def _valid_id(v):
    return type(v) is str and str(UUID(v))==v and UUID(v).int!=0

def _check(native, owner, turn, now, not_before, roots):
    # The allowlist is trusted configuration, independent of observed metadata.
    if type(roots) is not dict or not roots:
        return "hold"
    for uid, path in roots.items():
        if (not _valid_id(uid) or type(path) is not str or path.strip()!=path
                or not (PurePosixPath(path).is_absolute() or PureWindowsPath(path).is_absolute())
                or ".." in PureWindowsPath(path).parts):
            return "hold"
    if (owner not in roots or not _valid_id(turn) or turn in roots
            or type(now) is not int or type(not_before) is not int or not 0<not_before<=now
            or not _exact(native,{"guard","rounds"})):
        return "hold"
    guard=native["guard"]
    rounds=native["rounds"]
    if (not _exact(guard, GUARD|{"at","owner","turn","receipt_sha256"})
            or guard["owner"]!=owner or guard["turn"]!=turn
            or not all(guard[k] is True for k in GUARD)
            or type(rounds) is not list or len(rounds)!=2):
        return "hold"
    if any(not _exact(r,{"list","wait"}) for r in rounds):
        return "hold"
    prev=max(not_before,now-AGE)
    marks=set()
    def fresh(row):
        nonlocal prev
        ts=row["at"]
        token=row["receipt_sha256"]
        if (type(ts) is not int or not prev<=ts<=now or row["owner"]!=owner
                or type(token) is not str or not re.fullmatch("[a-f0-9]{64}",token)
                or len(set(token))==1 or token in marks):
            return False
        prev=ts
        marks.add(token)
        return True
    if not fresh(guard):
        return "hold"
    baseline=None
    for r in rounds:
        l,w=r["list"],r["wait"]
        if (not _exact(l,LIST) or not _exact(w,WAIT)
                or l["method"]!="list_threads" or w["method"]!="wait_threads"
                or not fresh(l) or not fresh(w)
                or l["host"]!="local" or l["root"]!=roots[owner] or l["archived"] is not False
                or l["status"] not in ("idle","notLoaded") or w["status"]!=l["status"]
                or w["turn"]!=turn or w["turn_status"]!="completed"
                or w["last_tool_status"]!="completed" or w["unresolved"] is not False
                or w["error"] is not None):
            return "hold"
        signature=[{k:v for k,v in row.items() if k not in ("at","receipt_sha256")} for row in (l,w)]
        if baseline is not None and signature!=baseline:
            return "hold"
        baseline=signature
    return baseline[0]["status"]

def evaluate(native, *, owner, turn, now, not_before, roots=None):
    """Return 'idle', 'notLoaded' or 'hold'. A result is not dispatch authorization."""
    try:
        return _check(native,owner,turn,now,not_before,roots)
    except (KeyError,TypeError,ValueError,AttributeError,OverflowError):
        return "hold"
