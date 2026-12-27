//! S3 离线单目标。调用方是受信宿主。IDE 插件不能获得本入口或自报主体。
//! 目标版本、派生工单、消费位置、监督状态都随同一账本冷恢复。
use super::*;
use domain::goals::{Goal, Scope};
use domain::supervision::{self as sup, Progress, Supervision};
use serde::{Deserialize, Serialize};

mod dispatch;
mod supervision;
pub use dispatch::{Lane, Report, RowView, Run, Waiting};
pub(super) use dispatch::{eligible, rank, refresh_wait};
pub use supervision::{Observation, Preflight, Signal, SignalResult};
pub(super) use supervision::{check_packet, guard, on_event, transfer};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Assignment {
    origin: TaskId,
    task: TaskId,
    // 最近一次派生或独立复验时采用的前置单及其签收版本。
    inputs: Vec<(TaskId, u64)>,
    // 取消最后一张承办单时，false 表示没有补单授权。
    cancelled: bool,
    replace: bool,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
struct Plan {
    version: u64,
    goal: Goal,
    jobs: BTreeMap<u64, Assignment>,
}

impl Plan {
    fn inputs(&self, tx: &dyn Tx, scope: &Scope) -> Result<Vec<(TaskId, u64)>, Error> {
        scope
            .needs
            .iter()
            .map(|n| {
                let a = self.jobs.get(n).ok_or(Error::Gap)?;
                Ok((a.task, item(tx, a.task)?.version()))
            })
            .collect()
    }
    fn valid_inputs(
        &self,
        tx: &dyn Tx,
        scope: &Scope,
        passed: &BTreeSet<u64>,
    ) -> Result<bool, Error> {
        if !scope.needs.is_subset(passed) {
            return Ok(false);
        }
        match self.jobs.get(&scope.id) {
            Some(a) if !a.cancelled => Ok(a.inputs == self.inputs(tx, scope)?),
            _ => Ok(true),
        }
    }
    fn ready(&self, tx: &dyn Tx, scope: &Scope) -> Result<bool, Error> {
        self.valid_inputs(tx, scope, &self.coverage(tx)?)
    }
    fn check_descendants(&self, tx: &dyn Tx, task: TaskId) -> Result<(), Error> {
        let mut affected = BTreeSet::from([self.scope(task)?.id]);
        for scope in self.goal.plan()? {
            if !scope.needs.is_disjoint(&affected) {
                affected.insert(scope.id);
                if let Some(a) = self.jobs.get(&scope.id)
                    && !a.cancelled
                {
                    available(tx, &scope.slot)?;
                    if item(tx, a.task)?.stage().holds_slot() {
                        return Err(Error::Pending);
                    }
                }
            }
        }
        Ok(())
    }
    fn scope(&self, task: TaskId) -> Result<&Scope, Error> {
        self.goal
            .scopes
            .iter()
            .find(|scope| {
                self.jobs
                    .get(&scope.id)
                    .is_some_and(|a| a.task == task && !a.cancelled)
            })
            .ok_or(Error::StaleVersion)
    }

    /// 按拓扑次序重新验证。即使下游曾签收，上游依据撤销也立即撤下覆盖。
    fn coverage(&self, tx: &dyn Tx) -> Result<BTreeSet<u64>, Error> {
        let mut passed = BTreeSet::new();
        for s in self.goal.plan()? {
            if self.valid_inputs(tx, s, &passed)?
                && let Some(job) = self.jobs.get(&s.id)
                && !job.cancelled
                && item(tx, job.task)?.stage() == Stage::Delivered
                && !operations::unsettled(tx, &s.slot)?
            {
                passed.insert(s.id);
            }
        }
        Ok(passed)
    }
}

fn current(tx: &dyn Tx) -> Result<Plan, Error> {
    read(tx, "flow", "plan")?.ok_or(Error::InvalidData)
}
fn managed(tx: &dyn Tx, task: TaskId) -> Result<bool, Error> {
    Ok(tx.get("scope", &key(task.0))?.is_some())
}
pub(crate) fn check_effect(tx: &dyn Tx, task: TaskId) -> Result<(), Error> {
    if managed(tx, task)? {
        let p = current(tx)?;
        if !p.ready(tx, p.scope(task)?)? {
            return Err(Error::Pending);
        }
    }
    Ok(())
}
fn supervisor(tx: &dyn Tx) -> Result<Supervision, Error> {
    Ok(read(tx, "flow", "supervision")?.unwrap_or_default())
}
fn admin(tx: &dyn Tx, caller: Caller) -> Result<(), Error> {
    if caller.role != Role::Coordinator {
        return Err(Error::NotAuthorized);
    }
    check_access(tx, caller)
}
fn writable(tx: &dyn Tx, caller: Caller) -> Result<(), Error> {
    admin(tx, caller)?;
    check_write(tx, caller)?;
    control::check_global(tx)
}
fn available(tx: &dyn Tx, slot: &str) -> Result<(), Error> {
    control::check_slot(tx, slot)?;
    if operations::unsettled(tx, slot)? {
        return Err(Error::Pending);
    }
    Ok(())
}
fn retire(tx: &mut dyn Tx, task: TaskId) -> Result<(), Error> {
    let mut old = item(tx, task)?;
    available(tx, &old.intake().slot)?;
    if old.stage().holds_slot() {
        return Err(Error::Pending);
    }
    if old.stage() != Stage::Delivered {
        old.retire()?;
        write(tx, "items", &key(task.0), &old)?;
    }
    Ok(())
}

/// 目标写入的幂等域与工单命令分开。冲突时给出与当前基线不同的范围。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Revision {
    Committed(u64),
    Conflict { current: u64, scopes: BTreeSet<u64> },
}
#[derive(Serialize, Deserialize)]
struct Edit {
    caller: Caller,
    expected: u64,
    goal: Goal,
    answer: Revision,
}

impl<L: Ledger> Service<L> {
    /// 只供离线宿主交回事件。回退的时钟不能让业务先提交，旧命令重放不前移时钟。
    pub fn reply_at(
        &self,
        caller: Caller,
        context: ContextId,
        id: CommandId,
        action: Action,
        now: u64,
    ) -> Result<(Outcome, bool), Error> {
        self.0.transact(|tx| {
            if matches!(action, Action::ClaimNext | Action::Register(_)) {
                return Err(Error::NotAuthorized);
            }
            let fresh = tx.get("commands", &key(id.0))?.is_none();
            if fresh {
                if now < counter(tx, "time")? {
                    return Err(Error::InvalidData);
                }
                write(tx, "counters", "time", &now)?;
            }
            let outcome = commands::commit(
                tx,
                Principal {
                    caller,
                    context: Some(context),
                },
                id,
                action,
            )?;
            Ok((outcome, fresh))
        })
    }

    /// 前置单换版后必须明确复验，即使本单已签收也不能直接恢复原有覆盖。
    pub fn revalidate_inputs(
        &self,
        caller: Caller,
        task: TaskId,
        expected: &[(TaskId, u64)],
        proof: [u8; 32],
    ) -> Result<(), Error> {
        self.0.transact(|tx| {
            check_write(tx, caller)?;
            if caller.role != Role::Acceptor
                || supervision::participated(tx, task, caller.actor, None)?
            {
                return Err(Error::NotAuthorized);
            }
            let mut plan = current(tx)?;
            let s = plan.scope(task)?;
            available(tx, &s.slot)?;
            if !s.needs.is_subset(&plan.coverage(tx)?) {
                return Err(Error::Pending);
            }
            let inputs = plan.inputs(tx, s)?;
            if inputs != expected {
                return Err(Error::StaleVersion);
            }
            let scope_id = s.id;
            let a = plan.jobs.get_mut(&scope_id).ok_or(Error::Gap)?;
            if a.inputs == inputs {
                return Ok(());
            }
            evidence::check(tx, &proof)?;
            let k = format!("{proof:02x?}");
            if tx.get("proof_use", &k)?.is_some() {
                return Err(Error::Rejected(RuleError::EvidenceReused));
            }
            write(tx, "proof_use", &k, &(task, caller, &inputs, "recheck"))?;
            a.inputs = inputs;
            write(tx, "flow", "plan", &plan)
        })
    }
    pub fn set_goal(
        &self,
        caller: Caller,
        request: u64,
        expected: u64,
        goal: Goal,
    ) -> Result<Revision, Error> {
        self.edit_goal(caller, request, expected, goal, None)
            .map(|(reply, _)| reply)
    }

    pub fn start_goal(
        &self,
        caller: Caller,
        request: u64,
        goal: Goal,
        now: u64,
    ) -> Result<(Revision, bool), Error> {
        self.edit_goal(caller, request, 0, goal, Some(now))
    }

    fn edit_goal(
        &self,
        caller: Caller,
        request: u64,
        expected: u64,
        goal: Goal,
        now: Option<u64>,
    ) -> Result<(Revision, bool), Error> {
        self.0.transact(|tx| {
            admin(tx, caller)?;
            let k = key(request);
            if let Some(old) = read::<Edit>(tx, "goal_edits", &k)? {
                return if (old.caller, old.expected, old.goal) == (caller, expected, goal) {
                    Ok((old.answer, false))
                } else {
                    Err(Error::CommandConflict)
                };
            }
            writable(tx, caller)?;
            goal.plan()?;
            let previous = read::<Plan>(tx, "flow", "plan")?;
            let version = previous.as_ref().map_or(0, |p| p.version);
            if previous.as_ref().is_some_and(|p| p.goal.id != goal.id) {
                return Err(Error::SourceConflict);
            }
            let answer = if version != expected {
                Revision::Conflict {
                    current: version,
                    scopes: previous
                        .as_ref()
                        .map(|p| p.goal.differences(&goal))
                        .unwrap_or_else(|| goal.scopes.iter().map(|s| s.id).collect()),
                }
            } else if previous.as_ref().is_some_and(|p| p.goal == goal) {
                Revision::Committed(version)
            } else {
                if let Some(now) = now {
                    if now < counter(tx, "time")? {
                        return Err(Error::InvalidData);
                    }
                    write(tx, "counters", "time", &now)?;
                }
                // S3 保守地使整版旧计划失效。未静止时不得接管其他人的写入。
                for s in &goal.scopes {
                    available(tx, &s.slot)?;
                }
                if let Some(p) = previous {
                    for a in p.jobs.values().filter(|a| !a.cancelled) {
                        retire(tx, a.task)?;
                        write(tx, "assignment_archive", &key(a.task.0), a)?;
                    }
                }
                let version = version.checked_add(1).ok_or(Error::SequenceExhausted)?;
                write(
                    tx,
                    "flow",
                    "plan",
                    &Plan {
                        goal: goal.clone(),
                        version,
                        jobs: BTreeMap::new(),
                    },
                )?;
                Revision::Committed(version)
            };
            write(
                tx,
                "goal_edits",
                &k,
                &Edit {
                    caller,
                    expected,
                    goal,
                    answer: answer.clone(),
                },
            )?;
            Ok((answer, true))
        })
    }

    pub fn set_thresholds(&self, caller: Caller, policy: sup::Thresholds) -> Result<bool, Error> {
        self.0.transact(|tx| {
            writable(tx, caller)?;
            let old = read::<sup::Thresholds>(tx, "flow", "thresholds")?.unwrap_or_default();
            if old == policy {
                return Ok(false);
            }
            if policy.version <= old.version {
                return Err(Error::StaleVersion);
            }
            if policy.change < 2
                || policy.change >= policy.diagnose
                || policy.diagnose >= policy.replan
                || policy.replan >= policy.escalate
            {
                return Err(Error::InvalidData);
            }
            write(tx, "flow", "thresholds", &policy)?;
            Ok(true)
        })
    }

    /// 只记录已核实的换方案、独立诊断或重规划依据。升级后必须停在裁决点。
    pub fn correction(
        &self,
        caller: Caller,
        task: TaskId,
        event: u64,
        proof: [u8; 32],
    ) -> Result<(), Error> {
        self.0.transact(|tx| {
            check_write(tx, caller)?;
            let p = current(tx)?;
            let scope = p.scope(task)?;
            available(tx, &scope.slot)?;
            let origin = p.jobs[&scope.id].origin;
            let (seq, step) = correction_due(tx, origin)?.ok_or(Error::StaleVersion)?;
            if event != seq {
                return Err(Error::StaleVersion);
            }
            let allowed = match step {
                sup::Step::Change | sup::Step::Replan => caller.role == Role::Coordinator,
                sup::Step::Diagnose => {
                    caller.role == Role::Acceptor
                        && !supervision::participated(tx, task, caller.actor, None)?
                }
                _ => false,
            };
            if !allowed {
                return Err(Error::NotAuthorized);
            }
            evidence::check(tx, &proof)?;
            let k = format!("{proof:02x?}");
            if tx.get("proof_use", &k)?.is_some() {
                return Err(Error::Rejected(RuleError::EvidenceReused));
            }
            write(tx, "proof_use", &k, &(task, seq, caller, step))?;
            write(
                tx,
                "correction_due",
                &key(origin.0),
                &Option::<(u64, sup::Step)>::None,
            )?;
            dispatch::refresh_wait(tx)
        })
    }

    /// 旧版 Web 宿主把不同原因均写入 REVIEW。只能凭独立核验修正旧归组。
    /// 不改原事件、计数策略、工单阶段或签收，不为常规重试清除停令。
    pub fn split_legacy_reviews(
        &self,
        caller: Caller,
        task: TaskId,
        labels: &[String],
        proof: [u8; 32],
    ) -> Result<(), Error> {
        self.0.transact(|tx| {
            check_write(tx, caller)?;
            control::check_global(tx)?;
            if caller.role != Role::Acceptor
                || supervision::participated(tx, task, caller.actor, None)?
            {
                return Err(Error::NotAuthorized);
            }
            let p = current(tx)?;
            let scope = p.scope(task)?;
            available(tx, &scope.slot)?;
            let origin = p.jobs[&scope.id].origin;
            if correction_due(tx, origin)?.is_some()
                || labels.len() != 5
                || labels.iter().any(|k| {
                    !k.starts_with("case-")
                        || k.len() != 69
                        || !k[5..].bytes().all(|b| b.is_ascii_hexdigit())
                })
            {
                return Err(Error::InvalidData);
            }
            evidence::check(tx, &proof)?;
            let k = format!("{proof:02x?}");
            if tx.get("proof_use", &k)?.is_some() {
                return Err(Error::Rejected(RuleError::EvidenceReused));
            }
            let keys: Vec<_> = labels
                .iter()
                .map(|label| supervision::case_key(label))
                .collect();
            let mut watch = supervisor(tx)?;
            watch
                .split_legacy_reviews(
                    origin,
                    scope.clause,
                    supervision::case_key("REVIEW"),
                    &keys,
                    proof,
                    counter(tx, "time")?,
                )
                .map_err(|_| Error::StaleVersion)?;
            write(tx, "flow", "supervision", &watch)?;
            write(tx, "proof_use", &k, &(task, caller, "review_split"))?;
            write(
                tx,
                "review_splits",
                &key(origin.0),
                &(task, caller, keys, proof),
            )?;
            dispatch::refresh_wait(tx)
        })
    }
    /// 仅能撤下指定基线的指定承办单，过期指令不能撤掉其替代单。
    pub fn cancel_assignment(
        &self,
        caller: Caller,
        version: u64,
        task: TaskId,
        replace: bool,
    ) -> Result<bool, Error> {
        self.0.transact(|tx| {
            writable(tx, caller)?;
            let mut p = current(tx)?;
            if p.version != version {
                return Err(Error::StaleVersion);
            }
            let a = p
                .jobs
                .values()
                .find(|a| a.task == task)
                .ok_or(Error::StaleVersion)?;
            if a.cancelled {
                return if a.replace == replace {
                    Ok(false)
                } else {
                    Err(Error::CommandConflict)
                };
            }
            p.check_descendants(tx, task)?;
            let a = p
                .jobs
                .values_mut()
                .find(|a| a.task == task)
                .ok_or(Error::StaleVersion)?;
            retire(tx, task)?;
            a.cancelled = true;
            a.replace = replace;
            write(tx, "assignment_archive", &key(task.0), a)?;
            if !replace {
                write(tx, "approval_requests", &key(task.0), &(caller, version))?;
            }
            write(tx, "flow", "plan", &p)?;
            Ok(true)
        })
    }

    pub fn allow_replacement(&self, caller: Caller, task: TaskId) -> Result<(), Error> {
        self.0.transact(|tx| {
            writable(tx, caller)?;
            let mut p = current(tx)?;
            let a = p
                .jobs
                .values_mut()
                .find(|a| a.task == task && a.cancelled && !a.replace)
                .ok_or(Error::StaleVersion)?;
            available(tx, &item(tx, task)?.intake().slot)?;
            a.replace = true;
            write(tx, "replacement_approvals", &key(task.0), &caller)?;
            write(tx, "flow", "plan", &p)
        })
    }

    /// 将主动回溯限定在当前基线上的条款。沿用 S2.1 检索权，未传给盲审上下文。
    pub fn scope_history(
        &self,
        caller: Caller,
        version: u64,
        scope: u64,
    ) -> Result<Vec<history::Hit>, Error> {
        self.0.transact(|tx| {
            admin(tx, caller)?;
            let p = current(tx)?;
            if p.version != version {
                return Err(Error::StaleVersion);
            }
            let s = p
                .goal
                .scopes
                .iter()
                .find(|s| s.id == scope)
                .ok_or(Error::InvalidData)?;
            history::search_at(
                tx,
                caller,
                &history::Search {
                    text: s.criterion.clone(),
                    ..Default::default()
                },
                20,
            )
        })
    }
}

fn correction_due(tx: &dyn Tx, origin: TaskId) -> Result<Option<(u64, sup::Step)>, Error> {
    Ok(read::<Option<_>>(tx, "correction_due", &key(origin.0))?.flatten())
}
