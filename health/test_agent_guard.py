import unittest

if __package__:
    from .agent_guard import decide
else:
    from agent_guard import decide


LIVE = dict(id="orig", role="A", target="left", basis="v1", state="completed")
DONE = dict(LIVE, state="received")


def check(*, native=(LIVE,), receipts=(DONE,), basis="v1", **kwargs):
    return decide("A", "left", basis, native=native, receipts=receipts,
                  reconciled=True, **kwargs)


class TestGuard(unittest.TestCase):
    def test_explicit_vacancy_only(self):
        self.assertEqual(check(native=[], receipts=[]).action, "spawn")
        self.assertEqual(decide("A", "t", "v", native=[], receipts=[]).action, "hold")
        for rows in [None, [{}], [LIVE, LIVE]]:
            self.assertEqual(check(native=rows, receipts=[]).action, "hold")
        self.assertEqual(check(native=[]).action, "hold")
        self.assertEqual(check(native=[], receipts=[], changed_from="v0").action, "hold")

    def test_in_flight_failed_or_unknown(self):
        for state in ["running", "pending_init", "failed", None, "unknown", "shutdown"]:
            d = check(native=[dict(LIVE, state=state)], basis="v2", changed_from="v1")
            self.assertEqual(d[:2], ("hold", "orig"))

    def test_collect_before_delta(self):
        for rows in [[], [dict(DONE, state="pending")]]:
            self.assertEqual(check(receipts=rows, basis="v2", changed_from="v1")[:2],
                             ("collect", "orig"))

    def test_receipt_conflict(self):
        for patch in [dict(id="other"), dict(basis="v0"), dict(state="failed"),
                      dict(state="unknown"), dict(state="completed")]:
            self.assertEqual(check(receipts=[dict(DONE, **patch)]).action, "hold")

    def test_no_rename_or_clock_delta(self):
        renamed = dict(LIVE, name="renamed-example", at="16:00", count=99)
        self.assertEqual(check(native=[renamed])[:2], ("reuse", "orig"))
        self.assertEqual(check(basis="16:00").action, "hold")
        for patch in [dict(role="A-new"), dict(target="left-1600")]:
            self.assertEqual(check(native=[dict(LIVE, **patch)], receipts=[]).action, "hold")

    def test_verified_delta_only_to_same_agent(self):
        self.assertEqual(check(basis="v2", changed_from="v0").action, "hold")
        self.assertEqual(check(basis="v2", changed_from="v1")[:2], ("resume", "orig"))
        self.assertEqual(check(changed_from="v1").action, "reuse")

    def test_other_role_independent(self):
        other = dict(LIVE, id="b", role="B", target="right", state="running")
        self.assertEqual(check(native=[other], receipts=[]).action, "spawn")
        self.assertEqual(check(native=[other, LIVE]).action, "reuse")
        self.assertEqual(check(native=[dict(other, target="left"), LIVE]).action, "hold")


if __name__ == "__main__":
    unittest.main()
