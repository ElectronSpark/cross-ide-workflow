//! Integration reports are observations. They never grant a merge or a provider budget.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
mod binding;
pub mod isolate;
pub mod links;
pub mod plan;
pub mod remote;
pub mod verdict;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Change {
    pub pr: u64,
    pub jobs: Vec<u64>,
    pub head: String,
    #[serde(default)]
    pub needs: Vec<u64>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Batch {
    pub base: String,
    pub changes: Vec<Change>,
}
impl Batch {
    pub fn validate(&self) -> Result<(), &'static str> {
        let mut rows = Vec::new();
        let mut seen = BTreeSet::new();
        for item in &self.changes {
            if item.jobs.is_empty()
                || item.needs.iter().any(|p| !seen.contains(p))
                || item.needs.iter().collect::<BTreeSet<_>>().len() != item.needs.len()
                || !seen.insert(item.pr)
            {
                return Err("invalid or out-of-order dependency");
            }
            for job in &item.jobs {
                rows.push((*job, item.pr, self.base.clone(), item.head.clone()));
            }
        }
        links::validate_links(&rows, &self.base)
    }
    pub fn ids(&self) -> Vec<u64> {
        self.changes.iter().map(|i| i.pr).collect()
    }
    pub fn split(&self, bad: &[u64]) -> Result<(Vec<u64>, Vec<u64>), &'static str> {
        let edges = self
            .changes
            .iter()
            .flat_map(|i| i.needs.iter().map(move |d| (i.pr, *d)))
            .collect::<Vec<_>>();
        plan::retry_plan(&self.ids(), &edges, bad)
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Observation {
    pub prs: Vec<u64>,
    pub outcome: String,
    pub commit: Option<String>,
    pub proof: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub batch: Batch,
    pub suite: String,
    pub attempts: Vec<Observation>,
    pub diagnosis: Vec<Vec<u64>>,
    pub passed: Vec<u64>,
    pub excluded: Vec<u64>,
    pub tip: Option<String>,
}
fn hash<T: Serialize>(v: &T) -> String {
    format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(v).expect("serializable report"))
    )
}

pub fn is_digest(x: &str, len: usize) -> bool {
    x.len() == len
        && x.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        && x.bytes().any(|b| b != b'0')
}

impl Report {
    pub fn id(&self) -> String {
        hash(&(&self.batch, &self.suite))
    }
    pub fn affected(&self) -> BTreeSet<u64> {
        let bad = self.diagnosis.iter().flatten().collect::<BTreeSet<_>>();
        self.batch
            .changes
            .iter()
            .filter(|c| bad.contains(&c.pr))
            .flat_map(|c| c.jobs.iter().copied())
            .collect()
    }
    pub fn validate(&self) -> Result<(), &'static str> {
        self.batch.validate()?;
        if !is_digest(&self.suite, 64)
            || !binding::bound(
                &self.batch.base,
                self.tip.as_deref(),
                self.attempts.first().and_then(|a| a.commit.as_deref()),
                self.attempts.last().and_then(|a| a.commit.as_deref()),
            )
            || self.attempts.len() > 128
            || self.attempts.iter().any(|a| {
                !is_digest(&a.proof, 64)
                    || match a.outcome.as_str() {
                        "conflict" => a.commit.is_some(),
                        "passed" | "regression" => !a
                            .commit
                            .as_ref()
                            .is_some_and(|c| is_digest(c, self.batch.base.len())),
                        _ => true,
                    }
            })
        {
            return Err("missing test evidence");
        }
        // Replay the deterministic selection, including every confirming probe.
        let mut it = self.attempts.iter();
        let expected = integrate(&self.batch, &self.suite, |ids| {
            let r = it.next().ok_or("missing attempt")?;
            if ids != r.prs {
                return Err("wrong subset");
            }
            Ok(r.clone())
        })?;
        if &expected != self || it.next().is_some() {
            return Err("inconsistent report");
        }
        Ok(())
    }
}

pub fn integrate<F>(batch: &Batch, suite: &str, mut run: F) -> Result<Report, &'static str>
where
    F: FnMut(&[u64]) -> Result<Observation, &'static str>,
{
    batch.validate()?;
    let mut attempts = Vec::new();
    let mut current = batch.ids();
    let mut culprits = Vec::new();
    let mut diagnosis = Vec::new();
    let mut excluded = Vec::new();
    let mut memo = BTreeMap::new();
    {
        let mut probe = |input: &[u64]| -> Result<bool, &'static str> {
            // Include dependencies in tests without attributing the failure to them.
            let mut closed = input.to_vec();
            for c in batch.changes.iter().rev() {
                if closed.contains(&c.pr) {
                    closed.extend(c.needs.iter().copied())
                }
            }
            let ordered = batch
                .ids()
                .into_iter()
                .filter(|x| closed.contains(x))
                .collect::<Vec<_>>();
            let ids = ordered.as_slice();
            if let Some(value) = memo.get(ids) {
                return Ok(*value);
            }
            if attempts.len() >= 128 {
                return Err("probe limit");
            }
            let result = run(ids)?;
            if result.prs != ids
                || !matches!(
                    result.outcome.as_str(),
                    "conflict" | "regression" | "passed"
                )
            {
                return Err("environment or invalid result");
            }
            let ok = result.outcome == "passed";
            memo.insert(ids.to_vec(), ok);
            attempts.push(result);
            Ok(ok)
        };
        if !probe(&[])? {
            return Err("baseline not green");
        }
        while !probe(&current)? {
            // Try omitting later changes first. A broken parent must not implicate its children.
            let reverse = current.iter().copied().rev().collect::<Vec<_>>();
            let mut bad = isolate::isolate(&reverse, 256, &mut probe)?;
            bad.reverse();
            if bad.is_empty() {
                return Err("no responsible changes");
            }
            culprits.extend_from_slice(&bad);
            diagnosis.push(bad);
            (current, excluded) = batch.split(&culprits)?;
        }
    }
    for group in &diagnosis {
        let mut ids: BTreeSet<_> = group.iter().copied().collect();
        for c in batch.changes.iter().rev() {
            if ids.contains(&c.pr) {
                ids.extend(&c.needs)
            }
        }
        let ordered = batch
            .ids()
            .into_iter()
            .filter(|p| ids.contains(p))
            .collect::<Vec<_>>();
        let original = attempts
            .iter()
            .find(|a| a.prs == ordered)
            .ok_or("unobserved diagnosis")?;
        if attempts.len() >= 127 {
            return Err("probe limit");
        }
        let retry = run(&ordered)?;
        if retry.prs != ordered
            || retry.commit != original.commit
            || retry.outcome != original.outcome
            || retry.outcome == "passed"
        {
            return Err("unstable diagnosis");
        }
        attempts.push(retry);
    }
    if !diagnosis.is_empty() {
        let retry = run(&current)?;
        if retry.prs != current
            || retry.outcome != "passed"
            || retry.commit
                != attempts
                    .iter()
                    .find(|a| a.prs == current)
                    .and_then(|a| a.commit.clone())
            || attempts.len() >= 128
        {
            return Err("unstable retry");
        }
        attempts.push(retry);
    }
    let tip = attempts
        .iter()
        .rev()
        .find(|a| a.prs == current)
        .and_then(|a| a.commit.clone());
    Ok(Report {
        batch: batch.clone(),
        suite: suite.to_owned(),
        attempts,
        diagnosis,
        passed: current,
        excluded,
        tip,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn exercise(bad: &[u64]) -> Report {
        let b = Batch {
            base: "a".repeat(40),
            changes: (1..=5)
                .map(|i| Change {
                    pr: i,
                    jobs: vec![100 + i],
                    head: format!("{i:040x}"),
                    needs: match i {
                        2 | 3 => vec![i - 1],
                        _ => vec![],
                    },
                })
                .collect(),
        };
        let r = integrate(&b, &"b".repeat(64), |ids| {
            let fail = bad.iter().all(|i| ids.contains(i));
            Ok(Observation {
                prs: ids.to_vec(),
                commit: Some(if ids.is_empty() {
                    b.base.clone()
                } else {
                    hash(&ids)[..40].to_owned()
                }),
                outcome: if fail { "regression" } else { "passed" }.into(),
                proof: hash(&ids),
            })
        })
        .unwrap();
        r.validate().unwrap();
        r
    }
    #[test]
    fn distinguish_cause_from_dependency() {
        let r = exercise(&[2]);
        assert_eq!(r.affected(), [102].into());
        assert_eq!(r.passed, [1, 4, 5]);
        assert_eq!(r.excluded, [2, 3]);
        assert_eq!(exercise(&[1]).affected(), [101].into());
        assert_eq!(exercise(&[3, 4]).affected(), [103, 104].into());
    }
    #[test]
    fn binds_every_attempt() {
        let r = exercise(&[3, 4]);
        for n in 0..r.attempts.len() {
            let mut f = r.clone();
            f.attempts.remove(n);
            assert!(f.validate().is_err());
        }
        let mut f = r.clone();
        f.attempts[0].commit = f.tip.clone();
        assert!(f.validate().is_err());
        let mut f = r.clone();
        f.excluded.clear();
        assert!(f.validate().is_err());
        let mut f = r;
        f.tip = None;
        assert!(f.validate().is_err());
    }
    #[test]
    fn refuse_flaky_results() {
        let r = exercise(&[1]);
        let mut n = 0;
        assert!(
            integrate(&r.batch, &r.suite, |ids| {
                let mut a = r.attempts.iter().find(|a| a.prs == ids).unwrap().clone();
                if ids == [1] {
                    n += 1;
                    if n == 2 {
                        a.outcome = "passed".into()
                    }
                }
                Ok(a)
            })
            .is_err()
        );
        assert_eq!(n, 2);
    }
}
