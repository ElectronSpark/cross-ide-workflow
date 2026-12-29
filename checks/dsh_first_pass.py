def summarize(rows):
    if not issubclass(type(rows), list):
        raise ValueError("rows must be a list")

    rows_by_run = {}
    for row in rows:
        if not issubclass(type(row), tuple) or len(row) != 5:
            raise ValueError("each row must be a 5-tuple")

        job, run, phase, attempt, engine = row
        for name, value in (("job", job), ("run", run), ("attempt", attempt)):
            if type(value) is bool or not issubclass(type(value), int) or int.__int__(value) <= 0:
                raise ValueError(f"{name} must be a positive int")
        # Compare and index scalar values without relying on subclass hash methods.
        job, run, attempt = int.__int__(job), int.__int__(run), int.__int__(attempt)
        if not issubclass(type(phase), str) or str.__str__(phase) not in ("work", "check", "review"):
            raise ValueError("invalid phase")
        if not issubclass(type(engine), str) or str.__str__(engine) not in ("deepseek", "codex", "unknown"):
            raise ValueError("invalid engine")

        row = (job, run, str.__str__(phase), attempt, str.__str__(engine))
        if rows_by_run.setdefault(run, row) != row:
            raise ValueError("same run has different row contents")

    first_work_jobs = set()
    counts = {"deepseek": 0, "codex": 0, "unknown": 0}
    for job, run, phase, attempt, engine in rows_by_run.values():
        if phase != "work" or attempt != 1:
            continue
        if job in first_work_jobs:
            raise ValueError("same job has two different first-work runs")
        first_work_jobs.add(job)
        counts[engine] += 1

    deepseek = counts["deepseek"]
    codex = counts["codex"]
    known_total = deepseek + codex
    ratio = deepseek * 10000 // known_total if known_total else None
    return (deepseek, codex, counts["unknown"], ratio)


if __name__ == "__main__":
    first = (1, 10, "work", 1, "deepseek")
    revision = (1, 11, "work", 2, "deepseek")
    unknown = (3, 50, "work", 1, "unknown")

    assert summarize([first, first]) == (1, 0, 0, 10000)
    assert summarize([first, revision]) == (1, 0, 0, 10000)
    assert summarize([unknown]) == (0, 0, 1, None)
    assert summarize([]) == (0, 0, 0, None)

    sample = [
        first,
        first,
        revision,
        (1, 20, "check", 1, "deepseek"),
        (1, 30, "review", 1, "deepseek"),
        (2, 40, "work", 1, "codex"),
        unknown,
        (4, 60, "work", 2, "codex"),
        (4, 61, "work", 1, "codex"),
    ]
    assert summarize(sample) == (1, 2, 1, 3333)

    for invalid_rows in (
        [first, (1, 10, "work", 1, "codex")],
        [first, (1, 20, "work", 1, "codex")],
        [first, (1, 20, "review", True, "codex")],
    ):
        try:
            summarize(invalid_rows)
        except ValueError:
            pass
        else:
            raise AssertionError(f"expected ValueError for {invalid_rows!r}")
