//! 单工程离线命令入口。实例由宿主装配，调用上下文来自可信调用方。
mod ledger;
pub use ledger::{Ledger, Project, Row, Tx};
use ledger::{check_access, check_write, counter, item, key, read, rows, write};
mod commands;
pub mod control;
pub mod escalation;
pub mod evidence;
pub mod flow;
pub mod history;
pub mod maintenance;
pub mod model_policy;
pub mod operations;
pub mod query;
pub mod resources;
pub mod routes;
pub mod team;
pub use workflow_domain as domain;
pub use workflow_domain::workflow;

use domain::review::{BranchId, ContextId, Evidence, ReviewBinding};
use domain::scheduling::Priority;
use domain::work::{
    ActorId, AttemptId, Change, Intake, Item, RuleError, Seat, Stage, TaskId, Ticket, Verdict,
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Coordinator,
    Worker,
    Reviewer(Seat),
    Acceptor,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Caller {
    pub actor: ActorId,
    pub role: Role,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Register(Intake),
    ClaimNext,
    TakeReview {
        task: TaskId,
        revision: u64,
        digest: [u8; 32],
    },
    Respond {
        binding: ReviewBinding,
        evidence: Evidence,
        verdict: Verdict,
    },
    Update {
        task: TaskId,
        expected_version: u64,
        change: Change,
    },
}

#[derive(
    serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord,
)]
pub struct CommandId(pub u64);

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Receipt {
    pub sequence: u64,
    pub task: TaskId,
    pub version: u64,
    pub revision: u64,
    pub stage: Stage,
    pub ticket: Option<Ticket>,
    pub branch: Option<BranchId>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Event {
    pub caller: Caller,
    pub context: Option<ContextId>,
    pub command: CommandId,
    pub action: Action,
    pub receipt: Receipt,
}

/// 决策时的依据。结果即使没有推进业务事件序列，也有独立的提交序号。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub commit_seq: u64,
    pub event_before: u64,
    pub observed_version: Option<u64>,
    pub wait: Option<WaitReason>,
    pub result: Result<Receipt, Error>,
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitReason {
    Empty,
    NoEligibleItem,
    Occupied,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Commitment {
    pub id: CommandId,
    pub caller: Caller,
    pub context: Option<ContextId>,
    pub action: Action,
    pub outcome: Outcome,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct Basis {
    observed_version: Option<u64>,
    wait: Option<WaitReason>,
}

/// 独验预检是宿主绑定的一部分，不能由 Action 自报。
#[derive(serde::Serialize, serde::Deserialize, Clone, Copy)]
struct Principal {
    caller: Caller,
    context: Option<ContextId>,
}

impl Principal {
    /// 先检查入口权限，不能让无权请求通过响应差异探测某一命令是否存在。
    fn authorize(self, action: &Action) -> Result<(), Error> {
        let permitted = match action {
            Action::Register(i) => {
                self.caller.role == Role::Coordinator && i.priority != Priority::P0
            }
            Action::ClaimNext => self.caller.role == Role::Worker,
            Action::TakeReview { .. } => self.review_identity().is_ok(),
            Action::Respond { binding, .. } => self.owns(*binding),
            Action::Update { change, .. } => match change {
                Change::Claim(_) => false,
                Change::Submit { .. } | Change::Release(_) => self.caller.role == Role::Worker,
                Change::Invalidate { .. } | Change::Accept | Change::RequestChanges { .. } => {
                    self.caller.role == Role::Acceptor
                }
            },
        };
        permitted.then_some(()).ok_or(Error::NotAuthorized)
    }

    fn review_identity(self) -> Result<(Seat, ContextId), Error> {
        match (self.caller.role, self.context) {
            (Role::Reviewer(seat), Some(context)) => Ok((seat, context)),
            _ => Err(Error::NotAuthorized),
        }
    }

    fn owns(self, binding: ReviewBinding) -> bool {
        self.caller.actor == binding.reviewer
            && self.review_identity() == Ok((binding.seat, binding.context))
    }

    fn may_read(self, entry: &Commitment) -> bool {
        self.caller == entry.caller && self.context == entry.context
    }
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NotAuthorized,
    CommandConflict,
    SourceConflict,
    NoReadyItem,
    UnknownTask,
    StaleVersion,
    Rejected(RuleError),
    /// 已确认未提交。仅此类存储故障可以按原号重试。
    StoreUnavailable,
    /// 未能确认提交结果。先按原号查账，不重发。
    CommitUnknown,
    SequenceExhausted,
    Stopped,
    Pending,
    Gap,
    InvalidData,
    MissingEvidence,
    UnknownDefect,
    History(domain::defects::Refusal),
}

impl From<RuleError> for Error {
    fn from(e: RuleError) -> Self {
        Self::Rejected(e)
    }
}

/// 任何写命令均经同一处提交。连接类型不属于业务幂等键。
pub struct Service<L>(L);

impl<L: Ledger> Service<L> {
    pub fn new(ledger: L) -> Self {
        Self(ledger)
    }

    pub fn execute(&self, caller: Caller, id: CommandId, action: Action) -> Result<Receipt, Error> {
        self.issue(caller, id, action)?.result
    }

    pub fn issue(&self, caller: Caller, id: CommandId, action: Action) -> Result<Outcome, Error> {
        self.issue_bound(caller, None, id, action)
    }

    pub fn issue_bound(
        &self,
        caller: Caller,
        context: Option<ContextId>,
        id: CommandId,
        action: Action,
    ) -> Result<Outcome, Error> {
        self.0
            .transact(|state| commands::commit(state, Principal { caller, context }, id, action))
    }

    pub fn lookup(&self, caller: Caller, id: CommandId) -> Result<Option<Outcome>, Error> {
        self.lookup_bound(caller, None, id)
    }

    pub fn lookup_bound(
        &self,
        caller: Caller,
        context: Option<ContextId>,
        id: CommandId,
    ) -> Result<Option<Outcome>, Error> {
        self.0.transact(|tx| {
            check_access(tx, caller)?;
            let principal = Principal { caller, context };
            Ok(read::<Commitment>(tx, "commands", &key(id.0))?
                .filter(|c| principal.may_read(c))
                .map(|c| c.outcome))
        })
    }

    /// 旧回执只有分支号。每次取件都复查当前分支与授权，不返回作者、意见等原始材料。
    pub fn packet(
        &self,
        caller: Caller,
        context: Option<ContextId>,
        task: TaskId,
        branch: BranchId,
    ) -> Result<ReviewBinding, Error> {
        self.0.transact(|tx| {
            check_access(tx, caller)?;
            let principal = Principal { caller, context };
            let binding = read::<Item>(tx, "items", &key(task.0))?
                .and_then(|item| item.active_binding(branch))
                .filter(|b| principal.owns(*b))
                .ok_or(Error::NotAuthorized)?;
            flow::check_packet(tx, binding)?;
            Ok(binding)
        })
    }

    /// 仅保留原身份的查阅权，不恢复其写权。
    pub fn restrict_writes(&self, actor: ActorId) -> Result<(), Error> {
        self.restrict(actor, "read_only")
    }
    pub fn revoke(&self, actor: ActorId) -> Result<(), Error> {
        self.restrict(actor, "revoked")
    }
    fn restrict(&self, actor: ActorId, bucket: &str) -> Result<(), Error> {
        self.0.transact(|tx| {
            let k = key(actor.0);
            if tx.get(bucket, &k)?.is_none() {
                let seq = counter(tx, "commands")?;
                write(tx, bucket, &k, &seq)?;
            }
            Ok(())
        })
    }

    /// 仅供离线宿主核验。真实端必须提供按身份裁剪的只读投影。
    pub fn inspect(&self) -> Result<Project, Error> {
        self.0.snapshot()
    }
}
