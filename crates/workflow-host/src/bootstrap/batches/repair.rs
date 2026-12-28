//! Link already imported reports as evidence on the original fault.
use super::{Entry, REPAIR_KEY, Report, load};
use crate::batch::{Change, is_digest};
use crate::bootstrap::{Error, Office, R, Tx, now, team};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

pub(super) mod plan;
pub(super) mod replay;

pub(super) type Entries<'a> = BTreeMap<String, &'a Entry>;
const LINK_SOURCE: &str = "controller_linked_evidence";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Link {
    old: String,
    next: String,
    issue: u64,
    reason: String,
    at: u64,
    old_sha256: String,
    next_sha256: String,
}

pub(super) fn valid_reason(reason: &str) -> bool {
    let folded = reason.to_ascii_lowercase();
    !reason.trim().is_empty()
        && reason.chars().count() <= 300
        && !reason.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && !team::filter::sensitive(reason)
        && !["\\\\", "file://"]
            .iter()
            .any(|prefix| folded.contains(prefix))
        && !folded.match_indices('/').any(|(offset, _)| {
            folded[offset + 1..]
                .split_once('/')
                .is_some_and(|(name, _)| matches!(name, "home" | "users" | "root"))
        })
        && !reason.as_bytes().windows(3).enumerate().any(|(i, b)| {
            b[0].is_ascii_alphabetic()
                && b[1] == b':'
                && matches!(b[2], b'/' | b'\\')
                && (i == 0 || !reason.as_bytes()[i - 1].is_ascii_alphanumeric())
        })
}

pub(super) fn index(entries: &[Entry]) -> Result<Entries<'_>, Error> {
    let mut indexed = BTreeMap::new();
    for entry in entries {
        if indexed.insert(entry.report.id(), entry).is_some() {
            return Err(Error::InvalidData);
        }
    }
    Ok(indexed)
}

fn check_source(s: &Office, entries: &Entries<'_>, old: &Entry, old_id: &str, issue: u64) -> R<()> {
    let origin = format!("批量集成 · {old_id}");
    let mut source = s
        .items
        .iter()
        .filter(|job| job.id == issue || job.origin == origin);
    if issue == 0
        || old.issue != Some(issue)
        || !source
            .next()
            .is_some_and(|job| job.id == issue && job.group == issue && job.origin == origin)
        || source.next().is_some()
        || entries
            .values()
            .filter(|entry| entry.issue == Some(issue))
            .count()
            != 1
    {
        return Err("故障原号或来源不唯一，须核对原批次故障工单".into());
    }
    Ok(())
}

fn check_jobs(s: &Office, report: &Report) -> R<()> {
    for id in report.batch.changes.iter().flat_map(|change| &change.jobs) {
        let mut matches = s.items.iter().filter(|job| job.id == *id);
        if matches.next().is_none() {
            return Err("批次关联工单不存在".into());
        }
        if matches.next().is_some() {
            return Err("批次关联工单号不唯一".into());
        }
    }
    Ok(())
}

fn resolve<'a>(
    s: &Office,
    entries: &Entries<'a>,
    old_id: &str,
    next_id: &str,
    issue: u64,
) -> R<(&'a Entry, &'a Entry)> {
    let (Some(&old), Some(&next)) = (entries.get(old_id), entries.get(next_id)) else {
        return Err("请先登记原批次和修订批次的报告".into());
    };
    check_source(s, entries, old, old_id, issue)?;
    if next.issue.is_some() {
        return Err("故障原号或来源不唯一，须核对原批次故障工单".into());
    }
    check_jobs(s, &old.report)?;
    check_jobs(s, &next.report)?;
    validate_repair(&old.report, &next.report)
        .map_err(|reason| format!("修订批次与原故障证据不一致（{reason}）"))?;
    let tip = next.report.tip.as_deref().ok_or("修订批次缺少最终候选")?;
    if tip == old.report.batch.base.as_str()
        || old.report.tip.as_deref() == Some(tip)
        || old
            .report
            .batch
            .changes
            .iter()
            .chain(&next.report.batch.changes)
            .any(|change| change.head == tip)
        || old
            .report
            .attempts
            .iter()
            .any(|attempt| attempt.commit.as_deref() == Some(tip))
    {
        return Err("修订批次最终候选复用了原基线、通过候选、PR 头或原批已测提交".into());
    }
    Ok((old, next))
}

pub(super) fn fingerprint(report: &Report) -> Result<String, Error> {
    let bytes = serde_json::to_vec(report).map_err(|_| Error::InvalidData)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn excluded_changes(report: &Report) -> impl Iterator<Item = &Change> {
    report
        .batch
        .changes
        .iter()
        .filter(|change| report.excluded.contains(&change.pr))
}

fn retry_needs<'a>(change: &'a Change, passed: &'a BTreeSet<u64>) -> impl Iterator<Item = &'a u64> {
    change.needs.iter().filter(|&pr| !passed.contains(pr))
}

fn job_scopes(report: &Report) -> (BTreeSet<u64>, BTreeSet<u64>) {
    let affected = report.affected();
    let dependency_only = excluded_changes(report)
        .flat_map(|change| change.jobs.iter().copied())
        .filter(|job| !affected.contains(job))
        .collect();
    (affected, dependency_only)
}

fn project(link: &Link, old: &Report) -> Value {
    let (affected, dependency_only) = job_scopes(old);
    json!({"old":link.old,"next":link.next,"issue":link.issue,"reason":link.reason,"at":link.at,
        "source":LINK_SOURCE,"affected":affected,"dependency_only":dependency_only})
}

fn read_links(tx: &dyn Tx) -> Result<Vec<Link>, Error> {
    let Some(raw) = tx.get("office", REPAIR_KEY)? else {
        return Ok(vec![]);
    };
    let links: Vec<Link> = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
    if links.is_empty() {
        return Err(Error::InvalidData);
    }
    Ok(links)
}

fn checked(
    s: &Office,
    entries: &Entries<'_>,
    links: &[Link],
) -> Result<BTreeMap<String, Value>, Error> {
    let mut projected = BTreeMap::new();
    let mut issues = BTreeSet::new();
    for link in links {
        let (old, next) = resolve(s, entries, &link.old, &link.next, link.issue)
            .map_err(|_| Error::InvalidData)?;
        if !issues.insert(link.issue)
            || !valid_reason(&link.reason)
            || link.old_sha256 != fingerprint(&old.report)?
            || link.next_sha256 != fingerprint(&next.report)?
        {
            return Err(Error::InvalidData);
        }
        let value = project(link, &old.report);
        if projected.insert(link.old.clone(), value.clone()).is_some()
            || projected.insert(link.next.clone(), value).is_some()
        {
            return Err(Error::InvalidData);
        }
    }
    Ok(projected)
}

pub(super) fn projections(
    tx: &dyn Tx,
    s: &Office,
    entries: &[Entry],
) -> Result<BTreeMap<String, Value>, Error> {
    let links = read_links(tx)?;
    if links.is_empty() {
        return Ok(BTreeMap::new());
    }
    checked(s, &index(entries)?, &links)
}

pub(super) fn apply(
    tx: &mut dyn Tx,
    s: &Office,
    old_id: &str,
    next_id: &str,
    issue: u64,
    reason: &str,
) -> Result<R<Value>, Error> {
    if issue == 0
        || old_id == next_id
        || !is_digest(old_id, 64)
        || !is_digest(next_id, 64)
        || !valid_reason(reason)
    {
        return Ok(Err("请提供两份不同批次、故障原号及脱敏复核说明".into()));
    }
    let reason = reason.trim();
    let entries = load(tx)?;
    let entries = index(&entries)?;
    let mut links = read_links(tx)?;
    let projected = checked(s, &entries, &links)?;
    if let Some(link) = links
        .iter()
        .find(|link| link.old == old_id || link.next == next_id || link.issue == issue)
    {
        return Ok(
            if link.old == old_id
                && link.next == next_id
                && link.issue == issue
                && link.reason == reason
            {
                let mut original = projected.get(old_id).ok_or(Error::InvalidData)?.clone();
                original["unchanged"] = json!(true);
                Ok(original)
            } else {
                Err("原故障或修订批次已有不同关联，请核对原记录".into())
            },
        );
    }
    let (old, next) = match resolve(s, &entries, old_id, next_id, issue) {
        Ok(reports) => reports,
        Err(reason) => return Ok(Err(reason)),
    };
    let link = Link {
        old: old_id.into(),
        next: next_id.into(),
        issue,
        reason: reason.into(),
        at: now(),
        old_sha256: fingerprint(&old.report)?,
        next_sha256: fingerprint(&next.report)?,
    };
    let result = project(&link, &old.report);
    links.push(link);
    tx.put(
        "office",
        REPAIR_KEY,
        serde_json::to_vec(&links).map_err(|_| Error::InvalidData)?,
    )?;
    Ok(Ok(result))
}

pub(super) fn validate_repair(old: &Report, next: &Report) -> Result<(), &'static str> {
    old.validate()?;
    next.validate()?;

    if old.diagnosis.is_empty() || old.excluded.is_empty() {
        return Err("old report lacks failures or exclusions");
    }
    if !next.diagnosis.is_empty() || !next.excluded.is_empty() {
        return Err("new report has failures or exclusions");
    }
    if old.suite != next.suite {
        return Err("suite mismatch");
    }
    if old.tip.as_deref() != Some(next.batch.base.as_str()) {
        return Err("base does not match old tip");
    }
    if next.batch.changes.is_empty() {
        return Err("empty repair batch");
    }

    let passed: BTreeSet<_> = old.passed.iter().copied().collect();
    let mut heads: BTreeSet<_> = old
        .batch
        .changes
        .iter()
        .map(|change| change.head.as_str())
        .collect();
    heads.insert(old.batch.base.as_str());
    heads.insert(next.batch.base.as_str());

    let mut repaired = next.batch.changes.iter();
    for previous in excluded_changes(old) {
        let current = repaired.next().ok_or("missing repair change")?;
        if previous.pr != current.pr {
            return Err("repair PR mismatch");
        }
        if previous.jobs != current.jobs {
            return Err("repair jobs mismatch");
        }
        if !retry_needs(previous, &passed).eq(current.needs.iter()) {
            return Err("repair dependencies mismatch");
        }
        if !heads.insert(current.head.as_str()) {
            return Err("repair head is reused");
        }
    }
    if repaired.next().is_some() {
        return Err("extra repair change");
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{Batch, Change, Observation, integrate};
    use crate::bootstrap::Job;

    fn report(batch: &Batch, failing: &[u64]) -> Report {
        let suite = "f".repeat(64);
        let report = integrate(batch, &suite, |prs| {
            let proof = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&(&batch.base, prs)).unwrap())
            );
            let failed = prs.iter().any(|pr| failing.contains(pr));
            Ok(Observation {
                prs: prs.to_vec(),
                commit: Some(if prs.is_empty() {
                    batch.base.clone()
                } else {
                    proof[..40].into()
                }),
                outcome: if failed { "regression" } else { "passed" }.into(),
                proof,
            })
        })
        .unwrap();
        report.validate().unwrap();
        report
    }

    fn fixture() -> (Report, Report) {
        let batch = Batch {
            base: "a".repeat(40),
            changes: (1..=3)
                .map(|pr| Change {
                    pr,
                    jobs: vec![pr],
                    head: format!("{pr:040x}"),
                    needs: if pr == 1 { vec![] } else { vec![1] },
                })
                .collect(),
        };
        let old = report(&batch, &[2, 3]);
        assert_eq!(old.passed, [1]);
        assert_eq!(old.excluded, [2, 3]);
        let next = report(
            &Batch {
                base: old.tip.clone().unwrap(),
                changes: batch.changes[1..]
                    .iter()
                    .map(|change| Change {
                        head: format!("{:040x}", 10 + change.pr),
                        needs: vec![],
                        ..change.clone()
                    })
                    .collect(),
            },
            &[],
        );
        (old, next)
    }

    fn resolve_fixture(old: &Report, next: &Report) -> R<()> {
        let (old_id, next_id) = (old.id(), next.id());
        let issue = 9;
        let mut office = Office {
            items: (1..=4)
                .map(|id| Job {
                    id,
                    group: id,
                    ..Job::default()
                })
                .collect(),
            ..Office::default()
        };
        office.items.push(Job {
            id: issue,
            group: issue,
            origin: format!("批量集成 · {old_id}"),
            ..Job::default()
        });
        let entries = [
            Entry {
                report: old.clone(),
                reason: "原批".into(),
                issue: Some(issue),
                at: 1,
            },
            Entry {
                report: next.clone(),
                reason: "修订批".into(),
                issue: None,
                at: 2,
            },
        ];
        resolve(&office, &index(&entries).unwrap(), &old_id, &next_id, issue).map(|_| ())
    }

    #[test]
    fn refuses_reused_repair_tip_even_when_the_report_still_validates() {
        let (old, next) = fixture();
        assert_eq!(resolve_fixture(&old, &next), Ok(()));
        assert_eq!(old.tip.as_deref(), Some(next.batch.base.as_str()));
        let unavailable = std::iter::once(&old.batch.base)
            .chain(old.tip.iter())
            .chain(
                old.batch
                    .changes
                    .iter()
                    .chain(&next.batch.changes)
                    .map(|change| &change.head),
            )
            .chain(
                old.attempts
                    .iter()
                    .filter_map(|attempt| attempt.commit.as_ref()),
            );
        for tip in unavailable {
            let mut forged = next.clone();
            forged.tip = Some(tip.clone());
            forged.attempts.last_mut().unwrap().commit = forged.tip.clone();
            assert_eq!(forged.id(), next.id());
            assert_eq!(forged.validate(), Ok(()));
            assert_eq!(validate_repair(&old, &forged), Ok(()));
            assert!(
                resolve_fixture(&old, &forged)
                    .unwrap_err()
                    .contains("最终候选复用")
            );
        }
    }

    #[test]
    fn refuses_individually_valid_reports_with_a_different_repair_scope() {
        let (old, next) = fixture();
        let mut wrong_jobs = next.batch.clone();
        wrong_jobs.changes[0].jobs = vec![4];
        let mut old_head = next.batch.clone();
        old_head.changes[0].head = old.batch.changes[1].head.clone();
        let mut wrong_base = next.batch.clone();
        wrong_base.base = old.batch.base.clone();
        let mut wrong_order = next.batch.clone();
        wrong_order.changes.swap(0, 1);

        for (batch, reason) in [
            (wrong_jobs, "repair jobs mismatch"),
            (old_head, "repair head is reused"),
            (wrong_base, "base does not match old tip"),
            (wrong_order, "repair PR mismatch"),
        ] {
            let substituted = report(&batch, &[]);
            assert!(
                resolve_fixture(&old, &substituted)
                    .unwrap_err()
                    .contains(reason)
            );
        }
    }
}
