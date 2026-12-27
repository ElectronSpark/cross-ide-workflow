//! 已绑定 Codex 每次启动占一个逻辑席。派发、通道预扣和收件共用宿主事务。
use super::*;
use workflow_application::resources::{self, Demand, Gate, Mode, Phase, Ticket};

const POOL: &str = "office-codex";

struct Seat {
    state: &'static str,
    run: Option<u64>,
    last: Option<Ticket>,
}

fn inspect(tx: &dyn Tx, office: &Office) -> E<Seat> {
    let mut active = office
        .items
        .iter()
        .filter(|j| matches!(j.state.as_str(), "running" | "reviewing" | "uncertain"));
    let job = active.next();
    let run = job.map(|j| j.run);
    let latest = resources::logical_seat(tx, POOL)?;
    // 升级前的操作可能没有仲裁记录。只按旧号收件，不补票或重发。
    if active.next().is_some()
        || run.is_some_and(|id| id == 0 || id > office.serial)
        || office.native.pending() != run
    {
        return Err(Error::InvalidData);
    }
    let state = match (job, latest) {
        (None, None | Some((_, Phase::Done | Phase::Cancelled))) => "free",
        (Some(_), None) => "legacy",
        (Some(j), Some((ticket, Phase::Running))) if ticket.job == j.run => {
            if j.state == "uncertain" {
                "uncertain"
            } else {
                "held"
            }
        }
        _ => return Err(Error::InvalidData),
    };
    Ok(Seat {
        state,
        run,
        last: latest.map(|(ticket, _)| ticket),
    })
}

pub(in crate::bootstrap) fn executor_seat(db: &impl Ledger) -> R<Value> {
    db.transact(|tx| {
        let office = Office::get(tx)?;
        let seat = match inspect(tx, &office) {
            Ok(seat) => seat,
            Err(Error::InvalidData) => Seat {
                state: "conflict",
                run: office.native.pending(),
                last: None,
            },
            Err(other) => return Err(other),
        };
        Ok(json!({
            "kind":"logical", "capacity":1, "state":seat.state,
            "occupied":u8::from(seat.state != "free"), "run":seat.run,
            "fence":seat.last.map(|t| t.fence)
        }))
    })
    .map_err(err)
}

pub(super) fn owns(tx: &dyn Tx, office: &Office, run: u64) -> E<bool> {
    Ok(owned_fence(tx, office, run)?.is_some())
}

pub(super) fn owned_fence(tx: &dyn Tx, office: &Office, run: u64) -> E<Option<u64>> {
    let seat = inspect(tx, office)?;
    Ok(seat
        .last
        .filter(|_| seat.run == Some(run) && matches!(seat.state, "held" | "uncertain"))
        .map(|ticket| ticket.fence))
}

// Return the confirmed fence from this reservation, before another run can replace it.
pub(super) fn reserve(tx: &mut dyn Tx, office: &Office, job: &Job) -> E<u64> {
    let seat = inspect(tx, office)?;
    if seat.run.is_some() {
        return Err(Error::Pending);
    }
    resources::transact(&Borrow(RefCell::new(tx)), |pool| {
        if seat.last.is_none() {
            pool.pool(POOL, &[], 1, Mode::Logical)?;
        }
        pool.advance(now())?;
        let mut request =
            resources::Request::new(job.run, 1, Priority::P2, vec![Demand::exclusive(POOL)]);
        request.line = job.group;
        request.revision = job.attempt;
        pool.submit(request, None)?;
        let ticket = pool.reserve()?.ok_or("执行席不可用")?;
        if ticket.job != job.run
            || pool.confirm(ticket, POOL, true)? != Phase::Running
            || !pool.writable(ticket)
        {
            return Err("执行席未确认".into());
        }
        pool.gate(ticket, Gate::PendingEffect)?;
        Ok(ticket.fence)
    })
    .map_err(|_| Error::Pending)
}

pub(super) fn release(tx: &mut dyn Tx, office: &Office, run: u64, success: bool) -> E<()> {
    let seat = inspect(tx, office)?;
    if seat.run != Some(run) {
        return Err(Error::StaleVersion);
    }
    let Some(ticket) = seat.last else {
        return Ok(());
    };
    resources::transact(&Borrow(RefCell::new(tx)), |pool| {
        pool.gate(ticket, Gate::Safe)?;
        pool.finish(ticket, success)?;
        pool.released(ticket, POOL)?;
        Ok(())
    })
    .map_err(|_| Error::InvalidData)
}
