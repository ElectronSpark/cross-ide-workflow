"""Two independent, synthetic lanes. No observer or executor is imported."""
import json
import unittest

if __package__:
    from . import flow_recovery as f
else:
    import flow_recovery as f


def key_for(lane, index=1):
    return lane[0].upper() + f"-{index:03d}"


def sample(gate="validated"):
    rows = []
    for lane in f.LANES:
        key = key_for(lane)
        item = dict(key=key, lane=lane, block=62, blocked_at=8200, gate=gate,
                    cause=f._seal("same"), failure_sha256=f._seal(key))
        if gate == "validated":
            item.update(measured_at=9700, probe="passed", test_sha256=f._seal("shared"),
                        evidence_sha256=f._seal(["evidence", key]))
        rows.append(dict(lane=lane, ok=True, seq=62, incidents=[item], review_holds=[],
                         owner_pending=[], legacy_holds=0, business_holds=[]))
    return rows


class Policy(unittest.TestCase):
    def test_backoff_then_one_shared_probe(self):
        rows = sample("await_probe")
        initial = f.advance(None, rows, 8500)
        self.assertEqual(len(initial["causes"]), 1)
        group, = initial["causes"].values()
        self.assertEqual((group["due"], group["phase"]), (9100, "backoff"))
        self.assertFalse(initial["actions"] or initial["alerts"])
        later = f.advance(initial, rows, 9100)
        self.assertEqual(next(iter(later["causes"].values()))["phase"], "await_probe")
        self.assertFalse(later["actions"])
        state = f.advance(later, sample(), 10000)
        self.assertEqual(len(state["actions"]), 2)
        self.assertEqual(len({i["test_sha256"] for i in state["actions"]}), 1)
        duplicate = f.advance(json.loads(json.dumps(state)), sample(), 10000)
        self.assertFalse(duplicate["actions"])
        self.assertEqual({a["reason"] for a in duplicate["alerts"]}, {"release_uncertain"})

    def test_irrelevant_hold_does_not_veto(self):
        rows = sample()
        rows[0].update(incidents=[], business_holds=[key_for("program", 2)])
        act, = f.advance(None, rows, 10000)["actions"]
        self.assertEqual(act["lane"], "content")

    def test_unknown_or_conflicting_cause(self):
        for key, value in [("cause", f._seal("other")), ("test_sha256", f._seal("other")),
                           ("gate", "evidence_invalid"), ("gate", "attempts_exhausted")]:
            rows = sample()
            rows[0]["incidents"][0][key] = value
            self.assertFalse(f.advance(None, rows, 10000)["actions"])
        for changes in [dict(ok=False), dict(review_holds=[key_for("program", 2)]), dict(owner_pending=[key_for("program", 2)])]:
            rows = sample()
            rows[0].update(changes)
            self.assertFalse(f.advance(None, rows, 10000)["actions"])

    def test_journal_integrity_and_monotone_clock(self):
        state = f.advance(None, sample(), 10000)
        with self.assertRaises(ValueError):
            f.advance(state, sample(), 9900)
        lost = sample()
        lost[0]["incidents"].clear()
        self.assertTrue(any(a["reason"] == "observation_lost" for a in
                            f.advance(state, lost, 10001)["alerts"]))
        state["actions"].pop()
        with self.assertRaises(ValueError):
            f.advance(state, sample(), 10001)

    def test_stall_does_not_issue_more_actions(self):
        rows = sample("await_claim")
        for row in rows:
            row["incidents"][0]["release"] = 63
            row["seq"] = 63
        state = f.advance(None, rows, 10000)
        self.assertFalse(state["alerts"])
        later = f.advance(state, rows, 11800)
        self.assertFalse(later["actions"])
        self.assertEqual({i["reason"] for i in later["alerts"]}, {"stalled_await_claim"})

    def test_rollback_and_duplicate_case(self):
        state = f.advance(None, sample("await_probe"), 9200)
        rows = sample()
        rows[0]["seq"] -= 1
        rolled = f.advance(state, rows, 10000)
        self.assertFalse(rolled["actions"])
        self.assertIn("snapshot_unknown", [a["reason"] for a in rolled["alerts"]])
        rows = sample()
        rows[0]["incidents"] *= 2
        with self.assertRaises(ValueError):
            f.advance(None, rows, 10000)

    def test_malformed_or_early_evidence(self):
        for field in ("failure_sha256", "test_sha256", "evidence_sha256", "cause", "reserved_at"):
            rows = sample()
            rows[0]["incidents"][0][field] = "invalid"
            with self.assertRaises(ValueError):
                f.advance(None, rows, 10000)
        for observed in (8200, 9099, 10001, True):
            rows = sample()
            rows[0]["incidents"][0]["measured_at"] = observed
            self.assertFalse(f.advance(None, rows, 10000)["actions"])

    def test_uncertainty_is_not_a_retry(self):
        rows = sample()
        state = f.advance(None, rows, 10000)
        for now in (10000, 12000, 13000):
            state = f.advance(state, rows, now)
            self.assertFalse(state["actions"])
            self.assertEqual({a["reason"] for a in state["alerts"]}, {"release_uncertain"})


if __name__ == "__main__":
    unittest.main()
