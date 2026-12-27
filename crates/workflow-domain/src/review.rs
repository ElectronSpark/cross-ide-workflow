//! 复核按已经取件的分支归并。上下文由离线宿主提供，客户端不能凭意见领取席位。
use crate::work::{ActorId, Candidate, RuleError, Seat, TaskId, Verdict};

#[derive(
    serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, Ord, PartialOrd, PartialEq,
)]
pub struct ContextId(pub u64);

#[derive(
    serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, Ord, PartialOrd, PartialEq,
)]
pub struct BranchId(pub u64);

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub struct ReviewBinding {
    pub task: TaskId,
    pub revision: u64,
    pub digest: [u8; 32],
    pub branch: BranchId,
    pub reviewer: ActorId,
    pub seat: Seat,
    pub context: ContextId,
}

/// 两类独验分别核对类型与证据摘要，不能拿候选或另一席的材料当作本席依据。
#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Copy, Eq, PartialEq)]
pub struct Evidence {
    pub kind: Seat,
    pub digest: [u8; 32],
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub struct Decision {
    pub evidence: Evidence,
    pub verdict: Verdict,
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub enum Closed {
    Returned,
    Invalidated(String),
}

#[derive(serde::Serialize, serde::Deserialize, Debug, Clone, Eq, PartialEq)]
pub struct Review {
    pub binding: ReviewBinding,
    pub decision: Option<Decision>,
    pub closed: Option<Closed>,
}

impl Review {
    pub fn open(&self) -> bool {
        self.decision.is_none() && self.closed.is_none()
    }
}

impl Candidate {
    pub(crate) fn take(&mut self, binding: ReviewBinding) -> Result<(), RuleError> {
        if self.revision != binding.revision || self.digest != binding.digest {
            return Err(RuleError::BindingMismatch);
        }
        if self
            .reviews
            .iter()
            .any(|r| r.binding.seat == binding.seat && r.closed.is_none())
        {
            return Err(RuleError::SeatTaken);
        }
        self.reviews.push(Review {
            binding,
            decision: None,
            closed: None,
        });
        Ok(())
    }

    pub(crate) fn record(
        &mut self,
        binding: ReviewBinding,
        evidence: Evidence,
        verdict: &Verdict,
    ) -> Result<(), RuleError> {
        let review = self
            .reviews
            .iter_mut()
            .find(|r| r.binding == binding)
            .ok_or(RuleError::BindingMismatch)?;
        if !review.open() {
            return Err(RuleError::ClosedBranch);
        }
        review.decision = Some(Decision {
            evidence,
            verdict: verdict.clone(),
        });
        if matches!(verdict, Verdict::Return(_)) {
            for r in self.reviews.iter_mut().filter(|r| r.closed.is_none()) {
                r.closed = Some(Closed::Returned);
            }
        }
        Ok(())
    }

    pub(crate) fn invalidate(&mut self, branch: BranchId, reason: &str) -> Result<(), RuleError> {
        if reason.trim().is_empty() {
            return Err(RuleError::InvalidInput);
        }
        let review = self
            .reviews
            .iter_mut()
            .find(|r| r.binding.branch == branch && r.closed.is_none())
            .ok_or(RuleError::ClosedBranch)?;
        review.closed = Some(Closed::Invalidated(reason.to_owned()));
        Ok(())
    }

    pub(crate) fn complete(&self, operation: bool) -> bool {
        let passed = |seat| {
            self.reviews.iter().any(|r| {
                r.binding.seat == seat
                    && r.closed.is_none()
                    && r.decision
                        .as_ref()
                        .is_some_and(|d| d.verdict == Verdict::Pass)
            })
        };
        passed(Seat::Blind) && (!operation || passed(Seat::Operation))
    }
}
