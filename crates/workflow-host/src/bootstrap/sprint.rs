//! Optional planning scope. Charges belong to the original dispatch, even if
//! the scope stops before that dispatch returns.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

mod actions;
mod gates;
mod ledger;
mod report;
#[cfg(test)]
mod tests;

pub(super) use actions::{apply, check_call};
pub(super) use gates::{Gates, admit, gates};
pub(super) use ledger::{annotate, refresh};
pub(super) use report::view;

const KEY: &str = "sprints";
const TIP: &str = "sprints_tip";

fn boundary(
    now: u64,
    deadline: Option<u64>,
    used: u64,
    budget: Option<u64>,
    goal: Option<bool>,
) -> Vec<&'static str> {
    let mut hits = Vec::new();
    if deadline.is_some_and(|limit| now >= limit) {
        hits.push("time");
    }
    if budget.is_some_and(|limit| used >= limit) {
        hits.push("budget");
    }
    if goal == Some(true) {
        hits.push("goal");
    }
    hits
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum State {
    Draft,
    Frozen,
    Active,
    Paused,
    Stopped,
    Closed,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Line {
    Member,
    Continuous,
    Backlog,
    Carry,
    Delivered,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Mapping {
    line: Line,
    sprint: Option<u64>,
    renew: Option<gates::Floor>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Charge {
    job: u64,
    run: u64,
    phase: String,
    attempt: u64,
    reserved_at: u64,
    settled_at: Option<u64>,
    accepted_at: Option<u64>,
    late: bool,
    source: Option<String>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sprint {
    id: u64,
    version: u64,
    name: String,
    goal: String,
    owner: String,
    zone: String,
    unit: String,
    target: bool,
    deadline: Option<u64>,
    budget: Option<u64>,
    state: State,
    created_at: u64,
    started_at: Option<u64>,
    stopped_at: Option<u64>,
    closed_at: Option<u64>,
    reasons: Vec<String>,
    initial: BTreeMap<u64, String>,
    jobs: BTreeMap<u64, String>,
    references: BTreeSet<u64>,
    backlog: BTreeSet<u64>,
    carry: BTreeSet<u64>,
    operations: Vec<Charge>,
    blocked_since: Option<u64>,
    blocked_seconds: u64,
    archived: Option<BTreeSet<u64>>,
}

impl Sprint {
    fn live(&self) -> bool {
        matches!(self.state, State::Active | State::Paused)
    }
    fn stop(&mut self, at: u64, reasons: Vec<&str>) {
        self.account_block(at, false);
        self.stopped_at = Some(at);
        self.reasons = reasons.into_iter().map(str::to_owned).collect();
        self.state = State::Stopped;
    }
    fn account_block(&mut self, at: u64, blocked: bool) {
        if blocked {
            self.blocked_since.get_or_insert(at);
        } else if let Some(since) = self.blocked_since.take() {
            self.blocked_seconds = self
                .blocked_seconds
                .saturating_add(at.saturating_sub(since));
        }
    }
    fn observe(&mut self, at: u64, complete: bool) {
        if !self.live() {
            return;
        }
        let reached = boundary(
            at,
            self.deadline,
            self.operations.len() as u64,
            self.budget,
            self.target.then_some(complete),
        );
        if !reached.is_empty() {
            let stopped = self.deadline.filter(|d| *d <= at).unwrap_or(at);
            self.stop(stopped, reached);
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    version: u64,
    rows: Vec<Sprint>,
    mapping: BTreeMap<u64, Mapping>,
    events: Vec<Value>,
}

impl Book {
    fn load(tx: &dyn Tx) -> Result<Self, Error> {
        match (tx.get("office", KEY)?, tx.get("office", TIP)?) {
            (None, None) => Ok(Self::default()),
            (Some(raw), Some(tip)) if Sha256::digest(&raw)[..] == tip[..] => {
                let book: Self = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
                if book.version == 0 || !book.consistent() {
                    return Err(Error::InvalidData);
                }
                Ok(book)
            }
            _ => Err(Error::InvalidData),
        }
    }
    fn save(&mut self, tx: &mut dyn Tx) -> Result<(), Error> {
        if !self.consistent() {
            return Err(Error::InvalidData);
        }
        self.version = self
            .version
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        let raw = serde_json::to_vec(&*self).map_err(|_| Error::InvalidData)?;
        tx.put("office", TIP, Sha256::digest(&raw).to_vec())?;
        tx.put("office", KEY, raw)
    }
    fn owner(&self, job: u64) -> Option<u64> {
        self.mapping.get(&job).and_then(|m| m.sprint)
    }
    fn consistent(&self) -> bool {
        let mut runs = BTreeSet::new();
        let mut members = BTreeMap::new();
        for (i, row) in self.rows.iter().enumerate() {
            if row.id != i as u64 + 1
                || row.version == 0
                || row.jobs.is_empty()
                || row.budget.is_some_and(|b| row.operations.len() as u64 > b)
                || row.operations.iter().any(|c| {
                    c.run == 0
                        || !runs.insert(c.run)
                        || c.settled_at.is_some() != c.source.is_some()
                        || (row.state == State::Closed && c.settled_at.is_none())
                })
                || (row.state == State::Closed) != row.archived.is_some()
            {
                return false;
            }
            if !matches!(row.state, State::Draft | State::Closed) {
                for &id in row.jobs.keys() {
                    if members.insert(id, row.id).is_some() || self.owner(id) != Some(row.id) {
                        return false;
                    }
                }
            }
        }
        self.mapping.iter().all(|(job, m)| {
            *job > 0
                && m.sprint == members.get(job).copied()
                && (m.line == Line::Member) == m.sprint.is_some()
        })
    }
}

// Reordering after a hand-back is limited to a single, explicitly stopped
// and archived target. No retry permission follows from this observation.
pub(super) fn handed_back(tx: &dyn Tx, j: &Job) -> Result<bool, Error> {
    let book = Book::load(tx)?;
    let Some(row) = book.rows.iter().rev().find(|r| r.jobs.contains_key(&j.id)) else {
        return Ok(false);
    };
    Ok(j.id == j.group
        && j.phase == "work"
        && j.state == "returned"
        && j.review.starts_with("RETURN\n")
        && j.prior
            .last()
            .is_some_and(|p| p["attempt"] == j.attempt && p["review"] == j.review)
        && row.state == State::Closed
        && row.reasons == ["manual"]
        && row.initial.len() == 1
        && row.initial == row.jobs
        && row.backlog.contains(&j.id)
        && row.archived.as_ref().is_some_and(|s| s.is_empty())
        && book
            .mapping
            .get(&j.id)
            .is_some_and(|m| m.line == Line::Backlog && m.sprint.is_none() && m.renew.is_some())
        && row.operations.iter().all(|c| c.settled_at.is_some())
        && row.operations.last().is_some_and(|c| {
            c.run == j.run
                && c.attempt == j.attempt
                && c.phase == "review"
                && c.accepted_at.is_none()
        })
        && book.reconciled(tx)?
        && !escalation::pending(tx, j.id)?
        && command_center::recovery_operations(tx)?.iter().any(|op| {
            op["event"] == "receipt"
                && op["job"] == j.id
                && op["phase"] == "review"
                && op["run"] == j.run
                && op["attempt"] == j.attempt
                && op["facts"]["valid"] == true
                && op["facts"]["next_state"] == "returned"
        }))
}

type Membership = BTreeMap<u64, (&'static str, Option<u64>)>;

pub(super) fn membership(tx: &dyn Tx) -> Result<Membership, Error> {
    Ok(Book::load(tx)?
        .mapping
        .into_iter()
        .map(|(job, m)| {
            let status = if m.line == Line::Member {
                "member"
            } else {
                "outside"
            };
            (job, (status, m.sprint))
        })
        .collect())
}
