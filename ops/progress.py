"""Versioned execution policy on top of the original, pinned queue.
Eligible order, add and done are extended. The original transaction includes all evidence.
"""
from pathlib import Path
import argparse
import hashlib
import importlib.util
import json
import os
import re
import sqlite3
import sys
import unicodedata

VERSION = "portable-1"
PIN = "95da6317a0b8aa29664079a7462d806f04013c094d91de1e48f1ede4a386507d"
ROOTS = {lane: {"delivery", "quality", "integration"} for lane in ("program", "content")}
KINDS = ("product", "integration", "support")
CLIENTS = ("codex", "claude", "antigravity")
HEX = re.compile("[a-f0-9]{64}")

def load_queue():
    p = Path(__file__).absolute().with_name("dispatch.py")
    if p.resolve(strict=True) != p or p.stat().st_nlink != 1 or hashlib.sha256(p.read_bytes()).hexdigest() != PIN:
        raise ValueError("queue version")
    spec = importlib.util.spec_from_file_location("line_dispatch", p)
    api = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(api)
    return api


q = load_queue()
baseline = q.action
fifo = q.ready


def sha(b):
    return hashlib.sha256(b).hexdigest()


def normal(s):
    return " ".join(unicodedata.normalize("NFKC", q.line(s)).casefold().split())


def read_small(area, rel):
    f = q.child(area, rel)
    q.need(f.stat().st_size <= 64000, "oversize")
    raw = f.read_bytes()
    body = json.loads(raw.decode("utf-8-sig"))
    q.need(isinstance(body, dict), "missing object")
    return body, sha(raw)


def classification(lane, doc):
    objective, effect = doc["objective"], doc["effect"]
    q.need(objective in ROOTS[lane] and effect in KINDS, "unmapped objective or effect")
    why = q.line(doc["expect"], 320)
    q.need(len(why) >= 8 and len(set(why)) >= 4, "missing observable expectation")
    return {"objective": objective, "effect": effect, "expect": sha(normal(why).encode())}


def prior(db, op):
    return {r["key"]: json.loads(r["detail"]) for r in db.execute(
        "SELECT key,detail FROM log WHERE op=? ORDER BY seq", (op,))}


def advise(db):
    out = prior(db, "outcome")
    streak = 0
    for x in reversed(list(out.values())):
        if x["effect"] != "support":
            break
        streak += 1
    return streak


def prioritized_ready(db):
    """Keep existing checkpoints and prefer a tangible outcome after two support items."""
    rows = fifo(db)
    if len(rows) < 2:
        return rows
    first = rows[0]
    if first["proof"]:
        return rows
    if advise(db) >= 2:
        intents=prior(db,"intent")
        for index,row in enumerate(rows):
            if intents.get(row["key"],{}).get("effect") in ("product","integration"):
                return [rows[index], *rows[:index], *rows[index+1:]]
    return rows


def plan_checks(db, lane, jobs, owner=None):
    seen = {normal(row[0]) for row in db.execute("SELECT goal FROM jobs")}
    expected = {v["expect"] for v in prior(db, "intent").values()}
    expected.update(v["expect"] for v in prior(db, "outcome").values())
    count = advise(db)
    pending = {r[0] for r in db.execute("SELECT key FROM jobs WHERE state!='done'")}
    count += sum(v["effect"] == "support" and k in pending for k,v in prior(db, "intent").items())
    if owner and owner not in prior(db, "intent"):
        # A legacy active job has not yet classified its outcome.
        count += 1
    links = []
    for row in jobs:
        title = normal(row["goal"])
        info = classification(lane, row)
        q.need(len(q.line(row["basis"], 250)) >= 6, "missing source")
        q.need(title not in seen and info["expect"] not in expected, "duplicate goal or expectation")
        if info["effect"] == "support":
            count += 1
            q.need(count <= 2, "return to product or integration before adding support")
        seen.add(title)
        expected.add(info["expect"])
        links.append((row["id"], info))
    return links


def checked_outcome(db, area, a, row):
    rel = "work/" + a.key + "/impact.json"
    doc, tag = read_small(area, rel)
    q.need(doc["id"] == a.key and a.artifact != rel, "impact cannot be main receipt")
    info = classification(a.lane, doc)
    assignment = prior(db, "intent").get(a.key)
    if not assignment:
        q.need(not any(info["expect"] == v["expect"] for v in prior(db, "intent").values()),
               "clash with another active expectation")
    if assignment:
        q.need(all(assignment[k] == v for k, v in info.items()), "wrong objective, effect or expectation")
    if info["effect"]=="support" and advise(db)>=2:
        # Preserve legitimate pre-upgrade results, but stop growing a support-only queue.
        info["review_due"]=True
    result = q.line(doc["result"], 460)
    q.need(len(result) >= 8 and normal(result) != normal(doc["expect"]), "missing measured outcome")
    actual = doc["evidence"]
    q.need(isinstance(actual, str) and actual.startswith("work/" + a.key + "/") and
           actual != rel, "unrelated evidence")
    p = q.child(area, actual)
    digest = q.digest(p)
    q.need(doc["evidence_sha256"] == digest, "wrong output digest")
    previous = prior(db, "outcome")
    q.need(all(v["evidence_sha256"] != digest and v["artifact"] != a.sha256 for v in previous.values()),
           "reused result")
    chk = q.receipt(area, a.key, a.artifact, a.sha256, a.check)
    if info["effect"] != "support":
        q.need(chk["mode"] == "independent" and normal(chk["reviewer"]).split("/")[-1] != normal(row["run"]), "independent outcome required")
        q.need(p.suffix.lower() != ".log" and
               not re.match(r"(?:report|manifest|readme|status|result|verify|evidence|log)(?:[0-9_\.-]|$)",p.name.lower()),
               "cite the actual changed deliverable")
        review, _ = read_small(area, a.check)
        q.need(review.get("impact_sha256") == tag, "review must bind impact")
    return dict(**info, impact_sha256=tag, artifact=a.sha256, evidence=actual, evidence_sha256=digest)


def apply(db, area, a):
    q.need(a.action != "init", "use bootstrap.py for empty initialization")
    if a.action not in ("add", "done"):
        result = baseline(db, area, a)
        if a.action == "verify":
            snapshot = metrics(db, area, a.lane, 0)
            q.need(not snapshot["damaged"] and not snapshot["unlinked"], "damaged or unlinked outcome")
            result["verified_links"] = len(snapshot["verified"])
        if a.action == "backlog":
            for task in result:
                enrich(db,task)
        if a.action == "claim":
            enrich(db,result)
        if a.action == "block":
            enrich(db,result.get("next"))
        return result
    row = db.execute("SELECT * FROM jobs WHERE key=?", (a.key,)).fetchone()
    q.need(row and row["state"] == "active" and q.secrets.compare_digest(row["token"], a.ticket)
           and not q.stop(db, area), "not owner or stopped")
    if a.action == "add":
        doc, h = read_small(area, a.plan)
        links = plan_checks(db, a.lane, doc["jobs"], a.key)
        result = baseline(db, area, a)
        q.need(q.digest(q.child(area, a.plan)) == h and not q.stop(db, area), "changed plan")
        for key, item in links:
            q.audit(db, "intent", key, row["run"], dict(**item, source=a.key, plan=h, expectation=next(r["expect"] for r in doc["jobs"] if r["id"] == key)))
        return q.status(db, area)
    impact = checked_outcome(db, area, a, row)
    q.audit(db, "outcome", a.key, row["run"], impact)
    result = baseline(db, area, a)
    q.need(q.digest(q.child(area, impact["evidence"])) == impact["evidence_sha256"] and
           q.digest(q.child(area, "work/" + a.key + "/impact.json")) == impact["impact_sha256"],
           "result changed during commit")
    enrich(db, result.get("next"))
    return result


def enrich(db, task):
    if not task or task.get("state") not in ("active","ready","blocked"):
        return
    intent = prior(db,"intent").get(task["key"])
    if intent:
        task["intent"] = {"objective":intent["objective"], "effect":intent["effect"],
                          "expect":intent["expectation"], "source":intent["source"]}


def report(root, lane, after):
    db, area = q.open_queue(root, lane, readonly=True)
    try:
        return metrics(db, area, lane, after)
    finally:
        db.close()


def metrics(db, area, lane, after):
    changes, broken, bypass = [], [], []
    for row in db.execute("""SELECT d.key,d.seq,d.run,d.detail proof,o.detail outcome FROM log d
        LEFT JOIN log o ON o.seq=d.seq-1 AND o.op='outcome' AND o.key=d.key AND o.run=d.run
        WHERE d.op='done' AND d.seq>? ORDER BY d.seq""", (after,)):
        k = row["key"]
        if row["outcome"] is None:
            bypass.append(k)
            continue
        try:
            v, p = json.loads(row["outcome"]), json.loads(row["proof"])
            q.need(q.receipt(area,k,p["file"],p["sha256"],p["check"]) == p and
                   v["artifact"] == p["sha256"] and
                   q.digest(q.child(area,"work/"+k+"/impact.json")) == v["impact_sha256"] and
                   q.digest(q.child(area,v["evidence"])) == v["evidence_sha256"], "impact changed")
            changes.append({"id":k,"seq":row["seq"],"objective":v["objective"],"effect":v["effect"]})
        except (ValueError, KeyError, TypeError, OSError):
            broken.append(k)
    streak = advise(db)
    return dict(lane=lane, through=db.execute("SELECT MAX(seq) FROM log").fetchone()[0],
                verified=changes, damaged=broken, unlinked=bypass, support_streak=streak,
                needs_product=streak >= 2)


def main():
    if len(sys.argv) >= 6 and sys.argv[5] == "report":
        p = argparse.ArgumentParser()
        p.add_argument("--root", required=True)
        p.add_argument("--lane", choices=q.LANES, required=True)
        p.add_argument("mode", choices=["report"])
        p.add_argument("--after", type=int, required=True)
        a = p.parse_args()
        print(json.dumps(report(a.root, a.lane, a.after)))
        return
    q.ready = prioritized_ready
    q.action = apply
    q.main()


if __name__ == "__main__":
    try:
        main()
    except (ValueError, TypeError, KeyError, AttributeError, OSError, sqlite3.Error, RecursionError) as exc:
        print(json.dumps({"error":type(exc).__name__, "message":str(exc)[:150]}))
        sys.exit(2)
