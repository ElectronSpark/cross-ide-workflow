//! 真实原件与离线核验事实在宿主边界装配。受管单不能从旧入口绕过预检。
use super::*;
use sha2::{Digest, Sha256};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Preflight {
    Clean,
    AuthorHistory,
    OldConclusion,
    Participant,
    Drift,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signal {
    Save(sup::Checkpoint),
    Block(sup::Wait),
    Unblock(sup::Block),
    Start(sup::Child),
    Return(u64, [u8; 32]),
    Cancel(u64),
    Release {
        child: u64,
        reconciled: bool,
        released: bool,
    },
    Lost,
    Reconnect(bool),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignalResult {
    Saved,
    Blocked(sup::Block),
    Returned(sup::Receipt),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Observation {
    pub status: sup::Status,
    pub response: Option<sup::Response>,
}

fn seat_key(task: TaskId, revision: u64, seat: Seat) -> String {
    format!("{}:{}:{seat:?}", task.0, revision)
}

pub(super) fn gap(tx: &dyn Tx, i: &Item) -> Result<bool, Error> {
    for seat in [Seat::Blind, Seat::Operation] {
        if read::<bool>(tx, "seat_gap", &seat_key(i.task(), i.revision(), seat))? == Some(true) {
            return Ok(true);
        }
    }
    Ok(false)
}
type Cleared = (TaskId, u64, Caller, [u8; 32]);
fn proof_key(digest: &[u8; 32]) -> String {
    format!("{digest:02x?}")
}

fn exposure_key(origin: TaskId, actor: ActorId) -> String {
    format!("{}:{}", origin.0, actor.0)
}

/// 独验和签收按整条替代链排除参与者。原作者重领制作不经过这个门。
pub(crate) fn participated(
    tx: &dyn Tx,
    task: TaskId,
    actor: ActorId,
    context: Option<ContextId>,
) -> Result<bool, Error> {
    let watch = supervisor(tx)?;
    let involved = |id| -> Result<bool, Error> {
        Ok(item(tx, id)?.participated(actor, context) || watch.participated(id, actor, context))
    };
    if involved(task)? {
        return Ok(true);
    }
    let (_, _, origin) =
        read::<(u64, u64, TaskId)>(tx, "scope", &key(task.0))?.ok_or(Error::Gap)?;
    if origin == task {
        return Ok(false);
    }
    if involved(origin)? {
        return Ok(true);
    }
    for (_, prior) in rows::<Assignment>(tx, "assignment_archive")? {
        if prior.origin == origin && prior.task != origin && involved(prior.task)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn approved(tx: &dyn Tx, origin: TaskId, ctx: ContextId, expected: Cleared) -> Result<(), Error> {
    let reviewer = expected.2;
    check_write(tx, reviewer)?;
    let k = key(ctx.0);
    if read::<Option<Cleared>>(tx, "clean", &k)?.flatten() != Some(expected)
        || tx.get("tainted", &k)?.is_some()
        || tx
            .get("exposed", &exposure_key(origin, reviewer.actor))?
            .is_some()
    {
        return Err(Error::NotAuthorized);
    }
    Ok(())
}

fn check_review(tx: &dyn Tx, origin: TaskId, b: ReviewBinding) -> Result<(), Error> {
    let caller = Caller {
        actor: b.reviewer,
        role: Role::Reviewer(b.seat),
    };
    approved(
        tx,
        origin,
        b.context,
        (b.task, b.revision, caller, b.digest),
    )
}

/// 调用方已核实当前开放分支和领取人。取件时再查预检、停令、依赖和冻结依据。
pub(crate) fn check_packet(tx: &dyn Tx, binding: ReviewBinding) -> Result<(), Error> {
    if !managed(tx, binding.task)? {
        return Ok(());
    }
    let plan = current(tx)?;
    let scope = plan.scope(binding.task)?;
    available(tx, &scope.slot)?;
    if !plan.ready(tx, scope)? {
        return Err(Error::Pending);
    }
    check_review(tx, plan.jobs[&scope.id].origin, binding)?;
    evidence::check(tx, &binding.digest)?;
    Ok(())
}

pub(crate) fn guard(tx: &dyn Tx, p: Principal, i: &Item, a: &Action) -> Result<(), Error> {
    let task = i.task();
    if !managed(tx, task)? {
        if i.stage() == Stage::Delivered
            && matches!(
                a,
                Action::Update {
                    change: Change::Invalidate { .. },
                    ..
                }
            )
        {
            return Err(Error::Rejected(RuleError::WrongStage));
        }
        return Ok(());
    }
    let plan = current(tx)?;
    let scope = plan.scope(task)?;
    let origin = plan.jobs[&scope.id].origin;
    let sup = supervisor(tx)?;
    if i.stage() == Stage::Delivered
        && matches!(
            a,
            Action::Update {
                change: Change::Invalidate { .. },
                ..
            }
        )
    {
        plan.check_descendants(tx, task)?;
    }
    if !plan.ready(tx, scope)?
        && !matches!(
            a,
            Action::Update {
                change: Change::Release(_) | Change::Invalidate { .. },
                ..
            }
        )
    {
        return Err(Error::Pending);
    }
    if let Some(t) = i.ticket()
        && !sup.can_continue(t)
    {
        return Err(Error::Pending);
    }
    if matches!(a, Action::TakeReview { .. } | Action::Respond { .. }) {
        let (_, ctx) = p.review_identity()?;
        let digest = match a {
            Action::TakeReview { digest, .. } => *digest,
            Action::Respond { binding, .. } => binding.digest,
            _ => unreachable!(),
        };
        approved(tx, origin, ctx, (task, i.revision(), p.caller, digest))?;
        // 交回时当前分支已登记复核者，复用本次预检与分支绑定。
        if matches!(a, Action::TakeReview { .. })
            && participated(tx, task, p.caller.actor, p.context)?
        {
            return Err(Error::NotAuthorized);
        }
    }
    if let Action::Update {
        change: Change::Accept | Change::Invalidate { .. } | Change::RequestChanges { .. },
        ..
    } = a
    {
        if participated(tx, task, p.caller.actor, p.context)? {
            return Err(Error::NotAuthorized);
        }
        if i.stage() == Stage::Delivered
            && rows::<Item>(tx, "items")?
                .iter()
                .any(|(_, j)| j.stage().holds_slot() && j.intake().slot == scope.slot)
        {
            return Err(Error::Pending);
        }
    }
    if matches!(
        a,
        Action::Update {
            change: Change::Accept,
            ..
        }
    ) {
        let candidate = i.history().last().ok_or(Error::MissingEvidence)?;
        evidence::check(tx, &candidate.digest)?;
        for r in candidate.reviews.iter().filter(|r| r.closed.is_none()) {
            check_review(tx, origin, r.binding)?;
            let proof = r.decision.as_ref().ok_or(Error::MissingEvidence)?.evidence;
            evidence::check(tx, &proof.digest)?;
        }
    }
    let d = match a {
        Action::Respond { evidence, .. } => Some(evidence.digest),
        Action::Update {
            change: Change::Submit { digest, .. },
            ..
        } => Some(*digest),
        _ => None,
    };
    if let Some(d) = d {
        evidence::check(tx, &d)?;
        if tx.get("proof_use", &proof_key(&d))?.is_some() {
            return Err(Error::Rejected(RuleError::EvidenceReused));
        }
    }
    Ok(())
}

pub(super) fn case_key(label: &str) -> u64 {
    let hash = Sha256::digest(label.as_bytes());
    u64::from_be_bytes(hash[..8].try_into().unwrap()).max(1)
}
pub(crate) fn on_event(tx: &mut dyn Tx, event: &Event) -> Result<(), Error> {
    let now = counter(tx, "time")?;
    let r = event.receipt;
    dispatch::stamp(tx, r, now)?;
    if !managed(tx, r.task)? {
        return Ok(());
    }
    let mut watch = supervisor(tx)?;
    let k = key(r.task.0);
    let progress = match &event.action {
        Action::ClaimNext => {
            write(tx, "attempt", &k, &r.sequence)?;
            Progress::Claim(r.sequence)
        }
        Action::Update {
            change: Change::Submit { digest, .. },
            ..
        } => {
            write(
                tx,
                "proof_use",
                &proof_key(digest),
                &(r.task, r.sequence, "candidate"),
            )?;
            write(tx, "candidate_seq", &k, &r.sequence)?;
            Progress::Result(*digest)
        }
        Action::TakeReview { .. } => {
            let Role::Reviewer(seat) = event.caller.role else {
                return Err(Error::InvalidData);
            };
            write(tx, "seat_gap", &seat_key(r.task, r.revision, seat), &false)?;
            Progress::Activity
        }
        Action::Respond {
            evidence, verdict, ..
        } => {
            write(
                tx,
                "proof_use",
                &proof_key(&evidence.digest),
                &(r.task, r.sequence, evidence.kind),
            )?;
            if let Verdict::Return(reason) = verdict {
                let plan = current(tx)?;
                let scope = plan.scope(r.task)?;
                let origin = plan.jobs[&scope.id].origin;
                // 模拟端以“稳定反例号|可变说明”交回，旧格式用整串作反例号。
                let normalized = reason
                    .split_once('|')
                    .map_or(reason.as_str(), |(id, _)| id)
                    .trim();
                let counterexample = case_key(normalized);
                let policy = read::<sup::Thresholds>(tx, "flow", "thresholds")?.unwrap_or_default();
                let failure = sup::Failure {
                    clause: scope.clause,
                    counterexample,
                    attempt: read(tx, "attempt", &k)?.ok_or(Error::Gap)?,
                    // 工单替换可使局部修订重新从一开始，冻结事件号跨替代单单调。
                    revision: read(tx, "candidate_seq", &k)?.ok_or(Error::Gap)?,
                    evidence: evidence.digest,
                };
                let response = watch
                    .failure(origin, failure, policy)
                    .map_err(|_| Error::InvalidData)?;
                write(tx, "strategies", &key(origin.0), &response)?;
                if response.first
                    && matches!(
                        response.step,
                        sup::Step::Change | sup::Step::Diagnose | sup::Step::Replan
                    )
                {
                    write(
                        tx,
                        "correction_due",
                        &key(origin.0),
                        &Some((r.sequence, response.step)),
                    )?;
                }
                write(
                    tx,
                    "failure_history",
                    &key(r.sequence),
                    &(origin, failure, policy, response),
                )?;
            }
            Progress::Result(evidence.digest)
        }
        Action::Update {
            change: Change::Accept,
            ..
        } => Progress::Delivered(r.revision),
        _ => Progress::Activity,
    };
    watch.record(r.task, now, progress);
    write(tx, "flow", "supervision", &watch)
}

pub(crate) fn transfer(
    tx: &mut dyn Tx,
    t: Ticket,
    context: Option<ContextId>,
    cp: Option<&sup::Checkpoint>,
) -> Result<(), Error> {
    if !managed(tx, t.task)? {
        return Ok(());
    }
    let cp = cp.ok_or(Error::MissingEvidence)?;
    if context.is_none() || !cp.pending.is_empty() {
        return Err(Error::Pending);
    }
    for d in &cp.evidence {
        evidence::check(tx, d)?;
    }
    let mut watch = supervisor(tx)?;
    watch
        .handoff(t, cp, tx.revision(), true, true)
        .map_err(|_| Error::Pending)?;
    write(tx, "flow", "supervision", &watch)
}

impl<L: Ledger> Service<L> {
    /// 可信模拟端的空载自检及冻结文件比对。不得从实际插件接受“我很干净”的声明。
    pub fn preflight(
        &self,
        admin: Caller,
        task: TaskId,
        reviewer: Caller,
        context: ContextId,
        exposure: Preflight,
        observed: [u8; 32],
    ) -> Result<Preflight, Error> {
        self.0.transact(|tx| {
            writable(tx, admin)?;
            check_write(tx, reviewer)?;
            let Role::Reviewer(seat) = reviewer.role else {
                return Err(Error::NotAuthorized);
            };
            let plan = current(tx)?;
            let scope = plan.scope(task)?;
            available(tx, &scope.slot)?;
            if !plan.ready(tx, scope)? {
                return Err(Error::Pending);
            }
            let i = item(tx, task)?;
            if i.stage() != Stage::Reviewing
                || (seat == Seat::Operation && !scope.operation_required)
            {
                return Err(Error::InvalidData);
            }
            let c = i.history().last().ok_or(Error::MissingEvidence)?;
            evidence::check(tx, &c.digest)?;
            let ctx = key(context.0);
            let approval = (task, i.revision(), reviewer, c.digest);
            let prior = read::<Option<Cleared>>(tx, "clean", &ctx)?.flatten();
            let actor_key = exposure_key(plan.jobs[&scope.id].origin, reviewer.actor);
            let reason = if exposure != Preflight::Clean {
                exposure
            } else if let Some(old) = read::<Preflight>(tx, "tainted", &ctx)? {
                old
            } else if let Some(old) = read::<Preflight>(tx, "exposed", &actor_key)? {
                old
            } else if observed != c.digest {
                Preflight::Drift
            } else if participated(tx, task, reviewer.actor, Some(context))?
                || prior.is_some_and(|old| old != approval)
            {
                Preflight::Participant
            } else {
                Preflight::Clean
            };
            if reason == Preflight::Clean {
                write(tx, "clean", &ctx, &approval)?;
            } else {
                if prior == Some(approval) {
                    write(tx, "clean", &ctx, &Option::<Cleared>::None)?;
                }
                if matches!(
                    exposure,
                    Preflight::AuthorHistory | Preflight::OldConclusion
                ) {
                    write(tx, "tainted", &ctx, &reason)?;
                    write(tx, "exposed", &actor_key, &reason)?;
                }
                write(
                    tx,
                    "conflicts",
                    &format!("{}:{ctx}:{}", task.0, reviewer.actor.0),
                    &reason,
                )?;
                if !c
                    .reviews
                    .iter()
                    .any(|r| r.binding.seat == seat && r.closed.is_none())
                {
                    write(tx, "seat_gap", &seat_key(task, i.revision(), seat), &true)?;
                }
            }
            Ok(reason)
        })
    }
    pub fn observe_task(&self, caller: Caller, task: TaskId) -> Result<Observation, Error> {
        self.0.transact(|tx| {
            admin(tx, caller)?;
            let plan = current(tx)?;
            let origin = plan.jobs[&plan.scope(task)?.id].origin;
            Ok(Observation {
                status: supervisor(tx)?.status(task),
                response: read(tx, "strategies", &key(origin.0))?,
            })
        })
    }

    /// 已核实的子分支事件。停写/撤权时不接受任何新动作。
    pub fn signal(&self, caller: Caller, t: Ticket, signal: Signal) -> Result<SignalResult, Error> {
        self.0.transact(|tx| {
            writable(tx, caller)?;
            let p = current(tx)?;
            let s = p.scope(t.task)?;
            available(tx, &s.slot)?;
            let i = item(tx, t.task)?;
            if i.ticket() != Some(t) {
                return Err(Error::StaleVersion);
            }
            let mut w = supervisor(tx)?;
            if matches!(
                signal,
                Signal::Start(_) | Signal::Reconnect(_) | Signal::Unblock(_)
            ) && !p.ready(tx, s)?
            {
                return Err(Error::Pending);
            }
            let now = counter(tx, "time")?;
            let mut answer = SignalResult::Saved;
            let res = match signal {
                Signal::Save(cp) => {
                    if (cp.goal, cp.goal_version, cp.revision)
                        != (p.goal.id, p.version, i.revision())
                        || cp.watermark > tx.revision()
                    {
                        return Err(Error::StaleVersion);
                    }
                    for d in &cp.evidence {
                        evidence::check(tx, d)?;
                    }
                    w.save(t, now, cp)
                }
                Signal::Block(reason) => w
                    .block(t.task, reason)
                    .map(|b| answer = SignalResult::Blocked(b)),
                Signal::Unblock(block) if block.task == t.task => w.unblock(block, now),
                Signal::Unblock(_) => return Err(Error::StaleVersion),
                Signal::Start(child) => {
                    check_write(
                        tx,
                        Caller {
                            role: Role::Worker,
                            actor: t.owner,
                        },
                    )?;
                    check_access(
                        tx,
                        Caller {
                            role: Role::Worker,
                            actor: child.actor,
                        },
                    )?;
                    if child.revision != i.revision()
                        || i.participated(child.actor, Some(child.context))
                    {
                        return Err(Error::NotAuthorized);
                    }
                    w.start_child(t, child)
                }
                Signal::Return(id, digest) => {
                    if w.child_active(t, id) {
                        if !p.ready(tx, s)? {
                            return Err(Error::Pending);
                        }
                        let actor = w.child_actor(t, id).ok_or(Error::StaleVersion)?;
                        check_write(
                            tx,
                            Caller {
                                role: Role::Worker,
                                actor: t.owner,
                            },
                        )?;
                        check_access(
                            tx,
                            Caller {
                                role: Role::Worker,
                                actor,
                            },
                        )?;
                    }
                    evidence::check(tx, &digest)?;
                    w.child_return(t, id, digest).map(|r| {
                        if r == sup::Receipt::Adopted {
                            w.record(t.task, now, Progress::Result(digest));
                        }
                        answer = SignalResult::Returned(r);
                    })
                }
                Signal::Cancel(id) => w.cancel_child(t, id),
                Signal::Release {
                    child,
                    reconciled,
                    released,
                } => w.release_child(t, child, reconciled, released),
                Signal::Lost => w.lose_parent(t),
                Signal::Reconnect(ok) => w.reconnect(t, ok),
            };
            res.map_err(|_| Error::Pending)?;
            write(tx, "flow", "supervision", &w)?;
            Ok(answer)
        })
    }
    pub fn diagnose(
        &self,
        caller: Caller,
        t: Ticket,
        mut probe: sup::Probe,
    ) -> Result<sup::Inspection, Error> {
        self.0.transact(|tx| {
            admin(tx, caller)?;
            check_write(tx, caller)?;
            let i = item(tx, t.task)?;
            if i.ticket() != Some(t) || !managed(tx, t.task)? || probe.now != counter(tx, "time")? {
                return Err(Error::StaleVersion);
            }
            // S3 每张执行单只有一个执行岗。换人或换端均保留原岗的提示记录。
            probe.role = 1;
            let plan = current(tx)?;
            let scope = plan.scope(t.task)?;
            match available(tx, &i.intake().slot) {
                Err(Error::Stopped) => probe.wait = Some(sup::Wait::Stopped),
                Err(Error::Pending) => probe.wait = Some(sup::Wait::InFlight),
                Ok(()) if !plan.ready(tx, scope)? => {
                    probe.wait = Some(sup::Wait::Unknown);
                }
                Err(e) => return Err(e),
                Ok(()) => (),
            }
            let holder = read::<Option<ContextId>>(tx, "holders", &key(t.task.0))?.flatten();
            if holder != Some(ContextId(probe.binding)) {
                probe.authorized = false;
            }
            let worker = Caller {
                role: Role::Worker,
                actor: t.owner,
            };
            match check_write(tx, worker) {
                Ok(()) => (),
                Err(Error::NotAuthorized) => probe.authorized = false,
                Err(e) => return Err(e),
            }
            let mut w = supervisor(tx)?;
            let result = w.inspect(t.task, probe);
            if result.stall.is_some() {
                write(tx, "diagnostics", &key(t.task.0), &result)?;
                if result.decision == sup::Action::Remind {
                    write(
                        tx,
                        "reminders",
                        &format!("{}:{}", t.task.0, probe.event),
                        &(t, result.stall, probe.checkpoint),
                    )?;
                }
            }
            write(tx, "flow", "supervision", &w)?;
            Ok(result)
        })
    }
}
