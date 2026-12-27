"""Synthetic, in-memory checks. No project configuration or fixtures needed."""

from dataclasses import asdict, replace
import json
from pathlib import Path
import sys
import unittest
from uuid import uuid4

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
try:
    from transfer import Event, Item, Policy, Watch, observe
finally:
    sys.path.pop(0)


def token():
    return uuid4().hex


class TransferTests(unittest.TestCase):
    def setUp(self):
        self.lead, self.owner, self.reviewer, self.lane = (token() for _ in range(4))
        self.keys = [token() for _ in range(3)]
        self.items = [Item(k, self.lane, tuple(self.keys[max(0, i - 1):i]))
                      for i, k in enumerate(self.keys)]
        self.policy = self.make(self.items)
        self.history = ()
        self.version = token()

    def make(self, items):
        return Policy(items, coordinator=self.lead, owners={self.lane: self.owner})

    def event(self, action, key=None):
        actor = {"review": self.reviewer, "offer": self.lead, "accept": self.lead}.get(action, self.owner)
        version = None if action in ("offer", "claim") else self.version
        return Event(key or self.keys[0], action, actor, token(), version)

    def add(self, *steps, key=None):
        for step in steps:
            event = self.event(step, key)
            self.history = self.policy.append(self.history, event, (*self.history, event))

    def rejected(self, event):
        with self.assertRaises(ValueError):
            self.policy.append(self.history, event, (*self.history, event))

    def test_empty_and_catalog_order(self):
        self.assertEqual(Policy([], coordinator=token(), owners={}).plan([], []), {})
        for invalid in (self.items[::-1], self.items * 2):
            with self.assertRaises(ValueError):
                self.make(invalid)

    def test_signoff_and_transitive_reconciliation(self):
        self.rejected(self.event("offer", self.keys[1]))
        for key in self.keys:
            self.add("offer", "claim", "land", "restore", "review", "accept", key=key)
        valid = set(self.history)
        valid.remove(next(e for e in self.history if e.action == "accept"))
        result = self.policy.plan(self.history, valid)
        for i, key in enumerate(self.keys):
            self.assertEqual(result[key].state, "conflict")
            self.assertEqual(result[key].blocked_by, self.items[i].depends)
            self.assertIsNone(result[key].next_action)
            self.assertEqual(result[key].version, self.version)
        restored = self.policy.plan(self.history, self.history)
        self.assertTrue(all(r.state == "accepted" for r in restored.values()))

    def test_revoked_predecessor_blocks_a_pending_offer(self):
        self.add("offer", "claim", "land", "restore", "review", "accept")
        self.add("offer", key=self.keys[1])
        event = self.event("claim", self.keys[1])
        valid = {e for e in (*self.history, event) if e.action != "accept"}
        with self.assertRaises(ValueError):
            self.policy.append(self.history, event, valid)

    def test_lane_exclusivity(self):
        self.policy = self.make([replace(i, depends=()) for i in self.items])
        self.add("offer", "claim")
        self.add("offer", key=self.keys[1])
        self.rejected(self.event("claim", self.keys[1]))
        self.rejected(self.event("offer", self.keys[2]))

    def test_return_requires_new_version_and_repeat_review(self):
        self.add("offer", "claim", "land", "restore", "review", "return")
        self.rejected(self.event("repair"))
        old = self.version
        self.version = token()
        self.add("repair")
        self.rejected(self.event("review"))
        self.add("restore")
        self.rejected(self.event("accept"))
        self.rejected(replace(self.event("review"), version=old))
        self.add("review", "accept")

    def test_distinct_receipts_and_reviewer(self):
        event = self.event("offer")
        with self.assertRaises(ValueError):
            self.policy.append((), event, [replace(event, actor=self.owner)])
        self.add("offer", "claim", "land", "restore")
        self.rejected(replace(self.event("review"), receipt=self.history[0].receipt))
        for actor in (self.owner, self.lead):
            self.rejected(replace(self.event("review"), actor=actor))


class ReminderTests(unittest.TestCase):
    def setUp(self):
        key, lane, lead, owner = (token() for _ in range(4))
        policy = Policy([Item(key, lane)], coordinator=lead, owners={lane: owner})
        log = [Event(key, "offer", lead, token()), Event(key, "claim", owner, token())]
        self.row = policy.plan(log, log)[key]
        self.flags = dict(scheduled=True, idle=True, pending=False, stopped=False,
                          channel_ok=True, interval=10, basis=token())

    def step(self, watch, now, **flags):
        return observe(watch, self.row, now=now, **(self.flags | flags))

    def test_manual_observation_does_not_consume_hint(self):
        watch, _ = self.step(None, 0)
        self.assertEqual(self.step(watch, 20, scheduled=False), (watch, None))
        self.assertIsNone(self.step(watch, 19)[1])
        sent, hint = self.step(watch, 20)
        self.assertTrue(hint)
        loaded = Watch(**json.loads(json.dumps(asdict(sent))))
        self.assertIsNone(self.step(loaded, 100)[1])

    def test_pause_or_changed_basis_resets_wait(self):
        for flag in (dict(stopped=True), dict(idle=False), dict(channel_ok=False),
                     dict(basis=token()), dict(basis=None)):
            watch, _ = self.step(None, 0)
            paused, hint = self.step(watch, 20, **flag)
            self.assertIsNone(hint)
            self.assertIsNone(self.step(paused, 21)[1])

    def test_pending_and_conflict_suppress_hint(self):
        watch, _ = self.step(None, 0)
        pending, _ = self.step(watch, 20, pending=True)
        self.assertIsNone(self.step(pending, 100)[1])
        self.row = replace(self.row, state="conflict")
        self.assertIsNone(self.step(watch, 100)[1])

    def test_clock_and_binding(self):
        watch, _ = self.step(None, 10)
        with self.assertRaises(ValueError):
            self.step(watch, 9)
        with self.assertRaises(ValueError):
            self.step(replace(watch, claim=token()), 30)

    def test_incomplete_checkpoint_or_observation(self):
        watch, _ = self.step(None, 0)
        with self.assertRaises(ValueError):
            self.step(replace(watch, basis=None), 20)
        with self.assertRaises(ValueError):
            self.step(watch, 20, idle=1)
        self.row = replace(self.row, state="landed")
        self.assertIsNone(self.step(watch, 20)[1])

    def test_version_or_interval_change_restarts_wait(self):
        watch, _ = self.step(None, 0)
        self.assertIsNone(self.step(watch, 20, interval=5)[1])
        self.row = replace(self.row, state="landed", version=token())
        changed, hint = self.step(watch, 20)
        self.assertIsNone(hint)
        self.assertTrue(self.step(changed, 40)[1])


if __name__ == "__main__":
    unittest.main()
