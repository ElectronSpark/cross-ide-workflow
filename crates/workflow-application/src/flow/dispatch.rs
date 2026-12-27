use super::*;
type Integration = (Vec<(TaskId, u64)>, [u8; 32]);

/// 由离线宿主绑定的逻辑执行岗。每次恢复重核身份和执行容量。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    pub actor: ActorId,
    pub context: ContextId,
    pub slots: BTreeSet<String>,
    pub capacity: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct Run {
    pub registered: Vec<TaskId>,
    pub claimed: Vec<Ticket>,
    /// 各消费方此次新增的签收序号。重放及历史导入不会生成新签收。
    pub deliveries: BTreeMap<String, Vec<u64>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Waiting {
    Dependency,
    Stopped,
    Pending,
    Approval,
    Planning,
    Ready,
    Active,
    Checkpoint,
    Review,
    NoIndependentSeat,
    Acceptance,
    Correct(u64, sup::Step),
    Escalated,
    Delivered,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RowView {
    pub scope: u64,
    pub origin: Option<TaskId>,
    pub task: Option<TaskId>,
    pub holder: Option<ActorId>,
    pub wait: Waiting,
    pub responsible: Role,
    pub next: &'static str,
    pub last_progress: Option<u64>,
    /// 只展现仍未恢复的本次异常，独立于工单生命周期。
    pub advice: Option<sup::Action>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub version: u64,
    pub covered: BTreeSet<u64>,
    pub rows: Vec<RowView>,
    pub open_approvals: usize,
    pub integration_eligible: bool,
    pub complete: bool,
}

#[derive(Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Ready {
    pub seq: u64,
    pub since: u64,
    pub elapsed: u64,
    pub paused: bool,
}
impl Ready {
    fn waited(&self, now: u64) -> u64 {
        self.elapsed.saturating_add(if self.paused {
            0
        } else {
            now.saturating_sub(self.since)
        })
    }
}
pub(super) fn stamp(tx: &mut dyn Tx, r: Receipt, now: u64) -> Result<(), Error> {
    if matches!(r.stage, Stage::Ready | Stage::Returned) {
        write(
            tx,
            "ready",
            &key(r.task.0),
            &Ready {
                seq: r.sequence,
                since: now,
                elapsed: 0,
                paused: false,
            },
        )?;
    }
    Ok(())
}
pub(crate) fn refresh_wait(tx: &mut dyn Tx) -> Result<(), Error> {
    let now = counter(tx, "time")?;
    for (k, i) in rows::<Item>(tx, "items")? {
        if !matches!(i.stage(), Stage::Ready | Stage::Returned) {
            continue;
        }
        let Some(mut ready) = read::<Ready>(tx, "ready", &k)? else {
            continue;
        };
        let paused = match available(tx, &i.intake().slot) {
            Ok(()) => false,
            Err(Error::Stopped | Error::Pending) => true,
            Err(e) => return Err(e),
        } || (managed(tx, i.task())? && !eligible(tx, &i, Some(&i.intake().slot))?);
        if ready.paused != paused {
            ready.elapsed = ready.waited(now);
            ready.paused = paused;
            ready.since = now;
            write(tx, "ready", &k, &ready)?;
        }
    }
    Ok(())
}

pub(crate) fn rank(tx: &dyn Tx, i: &Item, now: u64) -> Result<(Priority, u64, TaskId), Error> {
    let r = read::<Ready>(tx, "ready", &key(i.task().0))?.unwrap_or(Ready {
        seq: i.task().0,
        since: now,
        elapsed: 0,
        paused: false,
    });
    Ok((i.intake().priority.aged(r.waited(now)), r.seq, i.task()))
}
pub(crate) fn eligible(tx: &dyn Tx, i: &Item, slot: Option<&str>) -> Result<bool, Error> {
    if !managed(tx, i.task())? {
        return Ok(slot.is_none());
    }
    if slot != Some(i.intake().slot.as_str()) {
        return Ok(false);
    }
    let p = current(tx)?;
    let s = p.scope(i.task())?;
    let status = supervisor(tx)?.status(i.task());
    let origin = p.jobs[&s.id].origin;
    Ok(p.ready(tx, s)?
        && !supervisor(tx)?.status(origin).escalated
        && status.blocked.is_none()
        && correction_due(tx, origin)?.is_none())
}

fn automatic(tx: &mut dyn Tx, p: Principal, slot: &str, action: Action) -> Result<Receipt, Error> {
    // 从未使用的高号段分配，不能把外部请求的回执当作派单。
    let mut n = read::<u64>(tx, "flow", "next")?.unwrap_or(u64::MAX);
    while tx.get("commands", &key(n))?.is_some() {
        n = n.checked_sub(1).ok_or(Error::SequenceExhausted)?;
    }
    write(
        tx,
        "flow",
        "next",
        &n.checked_sub(1).ok_or(Error::SequenceExhausted)?,
    )?;
    commands::routed(tx, p, CommandId(n), action, Some(slot))?.result
}

fn derive(tx: &mut dyn Tx, caller: Caller, plan: &mut Plan, run: &mut Run) -> Result<(), Error> {
    let passed = plan.coverage(tx)?;
    for scope in plan.goal.plan()? {
        let prior = plan.jobs.get(&scope.id);
        if prior.is_some_and(|a| !a.cancelled || !a.replace) || !scope.needs.is_subset(&passed) {
            continue;
        }
        match available(tx, &scope.slot) {
            Ok(()) => (),
            Err(Error::Stopped | Error::Pending) => continue,
            Err(e) => return Err(e),
        }
        let source = format!(
            "flow/{}/{}/{}/{}",
            plan.goal.id,
            plan.version,
            scope.id,
            prior.map_or(0, |a| a.task.0)
        );
        let intake = Intake {
            slot: scope.slot.clone(),
            source,
            operation_required: scope.operation_required,
            priority: scope.priority,
        };
        let task = automatic(
            tx,
            Principal {
                caller,
                context: None,
            },
            &scope.slot,
            Action::Register(intake),
        )?
        .task;
        let origin_key = format!("{}:{}:{}", plan.goal.id, scope.clause, scope.id);
        let origin = read::<TaskId>(tx, "origins", &origin_key)?.unwrap_or(task);
        if origin == task {
            write(tx, "origins", &origin_key, &origin)?;
        }
        write(tx, "scope", &key(task.0), &(plan.version, scope.id, origin))?;
        let inputs = plan.inputs(tx, scope)?;
        plan.jobs.insert(
            scope.id,
            Assignment {
                origin,
                task,
                inputs,
                cancelled: false,
                replace: false,
            },
        );
        run.registered.push(task);
    }
    if !run.registered.is_empty() {
        write(tx, "flow", "plan", plan)?;
    }
    Ok(())
}

const CONSUMERS: [&str; 3] = ["flow/coverage", "flow/integration", "flow/schedule"];

/// 每个消费方独立收件。资格由签收原事件、当前版本及依赖共同决定。
fn consume(tx: &mut dyn Tx, run: &mut Run) -> Result<(), Error> {
    let end = counter(tx, "events")?;
    for consumer in CONSUMERS {
        let cursor = operations::position(tx, consumer)?;
        if cursor > end {
            return Err(Error::Gap);
        }
        for seq in (cursor..end).map(|n| n + 1) {
            let notice = operations::source(tx, seq)?.0;
            if operations::consume(tx, consumer, notice)?
                && notice.stage == query::QueueStage::Delivered
                && managed(tx, notice.task)?
            {
                run.deliveries.entry(consumer.into()).or_default().push(seq);
                write(
                    tx,
                    "delivered",
                    &format!("{consumer}:{}", notice.task.0),
                    &notice,
                )?;
            }
        }
    }
    Ok(())
}

fn dispatch(tx: &mut dyn Tx, lanes: &[Lane], run: &mut Run) -> Result<(), Error> {
    let mut actors = BTreeSet::new();
    let mut contexts = BTreeSet::new();
    let now = counter(tx, "time")?;
    for lane in lanes {
        if !actors.insert(lane.actor)
            || !contexts.insert(lane.context)
            || lane.capacity == 0
            || lane.slots.is_empty()
        {
            return Err(Error::InvalidData);
        }
        let caller = Caller {
            role: Role::Worker,
            actor: lane.actor,
        };
        let p = Principal {
            caller,
            context: Some(lane.context),
        };
        match check_write(tx, caller) {
            Ok(()) => (),
            Err(Error::NotAuthorized) => continue,
            Err(e) => return Err(e),
        }
        let items = rows::<Item>(tx, "items")?;
        let busy = items
            .iter()
            .filter(|(_, i)| i.stage() == Stage::Active(lane.actor))
            .count();
        let mut occupied: BTreeSet<_> = items
            .iter()
            .filter(|(_, i)| i.stage().holds_slot())
            .map(|(_, i)| &i.intake().slot)
            .collect();
        let mut candidates = Vec::new();
        for (_, i) in &items {
            let slot = &i.intake().slot;
            if !lane.slots.contains(slot)
                || !i.claimable_by(lane.actor, p.context)
                || occupied.contains(slot)
                || !eligible(tx, i, Some(slot))?
            {
                continue;
            }
            match available(tx, slot) {
                Ok(()) => (),
                Err(Error::Stopped | Error::Pending) => continue,
                Err(e) => return Err(e),
            }
            candidates.push((rank(tx, i, now)?, slot));
        }
        candidates.sort();
        let mut free = lane.capacity.saturating_sub(busy);
        for (_, slot) in candidates {
            if free == 0 {
                break;
            }
            if !occupied.insert(slot) {
                continue;
            }
            let actual = automatic(tx, p, slot, Action::ClaimNext)?;
            run.claimed.push(actual.ticket.ok_or(Error::InvalidData)?);
            free -= 1;
        }
    }
    Ok(())
}

fn describe(wait: &Waiting) -> (Role, &'static str) {
    use Waiting::*;
    match wait {
        Dependency => (Role::Coordinator, "等全部前置范围复验"),
        Stopped => (Role::Coordinator, "核对停令和解停依据"),
        Pending => (Role::Coordinator, "按原号核清未决"),
        Approval => (Role::Coordinator, "等待补单授权"),
        Planning => (Role::Coordinator, "等待新基线派生"),
        Ready => (Role::Worker, "等待合格执行岗和空槽"),
        Active => (Role::Worker, "交回冻结候选"),
        Checkpoint => (Role::Worker, "核对阻塞或子代理回件"),
        Review => (Role::Reviewer(Seat::Blind), "等待本版各席独验"),
        NoIndependentSeat => (Role::Coordinator, "补入未参与制作的干净独验主体"),
        Acceptance => (Role::Acceptor, "核验签收"),
        Correct(_, sup::Step::Diagnose) => (Role::Acceptor, "交回独立诊断依据"),
        Correct(_, sup::Step::Change) => (Role::Coordinator, "登记替代方案"),
        Correct(..) => (Role::Coordinator, "复核重新规划结果"),
        Escalated => (Role::Coordinator, "等待反例升级裁决"),
        Delivered => (Role::Coordinator, "核对集成资格"),
    }
}

fn report(tx: &dyn Tx) -> Result<Report, Error> {
    use Waiting::*;
    let plan = current(tx)?;
    let covered = plan.coverage(tx)?;
    let supervision = supervisor(tx)?;
    let mut rows = Vec::new();
    let mut eligible = true;
    let mut basis = Vec::new();
    for s in &plan.goal.scopes {
        let a = plan.jobs.get(&s.id);
        let current = a
            .filter(|j| !j.cancelled)
            .map(|a| item(tx, a.task))
            .transpose()?;
        let mut owner = None;
        let wait = match available(tx, &s.slot) {
            Err(Error::Stopped) => Stopped,
            Err(Error::Pending) => Pending,
            Err(e) => return Err(e),
            Ok(()) if a.is_some_and(|j| j.cancelled && !j.replace) => Approval,
            Ok(()) if !plan.valid_inputs(tx, s, &covered)? => Dependency,
            Ok(()) => match &current {
                None => Planning,
                Some(i) => {
                    let status = supervision.status(i.task());
                    if supervision.status(plan.jobs[&s.id].origin).escalated {
                        Escalated
                    } else if let Some((seq, step)) = correction_due(tx, plan.jobs[&s.id].origin)? {
                        Correct(seq, step)
                    } else if status.blocked.is_some() || status.children > 0 || status.parent_lost
                    {
                        Checkpoint
                    } else {
                        match i.stage() {
                            Stage::Ready | Stage::Returned => Ready,
                            Stage::Active(_) => Active,
                            Stage::Reviewing if supervision::gap(tx, i)? => NoIndependentSeat,
                            Stage::Reviewing => Review,
                            Stage::AwaitingAcceptance => Acceptance,
                            Stage::Delivered => Delivered,
                            Stage::Cancelled => return Err(Error::InvalidData),
                        }
                    }
                }
            },
        };
        eligible &= wait == Delivered;
        if let Some(i) = &current {
            owner = i.ticket().map(|t| t.owner);
            basis.push((i.task(), i.version()));
            for consumer in CONSUMERS {
                let notice = read::<operations::Notice>(
                    tx,
                    "delivered",
                    &format!("{consumer}:{}", i.task().0),
                )?;
                eligible &= notice.is_some_and(|n| n.version == i.version() && n.task == i.task());
            }
        }
        let (mut responsible, mut next) = describe(&wait);
        if wait == Review
            && current
                .as_ref()
                .and_then(|i| i.history().last())
                .is_some_and(|c| {
                    c.reviews.iter().any(|r| {
                        r.binding.seat == Seat::Blind
                            && r.closed.is_none()
                            && r.decision
                                .as_ref()
                                .is_some_and(|d| d.verdict == Verdict::Pass)
                    })
                })
        {
            responsible = Role::Reviewer(Seat::Operation);
            next = "等待本版操作复验";
        }
        let mut advice = None;
        if let Some(i) = &current
            && let Some(stall) = supervision.status(i.task()).stall
            && let Some(last) = read::<sup::Inspection>(tx, "diagnostics", &key(i.task().0))?
            && last.stall == Some(stall)
        {
            advice = Some(last.decision);
        }
        rows.push(RowView {
            scope: s.id,
            origin: a.map(|a| a.origin),
            task: current.as_ref().map(Item::task),
            holder: owner,
            wait,
            responsible,
            next,
            last_progress: a.and_then(|j| supervision.status(j.task).last_progress),
            advice,
        });
    }
    let open_approvals = plan
        .jobs
        .values()
        .filter(|a| a.cancelled && !a.replace)
        .count();
    let signed: Option<Integration> = read(tx, "integrated", &key(plan.version))?;
    let complete = eligible && signed.is_some_and(|(old, _)| old == basis);
    Ok(Report {
        version: plan.version,
        covered,
        rows,
        open_approvals,
        integration_eligible: eligible,
        complete,
    })
}

impl<L: Ledger> Service<L> {
    /// 模拟时钟来自宿主。时钟回退整笔拒绝。无业务事件不创建会话、不空领。
    pub fn advance(&self, caller: Caller, now: u64, lanes: &[Lane]) -> Result<Run, Error> {
        self.0.transact(|tx| {
            writable(tx, caller)?;
            let before = counter(tx, "time")?;
            if now < before {
                return Err(Error::InvalidData);
            }
            refresh_wait(tx)?;
            if now != before {
                write(tx, "counters", "time", &now)?;
            }
            let mut plan = current(tx)?;
            let mut run = Run::default();
            consume(tx, &mut run)?;
            derive(tx, caller, &mut plan, &mut run)?;
            refresh_wait(tx)?;
            dispatch(tx, lanes, &mut run)?;
            consume(tx, &mut run)?;
            Ok(run)
        })
    }
    pub fn progress(&self, caller: Caller) -> Result<Report, Error> {
        self.0.transact(|tx| {
            admin(tx, caller)?;
            report(tx)
        })
    }
    /// 只接受宿主核实过的合成集成结果，绑定每个签收版本，绝不合入真实工作树。
    pub fn integrate(
        &self,
        caller: Caller,
        version: u64,
        basis: &[(TaskId, u64)],
        digest: [u8; 32],
    ) -> Result<bool, Error> {
        self.0.transact(|tx| {
            if caller.role != Role::Acceptor {
                return Err(Error::NotAuthorized);
            }
            check_write(tx, caller)?;
            let r = report(tx)?;
            if r.version != version {
                return Err(Error::StaleVersion);
            }
            if !r.integration_eligible {
                return Err(Error::Pending);
            }
            evidence::check(tx, &digest)?;
            let mut expected = Vec::new();
            for row in r.rows {
                let i = item(tx, row.task.ok_or(Error::InvalidData)?)?;
                if supervision::participated(tx, i.task(), caller.actor, None)? {
                    return Err(Error::NotAuthorized);
                }
                expected.push((i.task(), i.version()));
            }
            if expected != basis {
                return Err(Error::StaleVersion);
            }
            if r.complete {
                let old: Option<Integration> = read(tx, "integrated", &key(version))?;
                return if old.is_some_and(|(_, d)| d == digest) {
                    Ok(false)
                } else {
                    Err(Error::CommandConflict)
                };
            }
            let k = format!("{digest:02x?}");
            if tx.get("proof_use", &k)?.is_some() {
                return Err(Error::Rejected(RuleError::EvidenceReused));
            }
            write(tx, "proof_use", &k, &(version, basis, "integration"))?;
            write(tx, "integrated", &key(version), &(basis, digest))?;
            Ok(true)
        })
    }
}
