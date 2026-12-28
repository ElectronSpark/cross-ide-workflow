"""Check sanitized, chronological events for successful single-attempt jobs.

Each tuple contains job, run, phase, event and integer timestamp in seconds.
Do not flatten returns, retries or failed jobs into this view. Sign-off wait
is elapsed time and may include validation. It does not measure user effort.
"""


def measure(rows):
    if type(rows) is not list:
        raise ValueError("rows must be a list")

    phases = ("work", "check", "review")
    events = ("reserved", "launched", "receipt")
    states = {}
    runs = set()
    previous_time = -1
    wait_seconds = 0

    for row in rows:
        if type(row) is not tuple or len(row) != 5:
            raise ValueError("each row must be a five-element tuple")

        job, run, phase, event, time = row

        if type(job) is not int or job <= 0:
            raise ValueError("invalid job")
        if type(run) is not int or run <= 0:
            raise ValueError("invalid run")
        if type(phase) is not str or phase not in phases:
            raise ValueError("invalid phase")
        if type(event) is not str or event not in (*events, "accepted"):
            raise ValueError("invalid event")
        if type(time) is not int or time < 0:
            raise ValueError("invalid time")
        if time < previous_time:
            raise ValueError("time must be nondecreasing")
        previous_time = time

        step, current_run, receipt_time = states.get(job, (0, None, None))

        if step == 10:
            raise ValueError("event after acceptance")

        if step == 9:
            if phase != "review" or event != "accepted" or run != current_run:
                raise ValueError("expected acceptance of the review run")
            wait_seconds += time - receipt_time
        else:
            phase_index, event_index = divmod(step, 3)
            if phase != phases[phase_index] or event != events[event_index]:
                raise ValueError("unexpected phase or event")

            if event_index == 0:
                if run in runs:
                    raise ValueError("run already used")
                runs.add(run)
                current_run = run
            elif run != current_run:
                raise ValueError("run mismatch")

            if step == 8:
                receipt_time = time

        states[job] = (step + 1, current_run, receipt_time)

    if any(step != 10 for step, _, _ in states.values()):
        raise ValueError("incomplete job")

    return {
        "jobs": len(states),
        "runs": len(runs),
        "wait_seconds": wait_seconds,
    }


def selftest():
    def expect_invalid(rows):
        try:
            measure(rows)
        except ValueError:
            return
        raise AssertionError("expected ValueError")

    def replace_field(rows, index, field, value):
        result = rows.copy()
        row = list(result[index])
        row[field] = value
        result[index] = tuple(row)
        return result

    assert measure([]) == {"jobs": 0, "runs": 0, "wait_seconds": 0}

    rows = [
        (1, 11, "work", "reserved", 0),
        (2, 21, "work", "reserved", 0),
        (1, 11, "work", "launched", 1),
        (2, 21, "work", "launched", 1),
        (2, 21, "work", "receipt", 2),
        (1, 11, "work", "receipt", 3),
        (1, 12, "check", "reserved", 3),
        (2, 22, "check", "reserved", 4),
        (2, 22, "check", "launched", 4),
        (1, 12, "check", "launched", 5),
        (1, 12, "check", "receipt", 6),
        (2, 22, "check", "receipt", 6),
        (2, 23, "review", "reserved", 7),
        (1, 13, "review", "reserved", 7),
        (1, 13, "review", "launched", 8),
        (2, 23, "review", "launched", 9),
        (1, 13, "review", "receipt", 10),
        (2, 23, "review", "receipt", 12),
        (2, 23, "review", "accepted", 15),
        (1, 13, "review", "accepted", 17),
    ]
    assert measure(rows) == {"jobs": 2, "runs": 6, "wait_seconds": 10}

    single = [row for row in rows if row[0] == 1]
    assert measure(single) == {"jobs": 1, "runs": 3, "wait_seconds": 7}

    simultaneous = [row[:4] + (0,) for row in rows]
    assert measure(simultaneous) == {
        "jobs": 2,
        "runs": 6,
        "wait_seconds": 0,
    }

    expect_invalid([
        (job, 11 if run == 21 else run, phase, event, time)
        for job, run, phase, event, time in rows
    ])
    expect_invalid([
        (job, 11 if run == 12 else run, phase, event, time)
        for job, run, phase, event, time in single
    ])

    for index in range(len(single)):
        expect_invalid(single[:index] + single[index + 1:])
        expect_invalid(single[:index] + [single[index]] + single[index:])

    equal_time = [row[:4] + (0,) for row in single]
    for index in range(len(equal_time) - 1):
        swapped = equal_time.copy()
        swapped[index], swapped[index + 1] = swapped[index + 1], swapped[index]
        expect_invalid(swapped)

    expect_invalid(replace_field(rows, 5, 4, 1))
    expect_invalid(replace_field(single, 1, 1, 99))
    expect_invalid(replace_field(single, 8, 1, 12))
    expect_invalid(replace_field(single, 9, 1, 11))
    expect_invalid(replace_field(single, 9, 2, "check"))
    expect_invalid(replace_field(single, 0, 2, "WORK"))
    expect_invalid(replace_field(single, 0, 3, "unknown"))

    for field in range(5):
        for value in (True, False, None, 1.0, [], {}):
            expect_invalid(replace_field(single, 0, field, value))

    for field in (0, 1):
        for value in (0, -1, "1"):
            expect_invalid(replace_field(single, 0, field, value))

    expect_invalid(replace_field(single, 0, 4, -1))
    expect_invalid(replace_field(single, 0, 4, "0"))
    expect_invalid(tuple(single))
    expect_invalid(None)
    expect_invalid([list(single[0])] + single[1:])
    expect_invalid([single[0][:-1]] + single[1:])
    expect_invalid([single[0] + (0,)] + single[1:])
