"""Read-only capacity simulations. All identifiers are generated in memory."""
from copy import deepcopy
import unittest
from uuid import uuid4

if __package__:
    from . import flow_capacity as g
else:
    import flow_capacity as g


def uid():
    return str(uuid4())


def task(role, job="primary", kind="author"):
    return dict(role=role, target=g.stamp(["target", role]), basis=g.stamp(["basis", role]),
                job=job, kind=kind, eligible=True)


def live(request, state="running", who=None):
    return dict(g.identity(request), id=who or uid(), state=state)


def received(row):
    return dict(row, state="received", receipt_sha256=g.stamp(row))


class CapacityTests(unittest.TestCase):
    def setUp(self):
        owner, turn = uid(), uid()
        self.options = dict(owner=owner, turn=turn, now=100, blocked_ids=[owner],
                            events=[], head=None, verified=True)
        self.scope = dict(job="primary", other=None, source=g.stamp("source"),
                          claim=1, pair=g.stamp(None))
        self.inv = dict(owner=owner, turn=turn, checked_at=100, limit=3, native_complete=True,
                        receipts_complete=True, reconciled=True, clear=True, native=[], receipts=[])

    def call(self, requests, **options):
        return g.plan(self.scope, self.inv, requests, **dict(self.options, **options))

    def append_event(self, action, row):
        event = dict(action=action, previous=self.options["head"], observed=100,
                     claim=self.scope["claim"], pair=self.scope["pair"], updates=[row])
        self.options["events"].append(event)
        self.options["head"] = g.stamp(event)

    def test_balanced_order_and_preview_only(self):
        self.scope.update(other="secondary", pair=g.stamp("paired"))
        jobs = [task("a2"), task("b2", "secondary"), task("a1"), task("b1", "secondary")]
        for n in range(5):
            self.inv["limit"] = n
            before = deepcopy([jobs, self.inv, self.scope, self.options])
            plan = self.call(jobs)
            self.assertEqual([x["role"] for x in plan["assignments"]], ["a1","b1","a2","b2"][:n])
            self.assertTrue(all(x["mode"] == "memory_only" for x in plan["assignments"]
                                if x["job"] == "secondary"))
            self.assertEqual(len(plan["deferred"]), 4-n)
            self.assertEqual(self.call(jobs[::-1]), plan)
            self.assertEqual(before, [jobs, self.inv, self.scope, self.options])
        self.inv.update(limit=2, native=[live(task("a1"))])
        self.assertEqual(self.call(jobs)["assignments"][0]["role"], "b1")
        self.assertEqual(self.call([task("bad", "secondary", "gap")])["action"], g.HOLD)

    def test_incomplete_stale_or_unsafe_inventory(self):
        actor = live(task("one"))
        for edit in (dict(verified=False), dict(blocked_ids=[]), dict(now=161), dict(turn=uid()),
                     dict(events=None), dict(head=g.stamp("missing"))):
            self.assertEqual(self.call([task("one")], **edit)["action"], g.HOLD)
        for edit in (dict(owner=uid()), dict(turn=uid()), dict(native_complete=False),
                     dict(receipts_complete=False), dict(clear=False), dict(reconciled=1),
                     dict(native=None), dict(limit=-1), dict(checked_at=101), dict(native=[actor]*2),
                     dict(native=[dict(actor, id=self.inv["owner"])]), dict(receipts=[received(actor)]),
                     dict(native=[actor], receipts=[received(actor)])):
            preview = g.plan(self.scope, dict(self.inv, **edit), [task("one")], **self.options)
            self.assertEqual(preview, dict(action=g.HOLD, assignments=[]))

    def test_unknown_and_in_flight_consume_capacity(self):
        item = task("one")
        for state in ("running", "completed", "failed", "pending_init", "shutdown"):
            self.inv["native"] = [live(item, state)]
            result = self.call([item])
            self.assertEqual(result["assignments"], [])
            self.assertEqual(result["capacity"]["occupied"], 1)
            expected = "collect" if state == "completed" else "hold"
            self.assertEqual(result["deferred"][0]["action"], expected)
        self.inv["native"] = [live(task("one", "other"))]
        self.assertEqual(self.call([item])["deferred"][0]["reason"], "assignment_conflict")
        self.assertEqual(self.call([item, dict(item, role="two")])["action"], g.HOLD)

    def test_no_redispatch_until_record(self):
        item = task("one")
        row = dict(self.call([item])["assignments"][0], status="reserved")
        self.append_event("reserve", row)
        self.assertEqual(self.call([item])["unmatched"], 1)
        self.assertEqual(self.call([item])["assignments"], [])
        actor = live(item, "completed")
        proof = received(actor)
        self.inv.update(native=[actor], receipts=[proof])
        result = self.call([item])
        self.assertEqual((result["record_due"], result["capacity"]["occupied"]), (1, 1))
        self.assertEqual(result["assignments"], [])
        self.append_event("record", dict(row, agent_id=actor["id"], status="received",
                                         receipt_sha256=proof["receipt_sha256"]))
        self.assertEqual(self.call([item])["deferred"][0]["action"], "reuse")
        delta = dict(item, basis=g.stamp("new"))
        self.assertEqual(self.call([delta])["assignments"], [])
        decision = self.call([dict(delta, changed_from=item["basis"])])["assignments"][0]
        self.assertEqual((decision["action"], decision["agent_id"]), ("resume", actor["id"]))
        self.inv.update(native=[], receipts=[])
        self.assertEqual(self.call([item])["assignments"], [])
        self.options["events"][0]["observed"] -= 1
        self.assertEqual(self.call([item])["action"], g.HOLD)

    def test_review_requires_frozen_candidate_and_no_outstanding_authors(self):
        review = task("review", kind="final_review")
        self.assertEqual(self.call([review])["action"], g.HOLD)
        review["candidate_frozen"] = True
        self.inv.update(native=[live(task("author"))])
        self.assertEqual(self.call([review])["deferred"][0]["reason"], "authors_outstanding")
        self.inv.update(native=[], limit=1)
        result = self.call([task("gap", kind="gap"), review])
        self.assertEqual(result["assignments"][0]["kind"], "final_review")
        self.assertIsNone(result["assignments"][0]["agent_id"])
        self.inv.update(native=[live(review)])
        self.assertEqual(self.call([task("other")])["deferred"][0]["reason"], "review_in_flight")
        original = dict(self.inv["native"][0], state="completed")
        self.inv.update(native=[original], receipts=[received(original)])
        renamed = dict(task("new-review", kind="final_review"), candidate_frozen=True)
        self.assertEqual(self.call([renamed])["deferred"][0]["reason"], "use_original_review")


if __name__ == "__main__":
    unittest.main()
