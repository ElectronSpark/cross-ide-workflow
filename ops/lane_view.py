"""Metadata-only view of dispatch.py v1. No initialization, claims or history fallback."""
import argparse
from contextlib import closing
import json
from pathlib import Path
import re
import sqlite3
import stat
import sys
import time

SOURCE = "continuous-v1"
LOCAL_ROOT = Path(__file__).resolve().parents[1] / "runtime" / SOURCE
PREFIX = {"program": "P", "content": "C"}
OPS = frozenset(("start", "queued", "claimed", "save", "park", "block", "done",
                 "pause", "resume", "release", "damaged", "quarantined",
                 "routed", "intent", "outcome", "integrated"))
MAX_SEQ = 2**53 - 1
DEFAULT_LIMIT = 20
MAX_LIMIT = 100
TOOL = dict(
    name="km_lane_view",
    description="Current continuous-v1 queues. Read-only metadata for work sessions. "
                "Omit lane for both, key for one task, after for events newer than a lane sequence. "
                "No claim, grant, proof verification or access to separate collaboration tasks.",
    inputSchema=dict(type="object", additionalProperties=False, required=[], properties={
        "lane": dict(type="string", enum=list(PREFIX)),
        "key": dict(type="string", pattern=r"^[PC]-[0-9]{3,6}$"),
        "after": dict(type="integer", minimum=0, maximum=MAX_SEQ,
                      description="Exclusive event sequence. Select one lane. Default is the latest page."),
        "before": dict(type="integer", minimum=1, maximum=MAX_SEQ,
                       description="Exclusive task cursor from next_before. Select one lane."),
        "limit": dict(type="integer", minimum=1, maximum=MAX_LIMIT, default=DEFAULT_LIMIT),
    }),
    annotations=dict(readOnlyHint=True, destructiveHint=False, openWorldHint=False))


def check(condition):
    if not condition:
        raise ValueError()


def number(value, low=0):
    check(type(value) is int and low <= value <= MAX_SEQ)
    return value


def valid_key(key, lane):
    check(type(key) is str and re.fullmatch(PREFIX[lane] + r"-[0-9]{3,6}", key))
    return key


def options(args):
    check(type(args) is dict and args.keys() <= TOOL["inputSchema"]["properties"].keys())
    lane = args.get("lane")
    check("lane" not in args or (type(lane) is str and lane in PREFIX))
    if "key" in args:
        key = args["key"]
        check(type(key) is str and key)
        lane = lane or ("program" if key[0] == "P" else "content")
        valid_key(key, lane)
    if "after" in args:
        check(lane and number(args["after"]) >= 0)
    if "before" in args:
        check(lane and "key" not in args and number(args["before"], 1))
    limit = number(args.get("limit", DEFAULT_LIMIT), 1)
    check(limit <= MAX_LIMIT)
    return ([lane] if lane else list(PREFIX)), args.get("key"), args.get("after"), args.get("before"), limit


def inspect_path(path, directory=False):
    s = path.lstat()
    check(not (getattr(s, "st_file_attributes", 0) & 0x400))
    check(stat.S_ISDIR(s.st_mode) if directory else stat.S_ISREG(s.st_mode) and s.st_nlink == 1)
    return s


def queue_path(root, lane):
    check(root == LOCAL_ROOT)
    check(root.is_absolute() and ".." not in root.parts and not root.anchor.startswith(("\\\\", "//")))
    check(not any(":" in part for part in root.parts[1:]))
    area = root / lane
    for path in (*reversed(area.parents), area):
        inspect_path(path, directory=True)
    path = area / "line.sqlite3"
    inspect_path(path)
    check(path.resolve(strict=True) == path)
    # SQLite can create -shm even for read-only WAL connections. Dispatch v1
    # uses rollback journaling. Reject WAL rather than bypassing SQLite locks.
    for suffix in ("-wal", "-shm", "-journal"):
        try:
            inspect_path(path.with_name(path.name + suffix))
        except FileNotFoundError:
            continue
        check(suffix == "-journal")
    with path.open("rb") as f:
        h = f.read(20)
    check(h[:16] == b"SQLite format 3\0" and h[18:20] == b"\1\1")
    return path


def stopped(folder):
    try:
        (folder / "STOP").lstat()
        return True
    except FileNotFoundError:
        return False


def summary(db, lane, root):
    # Never fetch stop reasons, origin, goal, basis, note, run or token.
    marker = LOCAL_ROOT.parents[1] / "ops" / "project.json"
    inspect_path(marker.parent, directory=True)
    inspect_path(marker)
    project = json.loads(marker.read_bytes())
    check(isinstance(project, dict) and project.get("format") == "workflow-local-v1"
          and project.get("schema") == 1 and type(project.get("project_id")) is str
          and re.fullmatch(r"km-[0-9a-f]{24}", project["project_id"]))
    records = db.execute("""SELECT lane=? AND root=? AND version=1 AND origin=?,
        stop IS NOT NULL AND stop<>'' FROM meta LIMIT 2""", (lane, str(root), project["project_id"])).fetchall()
    check(len(records) == 1 and records[0][0] == 1)
    counts = dict(ready=0, waiting=0, blocked=0, done=0, total=0)
    active = updated = next_ready = None
    for key, state, changed, unlocked in db.execute("""
            SELECT j.key,j.state,j.changed,j.prior IS NULL OR p.state='done'
            FROM jobs j LEFT JOIN jobs p ON j.prior=p.key ORDER BY j.rowid"""):
        valid_key(key, lane)
        counts["total"] += 1
        if state == "active":
            check(active is None)
            active, updated = key, number(changed)
        elif state == "ready" and unlocked:
            next_ready = next_ready or key
            counts["ready"] += 1
        elif state in ("ready", "blocked", "done"):
            counts["waiting" if state == "ready" else state] += 1
        else:
            raise ValueError()
    if counts["ready"] >= 2:
        # Progress uses only the last two effects and already eligible rows.
        recent = db.execute("""SELECT json_extract(detail,'$.effect') FROM log
                            WHERE op='outcome' ORDER BY seq DESC LIMIT 2""").fetchall()
        if recent == [("support",), ("support",)]:
            resume = db.execute("SELECT proof IS NOT NULL FROM jobs WHERE key=?", (next_ready,)).fetchone()
            if not resume[0]:
                candidate = db.execute("""SELECT j.key FROM jobs j
                    LEFT JOIN jobs p ON j.prior=p.key
                    WHERE j.state='ready' AND (j.prior IS NULL OR p.state='done')
                    AND (SELECT json_extract(t.detail,'$.effect') FROM log t
                         WHERE t.op='intent' AND t.key=j.key ORDER BY seq DESC LIMIT 1)
                         IN ('product','integration') ORDER BY j.rowid LIMIT 1""").fetchone()
                if candidate:
                    next_ready = valid_key(candidate[0],lane)
    seq = number(db.execute("SELECT max(seq) FROM log").fetchone()[0], 1)
    return dict(counts, paused=bool(records[0][1]) or stopped(root) or stopped(root / lane),
                active=active, updated=updated, next_ready=next_ready, last_seq=seq,
                stale=bool(active and int(time.time()) - updated > 3600))


def job(row, lane):
    cursor, key, kind, state, prior, changed, has_proof, sha, mode, review = row
    number(cursor, 1)
    valid_key(key, lane)
    check(kind in ("work", "milestone") and state in ("ready", "active", "blocked", "done"))
    if prior is not None:
        valid_key(prior, lane)
    if changed is not None:
        number(changed)
    result = dict(id=f"{SOURCE}/{lane}/{key}", key=key, kind=kind, state=state,
                  prior=prior, changed=changed)
    if state == "done" or has_proof:
        check(type(sha) is str and re.fullmatch("[0-9a-f]{64}", sha))
        if state == "done":
            check(mode in ("regression", "independent"))
            check(type(review) is str and re.fullmatch("[0-9a-f]{64}", review))
            result["receipt"] = dict(sha256=sha, check_sha=review, mode=mode)
        else:
            result["checkpoint"] = dict(sha256=sha)
    return result


def read(db, root, lane, key, after, before, limit):
    db.execute("PRAGMA query_only=ON")
    db.execute("PRAGMA trusted_schema=OFF")
    db.execute("PRAGMA temp_store=MEMORY")
    db.execute("BEGIN")
    tables = {r[1] for r in db.execute("PRAGMA main.table_list") if r[2] == "table"}
    check({"jobs", "log", "meta"} <= tables)
    status = summary(db, lane, root)
    rows = db.execute("""SELECT rowid,key,kind,state,prior,changed,proof IS NOT NULL,
        json_extract(proof,'$.sha256'),json_extract(proof,'$.mode'),json_extract(proof,'$.check_sha')
        FROM jobs WHERE (? IS NULL OR key=?) AND (? IS NULL OR rowid<?)
        ORDER BY rowid DESC LIMIT ?""", (key, key, before, before, limit+1)).fetchall()
    if key and not rows:
        return dict(ok=False, code="NOT_FOUND")
    jobs = [job(row, lane) for row in rows[:limit]]
    before_cursor = rows[limit-1][0] if len(rows) > limit else None
    # Last page by default. Explicit after=0 starts an ordered replay.
    order = "DESC" if after is None else "ASC"
    events = db.execute("""SELECT seq,ts,op,key FROM log
        WHERE seq>? AND (? IS NULL OR key=?) ORDER BY seq """ + order + " LIMIT ?",
        (after or 0, key, key, limit+1)).fetchall()
    page = []
    for seq, ts, op, event_key in events[:limit]:
        number(seq, 1)
        number(ts)
        if event_key is not None:
            valid_key(event_key, lane)
        page.append(dict(id=f"{SOURCE}/{lane}/{seq}", seq=seq, ts=ts,
                         op=op if op in OPS else "other", key=event_key))
    if after is None:
        page.reverse()
    return dict(ok=True, status=status, jobs=jobs, next_before=before_cursor, events=page,
                next_after=page[-1]["seq"] if page else after,
                more_events=len(events)>limit and after is not None,
                earlier_events=len(events)>limit and after is None)


def query(root, args):
    result = dict(ok=False, source=SOURCE, historical=False, read_only=True)
    try:
        lanes, *filters = options(args)
    except (ValueError, TypeError):
        return dict(result, code="ARGUMENTS")
    views = {}
    for lane in lanes:
        try:
            path = queue_path(Path(root), lane)
            with closing(sqlite3.connect(path.as_uri() + "?mode=ro", uri=True,
                                         isolation_level=None, timeout=0.25)) as db:
                views[lane] = read(db, Path(root), lane, *filters)
        except sqlite3.Error as exc:
            busy = getattr(exc, "sqlite_errorcode", None) in (sqlite3.SQLITE_BUSY, sqlite3.SQLITE_LOCKED)
            views[lane] = dict(ok=False, code="LANE_BUSY" if busy else "LANE_UNAVAILABLE")
        except (ValueError, OSError, RuntimeError, OverflowError, TypeError):
            views[lane] = dict(ok=False, code="LANE_UNAVAILABLE")
    result.update(ok=all(v["ok"] for v in views.values()), lanes=views)
    return result


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise ValueError()


def main():
    parser = Parser(prog="lane_view.py", description=__doc__, allow_abbrev=False,
                    argument_default=argparse.SUPPRESS)
    parser.add_argument("--root", type=Path, required=True)
    parser.add_argument("--lane", choices=PREFIX)
    parser.add_argument("--key")
    for name in ("after", "before", "limit"):
        parser.add_argument("--" + name, type=int)
    try:
        args = vars(parser.parse_args())
        output = query(args.pop("root"), args)
    except ValueError:
        output = dict(ok=False, code="ARGUMENTS")
    print(json.dumps(output, separators=(",", ":"), sort_keys=True))
    return 0 if output["ok"] else 2


if __name__ == "__main__":
    sys.exit(main())
