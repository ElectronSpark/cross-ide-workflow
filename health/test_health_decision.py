import unittest
from copy import deepcopy
if __package__:
    from . import health_decision as g
else:
    import health_decision as g

MONITOR = "test-monitor"

BASE=100000


def wake(i=0,**kwargs):
    t=BASE+i*900
    return dict(dict(kind="heartbeat",scheduled_at=t,now=t,monitor_id=MONITOR,busy=False),**kwargs)


def row(**kwargs):
    return dict(dict(role="program",target="left",evidence="a"*64,reason=g.FAULT,
                     first_at=BASE-900,bound=True,list_status="idle",wait_status="idle",
                     no_pending=True,no_inflight=True,stop=False,approval=False,read_material=False,
                     external=False,process_exited=True),**kwargs)


def task(**kwargs):
    return row(**dict(dict(reason="continue",healthy_channel=True,eligible=True),**kwargs))


def decide(state, wake, items):
    return g.decide(state, wake, items, monitor_id=MONITOR)


def tick(state,i,*items):
    return decide(state,wake(i),items)


class Decisions(unittest.TestCase):
    def test_unconfigured_monitor_holds(self):
        for identity in (None, "", " ", 1):
            initial = g.initial()
            output, plan = g.decide(initial, wake(monitor_id=identity), [task()], monitor_id=identity)
            self.assertEqual(initial, output)
            self.assertEqual(plan, [dict(action="hold", reason="unknown_trigger")])

    def test_common_incident_bounded_delays(self):
        a=row(first_at=BASE)
        b=row(role="content",target="right",first_at=BASE)
        s,d=tick(g.initial(),0,a,b)
        self.assertEqual([r["reason"] for r in d[1:]],["backoff","backoff"])
        s,d=tick(s,1,a,b)
        self.assertEqual([r["action"] for r in d[1:]],["technical_check","hold"])
        s=g.acknowledge(s,d[1]["key"],"1"*64,at=BASE+900,result="failed")
        s,d=tick(s,2,b,a)
        self.assertEqual(d[1]["due"],BASE+2700)
        s,d=tick(s,3,b,a)
        self.assertEqual(d[1]["action"],"technical_check")
        s=g.acknowledge(s,d[1]["key"],"2"*64,at=BASE+2700,result="failed")
        s,d=tick(s,15,row(target="left-alternate"),row(target="right-alternate",role="content"))
        self.assertEqual([v["reason"] for v in d[1:]],["await_new_evidence"]*2)
        self.assertEqual(len(s["used"]),2)
        s,d=tick(s,16,row(evidence="b"*64))
        self.assertEqual(d[1]["reason"],"evidence_unconfirmed")
        s,d=tick(s,17,row(evidence="b"*64,changed_from="a"*64,change_verified=True))
        self.assertEqual(d[1]["reason"],"backoff")

    def test_unreceived_and_wrong_receipts(self):
        s,d=tick(g.initial(),0,row())
        key=d[1]["key"]
        s,d=tick(s,3,row(role="content",target="right",evidence="e"*64))
        self.assertEqual(d[1]["reason"],"unreceived")
        for k,result in ((key,"unknown"),("b"*64,"failed"),(key,"received")):
            with self.assertRaises(ValueError):
                g.acknowledge(s,k,"1"*64,at=BASE+120,result=result)
        self.assertIn(key,s["pending"])

    def test_independent_route_only(self):
        s,d=tick(g.initial(),0,task(role="other",target="z"),row(),
                 task(role="other",target="z",independent_channel=True),
                 task(role="c",target="c",independent_channel=True,healthy_channel=False))
        self.assertEqual([e["action"] for e in d[1:]],["hold","technical_check","continue_normal","hold"])

    def test_fail_closed(self):
        for k,v in dict(list_status="notLoaded",wait_status="notLoaded",
                process_exited=False,stop=True,approval=True,external=True,read_material=True,
                no_pending=False,no_inflight=False,bound=False).items():
            for r in (row(**{k:v}),row()):
                if r[k]!=v: del r[k]
                s,d=tick(g.initial(),0,r)
                self.assertEqual(d[1]["action"],"hold",k)
                self.assertFalse(s["pending"])

    def test_repeated_manual_and_missed(self):
        s=g.initial()
        u,d=decide(s,wake(kind="manual"),[row()])
        self.assertEqual(u,s)
        self.assertEqual(d,[dict(action="manual_read_only")])
        for i in (1,2):
            s,d=decide(s,wake(i,busy=True),[row()])
            self.assertEqual(d[0]["action"],"hold")
        s,d=tick(s,4)
        self.assertEqual(d,[dict(action="check_current",catch_up=True)])
        s,d=tick(s,4,row())
        self.assertEqual(len(d),1)
        s,d=tick(s,5)
        self.assertFalse(d[0]["catch_up"])
        s,d=decide(s,wake(6,now=BASE+7*900),[row()])
        self.assertEqual(d[0]["reason"],"missed_no_replay")

    def test_ordinary_identity(self):
        s=g.initial()
        snapshot=deepcopy(s)
        s1,d=tick(s,1,task())
        self.assertEqual(s,snapshot)
        k=d[1]["key"]
        s2=g.acknowledge(s1,k,"2"*64,at=BASE+901,result="received")
        s2,d=tick(s2,2,task(display_name="changed",at="new"))
        self.assertEqual(d[1]["reason"],"already_recorded")
        s2,d=tick(s2,3,task(evidence="f"*64,changed_from="a"*64,change_verified=True))
        self.assertEqual(d[1]["action"],"continue_normal")
        with self.assertRaises(ValueError):
            g.acknowledge(s2,d[1]["key"],"2"*64,at=BASE+3000,result="received")

    def test_technical_success_never_releases(self):
        s,d=tick(g.initial(),1,row())
        s=g.acknowledge(s,d[1]["key"],"2"*64,at=BASE+901,result="passed")
        s,d=tick(s,2,row(),task(read_material=True))
        self.assertEqual([e["action"] for e in d[1:]],["hold","hold"])

    def test_unknown_trigger_or_corruption(self):
        for w in (wake(monitor_id="other"),wake(busy=None),wake(kind="other")):
            self.assertEqual(decide(g.initial(),w,[row()])[1][0]["action"],"hold")
        with self.assertRaises(ValueError):tick({},1,row())
        with self.assertRaises(ValueError):tick(g.initial(),1,row(evidence="timestamp"))


class Regression(unittest.TestCase):
    def test_cadence_and_lateness(self):
        for minutes in (15,30):
            s,_=tick(g.initial(),0)
            normal=minutes//15
            s,d=decide(s,wake(normal,interval_minutes=minutes,now=BASE+minutes*120-1),[])
            self.assertEqual(d,[dict(action="check_current",catch_up=False)])
            s,d=decide(s,wake(3*normal,interval_minutes=minutes),[])
            self.assertTrue(d[0]["catch_up"])
            s,d=decide(s,wake(4*normal,interval_minutes=minutes),[])
            self.assertFalse(d[0]["catch_up"])
        for minutes in (0,True,15.0,20):
            s,d=decide(g.initial(),wake(interval_minutes=minutes),[task()])
            self.assertEqual(s,g.initial())
            self.assertEqual(d[0]["action"],"hold")

    def test_backoff_not_doubled_on_30_minute_cadence(self):
        s,d=decide(g.initial(),wake(interval_minutes=30),[row(first_at=BASE)])
        self.assertEqual(d[1]["due"],BASE+900)
        s,d=decide(s,wake(2,interval_minutes=30),[row()])
        s=g.acknowledge(s,d[1]["key"],"1"*64,at=BASE+1801,result="failed")
        self.assertEqual(s["outage"]["due"],BASE+3601)

    def test_new_reason_same_identity(self):
        s,d=tick(g.initial(),0,task())
        s=g.acknowledge(s,d[1]["key"],"1"*64,at=BASE,result="received")
        s,d=tick(s,1,task(reason="other-label"))
        self.assertEqual(d[1]["reason"],"already_recorded")
        s,d=tick(s,2,task(reason="new-label",evidence="b"*64))
        self.assertEqual(d[1]["reason"],"evidence_unconfirmed")
        s,d=tick(s,3,task(reason="new-label",evidence="b"*64,change_verified=True,changed_from="a"*64))
        self.assertEqual(d[1]["action"],"continue_normal")

    def test_truncated_ledger(self):
        for item,result in ((task(),"received"),(row(),"failed")):
            s,d=tick(g.initial(),0,item)
            s=g.acknowledge(s,d[1]["key"],"1"*64,at=BASE,result=result)
            for bad in (dict(used=[]),dict(receipts=[]),dict(used=["f"*64]),dict(versions={})):
                corrupt=dict(s,**bad)
                with self.assertRaises(ValueError):tick(corrupt,1,task(independent_channel=True))

    def test_suspect_survives_omission(self):
        for flag in (dict(wait_status="notLoaded"),dict(list_status="busy"),dict(stop=True),
                     dict(process_exited=False),dict(approval=True),dict(read_material=True)):
            s,_=tick(g.initial(),0,row(**flag))
            s,_=tick(s,1)
            s,d=tick(s,2,task(),task(role="other",target="ticket"),
                     task(role="other",target="ticket",independent_channel=True))
            self.assertEqual([x["action"] for x in d[1:]],["hold","hold","continue_normal"])
            s,d=tick(s,3,row())
            self.assertEqual(d[1]["action"],"technical_check")

    def test_manual_keeps_pending_and_missed(self):
        s,d=tick(g.initial(),0,row())
        s,d=decide(s,wake(1,busy=True),[])
        before=deepcopy(s)
        for i in range(2,7):
            s,d=decide(s,wake(i,kind="manual"),[row(),task()])
            self.assertEqual(s,before)
            self.assertEqual(d,[dict(action="manual_read_only")])
        s,d=tick(s,2,row())
        self.assertTrue(d[0]["catch_up"])
        self.assertEqual(d[1]["reason"],"unreceived")

    def test_legacy_no_silent_reset(self):
        old=g.initial()
        old.pop("suspects")
        old["version"]=1
        self.assertEqual(tick(old,0)[0]["version"],2)
        old.update(used=["a"*64],receipts=["b"*64])
        with self.assertRaises(ValueError): tick(old,0)


if __name__=="__main__":unittest.main()
