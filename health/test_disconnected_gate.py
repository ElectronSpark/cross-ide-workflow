"""Synthetic only. No filesystem, database or service fixtures."""
from hashlib import sha256
from uuid import uuid4
from copy import deepcopy
import unittest
if __package__:
    from . import disconnected_gate as g
else:
    import disconnected_gate as g

OWNERS = [str(uuid4()) for _ in range(3)]
ROOTS = {owner: "/synthetic/" + name for owner, name in zip(OWNERS, ["left","right","supervisor"])}


def sample(owner,turn,status):
    def digest(s):return sha256(s.encode()).hexdigest()
    guard=dict(owner=owner,turn=turn,at=2988,receipt_sha256=digest("guard"),
               **dict.fromkeys(g.GUARD,True))
    rounds=[]
    for n in (2990,2994):
        l=dict(method="list_threads",owner=owner,at=n,receipt_sha256=digest(str(n)),
               status=status,host="local",root=ROOTS[owner],archived=False)
        w=dict(method="wait_threads",owner=owner,at=n+1,receipt_sha256=digest(str(n+1)),
               status=status,turn=turn,turn_status="completed",error=None,unresolved=False,
               last_tool_status="completed")
        rounds.append(dict(list=l,wait=w))
    return dict(guard=guard,rounds=rounds)

class Tests(unittest.TestCase):
    def setUp(self):
        self.owner=sorted(OWNERS)[0]
        self.turn=str(uuid4())
        self.n=sample(self.owner,self.turn,"notLoaded")
    def check(self,n,expected="hold",**kw):
        opts=dict(roots=ROOTS,owner=self.owner,turn=self.turn,now=3000,not_before=2901)
        self.assertEqual(g.evaluate(n,**{**opts,**kw}),expected)
    def test_real_status_retained(self):
        for owner in OWNERS:
            for state in ("idle","notLoaded"):
                n=sample(owner,self.turn,state);copy=deepcopy(n)
                self.check(n,state,owner=owner)
                self.assertEqual(copy,n)
    def test_no_mixed_observations(self):
        for mask in range(1,15):
            n=deepcopy(self.n)
            for i in range(4):
                if mask&(1<<i):n["rounds"][i//2][("list","wait")[i%2]]["status"]="idle"
            self.check(n)
    def test_exact_schema(self):
        for path in [("guard",),("rounds",0,"list"),("rounds",1,"wait")]:
            n=deepcopy(self.n); row=n
            for k in path:row=row[k]
            for k in list(row):
                v=row.pop(k);self.check(n);row[k]=v
            row["unexpected"]=True;self.check(n)
        for invalid in (None,False,[],[{},{}],{"guard":1},{"rounds":[None,None],"guard":{}}):self.check(invalid)
    def test_guard_must_come_first(self):
        for flag in g.GUARD:
            for value in (False,None,1):
                n=deepcopy(self.n);n["guard"][flag]=value;self.check(n)
        n=deepcopy(self.n);n["guard"]["at"]=2991;self.check(n)
    def test_identity(self):
        self.check(self.n,owner="unknown")
        self.check(self.n,turn=str(uuid4()))
        for name,v in (("root","/synthetic/other"),("archived",True),("host","remote"),("status","running"),("owner",str(uuid4()))):
            n=deepcopy(self.n);n["rounds"][1]["list"][name]=v;self.check(n)
    def test_supervision_root_separation(self):
        for roots in (None, {}, {self.owner:"relative"}, {self.owner:"/a/../b"}):
            self.check(self.n, roots=roots)
        supervisor=OWNERS[-1]
        for owner in OWNERS:
            n=sample(owner,self.turn,"notLoaded")
            for r in n["rounds"]:
                r["list"]["root"]=ROOTS[OWNERS[0]] if owner==supervisor else ROOTS[supervisor]
            self.check(n,owner=owner)
    def test_wait_errors(self):
        for name,v in (("status","busy"),("status","not_loaded"),("turn",str(uuid4())),("turn_status","failed"),
                       ("last_tool_status","running"),("error",False),("unresolved",True),("unresolved",0)):
            n=deepcopy(self.n);n["rounds"][1]["wait"][name]=v;self.check(n)
    def test_two_distinct_rounds(self):
        for count in (0,1,3):
            n=deepcopy(self.n);n["rounds"]=(n["rounds"]*2)[:count];self.check(n)
        n=deepcopy(self.n);n["rounds"][1]["wait"]["receipt_sha256"]=n["rounds"][0]["wait"]["receipt_sha256"];self.check(n)
    def test_chronology(self):
        self.check(self.n,now=3049)
        self.check(self.n,now=2994)
        self.check(self.n,not_before=2990)
        self.check(self.n,not_before=True)
        n=deepcopy(self.n);n["rounds"].reverse();self.check(n)
if __name__=="__main__":unittest.main()
