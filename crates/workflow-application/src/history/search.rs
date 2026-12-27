//! 确定性回溯。匹配结果没有写权限，结构关联也不构成因果关系。
use super::*;
use crate::domain::{
    defect_links::Relation,
    defects::{Signal, normalized},
};
use std::cmp::Reverse;

#[derive(Clone, Default, Debug)]
pub struct Search {
    pub text: String,
    pub signal: Option<Signal>,
    pub cause: Option<String>,
    pub affected: BTreeSet<String>,
    pub target: Option<Target>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Match {
    Source,
    Linked,
    Fingerprint,
    Assertion,
    Cause,
    Code,
    Component,
    Action,
    Affected,
    Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Hit {
    pub at: At,
    pub primary: DefectId,
    pub status: Status,
    pub source: String,
    pub reasons: BTreeSet<Match>,
    pub guards: BTreeSet<String>,
    pub failed: Vec<(String, String)>,
}
fn incident(edges: &BTreeSet<Edge>, id: DefectId, target: &Target) -> bool {
    let here = Target::Defect(id);
    edges
        .iter()
        .any(|e| (&e.from == target && e.to == here) || (&e.to == target && e.from == here))
}

impl Search {
    fn evaluate(&self, d: &Dossier, links: &Links) -> Result<Option<Hit>, Error> {
        let mut why = BTreeSet::new();
        let mut source = &d.original().source;
        let mut guards = BTreeSet::new();
        let mut failed = vec![];
        let needle = normalized(&self.text).to_lowercase();
        let mut searchable = vec![d.slot.as_str()];
        if self
            .target
            .as_ref()
            .is_some_and(|t| incident(&links.active, d.id, t))
        {
            why.insert(Match::Linked);
        }
        if self.cause.is_some() && self.cause.as_deref() == d.cause() {
            why.insert(Match::Cause);
        }
        let here = Target::Defect(d.id);
        for edge in links.for_target(&here) {
            if let (Relation::ProtectedBy, Target::Test(name)) = (edge.relation, &edge.to) {
                guards.insert(name.clone());
            }
        }
        for event in d.timeline() {
            match &event.change {
                Change::Observed(f) => {
                    if self.text == f.source {
                        source = &f.source;
                        why.insert(Match::Source);
                    }
                    let s = &f.signal;
                    if let Some(q) = &self.signal {
                        if s.fingerprint() == q.fingerprint() {
                            why.insert(Match::Fingerprint);
                        }
                        if normalized(&s.assertion) == normalized(&q.assertion) {
                            why.insert(Match::Assertion);
                        }
                        if normalized(&s.component) == normalized(&q.component) {
                            why.insert(Match::Component);
                        }
                        if normalized(&s.action) == normalized(&q.action) {
                            why.insert(Match::Action);
                        }
                        if s.code.is_some() && s.code == q.code {
                            why.insert(Match::Code);
                        }
                    }
                    if !f.affected.is_disjoint(&self.affected) {
                        why.insert(Match::Affected);
                    }
                    searchable.extend([
                        f.source.as_str(),
                        &f.build,
                        &f.environment,
                        &s.component,
                        &s.action,
                        &s.assertion,
                        &s.deviation,
                    ]);
                    searchable.extend(s.code.as_deref());
                    searchable.extend(f.cause.as_deref());
                    searchable.extend(f.affected.iter().map(String::as_str));
                }
                Change::Failed { approach, reason } => {
                    failed.push((approach.clone(), reason.clone()));
                    searchable.extend([approach.as_str(), reason.as_str()]);
                }
                Change::Proposed(fix) => searchable.extend([
                    fix.reference.as_str(),
                    &fix.guard,
                    &fix.description,
                    &fix.cause,
                    &fix.build,
                ]),
                Change::Verified { guard, .. } => {
                    guards.insert(guard.clone());
                }
                Change::Reopened { .. } => {}
            }
        }
        if !needle.is_empty()
            && searchable
                .into_iter()
                .chain(guards.iter().map(String::as_str))
                .any(|s| normalized(s).to_lowercase().contains(&needle))
        {
            why.insert(Match::Text);
        }
        if why.is_empty() {
            return Ok(None);
        }
        Ok(Some(Hit {
            at: d.at(),
            source: source.clone(),
            status: d.status,
            primary: links.canonical(d.id)?,
            reasons: why,
            failed,
            guards,
        }))
    }
}

impl<L: Ledger> Service<L> {
    /// S2.1 对单个工程做有限规模的扫描。精确来源、已确认关联和完整指纹优先，同分按永久号。
    pub fn search_history(
        &self,
        caller: Caller,
        query: &Search,
        limit: usize,
    ) -> Result<Vec<Hit>, Error> {
        self.0.transact(|tx| search_at(tx, caller, query, limit))
    }
}

pub(crate) fn search_at(
    tx: &dyn Tx,
    caller: Caller,
    query: &Search,
    limit: usize,
) -> Result<Vec<Hit>, Error> {
    can_read(tx, caller)?;
    if !(1..=100).contains(&limit)
        || query.signal.as_ref().is_some_and(|s| !s.valid())
        || query.text.len() > 2048
        || query.cause.as_ref().is_some_and(|s| !clean(&[s]))
        || query.affected.iter().any(|s| !clean(&[s]))
    {
        return Err(Error::InvalidData);
    }
    let links = graph(tx)?;
    let mut result = vec![];
    for (_, d) in rows::<Dossier>(tx, "defects")? {
        if let Some(hit) = query.evaluate(&d, &links)? {
            result.push(hit)
        }
    }
    result.sort_by_key(|h| {
        (
            h.reasons.first().copied(),
            Reverse(h.reasons.len()),
            h.at.id,
        )
    });
    result.truncate(limit);
    Ok(result)
}
