"""One idempotent route for an explicit user order, from any ordinary IDE.
A request reference is a deduplication key, never an authorization token.
No claiming, changing an existing assignment, sending messages or other actions.
"""
import argparse
import hashlib
import importlib.util
import json
from pathlib import Path
import re
import sqlite3
import sys


def load():
    path = Path(__file__).absolute().with_name("progress.py")
    if path.resolve(strict=True) != path or path.stat().st_nlink != 1 or hashlib.sha256(path.read_bytes()).hexdigest() != "d6cc131d2517b0b012986828e17b5bd23d337d72077e931520b1bd6adc755972":
        raise ValueError("version")
    spec = importlib.util.spec_from_file_location("progress", path)
    policy = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(policy)
    return policy


def route(a):
    p = load()
    q = p.q
    q.need(re.fullmatch(r"(?:program|content)/[A-Za-z0-9][A-Za-z0-9._-]{2,79}",a.ref), "invalid reference")
    lane = a.ref.split("/")[0]
    obj = {"goal":q.line(a.goal), "basis":q.line(a.basis,250), "expect":q.line(a.expect,320),
           "objective":a.objective, "effect":a.effect, "type":"milestone"}
    p.classification(lane,obj)
    ref = p.sha(p.normal(a.ref).encode())
    value = p.sha(json.dumps({k:p.normal(v) for k,v in obj.items()},sort_keys=True).encode())
    db,area=q.open_queue(a.root,lane,readonly=not a.register)
    try:
        for old in db.execute("SELECT key,detail FROM log WHERE op='routed' ORDER BY seq"):
            link=json.loads(old["detail"])
            if link["ref"]==ref:
                return {"state":"existing" if link["value"]==value else "conflict","id":old["key"]}
        goal=p.normal(obj["goal"])
        for row in db.execute("SELECT key,goal FROM jobs"):
            if p.normal(row["goal"])==goal:
                return {"state":"check_existing","id":row["key"]}
        if q.stop(db,area):
            return {"state":"paused"}
        if db.execute("SELECT 1 FROM jobs WHERE state='active'").fetchone():
            return {"state":"busy"}
        info=p.plan_checks(db,lane,[dict(obj,id="pending")])[0][1]
        if not a.register:
            return {"state":"new"}
        key="%s-%03d" % (q.LANES[lane],1+max((int(r[0][2:]) for r in db.execute("SELECT key FROM jobs")),default=0))
        q.plan(db,lane,[dict(obj,id=key)])
        q.audit(db,"intent",key,payload=dict(**info,source="user-request",expectation=obj["expect"]))
        q.audit(db,"routed",key,payload={"ref":ref,"value":value,"client":a.client})
        q.need(not q.stop(db,area),"paused")
        db.commit()
        return {"state":"queued","id":key}
    finally:
        db.close()


if __name__=="__main__":
    parser=argparse.ArgumentParser()
    for arg in ("root","ref","goal","basis","expect","objective","effect"):
        parser.add_argument("--"+arg,required=True)
    parser.add_argument("--client",choices=("codex","claude","antigravity"),required=True)
    parser.add_argument("--register",action="store_true")
    try:
        print(json.dumps(route(parser.parse_args())))
    except (ValueError,TypeError,KeyError,sqlite3.Error,OSError,AttributeError):
        print(json.dumps({"state":"check-request"}))
        sys.exit(2)
