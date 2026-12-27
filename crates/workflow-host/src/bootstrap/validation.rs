//! Fixed validation is authorized for one job attempt on a trusted commit.
//! Model output stays in the ledger. Only digests can cross into the runner.
use super::*;
use std::collections::BTreeMap;

mod decisions;
pub(in crate::bootstrap) mod proposal;
mod queue;
mod runner;
#[cfg(test)]
mod tests;
mod trust;
pub(super) use decisions::{apply, check_call, query};
pub(super) use queue::{Queue, accept, gates, idle};
pub(super) use trust::{Site, prepare};

const DATA: &str = "validation";
const TIP: &str = "validation_tip";
const PROFILE: &str = "fixed";
const STEPS: [&str; 9] = [
    "scope", "format", "test", "clippy", "build", "gui", "diff", "boundary", "cleanup",
];
const LOST: &str = "验证原件或来源不一致，请保留记录核查";
const OFFLINE: &str = "请先按本机受信工具和完整提交核定验证清单";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Tool {
    path: PathBuf,
    sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: u8,
    synthetic: bool,
    project: String,
    root: PathBuf,
    commit: String,
    tree: String,
    runner: String,
    tools: BTreeMap<String, Tool>,
    steps: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Ticket {
    id: u64,
    job: u64,
    attempt: u64,
    run: u64,
    candidate: String,
    plan: String,
    timeout_secs: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Outcome {
    ticket: u64,
    steps: Vec<StepResult>,
    passed: bool,
    reclaimed: bool,
    unchanged: bool,
    error: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct StepResult {
    kind: String,
    #[serde(default)]
    cases: BTreeMap<String, bool>,
    plan: String,
    program: String,
    input: String,
    output: String,
    code: Option<i32>,
    elapsed_ms: u64,
    passed: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Approval {
    approval: u64,
    job: u64,
    group: u64,
    attempt: u64,
    run: Option<u64>,
    candidate: Option<String>,
    profile: String,
    scope: String,
    plan: String,
    commit: String,
    tree: String,
    runner: String,
    host: String,
    steps: Vec<String>,
    timeout_secs: u64,
    parallel: u8,
    at: u64,
    until: u64,
    reason: String,
    revoked: bool,
    revocation: Option<Value>,
    ticket: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Run {
    id: u64,
    job: u64,
    group: u64,
    attempt: u64,
    run: u64,
    approval: u64,
    candidate: String,
    review: String,
    plan: String,
    commit: String,
    tree: String,
    runner: String,
    host: String,
    status: String,
    trusted: bool,
    started: u64,
    ended: Option<u64>,
    interrupted: Option<String>,
    steps: Vec<StepResult>,
    reclaimed: bool,
    unchanged: bool,
    error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Store {
    approvals: Vec<Approval>,
    runs: Vec<Run>,
}

fn digest(b: &[u8]) -> String {
    format!("{:x}", Sha256::digest(b))
}
fn hash<T: Serialize>(data: T) -> R<String> {
    Ok(digest(
        &serde_json::to_vec(&(PROJECT, "validation-v1", data)).map_err(err)?,
    ))
}
fn hex(s: &str, n: usize) -> bool {
    s.len() == n
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}
fn scope(j: &Job) -> R<String> {
    let original = hash((
        j.id,
        j.group,
        &j.origin,
        &j.title,
        &j.detail,
        &j.plan.brief,
        &j.workflow,
        j.split,
    ))?;
    if let Some(pin) = &j.proposal {
        hash((original, pin))
    } else {
        Ok(original)
    }
}

impl Approval {
    fn live(&self, time: u64) -> bool {
        !self.revoked && self.revocation.is_none() && self.at <= time && time < self.until
    }
    fn matches(&self, j: &Job) -> bool {
        self.job == j.id
            && self.group == j.group
            && j.validation == Some(self.approval)
            && self.attempt == j.attempt
            && scope(j).as_ref() == Ok(&self.scope)
            && self.run.is_none_or(|run| j.run == run)
    }
}

impl Run {
    fn pending(&self) -> bool {
        matches!(self.status.as_str(), "running" | "uncertain")
    }
    fn valid_steps(&self) -> bool {
        self.steps.len() == STEPS.len()
            && self.steps.iter().zip(STEPS).all(|(s, k)| {
                s.kind == k
                    && (s.cases.is_empty()
                        || (s.kind == "test"
                            && s.cases.keys().all(|d| hex(d, 64))
                            && (!s.passed || s.cases.values().all(|value| *value))))
                    && s.plan == self.plan
                    && [&s.program, &s.input, &s.output].iter().all(|d| hex(d, 64))
                    && ((s.passed && s.code == Some(0))
                        || (!s.passed && k == "test" && s.code == Some(101)))
            })
    }
    fn verified(&self) -> bool {
        self.trusted
            && self.interrupted.is_none()
            && self.reclaimed
            && self.unchanged
            && self.error.is_none()
            && self.ended.is_some_and(|e| e >= self.started)
            && self.valid_steps()
            && self.status
                == if self.steps.iter().all(|s| s.passed) {
                    "passed"
                } else {
                    "failed"
                }
    }
    fn anchored(&self, a: &Approval) -> bool {
        a.ticket == Some(self.id)
            && self.job == a.job
            && self.group == a.group
            && self.attempt == a.attempt
            && a.run == Some(self.run)
            && a.candidate.as_ref() == Some(&self.candidate)
            && self.approval == a.approval
            && self.plan == a.plan
            && self.commit == a.commit
            && self.host == a.host
            && self.tree == a.tree
            && self.runner == a.runner
            && self.started >= a.at
            && self.started < a.until
    }
}

impl Store {
    fn load(tx: &dyn Tx) -> Result<Self, Error> {
        let tip = tx.get("office", TIP)?;
        let Some(raw) = tx.get("office", DATA)? else {
            return if tip.is_none() {
                Ok(Self::default())
            } else {
                Err(Error::InvalidData)
            };
        };
        if tip.as_deref() != Some(&Sha256::digest(&raw)[..]) {
            return Err(Error::InvalidData);
        }
        let store: Self = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
        store.validate()?;
        Ok(store)
    }
    fn validate(&self) -> Result<(), Error> {
        for (idx, a) in self.approvals.iter().enumerate() {
            if a.approval != idx as u64 + 1
                || a.job == 0
                || a.group == 0
                || a.attempt == 0
                || a.until <= a.at
                || !hex(&a.commit, 40)
                || [&a.plan, &a.tree, &a.runner, &a.host, &a.scope]
                    .iter()
                    .any(|s| !hex(s, 64))
                || a.steps != STEPS
                || a.parallel != 1
                || a.profile != PROFILE
                || !(1..=7200).contains(&a.timeout_secs)
                || a.revoked != a.revocation.is_some()
                || a.run.is_some() != a.candidate.is_some()
                || a.ticket
                    .is_some_and(|id| !self.run(id).is_ok_and(|r| r.anchored(a)))
            {
                return Err(Error::InvalidData);
            }
        }
        if self.runs.iter().filter(|r| r.pending()).count() > 1 {
            return Err(Error::InvalidData);
        }
        for (idx, r) in self.runs.iter().enumerate() {
            if r.id != idx as u64 + 1
                || !r.anchored(self.approval(r.approval)?)
                || !hex(&r.candidate, 64)
                || !hex(&r.review, 64)
                || (r.trusted && !r.verified())
                || (r.status == "passed" && !r.verified())
            {
                return Err(Error::InvalidData);
            }
        }
        Ok(())
    }
    fn save(&self, tx: &mut dyn Tx) -> Result<(), Error> {
        self.validate()?;
        let raw = serde_json::to_vec(self).map_err(|_| Error::InvalidData)?;
        tx.put("office", TIP, Sha256::digest(&raw).to_vec())?;
        tx.put("office", DATA, raw)
    }
    fn approval(&self, id: u64) -> Result<&Approval, Error> {
        self.approvals
            .get(id.wrapping_sub(1) as usize)
            .filter(|a| a.approval == id)
            .ok_or(Error::MissingEvidence)
    }
    fn run(&self, id: u64) -> Result<&Run, Error> {
        self.runs
            .get(id.wrapping_sub(1) as usize)
            .filter(|r| r.id == id)
            .ok_or(Error::MissingEvidence)
    }
    fn latest(&self, job: u64) -> Option<&Approval> {
        self.approvals.iter().rev().find(|a| a.job == job)
    }
}

// Only a pending, live validation may share the machine with a different
// explicitly authorized target. Never treat an uncertain run as active.
pub(super) fn overlap_ticket(tx: &dyn Tx) -> Result<Option<(u64, u64, u64)>, Error> {
    let store = Store::load(tx)?;
    let mut active = store.runs.iter().filter(|r| r.pending());
    let Some(r) = active.next() else {
        return Ok(None);
    };
    let a = store.approval(r.approval)?;
    Ok((active.next().is_none()
        && r.status == "running"
        && r.interrupted.is_none()
        && r.ended.is_none()
        && r.anchored(a)
        && a.live(now())
        && now() < r.started.saturating_add(a.timeout_secs)
        && store
            .latest(r.job)
            .is_some_and(|last| last.approval == a.approval))
    .then_some((r.job, r.group, r.run)))
}

pub(in crate::bootstrap) fn verification_records(
    tx: &dyn Tx,
    job: u64,
) -> Result<Vec<Value>, Error> {
    let store = Store::load(tx)?;
    store
        .runs
        .iter()
        .filter(|r| job == 0 || r.job == job)
        .map(|r| {
            let mut data = json!(r);
            let interruption = r
                .interrupted
                .as_deref()
                .and_then(|k| STEPS.iter().position(|&s| s == k));
            for (idx, step) in r.steps.iter().enumerate() {
                let skipped = interruption.is_some_and(|i| idx > i)
                    && !matches!(step.kind.as_str(), "boundary" | "cleanup")
                    && step.code.is_none();
                data["steps"][idx]["state"] = json!(if step.passed {
                    "passed"
                } else if skipped {
                    "skipped"
                } else {
                    "failed"
                });
            }
            data["revoked"] = json!(store.approval(r.approval)?.revoked);
            data["until"] = json!(store.approval(r.approval)?.until);
            Ok(data)
        })
        .collect()
}
