"""Pure review-signal classifier for an independent review."""

from __future__ import annotations

__all__ = ["classify"]

_VALID_STATES = frozenset({
    "open",
    "active",
    "offered",
    "stopping",
    "paused",
    "blocked",
    "review",
    "done",
})

_VALID_VERDICTS = frozenset({"pass", "revise"})


def _require_positive_int(value: object, name: str) -> int:
    if type(value) is not int or value < 1:
        raise ValueError(f"{name} must be a positive integer (booleans rejected)")
    return value


def classify(
    state: str,
    version: int,
    review_version: int | None,
    verdict: str | None,
) -> str:
    """Return the review signal for a task snapshot without side effects."""
    if type(state) is not str or state not in _VALID_STATES:
        raise ValueError("state must be one of the eight valid task states")

    ver = _require_positive_int(version, "version")

    if review_version is None and verdict is None:
        has_current = False
    elif review_version is None or verdict is None:
        raise ValueError("review_version and verdict must both be None or both set")
    else:
        rev_ver = _require_positive_int(review_version, "review_version")
        if rev_ver >= ver:
            raise ValueError("review_version must be strictly less than version")
        if type(verdict) is not str or verdict not in _VALID_VERDICTS:
            raise ValueError("verdict must be 'pass' or 'revise'")
        has_current = rev_ver == ver - 1

    if has_current:
        if verdict == "revise" and state == "open":
            return "rework"
        if verdict == "pass" and state == "done":
            return "accepted"
        return "verify"

    if state == "done":
        return "verify"
    if state == "review":
        return "pending"
    return "none"
