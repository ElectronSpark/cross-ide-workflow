"""Independent, local execution queues. No network, process launch, or model access."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import sqlite3
import sys
import time

VERSION = 1
LOCAL_ROOT = Path(__file__).resolve().parents[1] / "runtime" / "continuous-v1"
LANES = {"program": "P", "content": "C"}
EXPIRE = 3600


def need(test, reason):
    if not test:
        raise ValueError(reason)


def plain(p, parent=None):
    need(p.is_absolute() and p.resolve(strict=True) == p and
         not any(a.is_symlink() or a.is_junction() for a in [p, *p.parents]),
         "unexpected path")
    if parent:
        need(p.is_relative_to(parent) and p.is_file() and p.stat().st_nlink == 1,
             "expected a private regular file")
    return p


def child(root, rel):
    need(isinstance(rel, str) and len(rel) <= 220 and
         not any(c in rel for c in ":\\\0") and
         all(a and a.strip(" .") == a for a in rel.split("/")), "bad relative path")
    p = plain(root / rel, root)
    need(0 < p.stat().st_size <= 64 * 1024 * 1024, "expected nonempty small receipt")
    return p


def digest(path):
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def line(text, size=500):
    need(isinstance(text, str) and 0 < len(text.strip()) <= size and text.isprintable(), "bad label")
    return text.strip()


def audit(db, op, key=None, run=None, payload=None):
    db.execute("INSERT INTO log(ts,op,key,run,detail) VALUES(?,?,?,?,?)",
               (int(time.time()), op, key, run, json.dumps(payload or {}, ensure_ascii=False)))


def plan(db, lane, tasks):
    need(isinstance(tasks, list) and 0 < len(tasks) <= 24, "invalid plan size")
    for row in tasks:
        key = row["id"]
        need(re.fullmatch(LANES[lane] + r"-[0-9]{3,6}", key), "invalid task id")
        title = line(row["goal"])
        origin = line(row["basis"], 250)
        prior = row.get("after")
        if prior:
            need(db.execute("SELECT 1 FROM jobs WHERE key=?", (prior,)).fetchone(), "unknown predecessor")
        need(row.get("type", "work") in ("work", "milestone"), "bad job type")
        db.execute("INSERT INTO jobs(key,goal,basis,prior,kind,state) VALUES(?,?,?,?,?,'ready')",
                   (key, title, origin, prior, row.get("type", "work")))
        audit(db, "queued", key, payload={"after": prior})


def open_queue(root, lane, init=None, readonly=False):
    base = plain(Path(root).absolute())
    need(base == LOCAL_ROOT, "different project root")
    area = base / lane
    plain(area)
    need(lane in LANES, "unknown lane")
    marker_path = plain(LOCAL_ROOT.parents[1] / "ops" / "project.json", LOCAL_ROOT.parents[1])
    marker = json.loads(marker_path.read_bytes())
    need(marker.get("format") == "workflow-local-v1" and marker.get("schema") == 1
         and re.fullmatch(r"km-[0-9a-f]{24}", marker.get("project_id", "")), "project not bound")
    path = init or area / "line.sqlite3"
    plain(path, area)
    db = sqlite3.connect(path.as_uri() + ("?mode=ro" if readonly else "?mode=rw"),
                         uri=True, timeout=10, isolation_level=None)
    db.row_factory = sqlite3.Row
    db.execute("PRAGMA trusted_schema=OFF")
    db.execute("PRAGMA foreign_keys=ON")
    if readonly:
        db.execute("PRAGMA query_only=ON")
    db.execute("BEGIN" if readonly else "BEGIN IMMEDIATE")
    if init:
        db.execute("CREATE TABLE meta(lane TEXT PRIMARY KEY, root TEXT, version INTEGER, origin TEXT, stop TEXT)")
        db.execute("CREATE TABLE jobs(key TEXT PRIMARY KEY,goal TEXT UNIQUE,basis TEXT,prior TEXT REFERENCES jobs(key),kind TEXT,state TEXT,run TEXT,token TEXT,changed INTEGER,note TEXT,proof TEXT)")
        db.execute("CREATE UNIQUE INDEX lane_writer ON jobs(state) WHERE state='active'")
        db.execute("CREATE TABLE log(seq INTEGER PRIMARY KEY,ts INTEGER,op TEXT,key TEXT,run TEXT,detail TEXT)")
    else:
        meta = db.execute("SELECT * FROM meta").fetchall()
        need(len(meta) == 1 and (meta[0]["lane"], meta[0]["root"], meta[0]["version"], meta[0]["origin"])
             == (lane, str(base), VERSION, marker["project_id"]), "wrong lane, root, schema or project")
    return db, area


def public(row):
    return {k: row[k] for k in ("key", "kind", "goal", "basis", "prior", "state", "run", "changed", "note")}


def stop(db, area):
    return bool(db.execute("SELECT stop FROM meta").fetchone()[0] or
                os.path.lexists(area / "STOP") or os.path.lexists(area.parent / "STOP"))


def ready(db):
    return db.execute("""SELECT j.* FROM jobs j LEFT JOIN jobs p ON p.key=j.prior
        WHERE j.state='ready' AND (j.prior IS NULL OR p.state='done') ORDER BY j.rowid""").fetchall()


def claim(db, area, run):
    if stop(db, area):
        return {"state": "paused"}
    active = db.execute("SELECT * FROM jobs WHERE state='active'").fetchone()
    if active:
        return {"state": "busy", "key": active["key"], "run": active["run"]}
    rows = ready(db)
    if not rows:
        waiting = db.execute("SELECT count(*) FROM jobs WHERE state!='done'").fetchone()[0]
        return {"state": "waiting" if waiting else "empty"}
    for row in rows:
        key = row["key"]
        if not row["proof"]:
            break
        try:
            ck = json.loads(row["proof"])
            need(digest(child(area, ck["file"])) == ck["sha256"], "checkpoint changed")
            break
        except (KeyError, OSError, ValueError, TypeError):
            db.execute("UPDATE jobs SET state='blocked',note='checkpoint mismatch',changed=? WHERE key=?",
                       (int(time.time()), key))
            audit(db, "damaged", key, run)
    else:
        return {"state": "waiting"}
    token = secrets.token_hex(16)
    db.execute("UPDATE jobs SET state='active',run=?,token=?,changed=? WHERE key=?",
               (run, token, int(time.time()), key))
    audit(db, "claimed", key, run)
    return {**public(db.execute("SELECT * FROM jobs WHERE key=?", (key,)).fetchone()), "ticket": token}


def receipt(area, key, evidence, sha, check):
    need(evidence.startswith("work/" + key + "/") and check.startswith("review/" + key + "/"),
         "task and files do not match")
    a, b = child(area, evidence), child(area, check)
    need(digest(a) == sha and b.stat().st_size <= 128000, "artifact checksum mismatch")
    raw = b.read_bytes()
    review = json.loads(raw.decode("utf-8-sig"))
    need(review["id"] == key and review["sha256"] == sha and review["verdict"] == "pass",
         "wrong review, verdict or hash")
    need(len(line(review["method"], 2000)) >= 8, "missing verification")
    label = line(review["reviewer"], 150)
    need(review["mode"] in ("independent", "regression"), "unknown review type")
    return dict(file=evidence, sha256=sha, check=check, check_sha=hashlib.sha256(raw).hexdigest(),
                mode=review["mode"], reviewer=label)


def status(db, area, verify=False):
    meta = db.execute("SELECT * FROM meta").fetchone()
    jobs = db.execute("SELECT * FROM jobs ORDER BY rowid").fetchall()
    active = next((r for r in jobs if r["state"] == "active"), None)
    blocked = [r for r in jobs if r["state"] == "blocked"]
    available = ready(db)
    done = [r for r in jobs if r["state"] == "done"]
    last = db.execute("SELECT seq,ts,op,key,run FROM log ORDER BY seq DESC LIMIT 1").fetchone()
    need(last is not None, "missing events")
    result = dict(lane=meta["lane"], origin=meta["origin"], paused=stop(db, area),
                  active=active["key"] if active else None, run=active["run"] if active else None,
                  updated=active["changed"] if active else None,
                  stale=bool(active and int(time.time()) - active["changed"] > EXPIRE),
                  ready=[r["key"] for r in available], blocked=[r["key"] for r in blocked],
                  waiting=len(jobs)-len(done)-len(available)-len(blocked)-int(bool(active)),
                  done=len(done), total=len(jobs), last=dict(last))
    if verify:
        need(db.execute("PRAGMA quick_check(1)").fetchone()[0] == "ok" and
             not db.execute("PRAGMA foreign_key_check").fetchall(), "queue damaged")
        for r in jobs:
            if r["state"] in ("active","ready") and r["proof"]:
                ck = json.loads(r["proof"])
                need(digest(child(area, ck["file"])) == ck["sha256"], "checkpoint changed " + r["key"])
        for r in done:
            p = json.loads(r["proof"])
            need(receipt(area, r["key"], p["file"], p["sha256"], p["check"]) == p,
                 "changed review " + r["key"])
        result["verified"] = len(done)
    return result


def action(db, area, a):
    op = a.action
    if op == "init":
        seed = json.loads(Path(a.plan).read_text("utf-8-sig"))
        need(seed["lane"] == a.lane, "seed mismatch")
        db.execute("INSERT INTO meta VALUES(?,?,?,?,NULL)", (a.lane, str(area.parent), VERSION, line(seed["origin"])))
        audit(db, "start", payload={"origin": seed["origin"]})
        need(seed["jobs"] == [], "initialize without tasks")
        return status(db, area)
    if op in ("status", "verify"):
        return status(db, area, op == "verify")
    if op == "events":
        return [dict(r) for r in db.execute("SELECT seq,ts,op,key,run FROM log WHERE seq>? ORDER BY seq LIMIT 200",
                                           (a.after,))]
    if op == "backlog":
        return [public(j) for j in db.execute("SELECT * FROM jobs WHERE state!='done' ORDER BY rowid")]
    if op == "claim":
        run = a.run or secrets.token_hex(12)
        need(re.fullmatch(r"[a-zA-Z0-9._-]{4,100}", run), "invalid run")
        if db.execute("SELECT 1 FROM log WHERE run=?", (run,)).fetchone():
            return {"state": "already_seen"}
        return claim(db, area, run)
    if op in ("pause", "resume"):
        value = db.execute("SELECT stop FROM meta").fetchone()[0]
        need(not value if op == "pause" else value and a.reason == value, "pause reason mismatch")
        db.execute("UPDATE meta SET stop=?", (line(a.reason) if op == "pause" else None,))
        audit(db, op)
        return status(db, area)
    row = db.execute("SELECT * FROM jobs WHERE key=?", (a.key,)).fetchone()
    need(row is not None, "unknown task")
    if op == "release":
        need(row["state"] == "blocked" and row["note"] == a.reason, "hold mismatch")
        proof = child(area, a.record)
        need(a.record.startswith("clearance/" + a.key + "/") and digest(proof) == a.sha256,
             "require new clearance evidence")
        previous = db.execute("SELECT op,detail FROM log WHERE key=? ORDER BY seq DESC LIMIT 1",
                              (a.key,)).fetchone()
        if previous["op"] == "quarantined":
            old = json.loads(previous["detail"])
            original = child(area, old["file"])
            need(digest(original) == old["sha256"] and not original.samefile(proof) and
                 old["sha256"] != a.sha256, "separate clearance required")
        db.execute("UPDATE jobs SET state='ready',note=?,changed=? WHERE key=?",
                   (a.record, int(time.time()), a.key))
        audit(db, op, a.key, payload={"file": a.record, "sha256": a.sha256})
        return status(db, area)
    if op == "recover":
        need(row["state"] == "active" and row["run"] == a.run and row["changed"] == a.changed,
             "owner or revision changed")
        need(int(time.time()) - row["changed"] > EXPIRE, "not stale")
        need(a.record.startswith("clearance/" + a.key + "/") and digest(child(area, a.record)) == a.sha256,
             "missing reconciliation")
        # Fence the old owner but do not assign a replacement. Separate release after reconciliation.
        db.execute("UPDATE jobs SET state='blocked',token=NULL,note=?,changed=? WHERE key=?",
                   (a.record, int(time.time()), a.key))
        audit(db, "quarantined", a.key, row["run"], {"file": a.record, "sha256": a.sha256})
        return status(db, area)
    need(row["state"] == "active" and secrets.compare_digest(row["token"], a.ticket), "stale ticket")
    run = row["run"]
    if op == "guard":
        return {"key": a.key, "run": run, "writable": not stop(db, area)}
    if op != "block":
        need(not stop(db, area), "paused")
    if op == "add":
        need(a.plan.startswith("plan/" + a.key + "/"), "need plan in owner's directory")
        doc = json.loads(child(area, a.plan).read_text("utf-8-sig"))
        need(doc["lane"] == a.lane, "wrong lane")
        plan(db, a.lane, doc["jobs"])
        return status(db, area)
    proof = None
    note = None
    if op == "done":
        proof = receipt(area, a.key, a.artifact, a.sha256, a.check)
        if row["kind"] == "milestone":
            need(not a.leave or db.execute("SELECT count(*) FROM log WHERE op='done' AND run=?", (run,)).fetchone()[0],
                 "first milestone must continue automatically")
            need(proof["mode"] == "independent" and proof["reviewer"] != run, "independent check required")
        state = "done"
    elif op == "block":
        note, state = line(a.reason), "blocked"
    elif op in ("save", "park"):
        p = child(area, a.record)
        need(a.record.startswith("work/" + a.key + "/") and digest(p) == a.sha256, "bad checkpoint")
        note, state = a.record, "active" if op == "save" else "ready"
        proof = {"file": a.record, "sha256": a.sha256}
        need(not row["proof"] or json.loads(row["proof"]).get("sha256") != a.sha256, "unchanged checkpoint")
    else:
        raise ValueError("unsupported command")
    need(op == "block" or not stop(db, area), "paused")
    db.execute("UPDATE jobs SET state=?,note=?,proof=?,token=?,changed=? WHERE key=?",
               (state, note, json.dumps(proof) if proof else None,
                a.ticket if state == "active" else None, int(time.time()), a.key))
    audit(db, op, a.key, run, proof)
    result = {"key": a.key, "state": state}
    if op in ("done", "block") and not a.leave:
        result["next"] = claim(db, area, run)
    return result


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--root", required=True)
    parser.add_argument("--lane", choices=LANES, required=True)
    sub = parser.add_subparsers(dest="action", required=True)
    for name, req in {
        "init":"plan", "claim":"", "backlog":"", "status":"", "events":"", "verify":"",
        "pause":"reason","resume":"reason","guard":"key ticket","add":"key ticket plan",
        "save":"key ticket record sha256","park":"key ticket record sha256",
        "done":"key ticket artifact sha256 check","block":"key ticket reason",
        "release":"key reason record sha256","recover":"key run changed record sha256",
    }.items():
        p = sub.add_parser(name)
        for field in req.split():
            p.add_argument("--" + field, required=True, type=int if field == "changed" else str)
        if name == "claim":
            p.add_argument("--run")
        if name == "events":
            p.add_argument("--after", type=int, default=0)
        if name in ("done", "block"):
            p.add_argument("--leave", action="store_true")
    a = parser.parse_args()
    need(Path(a.root).absolute() == LOCAL_ROOT, "different project root")
    if hasattr(a, "ticket"):
        need(re.fullmatch("[0-9a-f]{32}", a.ticket), "invalid ticket")
    tmp = None
    if a.action == "init":
        area = plain(Path(a.root).absolute()) / a.lane
        area.mkdir(exist_ok=True)
        plain(area)
        final = area / "line.sqlite3"
        need(not os.path.lexists(final), "queue already exists")
        tmp = area / ("init-" + secrets.token_hex(16) + ".sqlite3")
        with tmp.open("xb"):
            pass
    try:
        db, area = open_queue(a.root, a.lane, tmp,
                              a.action in ("status", "events", "backlog", "guard", "verify"))
        try:
            result = action(db, area, a)
            db.commit()
        finally:
            db.close()
        if tmp:
            if os.name == "nt":
                os.rename(tmp, final)  # fails if the destination exists
            else:
                os.link(tmp, final)
    finally:
        if tmp:
            tmp.unlink(missing_ok=True)
    print(json.dumps(result, ensure_ascii=False))


if __name__ == "__main__":
    sys.exit("Use progress.py for validated queue operations.")
