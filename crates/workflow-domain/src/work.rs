//! 单张工单的离线状态机。调用方负责验证主体、材料摘要及独立上下文。
use crate::review::{BranchId, ContextId, Evidence, Review, ReviewBinding};
use crate::scheduling::Priority;
use std::collections::BTreeSet;

// 本地账本内的稳定标识，不能从 IDE 名称或连接编号推导。
#[derive(
    serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, Ord, PartialOrd, PartialEq,
)]
pub struct ActorId(pub u64);

#[derive(
    serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, Ord, PartialOrd, PartialEq,
)]
pub struct TaskId(pub u64);

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub struct AttemptId(pub u64);

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub struct OwnerEpoch(pub u64);

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub struct Ticket {
    pub task: TaskId,
    pub owner: ActorId,
    pub attempt: AttemptId,
    pub owner_epoch: OwnerEpoch,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub struct Intake {
    pub source: String,
    // 仅为已规范化的逻辑排他槽，不代表文件路径。
    pub slot: String,
    pub priority: Priority,
    pub operation_required: bool,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub enum Stage {
    Ready,
    Active(ActorId),
    Reviewing,
    Returned,
    AwaitingAcceptance,
    Delivered,
    Cancelled,
}

impl Stage {
    pub fn holds_slot(self) -> bool {
        matches!(
            self,
            Self::Active(_) | Self::Reviewing | Self::AwaitingAcceptance
        )
    }
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub enum Seat {
    Blind,
    Operation,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub enum Verdict {
    Pass,
    Return(String),
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub struct Candidate {
    pub revision: u64,
    pub author: ActorId,
    pub digest: [u8; 32],
    pub reviews: Vec<Review>,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub enum Change {
    Claim(AttemptId),
    Release(Ticket),
    Submit { ticket: Ticket, digest: [u8; 32] },
    Invalidate { branch: BranchId, reason: String },
    RequestChanges { reason: String },
    Accept,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub enum RuleError {
    InvalidInput,
    WrongStage,
    WrongOwner,
    ParticipationConflict,
    RepeatedContent,
    BindingMismatch,
    ClosedBranch,
    LateReview,
    SeatTaken,
    EvidenceReused,
    VersionExhausted,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub struct Item {
    task: TaskId,
    intake: Intake,
    stage: Stage,
    version: u64,
    revision: u64,
    owner_epoch: OwnerEpoch,
    ticket: Option<Ticket>,
    makers: BTreeSet<ActorId>,
    maker_contexts: BTreeSet<ContextId>,
    candidates: Vec<Candidate>,
}

impl Item {
    pub fn new(task: TaskId, intake: Intake) -> Result<Self, RuleError> {
        for key in [&intake.source, &intake.slot] {
            if key.is_empty() || key.trim() != key {
                return Err(RuleError::InvalidInput);
            }
        }
        Ok(Self {
            task,
            intake,
            stage: Stage::Ready,
            version: 1,
            revision: 1,
            owner_epoch: OwnerEpoch(0),
            ticket: None,
            makers: Default::default(),
            maker_contexts: Default::default(),
            candidates: Vec::new(),
        })
    }

    pub fn task(&self) -> TaskId {
        self.task
    }
    pub fn owner_epoch(&self) -> OwnerEpoch {
        self.owner_epoch
    }
    pub fn intake(&self) -> &Intake {
        &self.intake
    }
    pub fn stage(&self) -> Stage {
        self.stage
    }
    pub fn version(&self) -> u64 {
        self.version
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn ticket(&self) -> Option<Ticket> {
        self.ticket
    }
    pub fn history(&self) -> &[Candidate] {
        &self.candidates
    }

    pub fn participated(&self, actor: ActorId, context: Option<ContextId>) -> bool {
        self.authored_by(actor, context) || self.reviewed_by(actor, context)
    }

    fn authored_by(&self, actor: ActorId, context: Option<ContextId>) -> bool {
        self.makers.contains(&actor) || context.is_some_and(|id| self.maker_contexts.contains(&id))
    }

    fn reviews(&self) -> impl Iterator<Item = &Review> {
        self.candidates.iter().flat_map(|c| &c.reviews)
    }

    fn reviewed_by(&self, actor: ActorId, context: Option<ContextId>) -> bool {
        self.reviews()
            .any(|r| r.binding.reviewer == actor || Some(r.binding.context) == context)
    }

    pub fn active_binding(&self, branch: BranchId) -> Option<ReviewBinding> {
        self.candidates
            .last()?
            .reviews
            .iter()
            .find(|r| r.binding.branch == branch && r.open())
            .map(|r| r.binding)
    }

    pub fn take_review(&mut self, binding: ReviewBinding) -> Result<(), RuleError> {
        use RuleError::*;
        if self.stage != Stage::Reviewing {
            return Err(WrongStage);
        }
        if binding.task != self.task
            || (binding.seat == Seat::Operation && !self.intake.operation_required)
        {
            return Err(InvalidInput);
        }
        if self.authored_by(binding.reviewer, Some(binding.context))
            || self.reviewed_by(binding.reviewer, Some(binding.context))
            || self.reviews().any(|r| r.binding.branch == binding.branch)
        {
            return Err(ParticipationConflict);
        }
        let next = self.version.checked_add(1).ok_or(VersionExhausted)?;
        self.candidates
            .last_mut()
            .ok_or(WrongStage)?
            .take(binding)?;
        self.version = next;
        Ok(())
    }

    /// 不用共用工单的旧行号覆盖当前行。只在原分支仍开放时归并本席的终局。
    pub fn respond(
        &mut self,
        binding: ReviewBinding,
        evidence: Evidence,
        verdict: &Verdict,
    ) -> Result<(), RuleError> {
        use RuleError::*;
        let original = self
            .reviews()
            .find(|r| r.binding == binding)
            .ok_or(BindingMismatch)?;
        if evidence.kind != binding.seat
            || matches!(verdict, Verdict::Return(reason) if reason.trim().is_empty())
        {
            return Err(InvalidInput);
        }
        if self.candidates.iter().any(|c| c.digest == evidence.digest)
            || self.reviews().any(|r| {
                r.decision
                    .as_ref()
                    .is_some_and(|d| d.evidence.digest == evidence.digest)
            })
        {
            return Err(EvidenceReused);
        }
        if original.decision.is_some() {
            return Err(ClosedBranch);
        }
        if original.closed.is_some() {
            return Err(LateReview);
        }
        if self.stage != Stage::Reviewing {
            return Err(WrongStage);
        }
        let next = self.version.checked_add(1).ok_or(VersionExhausted)?;
        let candidate = self.candidates.last_mut().ok_or(WrongStage)?;
        candidate.record(binding, evidence, verdict)?;
        self.stage = if matches!(verdict, Verdict::Return(_)) {
            Stage::Returned
        } else if candidate.complete(self.intake.operation_required) {
            Stage::AwaitingAcceptance
        } else {
            Stage::Reviewing
        };
        self.version = next;
        Ok(())
    }

    pub fn claimable_by(&self, actor: ActorId, context: Option<ContextId>) -> bool {
        matches!(self.stage, Stage::Ready | Stage::Returned) && !self.reviewed_by(actor, context)
    }

    /// 只撤销未被持有的候选，已签收事实留在旧基线。
    pub fn retire(&mut self) -> Result<(), RuleError> {
        if !matches!(self.stage, Stage::Ready | Stage::Returned) {
            return Err(RuleError::WrongStage);
        }
        self.version = self
            .version
            .checked_add(1)
            .ok_or(RuleError::VersionExhausted)?;
        self.stage = Stage::Cancelled;
        Ok(())
    }

    /// 宿主核实停写、原票及在途效果后，沿原尝试重授。旧参与史继续约束独验。
    pub fn takeover(
        &mut self,
        expected: Ticket,
        actor: ActorId,
        context: Option<ContextId>,
    ) -> Result<Ticket, RuleError> {
        use RuleError::*;
        if self.ticket != Some(expected) || self.stage != Stage::Active(expected.owner) {
            return Err(WrongOwner);
        }
        if self.reviewed_by(actor, context) {
            return Err(ParticipationConflict);
        }
        let version = self.version.checked_add(1).ok_or(VersionExhausted)?;
        let owner_epoch = OwnerEpoch(self.owner_epoch.0.checked_add(1).ok_or(VersionExhausted)?);
        let ticket = Ticket {
            owner: actor,
            owner_epoch,
            ..expected
        };
        self.version = version;
        self.owner_epoch = owner_epoch;
        self.ticket = Some(ticket);
        self.stage = Stage::Active(actor);
        self.makers.insert(actor);
        self.maker_contexts.extend(context);
        Ok(ticket)
    }

    /// 每次成功变更才提高行版本。失败时保留所有旧状态。
    pub fn apply(
        &mut self,
        actor: ActorId,
        context: Option<ContextId>,
        change: &Change,
    ) -> Result<(), RuleError> {
        use RuleError::*;
        let next = self.version.checked_add(1).ok_or(VersionExhausted)?;
        let making = matches!(
            change,
            Change::Claim(_) | Change::Release(_) | Change::Submit { .. }
        );
        if making && self.reviewed_by(actor, context) {
            return Err(ParticipationConflict);
        }
        let stage = match (self.stage, change) {
            (Stage::Ready | Stage::Returned, Change::Claim(attempt)) => {
                self.owner_epoch =
                    OwnerEpoch(self.owner_epoch.0.checked_add(1).ok_or(VersionExhausted)?);
                self.ticket = Some(Ticket {
                    task: self.task,
                    owner: actor,
                    attempt: *attempt,
                    owner_epoch: self.owner_epoch,
                });
                // 即使中途交还，也不能认定本次制作者未接触材料。
                self.makers.insert(actor);
                Stage::Active(actor)
            }
            (Stage::Active(owner), Change::Release(ticket)) => {
                if actor != owner || self.ticket != Some(*ticket) {
                    return Err(WrongOwner);
                }
                self.ticket = None;
                if self.candidates.is_empty() {
                    Stage::Ready
                } else {
                    Stage::Returned
                }
            }
            (Stage::Active(owner), Change::Submit { ticket, digest }) => {
                if actor != owner || self.ticket != Some(*ticket) {
                    return Err(WrongOwner);
                }
                if self.candidates.iter().any(|c| c.digest == *digest) {
                    return Err(RepeatedContent);
                }
                if !self.candidates.is_empty() {
                    self.revision = self.revision.checked_add(1).ok_or(VersionExhausted)?;
                }
                self.ticket = None;
                self.candidates.push(Candidate {
                    revision: self.revision,
                    author: actor,
                    digest: *digest,
                    reviews: Vec::new(),
                });
                Stage::Reviewing
            }
            (
                Stage::Reviewing | Stage::AwaitingAcceptance | Stage::Delivered,
                Change::Invalidate { branch, reason },
            ) => {
                if self.authored_by(actor, context) {
                    return Err(ParticipationConflict);
                }
                self.candidates
                    .last_mut()
                    .ok_or(WrongStage)?
                    .invalidate(*branch, reason)?;
                Stage::Reviewing
            }
            (Stage::AwaitingAcceptance, Change::RequestChanges { reason }) => {
                if reason.trim().is_empty() {
                    return Err(InvalidInput);
                }
                if self.participated(actor, context) {
                    return Err(ParticipationConflict);
                }
                Stage::Returned
            }
            (Stage::AwaitingAcceptance, Change::Accept) => {
                if self.authored_by(actor, context) {
                    return Err(ParticipationConflict);
                }
                if !self
                    .candidates
                    .last()
                    .is_some_and(|c| c.complete(self.intake.operation_required))
                {
                    return Err(WrongStage);
                }
                Stage::Delivered
            }
            _ => return Err(WrongStage),
        };
        if making {
            self.maker_contexts.extend(context);
        }
        self.stage = stage;
        self.version = next;
        Ok(())
    }
}
