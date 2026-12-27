//! 单工程监督记录。调用方在同一事务内归一原单、核对当前票、原件、停令和可信时钟。
//! 这里只使用已核实的事实，不发消息，不创建会话，也不授予办理权。
use crate::defects::{Digest, clean};
use crate::health::{self, Advice, Presence};
use crate::review::ContextId;
use crate::work::{ActorId, TaskId, Ticket};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Invalid,
    Conflict,
    Stale,
    Unresolved,
    Closed,
    MissingCheckpoint,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
pub struct Supervision {
    tasks: BTreeMap<TaskId, Watch>,
    policies: BTreeMap<u64, Thresholds>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
struct Watch {
    last_activity: Option<u64>,
    last_progress: Option<u64>,
    seen: BTreeSet<Progress>,
    stall: Option<Stall>,
    reminders: Vec<Reminder>,
    blocks: Vec<Block>,
    blocked: Option<Block>,
    checkpoints: Vec<Saved>,
    lost: Option<Ticket>,
    retired_epoch: Option<u64>,
    children: BTreeMap<u64, Assignment>,
    // 条款 -> 反例。拆单、重新领取和升版均不另计一组。
    failures: BTreeMap<u64, BTreeMap<u64, Track>>,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Status {
    pub last_activity: Option<u64>,
    pub last_progress: Option<u64>,
    pub blocked: Option<Block>,
    pub children: usize,
    pub parent_lost: bool,
    pub stall: Option<u64>,
    pub reminders: usize,
    pub escalated: bool,
}

/// Result 只接受填补证据缺口或已核实业务交回的摘要。草稿和检查点用 Activity。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Progress {
    Activity,
    Claim(u64),
    Result(Digest),
    Delivered(u64),
}

impl Watch {
    fn advance(&mut self, now: u64) {
        self.last_activity = Some(now);
        self.last_progress = Some(now);
        self.stall = None;
    }

    fn pending(&self) -> impl Iterator<Item = &Assignment> {
        self.children.values().filter(|c| !c.released)
    }

    fn escalated(&self) -> bool {
        self.failures
            .values()
            .flat_map(|cases| cases.values())
            .any(|case| case.resolution.is_none() && case.step == Some(Step::Escalate))
    }

    fn live(&self, ticket: Ticket) -> bool {
        self.retired_epoch
            .is_none_or(|epoch| ticket.owner_epoch.0 > epoch)
            && self.lost.is_none()
            && self.blocked.is_none()
            && !self.escalated()
    }
}

impl Supervision {
    pub fn status(&self, task: TaskId) -> Status {
        let Some(w) = self.tasks.get(&task) else {
            return Status::default();
        };
        Status {
            last_activity: w.last_activity,
            last_progress: w.last_progress,
            blocked: w.blocked,
            children: w.pending().count(),
            parent_lost: w.lost.is_some(),
            stall: w.stall.as_ref().map(|s| s.id),
            reminders: w.reminders.len(),
            escalated: w.escalated(),
        }
    }

    pub fn record(&mut self, task: TaskId, now: u64, progress: Progress) -> bool {
        let w = self.tasks.entry(task).or_default();
        if w.last_activity.is_some_and(|at| now < at) {
            return false;
        }
        w.last_activity = Some(now);
        if progress == Progress::Activity || !w.seen.insert(progress) {
            return false;
        }
        w.advance(now);
        // 仅实领或业务交回会消费检查点。解除阻塞仍须按原检查点恢复。
        if let Some(saved) = w.checkpoints.last_mut() {
            saved.processed = true;
        }
        true
    }

    /// 与工单本身的票据核验、停令、未决检查同时使用。
    pub fn can_continue(&self, ticket: Ticket) -> bool {
        self.tasks
            .get(&ticket.task)
            .is_none_or(|w| w.live(ticket) && w.pending().next().is_none())
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wait {
    Stopped,
    InFlight,
    Received,
    Absent,
    Approval,
    Manual,
    Unknown,
}

/// 只用于绑定解除依据的原单和本次阻塞。宿主另行核实解除权限与证据。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Block {
    pub task: TaskId,
    pub generation: u64,
    pub reason: Wait,
    pub checkpoint: Option<u64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Checkpoint {
    pub id: u64,
    pub goal: u64,
    pub goal_version: u64,
    pub revision: u64,
    pub watermark: u64,
    pub evidence: Vec<Digest>,
    pub pending: Vec<u64>,
    pub remaining: u64,
    pub boundary: String,
    pub next: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct Saved {
    ticket: Ticket,
    checkpoint: Checkpoint,
    processed: bool,
}

impl Supervision {
    pub fn block(&mut self, task: TaskId, reason: Wait) -> Result<Block, Error> {
        let w = self.tasks.entry(task).or_default();
        if let Some(current) = w.blocked {
            return (current.reason == reason)
                .then_some(current)
                .ok_or(Error::Conflict);
        }
        let block = Block {
            task,
            generation: (w.blocks.len() as u64)
                .checked_add(1)
                .ok_or(Error::Invalid)?,
            reason,
            checkpoint: w.checkpoints.last().map(|s| s.checkpoint.id),
        };
        w.blocks.push(block);
        w.blocked = Some(block);
        Ok(block)
    }

    pub fn unblock(&mut self, block: Block, now: u64) -> Result<(), Error> {
        let w = self.tasks.get_mut(&block.task).ok_or(Error::Stale)?;
        if w.blocked != Some(block) || w.last_activity.is_some_and(|at| now < at) {
            return Err(Error::Stale);
        }
        w.blocked = None;
        w.advance(now);
        Ok(())
    }

    pub fn checkpoint(&self, task: TaskId) -> Option<&Checkpoint> {
        Some(&self.tasks.get(&task)?.checkpoints.last()?.checkpoint)
    }

    pub fn save(&mut self, ticket: Ticket, now: u64, cp: Checkpoint) -> Result<(), Error> {
        if [cp.id, cp.goal, cp.goal_version, cp.revision, cp.watermark].contains(&0)
            || !clean(&[&cp.boundary, &cp.next])
            || cp.evidence.is_empty()
            || cp.evidence.iter().collect::<BTreeSet<_>>().len() != cp.evidence.len()
            || cp.pending.contains(&0)
            || cp.pending.iter().collect::<BTreeSet<_>>().len() != cp.pending.len()
        {
            return Err(Error::Invalid);
        }
        let w = self.tasks.entry(ticket.task).or_default();
        if w.lost.is_some()
            || w.retired_epoch
                .is_some_and(|epoch| ticket.owner_epoch.0 <= epoch)
            || w.last_activity.is_some_and(|at| now < at)
            || w.checkpoints.last().is_some_and(|last| {
                let prev = &last.checkpoint;
                cp.watermark < prev.watermark
                    || cp.revision < prev.revision
                    || cp.goal != prev.goal
                    || cp.goal_version < prev.goal_version
            })
        {
            return Err(Error::Stale);
        }
        if let Some(old) = w.checkpoints.iter().find(|s| s.checkpoint.id == cp.id) {
            if old.ticket != ticket || old.checkpoint != cp {
                return Err(Error::Conflict);
            }
        } else {
            w.checkpoints.push(Saved {
                ticket,
                checkpoint: cp,
                processed: false,
            });
        }
        w.last_activity = Some(now);
        Ok(())
    }

    /// 新端按获准原件重建并复述后，核对宿主已追平的水位。宿主须同事务换票。
    pub fn handoff(
        &mut self,
        ticket: Ticket,
        replay: &Checkpoint,
        through: u64,
        stopped: bool,
        reconciled: bool,
    ) -> Result<(), Error> {
        let w = self
            .tasks
            .get_mut(&ticket.task)
            .ok_or(Error::MissingCheckpoint)?;
        let saved = w.checkpoints.last().ok_or(Error::MissingCheckpoint)?;
        if saved.ticket != ticket
            || &saved.checkpoint != replay
            || through < replay.watermark
            || w.lost.is_some_and(|lost| lost != ticket)
            || w.retired_epoch
                .is_some_and(|epoch| ticket.owner_epoch.0 <= epoch)
        {
            return Err(Error::Stale);
        }
        if !stopped || !reconciled || w.pending().next().is_some() || w.blocked.is_some() {
            return Err(Error::Unresolved);
        }
        w.retired_epoch = Some(ticket.owner_epoch.0);
        w.lost = None;
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Round {
    pub id: u64,
    pub binding: u64,
    pub at: u64,
    pub expires: u64,
    pub presence: Presence,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    Wake,
    Pull,
    Unknown,
}

/// binding 是本次核实的原岗绑定。wait 汇集宿主侧的局部停令、预约、在途或已收未回。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Probe {
    pub event: u64,
    pub now: u64,
    pub due: u64,
    pub cause: u64,
    pub role: u64,
    pub binding: u64,
    pub checkpoint: u64,
    pub rounds: [Round; 2],
    pub wait: Option<Wait>,
    pub capability: Capability,
    pub authorized: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Hold(Wait),
    NotDue,
    CheckBinding,
    AwaitPickup,
    Remind,
    AlreadyReminded,
    Busy,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Inspection {
    pub decision: Action,
    pub diagnose: bool,
    pub stall: Option<u64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct Stall {
    id: u64,
    causes: BTreeSet<u64>,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct Reminder {
    stall: u64,
    event: u64,
    role: u64,
    binding: u64,
    checkpoint: u64,
    observations: [u64; 2],
}

impl Watch {
    fn decide(&self, stall: u64, p: Probe) -> Action {
        use Action::*;
        if let Some(wait) = p.wait.or(self.blocked.map(|b| b.reason)) {
            return Hold(wait);
        }
        if self.pending().next().is_some() {
            return Hold(Wait::InFlight);
        }
        if self.lost.is_some() || self.escalated() {
            return Hold(Wait::Manual);
        }
        let [a, b] = p.rounds;
        if p.binding == 0
            || a.id == b.id
            || a.at > b.at
            || p.rounds.iter().any(|r| {
                r.id == 0
                    || r.binding != p.binding
                    || !(r.at <= p.now && p.now < r.expires)
                    || self.last_progress.is_some_and(|at| r.at < at)
            })
        {
            return Hold(Wait::Unknown);
        }
        let rounds = [a.presence, b.presence];
        match health::observe(true, rounds) {
            Advice::CheckOriginalBinding => return CheckBinding,
            Advice::Hold if rounds.contains(&Presence::Busy) => return Busy,
            Advice::Hold => return Hold(Wait::Unknown),
            Advice::CheckResumeEligibility => {}
        }
        if self
            .reminders
            .iter()
            .any(|r| r.stall == stall && r.role == p.role)
        {
            return AlreadyReminded;
        }
        if !p.authorized {
            return Hold(Wait::Approval);
        }
        match p.capability {
            Capability::Unknown => return Hold(Wait::Unknown),
            Capability::Pull => return AwaitPickup,
            Capability::Wake => {}
        }
        let Some(saved) = self.checkpoints.last() else {
            return Hold(Wait::Unknown);
        };
        if saved.processed || saved.checkpoint.id != p.checkpoint {
            return Hold(Wait::Unknown);
        }
        if !saved.checkpoint.pending.is_empty() {
            return Hold(Wait::InFlight);
        }
        Remind
    }
}

impl Supervision {
    /// Remind 只登记一次获准提示。宿主同事务记发件，结果未知时只查原号。
    pub fn inspect(&mut self, task: TaskId, p: Probe) -> Inspection {
        let mut inspection = Inspection {
            decision: Action::Hold(Wait::Unknown),
            diagnose: false,
            stall: None,
        };
        let Some(w) = self.tasks.get(&task) else {
            return inspection;
        };
        inspection.stall = w.stall.as_ref().map(|s| s.id);
        if p.now < p.due || w.last_progress.is_some_and(|at| at > p.due) {
            inspection.decision = Action::NotDue;
            return inspection;
        }
        if [p.event, p.role, p.cause].contains(&0) || w.last_activity.is_some_and(|at| at > p.now) {
            return inspection;
        }
        // 同因只在还有受影响原单时归并。每单的恢复必须分别有业务证据。
        inspection.diagnose = !self.tasks.values().any(|other| {
            other
                .stall
                .as_ref()
                .is_some_and(|s| s.causes.contains(&p.cause))
        });
        let w = self.tasks.entry(task).or_default();
        let stall = w.stall.get_or_insert_with(|| Stall {
            id: p.event,
            causes: BTreeSet::new(),
        });
        stall.causes.insert(p.cause);
        let id = stall.id;
        inspection.stall = Some(id);
        inspection.decision = w.decide(id, p);
        if inspection.decision == Action::Remind {
            w.reminders.push(Reminder {
                stall: id,
                event: p.event,
                role: p.role,
                binding: p.binding,
                checkpoint: p.checkpoint,
                observations: p.rounds.map(|r| r.id),
            });
        }
        inspection
    }
}

/// S3 离线演练的单张工单上限。待核、已取消或已交回但未释放也占一席。
pub const CHILD_LIMIT: usize = 4;

/// 仅限已完成预检的只读子分支。没有领取主票、写入、转派或签收入口。
#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Child {
    pub id: u64,
    pub actor: ActorId,
    pub session: u64,
    pub context: ContextId,
    pub role: u64,
    pub branch: u64,
    pub revision: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Receipt {
    Adopted,
    Late,
    Duplicate,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
enum ChildState {
    Active,
    Adopted(Digest),
    Cancelled,
    Detached,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
struct Assignment {
    parent: Ticket,
    child: Child,
    state: ChildState,
    late: BTreeSet<Digest>,
    released: bool,
}

impl Supervision {
    pub fn start_child(&mut self, ticket: Ticket, child: Child) -> Result<(), Error> {
        if [
            child.id,
            child.actor.0,
            child.context.0,
            child.session,
            child.role,
            child.branch,
            child.revision,
        ]
        .contains(&0)
            || child.actor == ticket.owner
        {
            return Err(Error::Invalid);
        }
        if self.tasks.values().any(|w| {
            w.children.contains_key(&child.id)
                || w.pending()
                    .any(|c| c.child.session == child.session || c.child.context == child.context)
        }) {
            return Err(Error::Conflict);
        }
        let w = self.tasks.entry(ticket.task).or_default();
        if !w.live(ticket)
            || w.pending().any(|c| c.parent != ticket)
            || w.pending().count() >= CHILD_LIMIT
        {
            return Err(Error::Unresolved);
        }
        if w.children
            .values()
            .any(|c| c.parent.attempt == ticket.attempt && c.child.branch == child.branch)
        {
            return Err(Error::Conflict);
        }
        w.children.insert(
            child.id,
            Assignment {
                parent: ticket,
                child,
                state: ChildState::Active,
                late: BTreeSet::new(),
                released: false,
            },
        );
        Ok(())
    }

    pub fn participated(&self, task: TaskId, actor: ActorId, context: Option<ContextId>) -> bool {
        self.tasks.get(&task).is_some_and(|w| {
            w.children
                .values()
                .any(|c| c.child.actor == actor || Some(c.child.context) == context)
        })
    }

    pub fn child_active(&self, ticket: Ticket, id: u64) -> bool {
        self.tasks.get(&ticket.task).is_some_and(|w| {
            w.live(ticket)
                && w.children.get(&id).is_some_and(|c| {
                    c.parent == ticket && c.state == ChildState::Active && !c.released
                })
        })
    }

    /// 交回前按原绑定重查主体权限，不能使用回件自报的主体。
    pub fn child_actor(&self, ticket: Ticket, id: u64) -> Option<ActorId> {
        let c = self.tasks.get(&ticket.task)?.children.get(&id)?;
        (c.parent == ticket).then_some(c.child.actor)
    }

    pub fn lose_parent(&mut self, ticket: Ticket) -> Result<(), Error> {
        let w = self.tasks.entry(ticket.task).or_default();
        if w.lost.is_some_and(|lost| lost != ticket)
            || w.pending().any(|c| c.parent != ticket)
            || w.retired_epoch
                .is_some_and(|epoch| ticket.owner_epoch.0 <= epoch)
        {
            return Err(Error::Stale);
        }
        w.lost = Some(ticket);
        for c in w
            .children
            .values_mut()
            .filter(|c| c.state == ChildState::Active)
        {
            c.state = ChildState::Detached;
        }
        Ok(())
    }

    pub fn reconnect(&mut self, ticket: Ticket, reconciled: bool) -> Result<(), Error> {
        let w = self.tasks.get_mut(&ticket.task).ok_or(Error::Stale)?;
        if w.lost != Some(ticket) {
            return Err(Error::Stale);
        }
        if !reconciled || w.pending().next().is_some() {
            return Err(Error::Unresolved);
        }
        w.lost = None;
        Ok(())
    }

    fn child_mut(&mut self, ticket: Ticket, id: u64) -> Result<&mut Assignment, Error> {
        self.tasks
            .get_mut(&ticket.task)
            .and_then(|w| w.children.get_mut(&id))
            .filter(|c| c.parent == ticket)
            .ok_or(Error::Stale)
    }

    /// 用派任时的原票定位回件。旧分支永不跨任期转为有效交回。
    pub fn child_return(
        &mut self,
        ticket: Ticket,
        id: u64,
        evidence: Digest,
    ) -> Result<Receipt, Error> {
        let active = self.child_active(ticket, id);
        let c = self.child_mut(ticket, id)?;
        if c.state == ChildState::Adopted(evidence) || c.late.contains(&evidence) {
            return Ok(Receipt::Duplicate);
        }
        if !active {
            c.late.insert(evidence);
            return Ok(Receipt::Late);
        }
        c.state = ChildState::Adopted(evidence);
        Ok(Receipt::Adopted)
    }

    pub fn cancel_child(&mut self, ticket: Ticket, id: u64) -> Result<(), Error> {
        let c = self.child_mut(ticket, id)?;
        if c.state != ChildState::Active {
            return Err(Error::Closed);
        }
        c.state = ChildState::Cancelled;
        Ok(())
    }

    pub fn release_child(
        &mut self,
        ticket: Ticket,
        id: u64,
        reconciled: bool,
        released: bool,
    ) -> Result<(), Error> {
        let c = self.child_mut(ticket, id)?;
        if c.released {
            return Err(Error::Closed);
        }
        if !reconciled || !released || c.state == ChildState::Active {
            return Err(Error::Unresolved);
        }
        c.released = true;
        Ok(())
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Thresholds {
    pub version: u64,
    pub change: u64,
    pub diagnose: u64,
    pub replan: u64,
    pub escalate: u64,
}

impl Default for Thresholds {
    fn default() -> Self {
        Self {
            version: 1,
            change: 2,
            diagnose: 3,
            replan: 4,
            escalate: 5,
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Step {
    Repair,
    Change,
    Diagnose,
    Replan,
    Escalate,
}

impl Thresholds {
    fn step(self, n: u64) -> Step {
        if n >= self.escalate {
            Step::Escalate
        } else if n >= self.replan {
            Step::Replan
        } else if n >= self.diagnose {
            Step::Diagnose
        } else if n >= self.change {
            Step::Change
        } else {
            Step::Repair
        }
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Failure {
    pub clause: u64,
    pub counterexample: u64,
    pub attempt: u64,
    pub revision: u64,
    pub evidence: Digest,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct Response {
    pub count: u64,
    pub step: Step,
    pub first: bool,
}

#[derive(Serialize, Deserialize, Debug, Clone, Default, PartialEq, Eq)]
struct Track {
    // 每次实质修订只记一次，保留当时用到的策略及历轮补证。
    rounds: Vec<(Failure, u64)>,
    additional: BTreeSet<Digest>,
    step: Option<Step>,
    resolution: Option<Digest>,
}

impl Track {
    fn has_evidence(&self, evidence: Digest) -> bool {
        self.additional.contains(&evidence)
            || self.rounds.iter().any(|(f, _)| f.evidence == evidence)
    }
}

impl Supervision {
    /// 仅对已核实的独验退回调用。反例由宿主按复现输入、预期与实际差异归一。
    pub fn failure(
        &mut self,
        origin: TaskId,
        f: Failure,
        policy: Thresholds,
    ) -> Result<Response, Error> {
        if [
            f.clause,
            f.counterexample,
            f.attempt,
            f.revision,
            policy.version,
            policy.change,
        ]
        .contains(&0)
            || policy.change >= policy.diagnose
            || policy.diagnose >= policy.replan
            || policy.replan >= policy.escalate
        {
            return Err(Error::Invalid);
        }
        if self
            .policies
            .get(&policy.version)
            .is_some_and(|prior| *prior != policy)
        {
            return Err(Error::Conflict);
        }
        let case = self
            .tasks
            .entry(origin)
            .or_default()
            .failures
            .entry(f.clause)
            .or_default()
            .entry(f.counterexample)
            .or_default();
        if let Some(step) = case.step {
            let repeated = case
                .rounds
                .iter()
                .any(|(prev, _)| prev.attempt == f.attempt || prev.revision == f.revision);
            if !repeated && case.resolution.is_some() {
                return Err(Error::Closed);
            }
            if repeated || step == Step::Escalate {
                if !case.has_evidence(f.evidence) {
                    case.additional.insert(f.evidence);
                }
                return Ok(Response {
                    count: case.rounds.len() as u64,
                    step,
                    first: false,
                });
            }
            if case.has_evidence(f.evidence) {
                return Err(Error::Conflict);
            }
            if case
                .rounds
                .last()
                .is_some_and(|(prev, v)| prev.revision > f.revision || *v > policy.version)
            {
                return Err(Error::Stale);
            }
        }
        self.policies.insert(policy.version, policy);
        case.rounds.push((f, policy.version));
        let count = case.rounds.len() as u64;
        let step = policy.step(count).max(case.step.unwrap_or(Step::Repair));
        let first = case.step.replace(step) != Some(step);
        Ok(Response { count, step, first })
    }

    /// 宿主逐轮核实旧版误并的五次独验退回后，按原始轮次顺序提供反例号。
    /// 原组连同纠正决议留档。任一轮无法按当时策略重记，整笔不生效。
    pub fn split_legacy_reviews(
        &mut self,
        origin: TaskId,
        clause: u64,
        legacy: u64,
        replacements: &[u64],
        proof: Digest,
        now: u64,
    ) -> Result<(), Error> {
        if replacements.len() != 5
            || replacements.contains(&0)
            || replacements.iter().collect::<BTreeSet<_>>().len() != replacements.len()
        {
            return Err(Error::Invalid);
        }
        let groups = self
            .tasks
            .get(&origin)
            .and_then(|w| w.failures.get(&clause))
            .ok_or(Error::Stale)?;
        let old = groups.get(&legacy).ok_or(Error::Stale)?;
        if old.step != Some(Step::Escalate)
            || old.resolution.is_some()
            || !old.additional.is_empty()
            || old.rounds.len() != replacements.len()
            || replacements.iter().any(|id| groups.contains_key(id))
        {
            return Err(Error::Conflict);
        }
        let mut next = self.clone();
        next.resolve(origin, clause, legacy, proof, now)?;
        for (&(original, version), &counterexample) in old.rounds.iter().zip(replacements) {
            let policy = *self.policies.get(&version).ok_or(Error::Stale)?;
            if original.clause != clause
                || original.counterexample != legacy
                || policy.version != version
            {
                return Err(Error::Invalid);
            }
            next.failure(
                origin,
                Failure {
                    counterexample,
                    ..original
                },
                policy,
            )?;
        }
        *self = next;
        Ok(())
    }

    /// 已独立核实解决或条款获准撤除。只结束指定反例，保留计数与全部原始证据。
    pub fn resolve(
        &mut self,
        origin: TaskId,
        clause: u64,
        counterexample: u64,
        proof: Digest,
        now: u64,
    ) -> Result<(), Error> {
        let w = self.tasks.get_mut(&origin).ok_or(Error::Stale)?;
        if w.last_activity.is_some_and(|at| now < at) {
            return Err(Error::Stale);
        }
        let case = w
            .failures
            .get_mut(&clause)
            .and_then(|cases| cases.get_mut(&counterexample))
            .ok_or(Error::Stale)?;
        if case.resolution.is_some() || case.has_evidence(proof) {
            return Err(Error::Conflict);
        }
        case.resolution = Some(proof);
        w.advance(now);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::work::{AttemptId, OwnerEpoch};
    use Action::*;

    const A: TaskId = TaskId(1);
    const B: TaskId = TaskId(2);
    const PARENT: Ticket = Ticket {
        task: A,
        owner: ActorId(33),
        owner_epoch: OwnerEpoch(2),
        attempt: AttemptId(3),
    };
    const CHILD: Child = Child {
        id: 44,
        actor: ActorId(5),
        session: 6,
        context: ContextId(7),
        role: 8,
        branch: 9,
        revision: 1,
    };

    fn checkpoint(id: u64) -> Checkpoint {
        Checkpoint {
            id,
            goal: 2,
            goal_version: 3,
            revision: 1,
            watermark: 64,
            evidence: vec![[6; 32]],
            pending: vec![],
            remaining: 22,
            boundary: "scope-a".into(),
            next: "verify output".into(),
        }
    }

    fn probe(event: u64) -> Probe {
        Probe {
            event,
            now: 12,
            due: 11,
            cause: 23,
            role: 24,
            binding: 25,
            checkpoint: 1,
            rounds: [10, 11].map(|at| Round {
                id: at,
                binding: 25,
                at,
                expires: 13,
                presence: Presence::Idle,
            }),
            wait: None,
            capability: Capability::Wake,
            authorized: true,
        }
    }

    fn saved() -> Supervision {
        let mut s = Supervision::default();
        s.record(A, 1, Progress::Claim(3));
        s.save(PARENT, 2, checkpoint(1)).unwrap();
        s
    }

    #[test]
    fn a3_authorization_expires_with_its_block_and_keeps_the_checkpoint() {
        let mut s = saved();
        let old = s.block(A, Wait::Approval).unwrap();
        assert_eq!(s.block(A, Wait::Approval), Ok(old));
        assert!(!s.can_continue(PARENT));
        s.unblock(old, 3).unwrap();
        let current = s.block(A, Wait::Approval).unwrap();
        assert_eq!(current.generation, old.generation + 1);
        let before = s.clone();
        for stale in [
            old,
            Block { task: B, ..current },
            Block {
                reason: Wait::Manual,
                ..current
            },
        ] {
            assert_eq!(s.unblock(stale, 4), Err(Error::Stale));
            assert_eq!(s, before);
        }
        assert_eq!(s.inspect(A, probe(1)).decision, Hold(Wait::Approval));
        s.unblock(current, 13).unwrap();
        assert_eq!(s.checkpoint(A), Some(&checkpoint(1)));
        assert!(s.can_continue(PARENT));
        assert_eq!(s.status(A).stall, None);
        assert_eq!(s.unblock(current, 14), Err(Error::Stale));
        let p = Probe {
            now: 20,
            due: 15,
            rounds: probe(2).rounds.map(|r| Round {
                at: r.at + 6,
                expires: 21,
                ..r
            }),
            ..probe(2)
        };
        assert_eq!(s.inspect(A, p).decision, Remind);
    }

    #[test]
    fn a6_repeated_results_and_saves_refresh_only_activity() {
        let mut s = saved();
        assert_eq!(s.status(A).last_progress, Some(1));
        for n in [3, 4] {
            assert!(s.record(A, n, Progress::Result([n as u8; 32])));
        }
        for (at, n) in [(5, 4), (6, 3), (7, 4)] {
            assert!(!s.record(A, at, Progress::Result([n; 32])));
        }
        s.save(PARENT, 8, checkpoint(1)).unwrap();
        assert_eq!(s.status(A).last_activity, Some(8));
        assert_eq!(s.status(A).last_progress, Some(4));
        assert!(!s.record(A, 3, Progress::Delivered(1)));
        assert_eq!(s.inspect(A, probe(1)).decision, Hold(Wait::Unknown));
        assert!(s.record(A, 13, Progress::Delivered(1)));
        assert_eq!(s.status(A).stall, None);
    }

    #[test]
    fn g3_handoff_requires_complete_matching_current_snapshot_and_a_drained_writer() {
        let mut s = Supervision::default();
        let cp = checkpoint(1);
        assert_eq!(
            s.handoff(PARENT, &cp, 64, true, true),
            Err(Error::MissingCheckpoint)
        );
        for broken in [
            Checkpoint {
                evidence: vec![],
                ..cp.clone()
            },
            Checkpoint {
                boundary: String::new(),
                ..cp.clone()
            },
            Checkpoint {
                pending: vec![3, 3],
                ..cp.clone()
            },
            Checkpoint {
                next: " ".into(),
                ..cp.clone()
            },
            Checkpoint {
                goal_version: 0,
                ..cp.clone()
            },
            Checkpoint {
                watermark: 0,
                ..cp.clone()
            },
        ] {
            assert_eq!(s.save(PARENT, 1, broken), Err(Error::Invalid));
            assert_eq!(s, Supervision::default());
        }
        s.save(PARENT, 2, cp.clone()).unwrap();
        let other = Checkpoint {
            pending: vec![3],
            ..cp.clone()
        };
        assert_eq!(s.save(PARENT, 2, other.clone()), Err(Error::Conflict));
        assert_eq!(s.handoff(PARENT, &other, 64, true, true), Err(Error::Stale));
        assert_eq!(s.handoff(PARENT, &cp, 63, true, true), Err(Error::Stale));
        for (stopped, reconciled) in [(true, false), (false, true)] {
            assert_eq!(
                s.handoff(PARENT, &cp, 64, stopped, reconciled),
                Err(Error::Unresolved)
            );
        }
        s.save(PARENT, 3, checkpoint(2)).unwrap();
        assert_eq!(s.handoff(PARENT, &cp, 64, true, true), Err(Error::Stale));
        s.handoff(PARENT, &checkpoint(2), 65, true, true).unwrap();
        assert!(!s.can_continue(PARENT));
        assert_eq!(s.save(PARENT, 4, checkpoint(3)), Err(Error::Stale));
        assert!(s.can_continue(Ticket {
            owner_epoch: OwnerEpoch(3),
            ..PARENT
        }));
    }

    #[test]
    fn b6_common_fault_is_diagnosed_once_and_recovered_by_each_original_line() {
        let mut s = saved();
        let other = Ticket { task: B, ..PARENT };
        s.start_child(other, CHILD).unwrap();
        let mut unloaded = probe(70);
        for r in &mut unloaded.rounds {
            r.presence = Presence::NotLoaded;
        }
        let first = s.inspect(A, unloaded);
        assert_eq!(
            first,
            Inspection {
                decision: CheckBinding,
                diagnose: true,
                stall: Some(70)
            }
        );
        assert!(!s.inspect(A, unloaded).diagnose);
        let second = s.inspect(B, probe(71));
        assert_eq!(
            second,
            Inspection {
                decision: Hold(Wait::InFlight),
                diagnose: false,
                stall: Some(71)
            }
        );
        assert_eq!(s.status(A).reminders + s.status(B).reminders, 0);
        assert!(s.record(A, 13, Progress::Delivered(1)));
        assert_eq!(s.status(B).stall, Some(71));
        assert_eq!(s.child_return(other, 44, [5; 32]), Ok(Receipt::Adopted));
        s.release_child(other, 44, true, true).unwrap();
        assert!(s.record(B, 14, Progress::Result([5; 32])));
        assert_eq!(s.status(B).stall, None);
        assert_eq!(s.inspect(A, probe(72)).decision, NotDue);
    }

    #[test]
    fn f6_cannot_remind_on_one_round_stale_binding_or_untimely_evidence() {
        let mut s = saved();
        let p = probe(70);
        assert_eq!(s.inspect(B, p).decision, Hold(Wait::Unknown));
        assert_eq!(s.status(B), Status::default());
        assert_eq!(s.inspect(A, Probe { due: 13, ..p }).decision, NotDue);
        assert_eq!(s.status(A).stall, None);
        let [a, b] = p.rounds;
        for r in [
            a,
            Round { binding: 20, ..b },
            Round { expires: 12, ..b },
            Round { at: 13, ..b },
            Round {
                presence: Presence::Unknown,
                ..b
            },
            Round {
                presence: Presence::NotLoaded,
                ..b
            },
        ] {
            let check = s.inspect(
                A,
                Probe {
                    rounds: [a, r],
                    ..p
                },
            );
            assert_eq!(check.decision, Hold(Wait::Unknown));
        }
        assert_eq!(
            s.inspect(
                A,
                Probe {
                    rounds: [
                        a,
                        Round {
                            presence: Presence::Busy,
                            ..b
                        }
                    ],
                    ..p
                }
            )
            .decision,
            Busy
        );
        assert_eq!(
            s.inspect(A, Probe { checkpoint: 2, ..p }).decision,
            Hold(Wait::Unknown)
        );
        assert_eq!(s.status(A).reminders, 0);
        assert_eq!(s.inspect(A, p).decision, Remind);
    }

    #[test]
    fn f6_no_authority_or_transport_and_outstanding_receipts_have_no_wake_effect() {
        let mut s = saved();
        let p = probe(70);
        for wait in [
            Wait::Stopped,
            Wait::InFlight,
            Wait::Received,
            Wait::Absent,
            Wait::Approval,
            Wait::Manual,
            Wait::Unknown,
        ] {
            assert_eq!(
                s.inspect(
                    A,
                    Probe {
                        wait: Some(wait),
                        ..p
                    }
                )
                .decision,
                Hold(wait)
            );
        }
        assert_eq!(
            s.inspect(
                A,
                Probe {
                    authorized: false,
                    ..p
                }
            )
            .decision,
            Hold(Wait::Approval)
        );
        assert_eq!(
            s.inspect(
                A,
                Probe {
                    capability: Capability::Pull,
                    ..p
                }
            )
            .decision,
            AwaitPickup
        );
        assert_eq!(
            s.inspect(
                A,
                Probe {
                    capability: Capability::Unknown,
                    ..p
                }
            )
            .decision,
            Hold(Wait::Unknown)
        );
        s.save(
            PARENT,
            11,
            Checkpoint {
                pending: vec![4],
                ..checkpoint(2)
            },
        )
        .unwrap();
        assert_eq!(
            s.inspect(A, Probe { checkpoint: 2, ..p }).decision,
            Hold(Wait::InFlight)
        );
        assert_eq!(s.status(A).reminders, 0);
        assert_eq!(s.status(A).last_progress, Some(1));
    }

    #[test]
    fn f6_checkpoint_binding_and_restart_do_not_reset_the_original_stall() {
        let mut s = saved();
        assert_eq!(s.inspect(A, probe(70)).decision, Remind);
        assert_eq!(s.inspect(A, probe(70)).decision, AlreadyReminded);
        s.save(PARENT, 12, checkpoint(2)).unwrap();
        s.handoff(PARENT, &checkpoint(2), 64, true, true).unwrap();
        let mut restored = s.clone();
        let mut p = Probe {
            checkpoint: 2,
            binding: 50,
            ..probe(71)
        };
        for r in &mut p.rounds {
            r.binding = 50;
        }
        assert_eq!(
            restored.inspect(A, p),
            Inspection {
                decision: AlreadyReminded,
                diagnose: false,
                stall: Some(70)
            }
        );
        assert!(!restored.record(A, 13, Progress::Activity));
        assert!(!restored.record(A, 14, Progress::Claim(3)));
        assert_eq!(restored.status(A).stall, Some(70));
        assert_eq!(restored.status(A).reminders, 1);
        assert!(restored.record(A, 15, Progress::Claim(4)));
        assert_eq!(restored.status(A).stall, None);
        assert_eq!(restored.inspect(A, p).decision, NotDue);
    }

    #[test]
    fn g1_read_only_agent_is_bound_once_and_can_return_only_one_result() {
        let mut s = saved();
        for c in [
            Child {
                actor: PARENT.owner,
                ..CHILD
            },
            Child {
                context: ContextId(0),
                ..CHILD
            },
        ] {
            assert_eq!(s.start_child(PARENT, c), Err(Error::Invalid));
        }
        s.start_child(PARENT, CHILD).unwrap();
        assert!(s.child_active(PARENT, 44));
        assert_eq!(s.child_actor(PARENT, 44), Some(CHILD.actor));
        assert_eq!(
            s.start_child(PARENT, Child { id: 45, ..CHILD }),
            Err(Error::Conflict)
        );
        assert_eq!(
            s.release_child(PARENT, 44, true, true),
            Err(Error::Unresolved)
        );
        let wrong = Ticket {
            owner_epoch: OwnerEpoch(3),
            ..PARENT
        };
        assert_eq!(s.child_actor(wrong, 44), None);
        assert_eq!(s.child_return(wrong, 44, [7; 32]), Err(Error::Stale));
        assert_eq!(s.child_return(PARENT, 44, [7; 32]), Ok(Receipt::Adopted));
        assert!(!s.child_active(PARENT, 44));
        assert!(!s.can_continue(PARENT));
        assert_eq!(s.child_return(PARENT, 44, [7; 32]), Ok(Receipt::Duplicate));
        assert_eq!(s.child_return(PARENT, 44, [8; 32]), Ok(Receipt::Late));
        assert_eq!(
            s.release_child(PARENT, 44, false, true),
            Err(Error::Unresolved)
        );
        assert_eq!(
            s.release_child(PARENT, 44, true, false),
            Err(Error::Unresolved)
        );
        s.release_child(PARENT, 44, true, true).unwrap();
        assert!(s.can_continue(PARENT));
        assert!(s.participated(A, CHILD.actor, None));
        assert!(s.participated(A, ActorId(111), Some(CHILD.context)));
        assert!(!s.participated(B, CHILD.actor, None));
        assert_eq!(s.start_child(PARENT, CHILD), Err(Error::Conflict));
    }

    #[test]
    fn g1_active_bindings_are_exclusive_across_tasks_until_release() {
        let mut s = saved();
        s.start_child(PARENT, CHILD).unwrap();
        let other = Ticket { task: B, ..PARENT };
        let next = Child {
            id: 45,
            branch: 10,
            actor: ActorId(55),
            ..CHILD
        };
        for collision in [
            Child {
                context: ContextId(88),
                ..next
            },
            Child {
                session: 88,
                ..next
            },
        ] {
            assert_eq!(s.start_child(other, collision), Err(Error::Conflict));
        }
        s.cancel_child(PARENT, CHILD.id).unwrap();
        assert_eq!(s.start_child(other, next), Err(Error::Conflict));
        s.release_child(PARENT, CHILD.id, true, true).unwrap();
        s.start_child(other, next).unwrap();
        assert!(s.participated(A, ActorId(55), Some(next.context)));
    }

    #[test]
    fn g1_unconfirmed_release_cannot_free_a_logical_seat() {
        let mut s = saved();
        let child = |n| Child {
            id: n,
            branch: n,
            actor: ActorId(n + 100),
            session: n,
            context: ContextId(n),
            ..CHILD
        };
        for n in 1..=CHILD_LIMIT as u64 {
            s.start_child(PARENT, child(n)).unwrap();
        }
        let extra = child(CHILD_LIMIT as u64 + 1);
        s.cancel_child(PARENT, 1).unwrap();
        assert_eq!(
            s.release_child(PARENT, 1, true, false),
            Err(Error::Unresolved)
        );
        assert_eq!(s.start_child(PARENT, extra), Err(Error::Unresolved));
        s.release_child(PARENT, 1, true, true).unwrap();
        s.start_child(PARENT, extra).unwrap();
        assert_eq!(s.status(A).children, CHILD_LIMIT);
    }

    #[test]
    fn g1_cancel_preserves_late_evidence_without_reactivating_the_branch() {
        let mut s = saved();
        s.start_child(PARENT, CHILD).unwrap();
        s.cancel_child(PARENT, 44).unwrap();
        assert!(!s.child_active(PARENT, 44));
        assert_eq!(s.child_return(PARENT, 44, [9; 32]), Ok(Receipt::Late));
        assert_eq!(s.child_return(PARENT, 44, [9; 32]), Ok(Receipt::Duplicate));
        assert!(!s.can_continue(PARENT));
        s.release_child(PARENT, 44, true, true).unwrap();
        assert_eq!(s.child_return(PARENT, 44, [8; 32]), Ok(Receipt::Late));
        assert_eq!(s.status(A).children, 0);
        assert!(s.can_continue(PARENT));
    }

    #[test]
    fn g1_parent_loss_freezes_siblings_and_reconnection_never_adopts_orphans() {
        let mut s = saved();
        s.start_child(PARENT, CHILD).unwrap();
        let other = Child {
            id: 45,
            branch: 10,
            actor: ActorId(77),
            session: 22,
            context: ContextId(18),
            ..CHILD
        };
        s.start_child(PARENT, other).unwrap();
        s.lose_parent(PARENT).unwrap();
        for id in [44, 45] {
            assert!(!s.child_active(PARENT, id));
            assert_eq!(s.child_return(PARENT, id, [9; 32]), Ok(Receipt::Late));
            assert_eq!(
                s.handoff(PARENT, &checkpoint(1), 64, true, true),
                Err(Error::Unresolved)
            );
            assert_eq!(s.reconnect(PARENT, true), Err(Error::Unresolved));
            s.release_child(PARENT, id, true, true).unwrap();
        }
        assert_eq!(s.status(A).children, 0);
        assert_eq!(
            s.start_child(
                PARENT,
                Child {
                    id: 46,
                    branch: 11,
                    ..CHILD
                }
            ),
            Err(Error::Unresolved)
        );
        assert_eq!(s.reconnect(PARENT, false), Err(Error::Unresolved));
        assert!(!s.can_continue(PARENT));
        s.reconnect(PARENT, true).unwrap();
        assert!(s.can_continue(PARENT));
        assert_eq!(s.child_return(PARENT, 44, [10; 32]), Ok(Receipt::Late));
        assert_eq!(s.status(A).last_progress, Some(1));
    }

    fn failed(n: u64) -> Failure {
        Failure {
            clause: 1,
            counterexample: 2,
            attempt: n + 10,
            revision: n,
            evidence: [n as u8; 32],
        }
    }

    fn legacy_reviews() -> Supervision {
        let mut s = saved();
        for n in 1..=5 {
            s.failure(
                A,
                failed(n),
                Thresholds {
                    version: n,
                    ..Thresholds::default()
                },
            )
            .unwrap();
        }
        s
    }

    #[test]
    fn f5_split_preserves_original_decision_and_recounts_in_supplied_order() {
        let mut s = legacy_reviews();
        let mut old = s.tasks[&A].failures[&1][&2].clone();
        let ids = [90, 11, 44, 20, 8];
        assert!(s.status(A).escalated);
        s.split_legacy_reviews(A, 1, 2, &ids, [99; 32], 10).unwrap();
        old.resolution = Some([99; 32]);
        assert_eq!(s.tasks[&A].failures[&1][&2], old);
        assert!(s.can_continue(PARENT));
        assert_eq!(s.status(A).last_progress, Some(10));
        for (&(f, version), counterexample) in old.rounds.iter().zip(ids) {
            let track = &s.tasks[&A].failures[&1][&counterexample];
            assert_eq!(
                track.rounds,
                vec![(
                    Failure {
                        counterexample,
                        ..f
                    },
                    version
                )]
            );
            assert_eq!(track.step, Some(Step::Repair));
            assert_eq!(track.resolution, None);
        }
        let policy = s.policies[&5];
        let again = s
            .failure(
                A,
                Failure {
                    counterexample: 8,
                    ..failed(6)
                },
                policy,
            )
            .unwrap();
        assert_eq!((again.count, again.step), (2, Step::Change));
        let before = s.clone();
        assert!(
            s.split_legacy_reviews(A, 1, 2, &[31, 32, 33, 34, 35], [98; 32], 11)
                .is_err()
        );
        assert_eq!(s, before);
    }

    #[test]
    fn f5_split_refuses_collisions_extra_evidence_and_partial_replay_atomically() {
        let mut s = legacy_reviews();
        s.failure(
            A,
            Failure {
                counterexample: 7,
                ..failed(1)
            },
            Thresholds::default(),
        )
        .unwrap();
        let reject = |mut state: Supervision, ids: &[u64], proof| {
            let before = state.clone();
            assert!(state.split_legacy_reviews(A, 1, 2, ids, proof, 10).is_err());
            assert_eq!(state, before);
        };
        for ids in [
            &[10, 11, 12, 13][..],
            &[10, 11, 12, 13, 0],
            &[10, 11, 12, 13, 10],
            &[10, 11, 12, 13, 2],
            &[10, 11, 12, 13, 7],
        ] {
            reject(s.clone(), ids, [99; 32]);
        }
        let ids = [10, 11, 12, 13, 14];
        reject(s.clone(), &ids, [4; 32]);
        let mut missing = s.clone();
        missing.policies.remove(&5);
        reject(missing, &ids, [99; 32]);
        s.failure(A, failed(6), Thresholds::default()).unwrap();
        reject(s, &ids, [99; 32]);
    }

    #[test]
    fn f5_same_counterexample_survives_revisions_and_escalates_only_once() {
        let mut s = saved();
        let policy = Thresholds::default();
        for (i, step) in [
            Step::Repair,
            Step::Change,
            Step::Diagnose,
            Step::Replan,
            Step::Escalate,
        ]
        .into_iter()
        .enumerate()
        {
            let n = i as u64 + 1;
            let next = Response {
                count: n,
                step,
                first: true,
            };
            assert_eq!(s.failure(A, failed(n), policy), Ok(next));
            for replay in [
                failed(1),
                Failure {
                    attempt: 999,
                    evidence: [20; 32],
                    ..failed(n)
                },
            ] {
                assert_eq!(
                    s.failure(A, replay, policy),
                    Ok(Response {
                        first: false,
                        ..next
                    })
                );
            }
            assert_eq!(s.status(A).escalated, n == 5);
        }
        assert!(!s.can_continue(PARENT));
        assert_eq!(
            s.failure(A, failed(6), policy),
            Ok(Response {
                first: false,
                count: 5,
                step: Step::Escalate
            })
        );
        assert_eq!(s.status(A).last_progress, Some(1));
        assert_eq!(s.resolve(A, 1, 2, [1; 32], 8), Err(Error::Conflict));
        s.resolve(A, 1, 2, [90; 32], 9).unwrap();
        assert!(s.can_continue(PARENT));
        assert_eq!(s.status(A).last_progress, Some(9));
        assert!(!s.failure(A, failed(1), policy).unwrap().first);
    }

    #[test]
    fn f5_thresholds_are_versioned_and_related_problems_do_not_share_a_counter() {
        let mut s = saved();
        let policy = Thresholds {
            version: 2,
            change: 3,
            diagnose: 4,
            replan: 5,
            escalate: 6,
        };
        for f in [
            failed(1),
            Failure {
                clause: 3,
                ..failed(1)
            },
            Failure {
                counterexample: 3,
                ..failed(1)
            },
        ] {
            assert_eq!(s.failure(A, f, policy).unwrap().count, 1);
        }
        assert_eq!(s.failure(B, failed(1), policy).unwrap().count, 1);
        assert_eq!(
            s.failure(A, failed(2), policy),
            Ok(Response {
                count: 2,
                step: Step::Repair,
                first: false
            })
        );
        assert_eq!(
            s.failure(A, failed(3), policy),
            Ok(Response {
                count: 3,
                step: Step::Change,
                first: true
            })
        );
        let before = s.clone();
        assert_eq!(
            s.failure(
                A,
                failed(4),
                Thresholds {
                    change: 2,
                    ..policy
                }
            ),
            Err(Error::Conflict)
        );
        assert_eq!(
            s.failure(
                A,
                failed(4),
                Thresholds {
                    diagnose: 3,
                    ..policy
                }
            ),
            Err(Error::Invalid)
        );
        assert_eq!(
            s.failure(A, failed(4), Thresholds::default()),
            Err(Error::Stale)
        );
        assert_eq!(
            s.failure(
                A,
                Failure {
                    evidence: [1; 32],
                    ..failed(4)
                },
                policy
            ),
            Err(Error::Conflict)
        );
        assert_eq!(s, before);
        let changed = Thresholds {
            version: 3,
            ..Thresholds::default()
        };
        assert_eq!(s.failure(A, failed(4), changed).unwrap().step, Step::Replan);
        s.failure(A, failed(5), changed).unwrap();
        s.resolve(A, 1, 3, [90; 32], 10).unwrap();
        assert!(s.status(A).escalated);
    }
}
