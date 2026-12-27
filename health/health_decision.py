"""Pure supervision policy. All times are UTC epoch seconds. No I/O.

Input is an authenticated snapshot, never inferred from chat or local caches.
A content fingerprint excludes clock, display name, run and replacement tickets.
A shared outage uses the same technical fingerprint on both lanes. Only a
verified substantive change linked to its predecessor can supersede it.

CAS-persist the returned state BEFORE acting, discard decisions on CAS failure.
A missing or corrupt existing ledger is NOT initial(). Reconcile it separately.
Technical checks never grant release, acceptance, model or external access.
"""
from copy import deepcopy
from hashlib import sha256
import json
import re

FAULT = "preflight_disconnect"
BACKOFF = 900


def initial():
    """Only for a verified, first-ever empty ledger."""
    return dict(version=2, tick=0, now=0, missed=False, pending={}, used=[], suspects={},
                receipts=[], versions={}, outage=None)


def _need(ok):
    if not ok:
        raise ValueError("reconcile")


def _int(n):
    return type(n) is int and n>0


def _fp(v):
    return isinstance(v,str) and re.fullmatch("[0-9a-f]{64}",v) is not None


def _hash(*values):
    return sha256(json.dumps(values, separators=(",",":")).encode()).hexdigest()


def _copy(state):
    _need(type(state) is dict)
    # Nonempty v1 ledgers hid the role/target inside a cause-dependent hash.
    # Do not invent an identity or silently clear earlier dispatches.
    if state.get("version")==1:
        _need(state.keys()==initial().keys()-{"suspects"} and state["outage"] is None
              and state["pending"]=={} and state["used"]==state["receipts"]==[]
              and state["versions"]=={})
        state=dict(state,version=2,suspects={})
    _need(state.keys()==initial().keys() and type(state["version"]) is int and state["version"]==2)
    _need(all(type(state[k]) is int and state[k]>=0 for k in ("tick","now")))
    _need(type(state["missed"]) is bool and type(state["pending"]) is dict
          and type(state["versions"]) is dict)
    for entries in (state["used"],state["receipts"]):
        _need(type(entries) is list and all(map(_fp,entries)) and len(set(entries))==len(entries))
    _need(state["tick"]<=state["now"] and type(state["suspects"]) is dict)
    _need(all(_fp(k) and _fp(v) for k,v in state["suspects"].items()))
    used=set(state["used"])
    _need(len(used)==len(state["pending"])+len(state["receipts"]))
    ordinary=set()
    for key,values in state["versions"].items():
        _need(_fp(key) and type(values) is list and values and all(map(_fp,values))
              and len(set(values))==len(values))
        if key!=_hash(FAULT):
            ordinary.update(_hash(key,fp) for fp in values)
    fingerprints=state["versions"].get(_hash(FAULT),[])
    tech=state["outage"]
    _need((tech is not None)==bool(fingerprints))
    expected=set(ordinary)
    for fp in fingerprints:
        first,second=(_hash(FAULT,fp,n) for n in (1,2))
        _need(second not in used or first in used)
        expected.update({first,second} & used)
    _need(expected==used)
    if tech is not None:
        _need(type(tech) is dict and tech["fp"]==fingerprints[-1] and type(tech["attempts"]) is int
              and tech["attempts"]==sum(_hash(FAULT,tech["fp"],i) in used for i in (1,2))
              and _int(tech["due"]) and type(tech["passed"]) is bool)
        _need(not tech["passed"] or tech["attempts"]>0)
    for key,entry in state["pending"].items():
        _need(key in used and type(entry) is dict and _int(entry["at"]) and entry["at"]<=state["now"])
        _need(entry["kind"] in ("technical_check","continue_normal"))
        scope=_hash(entry["role"],entry["target"])
        fp=entry["evidence"]
        if entry["kind"]=="technical_check":
            _need(tech is not None and not tech["passed"] and fp==tech["fp"]
                  and key==_hash(FAULT,fp,tech["attempts"]))
        else:
            _need(key==_hash(scope,fp) and state["versions"][scope][-1]==fp)
    return deepcopy(state)


def _item(item):
    for k in ("role","target","reason"):
        v=item[k]
        _need(type(v) is str and v and v.strip()==v)
    _need(_fp(item["evidence"]))


def _safe(item):
    # Missing fields, notLoaded, old statuses and unresolved sends all fail shut.
    return (item.get("list_status")=="idle" and item.get("wait_status")=="idle"
            and all(item.get(k) is True for k in ("bound","no_pending","no_inflight"))
            and all(item.get(k) is False for k in ("stop","approval","read_material","external")))


def _version(s,scope,row):
    versions=s["versions"].get(scope,[])
    fp=row["evidence"]
    if versions and fp==versions[-1]:
        return True
    if versions and (fp in versions or row.get("changed_from")!=versions[-1]
                     or row.get("change_verified") is not True):
        return False
    s["versions"][scope]=versions+[fp]
    return True


def _plan(s,row,now,blocked):
    role,target,cause,fp=(row[k] for k in ("role","target","reason","evidence"))
    def hold(reason):
        return dict(action="hold",reason=reason)
    if not _safe(row):
        return hold("unsafe_or_unknown")
    technical=cause==FAULT
    for item in s["pending"].values():
        if item["role"]==role or item["target"]==target or (
                technical and item["kind"]=="technical_check"):
            return hold("unreceived")
    if technical:
        if row.get("process_exited") is not True or blocked:
            return hold("outage_unresolved")
        observed=row.get("first_at",now)
        _need(_int(observed) and observed<=now)
        if not _version(s,_hash(FAULT),row):
            return hold("evidence_unconfirmed")
        tech=s["outage"]
        if tech is None or tech["fp"]!=fp:
            # A newer fingerprint does not inherit the age of an older incident.
            due=(observed if tech is None else now)+BACKOFF
            tech=s["outage"]=dict(fp=fp,attempts=0,due=due,passed=False)
        if tech["passed"] or tech["attempts"]>=2:
            return hold("await_new_evidence")
        if now<tech["due"]:
            return dict(action="hold",reason="backoff",due=tech["due"])
        tech["attempts"]+=1
        kind="technical_check"
        key=_hash(FAULT,fp,tech["attempts"])
    else:
        if row.get("healthy_channel") is not True or row.get("eligible") is not True:
            return hold("channel_unproven")
        scope=_hash(role,target)
        if scope in s["suspects"] or (blocked and row.get("independent_channel") is not True):
            return hold("shared_outage")
        if not _version(s,scope,row):
            return hold("evidence_unconfirmed")
        kind="continue_normal"
        key=_hash(scope,fp)  # A reason label alone is not new evidence.
    if key in s["used"]:
        return hold("already_recorded")
    s["used"].append(key)
    s["pending"][key]=dict(kind=kind,role=role,target=target,evidence=fp,at=now)
    return dict(action=kind,key=key)


def decide(state, wake, items, *, monitor_id=None):
    """One call for the complete batch. First row describes the wake.
    Supply monitor_id from trusted configuration, independently of the wake.
    All subsequent rows follow input order. Manual never consumes a heartbeat.
    Invalid ledger or evidence raises ValueError/KeyError; do not start over.
    """
    s=_copy(state)
    if wake.get("kind")=="manual":
        return deepcopy(state),[dict(action="manual_read_only")]
    tick,now=wake.get("scheduled_at"),wake.get("now")
    # interval_minutes is the actual cadence for this scheduled slot.
    minutes=wake.get("interval_minutes",15)
    if not (type(minutes) is int and minutes in (15,30)
            and type(monitor_id) is str and monitor_id and monitor_id.strip() == monitor_id
            and wake.get("kind")=="heartbeat" and wake.get("monitor_id")==monitor_id
            and _int(tick) and _int(now) and now>=tick and now>=s["now"]
            and type(wake.get("busy")) is bool):
        return s,[dict(action="hold",reason="unknown_trigger")]
    if tick<=s["tick"]:
        return s,[dict(action="hold",reason="duplicate_or_old_tick")]
    previous=s["tick"]
    s.update(tick=tick,now=now)
    period=minutes*60
    if wake["busy"] or now-tick>=period:
        s["missed"]=True
        return s,[dict(action="hold",reason="missed_no_replay")]
    catch_up=s["missed"] or (previous>0 and tick-previous>period)
    s["missed"]=False
    results=[dict(action="check_current",catch_up=catch_up)]
    _need(type(items) in (list,tuple))
    for item in items:
        _item(item)
    faults=[r for r in items if r["reason"]==FAULT]
    unknown=any(not _safe(r) or r.get("process_exited") is not True for r in faults)
    unknown |= len({r["evidence"] for r in faults})>1
    # Observe unsafe reports BEFORE _plan can reject them. Omission, renaming
    # or changing tickets cannot clear the unresolved shared-channel warning.
    for r in faults:
        scope=_hash(r["role"],r["target"])
        old=s["suspects"].get(scope)
        if unknown:
            s["suspects"].setdefault(scope,r["evidence"])
        elif old and (old==r["evidence"] or (r.get("change_verified") is True
                                             and r.get("changed_from")==old)):
            del s["suspects"][scope]
    unknown |= bool(s["suspects"])
    outage=bool(unknown or faults or (s["outage"] and not s["outage"]["passed"]))
    for row in items:
        results.append(_plan(s,row,now,unknown if row["reason"]==FAULT else outage))
    return s,results


def acknowledge(state,key,receipt,*,at,result):
    """Caller first verifies receipt identity, origin, completion and no pending.
    Use failed/passed for a closed technical probe, received for normal work.
    Unknown delivery or incomplete result: leave the original pending entry.
    """
    s=_copy(state)
    _need(key in s["pending"] and _fp(receipt) and receipt not in s["receipts"])
    entry=s["pending"][key]
    _need(_int(at) and at>=entry["at"])
    if entry["kind"]=="technical_check":
        t=s["outage"]
        _need(result in ("passed","failed") and entry["evidence"]==t["fp"] and
              key==_hash(FAULT,t["fp"],t["attempts"]))
        t["passed"]=result=="passed"
        t["due"]=at+2*BACKOFF
    else:
        _need(result=="received")
    s["receipts"].append(receipt)
    del s["pending"][key]
    return s
