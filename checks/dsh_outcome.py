_VALID_PREFIXES = (
    ("reserved",),
    ("reserved", "launched"),
    ("reserved", "launched", "received"),
    ("reserved", "launched", "blocked"),
    ("reserved", "launched", "uncertain"),
    ("reserved", "launched", "uncertain", "cost_pending"),
)


def diagnose(rows):
    if not issubclass(type(rows), list):
        raise ValueError("rows must be a list")
    if not 1 <= list.__len__(rows) <= 4:
        raise ValueError("rows must contain one to four events")

    first_run = None
    events = []
    timestamps = []

    for row in list.__iter__(rows):
        if not issubclass(type(row), tuple) or tuple.__len__(row) != 3:
            raise ValueError("each row must be a 3-tuple")
        run, event, seconds = tuple.__iter__(row)

        if not issubclass(type(run), int) or type(run) is bool:
            raise ValueError("run must be an integer")
        if not issubclass(type(event), str):
            raise ValueError("event must be a string")
        if not issubclass(type(seconds), int) or type(seconds) is bool:
            raise ValueError("unix seconds must be an integer")

        run = int.__int__(run)
        seconds = int.__int__(seconds)
        if run <= 0:
            raise ValueError("run must be positive")
        if seconds < 0:
            raise ValueError("unix seconds must be non-negative")

        if first_run is None:
            first_run = run
        elif run != first_run:
            raise ValueError("all rows must belong to the same run")
        if timestamps and seconds < timestamps[-1]:
            raise ValueError("unix seconds must not go backwards")

        events.append(str.__str__(event))
        timestamps.append(seconds)

    if tuple(events) not in _VALID_PREFIXES:
        raise ValueError("invalid event sequence")

    outcome_seconds = None
    pending_seconds = None
    if len(events) >= 3:
        outcome_seconds = timestamps[2] - timestamps[1]
    if len(events) == 4:
        pending_seconds = timestamps[3] - timestamps[2]

    return events[-1], outcome_seconds, pending_seconds


if __name__ == "__main__":
    from unittest.mock import Mock

    assert diagnose(
        [(7, "reserved", 10), (7, "launched", 12), (7, "received", 20)]
    ) == ("received", 8, None)

    assert diagnose(
        [(2, "reserved", 1), (2, "launched", 5), (2, "blocked", 5)]
    ) == ("blocked", 0, None)

    pending_rows = [
        (5, "reserved", 3),
        (5, "launched", 6),
        (5, "uncertain", 15),
        (5, "cost_pending", 21),
    ]
    assert diagnose(pending_rows) == ("cost_pending", 9, 6)
    assert diagnose(pending_rows[:3]) == ("uncertain", 9, None)
    assert diagnose(pending_rows[:2]) == ("launched", None, None)

    class UnhashableEvent(str):
        __hash__ = None

    assert diagnose(
        [(1, UnhashableEvent("reserved"), 0)]
    ) == ("reserved", None, None)

    for invalid_rows in (
        [(3, "reserved", 10), (3, "launched", 8)],
        [(3, "launched", 8), (3, "reserved", 10)],
        [(Mock(spec=int), "reserved", 0)],
        [(1, "reserved", Mock(spec=int))],
        [(1, Mock(spec=str), 0)],
        [Mock(spec=tuple)],
        Mock(spec=list),
    ):
        raised_value_error = False
        try:
            diagnose(invalid_rows)
        except ValueError:
            raised_value_error = True
        assert raised_value_error, "expected ValueError for invalid input"
