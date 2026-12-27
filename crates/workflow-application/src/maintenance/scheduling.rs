//! 维护与业务共享同一仲裁器。桌面凭据只对已登记的隔离测试窗口生效。
use super::*;
use std::{
    sync::{Barrier, Mutex},
    thread,
};

pub(super) fn activate(a: &mut Arbiter, t: Ticket) -> Result<()> {
    while a.phase(t.job) == Some(Phase::Reserved) {
        let pool = a.next_pool(t)?.to_owned();
        a.confirm(t, &pool, true)?;
    }
    require(a.writable(t), "资源未全部确认")?;
    a.gate(t, Gate::Safe)
}

pub(super) fn acquire(a: &mut Arbiter) -> Result<Ticket> {
    let t = a.reserve()?.ok_or("无可用资源")?;
    activate(a, t)?;
    Ok(t)
}

pub(super) fn release(a: &mut Arbiter, t: Ticket) -> Result<()> {
    while a.phase(t.job) == Some(Phase::Releasing) {
        let pool = a.next_pool(t)?.to_owned();
        a.released(t, &pool)?;
    }
    Ok(())
}

pub(super) fn request(id: u64, priority: Priority, pool: &str) -> Request {
    let mut req = Request::new(id, 1, priority, vec![Demand::exclusive(pool)]);
    if matches!(priority, Priority::P3 | Priority::P4) {
        req.line = 2;
    }
    req
}

// 两个独立调用方在同一批申请已登记后竞争，线程先后不改变业务顺位。
fn compete(a: &mut Arbiter) -> Result<Ticket> {
    let shared = Mutex::new(a);
    let barrier = Barrier::new(2);
    let reserve = || {
        barrier.wait();
        shared.lock().map_err(|_| "仲裁器不可用")?.reserve()
    };
    let (left, right) = thread::scope(|scope| {
        let other = scope.spawn(reserve);
        let left = reserve();
        (left, other.join())
    });
    left?
        .xor(right.map_err(|_| "仲裁线程中断")??)
        .ok_or_else(|| "竞争未产生唯一有效预留".into())
}

fn budget(a: &mut Arbiter) -> Result<()> {
    for (scope, n) in [
        (Budget::Account, 2),
        (Budget::Project(1), 2),
        (Budget::Line(1, 1), 1),
        (Budget::Line(1, 2), 1),
        (Budget::Job(1), 2),
        (Budget::Job(3), 1),
    ] {
        a.limit(
            scope,
            Limit {
                concurrent: 1,
                total: Cost {
                    calls: n,
                    ..Cost::default()
                },
            },
        )?;
    }
    Ok(())
}

fn business_first() -> Result<()> {
    use Priority::*;
    let mut a = Arbiter::default();
    a.pool("seat", &[], 1, PoolMode::Logical)?;
    budget(&mut a)?;
    a.submit(request(1, P4, "seat"), None)?;
    a.submit(request(2, P2, "seat"), None)?;
    let business = compete(&mut a)?;
    require(business.job == 2, "最后一席未给业务")?;
    activate(&mut a, business)?;
    a.finish(business, true)?;
    release(&mut a, business)?;
    let maintenance = acquire(&mut a)?;
    let call = Cost {
        calls: 1,
        ..Cost::default()
    };
    require(a.reserve_call(maintenance, 1, call)?, "维护预算未获预留")?;
    a.submit(request(3, P1, "seat"), None)?;
    require(a.request_yield(3).is_err(), "未结调用被强抢")?;
    a.settle(maintenance, 1, call)?;
    require(
        a.reserve_call(maintenance, 2, call).is_err()
            && a.balance(Budget::Line(1, 1))?.remaining == call,
        "维护越过本线预算",
    )?;
    for gate in [Gate::Reviewing, Gate::Committing, Gate::PendingEffect] {
        a.gate(maintenance, gate)?;
        require(a.request_yield(3).is_err(), "保护阶段被抢占")?;
    }
    a.gate(maintenance, Gate::Safe)?;
    require(a.request_yield(3)? == [maintenance], "让出对象错误")?;
    let point = Checkpoint {
        ticket: maintenance,
        digest: digest(&(maintenance, "step1", "verify"))?,
        next: "verify".into(),
    };
    a.answer_yield(maintenance, 3, Some(point.clone()))?;
    require(
        a.reserve()?.is_none() && a.resume(&point).is_err(),
        "释放未核准就让出",
    )?;
    release(&mut a, maintenance)?;
    let urgent = acquire(&mut a)?;
    require(
        urgent.job == 3 && a.reserve_call(urgent, 2, call)?,
        "维护耗尽影响业务",
    )?;
    a.settle(urgent, 2, call)?;
    a.finish(urgent, true)?;
    release(&mut a, urgent)?;
    a.resume(&point)?;
    let resumed = acquire(&mut a)?;
    require(
        resumed.job == maintenance.job
            && resumed.fence > maintenance.fence
            && !a.writable(maintenance)
            && a.balance(Budget::Account)?.remaining.calls == 0
            && a.reserve_call(resumed, 3, call).is_err(),
        "恢复越过额度或旧票仍有效",
    )
}

#[derive(Clone, Copy, Default)]
pub struct Observation {
    pub foreground: Option<u64>,
    pub idle: bool,
    pub unlocked: bool,
    pub isolated: bool,
    pub authorized: bool,
}

/// 只判断本步骤的模拟输入资格，不注入按键、改变焦点或操作用户桌面。
#[derive(Default)]
pub struct Desktop {
    windows: BTreeMap<u64, u64>,
    armed: Option<Ticket>,
}

impl Desktop {
    pub fn register(&mut self, a: &mut Arbiter, job: u64, window: u64) -> Result<()> {
        require(
            window != 0 && !self.windows.contains_key(&job),
            "桌面窗口或检查号无效",
        )?;
        a.submit(request(job, Priority::P4, "desktop"), None)?;
        self.windows.insert(job, window);
        Ok(())
    }
    fn safe(&self, a: &Arbiter, t: Ticket, state: Observation) -> bool {
        state.foreground.is_some()
            && self.windows.get(&t.job).copied() == state.foreground
            && state.idle
            && state.unlocked
            && state.authorized
            && state.isolated
            && a.writable(t)
    }
    pub fn recheck(&mut self, a: &Arbiter, t: Ticket, state: Observation) -> bool {
        self.armed = self.safe(a, t, state).then_some(t);
        self.armed.is_some()
    }
    pub fn permit_step(&mut self, a: &Arbiter, t: Ticket, state: Observation) -> bool {
        if self.armed != Some(t) || !self.safe(a, t, state) {
            self.armed = None;
            return false;
        }
        true
    }
}

fn desktop() -> Result<()> {
    let mut a = Arbiter::default();
    a.pool("desktop", &[], 1, PoolMode::Controlled)?;
    a.attest("desktop", 20)?;
    let mut desk = Desktop::default();
    desk.register(&mut a, 1, 11)?;
    desk.register(&mut a, 2, 12)?;
    let first = compete(&mut a)?;
    activate(&mut a, first)?;
    let ok = Observation {
        foreground: Some(11),
        idle: true,
        unlocked: true,
        isolated: true,
        authorized: true,
    };
    for problem in [
        Observation { idle: false, ..ok },
        Observation {
            foreground: Some(12),
            ..ok
        },
        Observation {
            unlocked: false,
            ..ok
        },
        Observation::default(),
        Observation {
            authorized: false,
            ..ok
        },
    ] {
        require(
            desk.recheck(&a, first, ok)
                && desk.permit_step(&a, first, ok)
                && !desk.permit_step(&a, first, problem)
                && !desk.permit_step(&a, first, ok),
            "桌面失守后自动续用",
        )?;
    }
    a.finish(first, true)?;
    release(&mut a, first)?;
    let second = acquire(&mut a)?;
    let other = Observation {
        foreground: Some(12),
        ..ok
    };
    require(
        !desk.recheck(&a, first, ok) && desk.recheck(&a, second, other),
        "窗口错绑或旧租约复活",
    )?;
    a.advance(20)?;
    require(!desk.permit_step(&a, second, other), "过期桌面控制仍可用")
}

pub(super) fn exercise(log: &mut Vec<String>) -> Result<()> {
    business_first()?;
    log.push("J3 双线程争用末席，P2 业务先领。P1 等待巡检保存检查点和释放确认，维护额度耗尽未占用业务额度".into());
    desktop()?;
    log.push("J4 两项检查独占一份模拟桌面租约。用户输入、前台变化、锁屏、状态不明或撤权立即停用，恢复前逐项复核".into());
    Ok(())
}
