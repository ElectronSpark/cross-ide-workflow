//! 单一受信分配方。工程必须共用同一账本，不能从各自的投影签发票据。
//! 时钟、审批、设备状态、回执和检查点均由宿主核实后输入。这里没有外部调用。
mod budget;
mod queue;
mod restore;
mod simulation;
pub use simulation::exercise;

pub use budget::{Balance, Budget, Cost, Limit};
pub use restore::{RecoveryMode, RecoveryPlan, RecoveryStep, StepEvidence, StepReading};
pub use workflow_domain::scheduling::Priority;

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

type Result<T> = std::result::Result<T, String>;

/// 只读核对单席逻辑池。旧库没有仲裁记录时不初始化或改变水位。
/// 已有记录的池须有授票历史，未释放的票必须是该池的最后一张。
pub fn logical_seat(
    tx: &dyn crate::Tx,
    pool: &str,
) -> std::result::Result<Option<(Ticket, Phase)>, crate::Error> {
    use crate::Error::InvalidData;
    let Some(state) = crate::read::<Arbiter>(tx, "resources", "arbiter")? else {
        return Ok(None);
    };
    if state.issuer != tx.lineage()
        || state
            .pools
            .get(pool)
            .is_none_or(|p| p.mode != Mode::Logical || p.capacity != 1)
    {
        return Err(InvalidData);
    }
    let mut latest: Option<(Ticket, Phase)> = None;
    let mut active = None;
    for (&id, job) in state.jobs.iter().filter(|(_, j)| j.demand(pool).is_some()) {
        let Some(ticket) = job.ticket else {
            if job.holds() {
                return Err(InvalidData);
            }
            continue;
        };
        if ticket.issuer != state.issuer
            || ticket.job != id
            || ticket.fence > state.fence
            || (job.holds() && active.replace(ticket).is_some())
        {
            return Err(InvalidData);
        }
        if latest.is_none_or(|(t, _)| t.fence < ticket.fence) {
            latest = Some((ticket, job.phase));
        }
    }
    let last = latest.ok_or(InvalidData)?;
    if active.is_some_and(|ticket| ticket != last.0) {
        return Err(InvalidData);
    }
    Ok(Some(last))
}

/// A frozen projection is insufficient while reservation, release, or billing is unresolved.
pub fn check_handover(tx: &dyn crate::Tx) -> std::result::Result<(), crate::Error> {
    let Some(state) = crate::read::<Arbiter>(tx, "resources", "arbiter")? else {
        return Ok(());
    };
    if state.issuer != tx.lineage()
        || state.stopped
        || state.budget.unresolved()
        || state.jobs.values().any(|j| {
            j.holds()
                && (j.uncertain
                    || j.phase != Phase::Running
                    || j.gate != Gate::Safe
                    || j.revoked
                    || j.awaiting_restore())
        })
    {
        return Err(crate::Error::InvalidData);
    }
    Ok(())
}

/// 用独立仲裁账本的单写事务串行化各工程。整个闭包遭拒时不写任何变动。
pub fn transact<T>(
    ledger: &impl crate::Ledger,
    change: impl FnOnce(&mut Arbiter) -> Result<T>,
) -> Result<T> {
    ledger
        .transact(|tx| {
            let bytes = tx.get("resources", "arbiter")?;
            let mut state: Arbiter = match &bytes {
                Some(raw) => serde_json::from_slice(raw).map_err(|_| crate::Error::InvalidData)?,
                None => Arbiter {
                    issuer: tx.lineage(),
                    ..Arbiter::default()
                },
            };
            if state.issuer != tx.lineage() {
                return Err(crate::Error::InvalidData);
            }
            let result = change(&mut state);
            if result.is_ok() {
                if state.issuer != tx.lineage() {
                    return Err(crate::Error::InvalidData);
                }
                let updated = serde_json::to_vec(&state).map_err(|_| crate::Error::InvalidData)?;
                if bytes.as_ref() != Some(&updated) {
                    tx.put("resources", "arbiter", updated)?;
                }
            }
            Ok(result)
        })
        .map_err(|e| format!("仲裁事务未确认，先查原号 {e:?}"))?
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum Mode {
    Logical,
    Observed,
    Controlled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Pool {
    capacity: u64,
    mode: Mode,
    until: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Demand {
    pub pool: String,
    pub units: u64,
    pub exclusive: bool,
}

impl Demand {
    pub fn shared(pool: &str, units: u64) -> Self {
        Self {
            pool: pool.into(),
            units,
            exclusive: false,
        }
    }
    pub fn exclusive(pool: &str) -> Self {
        Self {
            exclusive: true,
            ..Self::shared(pool, 1)
        }
    }
}

/// id 是仲裁账本内的稳定唯一号。各工程须保留自身原号与该号的映射。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub project: u64,
    pub line: u64,
    pub revision: u64,
    pub priority: Priority,
    pub demands: Vec<Demand>,
    pub scope: Option<String>,
    pub after: BTreeSet<u64>,
}

impl Request {
    pub fn new(id: u64, project: u64, priority: Priority, demands: Vec<Demand>) -> Self {
        Self {
            id,
            project,
            line: 1,
            revision: 1,
            priority,
            demands,
            scope: None,
            after: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Emergency {
    pub approver: u64,
    pub project: u64,
    pub job: u64,
    pub until: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticket {
    issuer: [u8; 16],
    pub job: u64,
    pub project: u64,
    pub revision: u64,
    pub attempt: u64,
    /// 每次授予分配全局递增值，校验时按本次持有记录对照，互不覆盖。
    pub fence: u64,
}

/// 仅 Safe 代表宿主已核实身份、可保存检查点和无未决副作用。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Gate {
    Unverified,
    Committing,
    Reviewing,
    Handoff,
    PendingEffect,
    Safe,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Checkpoint {
    pub ticket: Ticket,
    /// 宿主回读通过的不可变原件摘要，覆盖已完成步骤、结果和回执。
    pub digest: [u8; 32],
    pub next: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Waiting,
    Reserved,
    Running,
    Releasing,
    Parked,
    Done,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Job {
    req: Request,
    approval: Option<Emergency>,
    phase: Phase,
    ready_seq: u64,
    waited: u64,
    bypass: BTreeMap<String, u8>,
    attempt: u64,
    ticket: Option<Ticket>,
    frozen: Priority,
    gate: Gate,
    /// 正向逐项确认，逆向逐项补偿。未决的下一项也在补偿范围内。
    acquired: usize,
    uncertain: bool,
    after_release: Phase,
    checkpoint: Option<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recovery: Option<restore::Recovery>,
    requested_by: Option<u64>,
    revoked: bool,
}

impl Job {
    fn holds(&self) -> bool {
        matches!(
            self.phase,
            Phase::Reserved | Phase::Running | Phase::Releasing
        )
    }
    fn demand(&self, pool: &str) -> Option<&Demand> {
        self.req.demands.iter().find(|d| d.pool == pool)
    }
}

#[derive(Default, Clone, Debug, Serialize, Deserialize)]
pub struct Arbiter {
    issuer: [u8; 16],
    pools: BTreeMap<String, Pool>,
    aliases: BTreeMap<String, String>,
    jobs: BTreeMap<u64, Job>,
    now: u64,
    stopped: bool,
    sequence: u64,
    fence: u64,
    budget: budget::Book,
}

impl Arbiter {
    pub fn pool(&mut self, name: &str, aliases: &[&str], capacity: u64, mode: Mode) -> Result<()> {
        let names = std::iter::once(name)
            .chain(aliases.iter().copied())
            .collect::<BTreeSet<_>>();
        if capacity == 0
            || names.len() != aliases.len() + 1
            || names
                .iter()
                .any(|n| n.is_empty() || n.trim() != *n || self.aliases.contains_key(*n))
        {
            return Err("池容量无效或规范名与别名冲突".into());
        }
        for alias in names {
            self.aliases.insert(alias.into(), name.into());
        }
        self.pools.insert(
            name.into(),
            Pool {
                capacity,
                mode,
                until: if mode == Mode::Logical { u64::MAX } else { 0 },
            },
        );
        Ok(())
    }

    /// 可信观测或控制能力到期时封池。传 0 表示实控故障，不改变接入级别。
    pub fn attest(&mut self, pool: &str, until: u64) -> Result<()> {
        let name = self.aliases.get(pool).ok_or("未知池")?;
        let p = self.pools.get_mut(name).ok_or("缺失规范池")?;
        if p.mode == Mode::Logical || (until != 0 && until <= self.now) {
            return Err("观测类型或时效不符".into());
        }
        p.until = until;
        Ok(())
    }

    pub fn phase(&self, id: u64) -> Option<Phase> {
        self.jobs.get(&id).map(|j| j.phase)
    }
    pub fn checkpoint(&self, id: u64) -> Option<&Checkpoint> {
        self.jobs.get(&id)?.checkpoint.as_ref()
    }
    pub fn ticket(&self, id: u64) -> Option<Ticket> {
        self.jobs.get(&id)?.ticket
    }

    pub fn stop(&mut self, stopped: bool) {
        self.stopped = stopped;
    }

    pub fn advance(&mut self, now: u64) -> Result<()> {
        if now < self.now {
            return Err("仲裁时钟倒退".into());
        }
        if !self.stopped {
            for job in self
                .jobs
                .values_mut()
                .filter(|j| j.phase == Phase::Waiting && j.ready_seq != 0)
            {
                let until = job
                    .req
                    .demands
                    .iter()
                    .map(|d| self.pools[&d.pool].until)
                    .chain(job.approval.map(|a| a.until))
                    .fold(now, u64::min);
                job.waited = job.waited.saturating_add(until.saturating_sub(self.now));
            }
        }
        self.now = now;
        Ok(())
    }

    fn admissible(&self, job: &Job) -> bool {
        !self.stopped
            && !job.revoked
            && job.approval.is_none_or(|a| a.until > self.now)
            && job
                .req
                .demands
                .iter()
                .all(|d| self.pools[&d.pool].until > self.now)
    }

    fn holder(&self, t: Ticket) -> Result<&Job> {
        self.jobs
            .get(&t.job)
            .filter(|j| j.ticket == Some(t) && j.holds())
            .ok_or_else(|| "票据或栅栏已失效".into())
    }

    pub fn writable(&self, t: Ticket) -> bool {
        self.holder(t).is_ok_and(|j| {
            j.phase == Phase::Running && !j.uncertain && !j.awaiting_restore() && self.admissible(j)
        })
    }

    /// 断线将整份占用隔离。只有受信清理入口有权核对并归还。
    pub fn disconnect(&mut self, t: Ticket) -> Result<()> {
        self.holder(t)?;
        self.jobs.get_mut(&t.job).unwrap().uncertain = true;
        Ok(())
    }

    pub fn revoke(&mut self, id: u64) -> Result<()> {
        let job = self.jobs.get_mut(&id).ok_or("未知申请")?;
        job.revoked = true;
        if matches!(job.phase, Phase::Waiting | Phase::Parked) {
            job.phase = Phase::Cancelled;
        }
        if job.phase == Phase::Releasing && job.after_release == Phase::Parked {
            job.after_release = Phase::Cancelled;
        }
        for j in self
            .jobs
            .values_mut()
            .filter(|j| j.requested_by == Some(id))
        {
            j.requested_by = None;
        }
        Ok(())
    }

    /// 待确认的下一项。第一次开始外部操作之前应已提交整组预留。
    pub fn next_pool(&self, t: Ticket) -> Result<&str> {
        let j = self.holder(t)?;
        let index = match j.phase {
            Phase::Reserved => j.acquired,
            Phase::Releasing => j.acquired.checked_sub(1).ok_or("无待释放项")?,
            _ => return Err("没有待核资源".into()),
        };
        Ok(&j.req.demands.get(index).ok_or("待核顺序异常")?.pool)
    }

    /// 接收明确申请结果。失败时只补偿已取得的前缀，结果未知必须走 disconnect。
    pub fn confirm(&mut self, t: Ticket, pool: &str, success: bool) -> Result<Phase> {
        let j = self.holder(t)?;
        if j.phase != Phase::Reserved || self.next_pool(t)? != pool {
            return Err("非本轮待确认资源".into());
        }
        let proceed = success && self.admissible(j) && !j.uncertain;
        let j = self.jobs.get_mut(&t.job).unwrap();
        if success {
            j.acquired += 1;
        }
        if !proceed {
            self.release_to(t, Phase::Cancelled);
        } else if j.acquired == j.req.demands.len() {
            j.phase = Phase::Running;
        }
        Ok(self.jobs[&t.job].phase)
    }

    pub fn gate(&mut self, t: Ticket, gate: Gate) -> Result<()> {
        let j = self.holder(t)?;
        if j.phase != Phase::Running {
            return Err("尚未开工或正在释放".into());
        }
        self.jobs.get_mut(&t.job).unwrap().gate = gate;
        Ok(())
    }

    /// 受信收尾。失败、撤权、断线时只能清理，不能借此宣告原任务完成。
    pub fn finish(&mut self, t: Ticket, completed: bool) -> Result<()> {
        let j = self.holder(t)?;
        if j.phase == Phase::Releasing
            || self.budget.pending(t)
            || (j.phase == Phase::Running && j.gate != Gate::Safe)
            || (completed && !self.writable(t))
        {
            return Err("未到安全点或无完成资格".into());
        }
        // 断在下一项确认前时无法证明该项尚未取得，按已取得要求释放证明。
        if j.phase == Phase::Reserved {
            self.jobs.get_mut(&t.job).unwrap().acquired += 1;
        }
        self.release_to(
            t,
            if completed {
                Phase::Done
            } else {
                Phase::Cancelled
            },
        );
        Ok(())
    }

    fn release_to(&mut self, t: Ticket, end: Phase) {
        let j = self.jobs.get_mut(&t.job).unwrap();
        j.requested_by = None;
        j.after_release = end;
        j.phase = if j.acquired == 0 {
            end
        } else {
            Phase::Releasing
        };
    }

    /// 只接受已核实释放或从未取得的证据。没有证据时不可调用，保留全部预留。
    pub fn released(&mut self, t: Ticket, pool: &str) -> Result<Phase> {
        let j = self.holder(t)?;
        if j.phase != Phase::Releasing || self.next_pool(t)? != pool {
            return Err("释放顺序或栅栏不符".into());
        }
        let j = self.jobs.get_mut(&t.job).unwrap();
        j.acquired -= 1;
        if j.acquired == 0 {
            j.phase = j.after_release;
            j.uncertain = false;
            self.refresh_ready();
        }
        Ok(self.jobs[&t.job].phase)
    }
}
