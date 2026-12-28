//! Durable synthetic observations. These records grant no merge or dispatch authority.
use super::{Entry, load as reports, repair};
use crate::batch::is_digest;
use crate::batch::remote::{Binding, Event, MAX_DELIVERIES, check_merge_parents, fold};
use crate::bootstrap::{Error, Office, R, Tx};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub(in crate::bootstrap) const KEY: &str = "batch_pr_observations_v1";
const BUCKET: &str = "batch_pr_observations";
const MAX_BINDINGS: usize = 128;
type Cards = BTreeMap<String, Vec<Value>>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Frozen {
    id: String,
    report_sha256: String,
    binding: String,
    pr: Binding,
    reason: String,
    events: Vec<Event>,
}

impl Frozen {
    fn card(&self, office: &Office, entries: &repair::Entries<'_>) -> R<Value> {
        let report = &entries.get(&self.id).ok_or("请先登记完整批次报告")?.report;
        let change = self.pr.passed_change(&self.id, report)?;
        let report_sha256 = repair::fingerprint(report).map_err(|_| "无法核对报告摘要")?;
        if self.report_sha256 != report_sha256
            || self.binding != self.pr.digest(&self.id, &report_sha256)
            || !repair::valid_reason(&self.reason)
            || self.reason.trim() != self.reason
            || change
                .jobs
                .iter()
                .any(|id| !office.items.iter().any(|job| job.id == *id))
        {
            return Err("请核对原报告摘要、工单和脱敏绑定依据".into());
        }
        for event in &self.events {
            self.pr
                .check_event(&report.batch.base, &change.head, event)?;
        }
        let facts = fold(&self.events)?;
        let state = if self.events.is_empty() {
            "bound"
        } else {
            facts.state()
        };
        Ok(json!({
            "synthetic":true,"id":self.id,"binding":self.binding,"repo_id":self.pr.repo_id,
            "local_pr":self.pr.local_pr,"remote_pr":self.pr.remote_pr,"target_ref":self.pr.target_ref,
            "jobs":change.jobs,"opened":facts.opened,"merged":facts.merged,
            "unique":facts.unique,"state":state,"deliveries":self.events.len()
        }))
    }
}

fn load(tx: &dyn Tx) -> Result<Vec<Frozen>, Error> {
    let marker = tx.get("office", KEY)?;
    let stored = tx.scan(BUCKET, None, MAX_BINDINGS + 1)?;
    if marker.is_none() && stored.is_empty() {
        return Ok(vec![]);
    }
    if marker.as_deref() != Some(b"1") || stored.is_empty() || stored.len() > MAX_BINDINGS {
        return Err(Error::InvalidData);
    }
    let mut rows = Vec::with_capacity(stored.len());
    for (key, raw) in stored {
        let row: Frozen = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
        if row.binding != key || serde_json::to_vec(&row).map_err(|_| Error::InvalidData)? != raw {
            return Err(Error::InvalidData);
        }
        rows.push(row);
    }
    rows.sort_by(|a, b| (&a.id, a.pr.local_pr).cmp(&(&b.id, b.pr.local_pr)));
    Ok(rows)
}

fn save(tx: &mut dyn Tx, row: &Frozen) -> Result<(), Error> {
    if tx.get("office", KEY)?.is_none() {
        tx.put("office", KEY, b"1".to_vec())?;
    }
    tx.put(
        BUCKET,
        &row.binding,
        serde_json::to_vec(row).map_err(|_| Error::InvalidData)?,
    )
}

fn checked(
    rows: &[Frozen],
    office: &Office,
    entries: &repair::Entries<'_>,
) -> Result<Cards, Error> {
    let mut cards = Cards::new();
    let mut local = BTreeSet::new();
    let mut remote = BTreeSet::new();
    let mut digests = BTreeSet::new();
    let mut deliveries = BTreeSet::new();
    for row in rows {
        if !local.insert((&row.id, row.pr.local_pr))
            || !remote.insert((row.pr.repo_id, row.pr.remote_pr))
            || !digests.insert(&row.binding)
            || row.events.len() > MAX_DELIVERIES
            || row
                .events
                .iter()
                .any(|event| !deliveries.insert((row.pr.repo_id, event.delivery)))
        {
            return Err(Error::InvalidData);
        }
        let card = row.card(office, entries).map_err(|_| Error::InvalidData)?;
        cards.entry(row.id.clone()).or_default().push(card);
    }
    check_merge_parents(rows.iter().flat_map(|row| &row.events)).map_err(|_| Error::InvalidData)?;
    Ok(cards)
}

pub(super) fn projections(tx: &dyn Tx, office: &Office, entries: &[Entry]) -> Result<Cards, Error> {
    let rows = load(tx)?;
    if rows.is_empty() {
        return Ok(Cards::new());
    }
    checked(&rows, office, &repair::index(entries)?)
}

pub(in crate::bootstrap) fn preflight(tx: &dyn Tx) -> Result<(), Error> {
    let rows = load(tx)?;
    if !rows.is_empty() {
        checked(&rows, &Office::get(tx)?, &repair::index(&reports(tx)?)?)?;
    }
    Ok(())
}

fn unchanged(result: R<Value>) -> Result<R<Value>, Error> {
    let mut value = result.map_err(|_| Error::InvalidData)?;
    value["unchanged"] = json!(true);
    Ok(Ok(value))
}

pub(super) fn bind(
    tx: &mut dyn Tx,
    office: &Office,
    id: String,
    report_sha256: String,
    pr: Binding,
    reason: &str,
) -> Result<R<Value>, Error> {
    if !is_digest(&id, 64) || !is_digest(&report_sha256, 64) || !repair::valid_reason(reason) {
        return Ok(Err("请提供原批次、完整报告摘要和脱敏绑定依据".into()));
    }
    let entries = reports(tx)?;
    let entries = repair::index(&entries)?;
    let rows = load(tx)?;
    checked(&rows, office, &entries)?;
    let frozen = Frozen {
        binding: pr.digest(&id, &report_sha256),
        id,
        report_sha256,
        pr,
        reason: reason.trim().into(),
        events: vec![],
    };
    let result = match frozen.card(office, &entries) {
        Ok(result) => result,
        Err(error) => return Ok(Err(error)),
    };
    if let Some(old) = rows.iter().find(|row| {
        (row.id == frozen.id && row.pr.local_pr == frozen.pr.local_pr)
            || (row.pr.repo_id == frozen.pr.repo_id && row.pr.remote_pr == frozen.pr.remote_pr)
            || row.binding == frozen.binding
    }) {
        if old.id == frozen.id
            && old.report_sha256 == frozen.report_sha256
            && old.pr == frozen.pr
            && old.reason == frozen.reason
        {
            return unchanged(old.card(office, &entries));
        }
        return Ok(Err("本地或远端 PR 已绑定，不能覆盖原记录".into()));
    }
    if rows.len() == MAX_BINDINGS {
        return Ok(Err("合成 PR 绑定已达上限".into()));
    }
    save(tx, &frozen)?;
    Ok(Ok(result))
}

pub(super) fn observe(
    tx: &mut dyn Tx,
    office: &Office,
    binding: &str,
    event: Event,
) -> Result<R<Value>, Error> {
    if !is_digest(binding, 64) {
        return Ok(Err("请使用冻结的 PR 绑定摘要".into()));
    }
    let entries = reports(tx)?;
    let entries = repair::index(&entries)?;
    let mut rows = load(tx)?;
    checked(&rows, office, &entries)?;
    let Some(index) = rows.iter().position(|row| row.binding == binding) else {
        return Ok(Err("请先独立冻结原 PR 绑定".into()));
    };
    let repo = rows[index].pr.repo_id;
    for row in rows.iter().filter(|row| row.pr.repo_id == repo) {
        if let Some(previous) = row
            .events
            .iter()
            .find(|item| item.delivery == event.delivery)
        {
            if row.binding == binding && previous == &event {
                return unchanged(row.card(office, &entries));
            }
            return Ok(Err("同一仓库的投递号已有不同内容".into()));
        }
    }
    if let Err(error) = check_merge_parents(
        rows.iter()
            .flat_map(|row| &row.events)
            .chain(std::iter::once(&event)),
    ) {
        return Ok(Err(error.into()));
    }
    let row = &mut rows[index];
    if row.events.len() == MAX_DELIVERIES {
        return Ok(Err("当前绑定的不同投递已达上限".into()));
    }
    row.events.push(event);
    let result = match row.card(office, &entries) {
        Ok(result) => result,
        Err(error) => return Ok(Err(error)),
    };
    save(tx, row)?;
    Ok(Ok(result))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{Batch, Change, Observation, Report, integrate, remote::observe_local};
    use crate::bootstrap::Job;
    use workflow_application::Ledger;
    use workflow_store::MemoryLedger;

    fn command(db: &MemoryLedger, body: Value) -> R<Value> {
        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            let result = super::super::apply(tx, &mut office, &body)?;
            if result.as_ref().is_ok_and(|row| row["unchanged"] != true) {
                office.put(tx)?;
            }
            Ok(result)
        })
        .unwrap()
    }

    fn fixture() -> (MemoryLedger, Report) {
        let db = MemoryLedger::default();
        db.transact(|tx| {
            Office {
                items: (1..=2)
                    .map(|id| Job {
                        id,
                        group: id,
                        ..Job::default()
                    })
                    .collect(),
                ..Office::default()
            }
            .put(tx)
        })
        .unwrap();
        let batch = Batch {
            base: "a".repeat(40),
            changes: (1..=2)
                .map(|pr| Change {
                    pr,
                    jobs: vec![pr],
                    head: format!("{pr:040x}"),
                    needs: vec![],
                })
                .collect(),
        };
        let report = integrate(&batch, &"f".repeat(64), |prs| {
            Ok(Observation {
                prs: prs.to_vec(),
                outcome: "passed".into(),
                commit: Some(if prs.is_empty() {
                    batch.base.clone()
                } else {
                    "b".repeat(40)
                }),
                proof: "c".repeat(64),
            })
        })
        .unwrap();
        command(
            &db,
            json!({"op":"record","id":report.id(),"report":report,"reason":"synthetic batch"}),
        )
        .unwrap();
        (db, report)
    }

    fn freeze(report: &Report, local: u64, remote: u64) -> Value {
        json!({
            "op":"bind_pr","id":report.id(),"report_sha256":repair::fingerprint(report).unwrap(),
            "binding":{"repo_id":7,"target_ref":"refs/heads/main","local_pr":local,"remote_pr":remote},
            "reason":"synthetic observation"
        })
    }

    fn reception(report: &Report, bound: &Value, delivery: u64, merge: Option<String>) -> Value {
        let pr = bound["local_pr"].as_u64().unwrap();
        let base = &report.batch.base;
        let head = &report
            .batch
            .changes
            .iter()
            .find(|item| item.pr == pr)
            .unwrap()
            .head;
        let parents = if merge.is_some() {
            vec![base, head]
        } else {
            vec![]
        };
        json!({
            "op":"observe_pr","binding":bound["binding"],
            "event":{"delivery":delivery,"repo_id":bound["repo_id"],"target_ref":bound["target_ref"],
                "remote_pr":bound["remote_pr"],"base":base,"head":head,"merge":merge,"merge_parents":parents}
        })
    }

    #[test]
    fn binds_and_folds_scoped_deliveries_across_transactions() {
        let (db, report) = fixture();
        let mut wrong_report = freeze(&report, 1, 10);
        wrong_report["report_sha256"] = json!("d".repeat(64));
        assert!(command(&db, wrong_report).is_err());
        let request = freeze(&report, 1, 10);
        let first = command(&db, request.clone()).unwrap();
        assert_eq!(first["state"], "bound");
        assert_eq!(first["deliveries"], 0);
        assert_eq!(command(&db, request.clone()).unwrap()["unchanged"], true);
        assert!(command(&db, freeze(&report, 1, 11)).is_err());
        assert!(command(&db, freeze(&report, 2, 10)).is_err());
        let second = command(&db, freeze(&report, 2, 11)).unwrap();

        let merged_event = reception(&report, &first, 101, Some("d".repeat(40)));
        let pending = command(&db, merged_event.clone()).unwrap();
        assert_eq!(pending["state"], "awaiting_open");
        assert_eq!(pending["unique"], 1);
        assert_eq!(pending["merged"], "d".repeat(40));
        assert!(command(&db, reception(&report, &second, 101, None)).is_err());
        assert!(command(&db, reception(&report, &first, 101, None)).is_err());
        assert_eq!(
            command(&db, merged_event.clone()).unwrap()["unchanged"],
            true
        );

        let opened = reception(&report, &first, 102, None);
        let with_both = command(&db, opened.clone()).unwrap();
        assert_eq!(with_both["state"], "merged");
        assert_eq!(with_both["unique"], 2);
        assert_eq!(with_both["deliveries"], 2);
        assert!(command(&db, reception(&report, &first, 103, Some("e".repeat(40)))).is_err());
        let again = command(&db, reception(&report, &first, 103, None)).unwrap();
        assert_eq!(again["unique"], 2);
        assert_eq!(again["deliveries"], 3);
        assert!(again.get("event").is_none());
        assert!(again.get("reason").is_none());

        let line = json!({"id":report.id(),"report":report,"binding":request["binding"],
                          "events":[merged_event["event"],opened["event"]]})
        .to_string();
        assert_eq!(observe_local(&line).unwrap()["binding"], again["binding"]);
        db.transact(|tx| {
            preflight(tx)?;
            let office = Office::get(tx)?;
            let card = super::super::view(tx, &office)?;
            assert_eq!(card[0]["pr_observations"], json!([again, second]));
            let raw = serde_json::from_slice::<Value>(&tx.get("office", "v1")?.unwrap()).unwrap();
            assert!(
                raw["reader_features"]["features"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("batch-pr-observations-v1"))
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn validates_limited_wire_and_rejects_corrupt_observations_on_reread() {
        let (db, report) = fixture();
        let body = freeze(&report, 1, 10);
        let line = json!({"body":body}).to_string();
        assert!(super::super::check_call(line.as_bytes(), &body, false).is_err());
        assert!(super::super::check_call(line.as_bytes(), &body, true).is_ok());
        let duplicate = line.replace(r#""repo_id":7"#, r#""repo_id":7,"repo_id":7"#);
        assert!(super::super::check_call(duplicate.as_bytes(), &body, true).is_err());
        let before = command(&db, body).unwrap();
        let mut missing = reception(&report, &before, 1, None);
        missing["event"].as_object_mut().unwrap().remove("merge");
        let line = json!({"body":missing}).to_string();
        assert!(super::super::check_call(line.as_bytes(), &missing, true).is_err());
        let observed = command(&db, reception(&report, &before, 1, None)).unwrap();
        assert_eq!(observed["state"], "opened");
        db.transact(|tx| {
            let mut rows = load(tx)?;
            rows[0].events[0] = serde_json::from_value(json!({
                "delivery":1,"repo_id":7,"target_ref":"refs/heads/main","remote_pr":10,
                "base":"e".repeat(40),"head":report.batch.changes[0].head,"merge":null,"merge_parents":[]
            }))
            .unwrap();
            save(tx, &rows[0])
        })
        .unwrap();
        assert!(matches!(
            db.transact(|tx| preflight(tx)),
            Err(Error::InvalidData)
        ));
    }

    #[test]
    fn one_repository_cannot_claim_inconsistent_parents_for_the_same_merge() {
        let (db, report) = fixture();
        let first = command(&db, freeze(&report, 1, 10)).unwrap();
        let second = command(&db, freeze(&report, 2, 11)).unwrap();
        let merge = "d".repeat(40);
        let original = command(&db, reception(&report, &first, 1, Some(merge.clone()))).unwrap();
        assert_eq!(original["unique"], 1);
        let repeated = command(&db, reception(&report, &first, 2, Some(merge.clone()))).unwrap();
        assert_eq!(repeated["unique"], 1);
        assert_eq!(repeated["deliveries"], 2);
        let conflict = reception(&report, &second, 3, Some(merge));
        assert!(
            command(&db, conflict.clone())
                .unwrap_err()
                .contains("不同父序")
        );
        db.transact(|tx| {
            preflight(tx)?;
            let mut rows = load(tx)?;
            assert_eq!(rows[0].events.len(), 2);
            assert!(rows[1].events.is_empty());
            rows[1]
                .events
                .push(serde_json::from_value(conflict["event"].clone()).unwrap());
            save(tx, &rows[1])
        })
        .unwrap();
        assert!(matches!(
            db.transact(|tx| preflight(tx)),
            Err(Error::InvalidData)
        ));
    }
}
