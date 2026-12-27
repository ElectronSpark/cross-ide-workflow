"""Synthetic checkpoints only."""
from datetime import datetime, timezone
import json
import unittest
from uuid import uuid4

if __package__:
    from . import supervision_gate as g
else:
    import supervision_gate as g


def iso(seconds):
    return datetime.fromtimestamp(seconds, timezone.utc).isoformat()


class Gate(unittest.TestCase):
    def setUp(self):
        owner = str(uuid4())
        self.args = dict(owner=owner, now_ms=100_000, config_sha256=g.digest(b"policy"),
                         acknowledged=[], pending=None, stopped=False, verified=True)
        self.doc = dict(schema=g.SCHEMA, owner_thread_id=owner, checked_at=iso(90),
                        checkpoint_id="redacted-value", monitoring_required=True,
                        next_check_at=iso(98), state="running", private="hidden")

    def check(self, **kwargs):
        return g.observe(self.doc, **dict(self.args, **kwargs))

    def test_redacted(self):
        result = self.check()
        self.assertEqual(result["action"], "verify_native_idle")
        self.assertNotIn("redacted-value", json.dumps(result))
        self.assertNotIn("hidden", json.dumps(result))
        self.assertEqual(self.args["acknowledged"], [])

    def test_dedupe(self):
        old = self.check()["event"]
        self.doc.update(checked_at=iso(99))
        self.assertEqual(self.check(acknowledged=[old])["action"], "already_acknowledged")
        self.doc.update(checkpoint_id="new", state="attention")
        self.assertEqual(self.check(pending=old)["action"], "reconcile")
        self.assertNotEqual(old, self.check(acknowledged=[old])["event"])
        self.assertEqual(self.check(acknowledged=[old])["seq"], 2)

    def test_ineligible(self):
        for edit in (dict(state="paused"), dict(state="complete"), dict(monitoring_required=False),
                     dict(next_check_at=iso(101))):
            self.assertEqual(g.observe(dict(self.doc, **edit), **self.args)["action"], "observe_only")
        for edit in (dict(owner_thread_id=str(uuid4())), dict(monitoring_required=1),
                     dict(checked_at=iso(101)), dict(state="other"), dict(checked_at=iso(90)[:10]),
                     dict(checkpoint_id=" "), dict(schema="unknown")):
            self.assertEqual(g.observe(dict(self.doc, **edit), **self.args)["action"], "hold_and_reconcile")

    def test_freshness_and_binding(self):
        baseline = self.check()
        self.assertEqual(self.check(stamp=100_000, now_ms=160_000), baseline)
        self.assertNotEqual(self.check(config_sha256=g.digest(b"new")), baseline)
        self.doc.update(checked_at=iso(99))
        self.assertNotEqual(self.check(), baseline)
        for edit in (dict(stamp=100_000, now_ms=160_001), dict(stamp=97_000),
                     dict(verified=1), dict(acknowledged=None), dict(pending="invalid"),
                     dict(stopped=None), dict(acknowledged=[baseline["event"]]*2)):
            self.assertEqual(self.check(**edit)["action"], "hold_and_reconcile")
        self.assertEqual(self.check(stopped=True)["action"], "stopped")


if __name__ == "__main__":
    unittest.main()
