//! 单个缺陷的演变。按追加次序判定，不依赖客户端时间排序，也不改变工单状态。
use crate::work::ActorId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

pub type Digest = [u8; 32];

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct DefectId(pub u64);

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub struct At {
    pub id: DefectId,
    pub version: u64,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Signal {
    pub component: String,
    pub action: String,
    pub assertion: String,
    pub deviation: String,
    pub code: Option<String>,
}

/// 保留标识符大小写与标点。计时、会话号等动态字段不进入规范信号。
pub fn normalized(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}
impl Signal {
    pub fn fingerprint(&self) -> [String; 5] {
        [
            &self.component,
            &self.action,
            &self.assertion,
            &self.deviation,
            self.code.as_deref().unwrap_or(""),
        ]
        .map(normalized)
    }
    pub fn valid(&self) -> bool {
        clean(&[
            &self.component,
            &self.action,
            &self.assertion,
            &self.deviation,
        ]) && self.code.as_ref().is_none_or(|x| clean(&[x]))
    }
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Coverage {
    Unknown,
    Absent,
    Contains(String),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// 稳定来源号，不能用会话号。每一次新的发生必须有独立来源与原件。
    pub source: String,
    pub observed_at: String,
    pub build: String,
    pub environment: String,
    pub signal: Signal,
    pub cause: Option<String>,
    pub affected: BTreeSet<String>,
    pub coverage: Coverage,
    pub reproduced: bool,
}

pub fn clean(values: &[&str]) -> bool {
    values.iter().all(|v| {
        !v.is_empty() && v.len() <= 2048 && v.trim() == *v && !v.chars().any(char::is_control)
    })
}

impl Finding {
    pub fn valid(&self) -> bool {
        clean(&[
            &self.source,
            &self.observed_at,
            &self.build,
            &self.environment,
        ]) && self.signal.valid()
            && self.cause.as_ref().is_none_or(|v| clean(&[v]))
            && self.affected.iter().all(|v| clean(&[v]))
            && !matches!(&self.coverage,Coverage::Contains(v) if !clean(&[v]))
    }
}

/// 由修复方提交的版本、保护用例及根因。签收方须在同一构建上验证。
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Fix {
    pub reference: String,
    pub build: String,
    pub guard: String,
    pub cause: String,
    pub description: String,
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub enum Change {
    Observed(Finding),
    Failed {
        approach: String,
        reason: String,
    },
    Proposed(Fix),
    Verified {
        reference: String,
        build: String,
        guard: String,
    },
    Reopened {
        source: String,
    },
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    pub cycle: u64,
    pub watermark: u64,
    pub actor: ActorId,
    pub proof: Digest,
    pub change: Change,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Open,
    Proposed,
    Closed,
}

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Invalid,
    WrongStage,
    Conflict,
    SelfReview,
    WrongFix,
    NoNewObservation,
    NotReproduced,
    UnknownCause,
    DifferentCause,
    DifferentSignal,
    OldBuild,
    UnprovenFix,
    ReusedProof,
    DuplicateAlias,
    InvalidLink(crate::defect_links::LinkError),
}

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Dossier {
    pub id: DefectId,
    pub slot: String,
    pub status: Status,
    pub cycle: u64,
    entries: Vec<Entry>,
}
impl Dossier {
    pub fn open(
        id: DefectId,
        slot: String,
        finding: Finding,
        actor: ActorId,
        proof: Digest,
        watermark: u64,
    ) -> Result<Self, Refusal> {
        if !clean(&[&slot]) || !finding.valid() {
            return Err(Refusal::Invalid);
        }
        Ok(Self {
            id,
            slot,
            status: Status::Open,
            cycle: 1,
            entries: vec![Entry {
                cycle: 1,
                actor,
                proof,
                watermark,
                change: Change::Observed(finding),
            }],
        })
    }
    pub fn timeline(&self) -> &[Entry] {
        &self.entries
    }
    pub fn at(&self) -> At {
        At {
            id: self.id,
            version: self.entries.len() as u64,
        }
    }
    pub fn original(&self) -> &Finding {
        match &self.entries[0].change {
            Change::Observed(f) => f,
            _ => unreachable!("档案首项为发生记录"),
        }
    }
    pub fn last_fix(&self) -> Option<&Fix> {
        self.entries.iter().rev().find_map(|e| match &e.change {
            Change::Proposed(f) => Some(f),
            _ => None,
        })
    }
    pub fn cause(&self) -> Option<&str> {
        self.original().cause.as_deref().or_else(|| {
            let reference = self.entries.iter().find_map(|e| match &e.change {
                Change::Verified { reference, .. } => Some(reference),
                _ => None,
            })?;
            self.entries.iter().find_map(|e| match &e.change {
                Change::Proposed(f) if f.reference == *reference => Some(f.cause.as_str()),
                _ => None,
            })
        })
    }
    /// 只在本工程同槽、结构信号与已知根因完全一致时自动归入同一档案。
    pub fn matches(&self, slot: &str, f: &Finding) -> bool {
        self.slot == slot
            && f.cause.is_some()
            && f.cause.as_deref() == self.cause()
            && self.original().signal.fingerprint() == f.signal.fingerprint()
    }

    /// 用作只读解释和重开裁决。仅认最近一次关闭之后提交的发生。
    pub fn check_regression(&self, source: &str) -> Result<(), Refusal> {
        use Refusal::*;
        if self.status != Status::Closed {
            return Err(WrongStage);
        }
        let fix = self.last_fix().ok_or(WrongFix)?;
        let observed = self
            .entries
            .iter()
            .rev()
            .take_while(|e| !matches!(e.change, Change::Verified { .. }))
            .find_map(|e| match &e.change {
                Change::Observed(f) if f.source == source => Some(f),
                _ => None,
            })
            .ok_or(NoNewObservation)?;
        if !observed.reproduced {
            return Err(NotReproduced);
        }
        if observed.cause.as_deref().ok_or(UnknownCause)? != fix.cause {
            return Err(DifferentCause);
        }
        if observed.signal.fingerprint() != self.original().signal.fingerprint() {
            return Err(DifferentSignal);
        }
        match &observed.coverage {
            Coverage::Contains(id) if *id == fix.reference => Ok(()),
            Coverage::Absent => Err(OldBuild),
            _ => Err(UnprovenFix),
        }
    }

    pub fn apply(
        &mut self,
        actor: ActorId,
        proof: Digest,
        watermark: u64,
        change: Change,
    ) -> Result<(), Refusal> {
        use Refusal::*;
        if self.entries.iter().any(|e| e.proof == proof) {
            return Err(ReusedProof);
        }
        if self.entries.last().is_none_or(|e| e.watermark >= watermark) {
            return Err(Conflict);
        }
        let mut cycle = self.cycle;
        let status =
            match &change {
                Change::Observed(f) => {
                    if !f.valid() {
                        return Err(Invalid);
                    }
                    if self
                        .entries
                        .iter()
                        .any(|e| matches!(&e.change,Change::Observed(old) if old.source==f.source))
                    {
                        return Err(Conflict);
                    }
                    if self.status == Status::Closed {
                        Status::Closed
                    } else {
                        Status::Open
                    }
                }
                Change::Failed { approach, reason } => {
                    if self.status == Status::Closed {
                        return Err(WrongStage);
                    }
                    if !clean(&[approach, reason]) {
                        return Err(Invalid);
                    }
                    Status::Open
                }
                Change::Proposed(fix) => {
                    if self.status != Status::Open {
                        return Err(WrongStage);
                    }
                    if !clean(&[
                        &fix.reference,
                        &fix.build,
                        &fix.guard,
                        &fix.cause,
                        &fix.description,
                    ]) {
                        return Err(Invalid);
                    }
                    if self.cause().is_some_and(|c| c != fix.cause) {
                        return Err(DifferentCause);
                    }
                    if self.entries.iter().any(
                        |e| matches!(&e.change,Change::Proposed(f) if f.reference==fix.reference),
                    ) {
                        return Err(WrongFix);
                    }
                    Status::Proposed
                }
                Change::Verified {
                    reference,
                    build,
                    guard,
                } => {
                    if self.status != Status::Proposed {
                        return Err(WrongStage);
                    }
                    let fix = self.last_fix().ok_or(WrongFix)?;
                    if (reference, build, guard) != (&fix.reference, &fix.build, &fix.guard) {
                        return Err(WrongFix);
                    }
                    self.independent(actor)?;
                    Status::Closed
                }
                Change::Reopened { source } => {
                    self.check_regression(source)?;
                    self.independent(actor)?;
                    cycle = cycle.checked_add(1).ok_or(Invalid)?;
                    Status::Open
                }
            };
        self.entries.push(Entry {
            cycle,
            watermark,
            actor,
            proof,
            change,
        });
        self.status = status;
        self.cycle = cycle;
        Ok(())
    }
    fn independent(&self, actor: ActorId) -> Result<(), Refusal> {
        if self.entries.iter().any(|e| {
            e.actor == actor
                && matches!(
                    e.change,
                    Change::Observed(_) | Change::Proposed(_) | Change::Failed { .. }
                )
        }) {
            return Err(Refusal::SelfReview);
        }
        Ok(())
    }
}
