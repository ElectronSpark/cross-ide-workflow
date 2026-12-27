use super::*;

fn require(condition: bool, message: &str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(message.into())
    }
}

fn acquire(arbiter: &mut Arbiter) -> Result<Ticket> {
    let t = arbiter.reserve()?.ok_or("未取得预留")?;
    while arbiter.phase(t.job) == Some(Phase::Reserved) {
        let pool = arbiter.next_pool(t)?.to_string();
        arbiter.confirm(t, &pool, true)?;
    }
    require(arbiter.writable(t), "未能开工")?;
    arbiter.gate(t, Gate::Safe)?;
    Ok(t)
}

fn release(arbiter: &mut Arbiter, t: Ticket) -> Result<()> {
    while arbiter.phase(t.job) == Some(Phase::Releasing) {
        let pool = arbiter.next_pool(t)?.to_string();
        arbiter.released(t, &pool)?;
    }
    Ok(())
}

/// 无网络、无设备、无项目写入的本地演练。每行均在对应断言成立后生成。
pub fn exercise() -> Result<Vec<String>> {
    use Priority::*;
    let mut log = Vec::new();
    let mut a = Arbiter::default();
    a.pool("device", &["left", "right"], 1, Mode::Controlled)?;
    a.attest("left", 10_000)?;
    let device = |id, project, priority, alias| {
        Request::new(id, project, priority, vec![Demand::exclusive(alias)])
    };
    require(
        a.submit(device(1, 1, P0, "left"), None).is_err(),
        "无批准的 P0 越权",
    )?;
    a.submit(device(1, 1, P4, "left"), None)?;
    a.advance(5400)?;
    a.submit(device(2, 2, P1, "right"), None)?;
    let old = a.reserve()?.ok_or("无预留")?;
    require(old.job == 1, "老化顺序错误")?;
    a.disconnect(old)?;
    require(a.reserve()?.is_none(), "断线后重复预留")?;
    a.finish(old, false)?;
    require(a.reserve()?.is_none(), "未确认释放即重授")?;
    release(&mut a, old)?;
    let fresh = acquire(&mut a)?;
    require(fresh.project == 2 && !a.writable(old), "跨工程重授失败")?;
    log.push(format!("C1 C3 H1　未批准的 P0 被拒。后台单 #{} 等待 5400 秒先领。核实释放后工程 {} 获栅栏 {}，旧票失效。",old.job,fresh.project,fresh.fence));

    let mut a = Arbiter::default();
    a.pool("lane", &[], 1, Mode::Logical)?;
    a.pool("sample", &[], 1, Mode::Observed)?;
    a.attest("sample", 1)?;
    a.advance(1)?;
    a.submit(device(3, 1, P1, "sample"), None)?;
    require(a.reserve()?.is_none(), "过期观测未封池")?;
    a.submit(device(4, 1, P3, "lane"), None)?;
    let first = acquire(&mut a)?;
    a.submit(device(5, 2, P1, "lane"), None)?;
    let rank = a.effective(4).ok_or("缺少优先级")?;
    require(rank == P1, "冲突继承失败")?;
    a.gate(first, Gate::Committing)?;
    require(a.request_yield(5).is_err(), "临界区被抢占")?;
    a.gate(first, Gate::Safe)?;
    require(a.request_yield(5)? == vec![first], "让出范围错误")?;
    let cp = Checkpoint {
        ticket: first,
        digest: [4; 32],
        next: "verify".into(),
    };
    a.answer_yield(first, 5, Some(cp.clone()))?;
    release(&mut a, first)?;
    let urgent = acquire(&mut a)?;
    require(urgent.job == 5, "高优先级未实领")?;
    a.resume(&cp)?;
    a.finish(urgent, true)?;
    release(&mut a, urgent)?;
    let next = acquire(&mut a)?;
    require(
        next.job == first.job && next.attempt > first.attempt && !a.writable(first),
        "原单恢复错误",
    )?;
    log.push(format!("C2 C4 C5 C6　过期观测封池。持有者继承 {rank:?}。提交中拒绝让出，安全点让出后 #{} 实领，原单 #{} 第 {} 次从 {} 继续。",urgent.job,next.job,next.attempt,cp.next));

    let cost = |fee| Cost {
        calls: 1,
        tokens: 0,
        fee,
    };
    for scope in [
        Budget::Account,
        Budget::Project(1),
        Budget::Line(1, 1),
        Budget::Job(4),
    ] {
        a.limit(
            scope,
            Limit {
                concurrent: 2,
                total: Cost {
                    calls: 2,
                    tokens: 0,
                    fee: 15,
                },
            },
        )?;
    }
    require(a.reserve_call(next, 1, cost(10))?, "首次预留失败")?;
    require(a.reserve_call(next, 2, cost(6)).is_err(), "预算超卖")?;
    let before = a.balance(Budget::Account)?;
    a.revoke(next.job)?;
    require(
        a.settle(next, 1, cost(7))? && !a.settle(next, 1, cost(7))?,
        "重复扣费",
    )?;
    let after = a.balance(Budget::Account)?;
    require(
        after.active == 0 && after.spent.fee == 7 && after.remaining.fee == 8,
        "余额或并发错误",
    )?;
    log.push(format!(
        "H2　上限 15，预留 {} 后追加 6 被拒。撤权后回件两次，实扣 {}，余额 {}，并发 {}。",
        before.held.fee, after.spent.fee, after.remaining.fee, after.active
    ));
    Ok(log)
}
