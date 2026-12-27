"""统计一次完整协作流程的各阶段用时（毫秒）。"""


def summarize(events):
    """校验事件顺序及时间，返回总耗时、各阶段耗时和退回次数。"""
    if not isinstance(events, list) or len(events) < 6 or (len(events) - 6) % 3:
        raise ValueError("需要完整的事件列表，每轮返修包含三个事件")

    stream = iter(events)
    previous = 0

    def take(expected):
        nonlocal previous
        item = next(stream, None)
        if not isinstance(item, tuple) or len(item) != 2:
            raise ValueError("每个事件须为二元组")
        label, stamp = item
        if not isinstance(label, str) or label != expected:
            raise ValueError(f"此处应为 {expected} 事件")
        if not isinstance(stamp, int) or isinstance(stamp, bool) or stamp < previous:
            raise ValueError("时刻须为非负整数毫秒，且不能倒退")
        previous = stamp
        return stamp

    created = take("create")
    take("claim")
    handed_off = take("handoff")
    accepted = take("accept")
    submitted = take("submit")
    build_ms = submitted - accepted

    revisions = (len(events) - 6) // 3
    review_ms = rework_ms = 0
    for _ in range(revisions):
        revised = take("revise")
        review_ms += revised - submitted
        take("claim")
        submitted = take("submit")
        # 退回后等待重新认领的时间也计入返工。
        rework_ms += submitted - revised

    passed = take("pass")
    review_ms += passed - submitted
    return {
        "total_ms": passed - created,
        "handoff_ms": accepted - handed_off,
        "build_ms": build_ms,
        "review_ms": review_ms,
        "rework_ms": rework_ms,
        "revisions": revisions,
    }
