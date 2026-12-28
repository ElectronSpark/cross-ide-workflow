//! Project a repair plan from the verified original report and fault record.
use super::{
    Error, LINK_SOURCE, Office, R, Tx, check_jobs, check_source, checked, excluded_changes,
    fingerprint, index, is_digest, job_scopes, load, read_links, retry_needs, team,
};
use crate::bootstrap::{Ledger, SqliteLedger, err};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    area: String,
    body: Plan,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    op: String,
    id: String,
    report_sha256: String,
    issue: u64,
}

fn parse(bytes: &[u8]) -> R<Plan> {
    team::filter::strict(bytes)?;
    let shape: Value = serde_json::from_slice(bytes).map_err(|_| "无效的修订清单查询")?;
    if !shape.is_object() || !shape["body"].is_object() {
        return Err("修订清单查询及条件必须为对象".into());
    }
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| "无效的修订清单查询")?;
    let plan = envelope.body;
    if envelope.area != "integration_query" || plan.op != "repair_plan" {
        return Err("无效的修订清单查询".into());
    }
    if plan.issue == 0 || !is_digest(&plan.id, 64) || !is_digest(&plan.report_sha256, 64) {
        return Err("请使用原批次、完整报告摘要及原故障号".into());
    }
    Ok(plan)
}

fn project(tx: &dyn Tx, plan: &Plan) -> Result<R<Value>, Error> {
    let office = Office::get(tx)?;
    let entries = load(tx)?;
    let entries = index(&entries)?;
    let Some(&old) = entries.get(&plan.id) else {
        return Ok(Err("原批次报告未登记".into()));
    };
    let report = &old.report;
    if fingerprint(report)? != plan.report_sha256
        || report.diagnosis.is_empty()
        || report.excluded.is_empty()
        || report.validate().is_err()
    {
        return Ok(Err("须核对原故障报告及完整摘要".into()));
    }
    if let Err(reason) = check_source(&office, &entries, old, &plan.id, plan.issue)
        .and_then(|()| check_jobs(&office, report))
    {
        return Ok(Err(reason));
    }
    let tip = report.tip.as_deref().ok_or(Error::InvalidData)?;
    let links = read_links(tx)?;
    checked(&office, &entries, &links)?;
    let linked = links
        .iter()
        .find(|link| link.old == plan.id)
        .map(|link| json!({"next":link.next,"source":LINK_SOURCE}));

    let (affected, dependency_only) = job_scopes(report);
    let passed = report.passed.iter().copied().collect::<BTreeSet<_>>();
    let reproduce = report
        .diagnosis
        .iter()
        .flatten()
        .copied()
        .collect::<BTreeSet<_>>();
    let changes = excluded_changes(report)
        .map(|change| {
            let role = if reproduce.contains(&change.pr) {
                "reproduce"
            } else {
                "wait_dependency"
            };
            let needs = retry_needs(change, &passed).copied().collect::<Vec<_>>();
            json!({"pr":change.pr,"head":change.head,"jobs":change.jobs,"needs":needs,"role":role})
        })
        .collect::<Vec<_>>();
    Ok(Ok(json!({
        "id":plan.id,"report_sha256":plan.report_sha256,"issue":plan.issue,"suite":report.suite,
        "tip":tip,"passed":report.passed,"diagnosis":report.diagnosis,"affected":affected,
        "dependency_only":dependency_only,"changes":changes,"linked":linked
    })))
}

pub(in crate::bootstrap) fn query(db: &SqliteLedger, bytes: &[u8]) -> R<Value> {
    let plan = parse(bytes)?;
    db.transact(|tx| project(tx, &plan)).map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{Batch, Change, Observation, Report, integrate};
    use crate::bootstrap::{Job, PROJECT, batches};
    use sha2::{Digest, Sha256};

    fn change(pr: u64, jobs: &[u64], needs: &[u64]) -> Change {
        Change {
            pr,
            jobs: jobs.to_vec(),
            head: format!("{pr:040x}"),
            needs: needs.to_vec(),
        }
    }

    fn report(batch: &Batch, combination: &[u64], conflict: bool) -> Report {
        integrate(batch, &"f".repeat(64), |subset| {
            let failed =
                !combination.is_empty() && combination.iter().all(|pr| subset.contains(pr));
            let proof = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&(&batch.base, subset)).unwrap())
            );
            Ok(Observation {
                prs: subset.to_vec(),
                outcome: if failed && conflict {
                    "conflict"
                } else if failed {
                    "regression"
                } else {
                    "passed"
                }
                .into(),
                commit: if failed && conflict {
                    None
                } else if subset.is_empty() {
                    Some(batch.base.clone())
                } else {
                    Some(proof[..40].into())
                },
                proof,
            })
        })
        .unwrap()
    }

    fn send(db: &SqliteLedger, body: Value) -> Value {
        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            let result = batches::apply(tx, &mut office, &body)?.unwrap();
            office.put(tx)?;
            Ok(result)
        })
        .unwrap()
    }

    fn record(db: &SqliteLedger, report: &Report) -> Value {
        send(
            db,
            json!({"op":"record","id":report.id(),"report":report,"reason":"synthetic batch"}),
        )
    }

    fn fixture(old: &Report) -> (tempfile::TempDir, SqliteLedger, Value) {
        let root = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&root.path().join("db"), PROJECT).unwrap();
        db.transact(|tx| {
            Office {
                items: old
                    .batch
                    .changes
                    .iter()
                    .flat_map(|change| &change.jobs)
                    .copied()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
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
        let issue = record(&db, old)["issue"].as_u64().unwrap();
        let request = json!({"area":"integration_query","body":{
            "op":"repair_plan","id":old.id(),"report_sha256":fingerprint(old).unwrap(),"issue":issue
        }});
        (root, db, request)
    }

    fn read(db: &SqliteLedger, request: &Value) -> R<Value> {
        let before = db.head().unwrap();
        let result = query(db, request.to_string().as_bytes());
        assert_eq!(db.head().unwrap(), before);
        result
    }

    #[test]
    fn replays_joint_failure_with_mixed_dependencies_and_shared_jobs() {
        let old = report(
            &Batch {
                base: "a".repeat(40),
                changes: vec![
                    change(1, &[1], &[]),
                    change(2, &[2], &[]),
                    change(3, &[3], &[]),
                    change(4, &[1, 4], &[1, 3]),
                ],
            },
            &[1, 2],
            false,
        );
        assert_eq!(old.diagnosis, [vec![1, 2]]);
        assert_eq!(old.passed, [3]);
        let (_root, db, request) = fixture(&old);
        let expected = json!({
            "id":old.id(),"report_sha256":fingerprint(&old).unwrap(),"issue":request["body"]["issue"],
            "suite":old.suite,"tip":old.tip,"passed":[3],"diagnosis":[[1,2]],
            "affected":[1,2],"dependency_only":[4],"linked":null,
            "changes":[
                {"pr":1,"head":old.batch.changes[0].head,"jobs":[1],"needs":[],"role":"reproduce"},
                {"pr":2,"head":old.batch.changes[1].head,"jobs":[2],"needs":[],"role":"reproduce"},
                {"pr":4,"head":old.batch.changes[3].head,"jobs":[1,4],"needs":[1],"role":"wait_dependency"}
            ]
        });
        assert_eq!(read(&db, &request).unwrap(), expected);
        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            let duplicate = office.items.iter().find(|job| job.id == 1).unwrap().clone();
            office.items.push(duplicate);
            office.put(tx)
        })
        .unwrap();
        assert_eq!(read(&db, &request).unwrap_err(), "批次关联工单号不唯一");
        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            assert_eq!(office.items.pop().unwrap().id, 1);
            office.put(tx)
        })
        .unwrap();
        assert_eq!(read(&db, &request).unwrap(), expected);

        let next = report(
            &Batch {
                base: old.tip.clone().unwrap(),
                changes: vec![
                    Change {
                        head: "2".repeat(40),
                        ..change(1, &[1], &[])
                    },
                    Change {
                        head: "3".repeat(40),
                        ..change(2, &[2], &[])
                    },
                    Change {
                        head: "4".repeat(40),
                        ..change(4, &[1, 4], &[1])
                    },
                ],
            },
            &[],
            false,
        );
        record(&db, &next);
        let successful = json!({"area":"integration_query","body":{
            "op":"repair_plan","id":next.id(),"report_sha256":fingerprint(&next).unwrap(),
            "issue":request["body"]["issue"]
        }});
        assert!(read(&db, &successful).is_err());
        send(
            &db,
            json!({"op":"link_repair","old":old.id(),"next":next.id(),"issue":request["body"]["issue"],
                        "reason":"synthetic review note"}),
        );
        let mut linked = expected;
        linked["linked"] = json!({"next":next.id(),"source":LINK_SOURCE});
        assert_eq!(read(&db, &request).unwrap(), linked);

        db.transact(|tx| {
            let mut links = read_links(tx)?;
            links[0].next_sha256 = "e".repeat(64);
            tx.put(
                "office",
                super::super::REPAIR_KEY,
                serde_json::to_vec(&links).unwrap(),
            )
        })
        .unwrap();
        assert!(read(&db, &request).is_err());
    }

    #[test]
    fn all_excluded_uses_the_confirmed_base_and_requires_original_sources() {
        let old = report(
            &Batch {
                base: "a".repeat(40),
                changes: vec![change(1, &[1], &[]), change(2, &[2], &[1])],
            },
            &[1],
            true,
        );
        assert!(old.passed.is_empty());
        assert_eq!(old.excluded, [1, 2]);
        let (_root, db, request) = fixture(&old);
        let result = read(&db, &request).unwrap();
        assert_eq!(result["tip"], old.batch.base);
        assert_eq!(result["diagnosis"], json!([[1]]));
        assert_eq!(result["affected"], json!([1]));
        assert_eq!(result["dependency_only"], json!([2]));
        for operation in [json!({"repair_plan":null}), json!("other")] {
            let mut wrong = request.clone();
            wrong["body"]["op"] = operation;
            assert_eq!(read(&db, &wrong).unwrap_err(), "无效的修订清单查询");
        }
        for (key, bad) in [
            ("id", json!("a".repeat(64))),
            ("report_sha256", json!("e".repeat(64))),
            ("issue", json!(1)),
            ("unexpected", json!(true)),
            ("issue", json!("3")),
        ] {
            let mut wrong = request.clone();
            wrong["body"][key] = bad;
            assert!(read(&db, &wrong).is_err());
        }
        let plain = request.to_string();
        let duplicate = plain.replacen(r#""issue":3"#, r#""issue":3,"issue":3"#, 1);
        assert_ne!(duplicate, plain);
        assert!(parse(plain.as_bytes()).is_ok() && parse(duplicate.as_bytes()).is_err());
        let mut extra_envelope = request.clone();
        extra_envelope["expected"] = json!(0);
        assert!(read(&db, &extra_envelope).is_err());

        let issue = request["body"]["issue"].as_u64().unwrap();
        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            let original = office
                .items
                .iter()
                .find(|job| job.id == issue)
                .unwrap()
                .origin
                .clone();
            office.items[0].origin = original;
            office.put(tx)
        })
        .unwrap();
        assert!(read(&db, &request).unwrap_err().contains("来源不唯一"));
        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            office.items[0].origin.clear();
            office.items.last_mut().unwrap().origin.clear();
            office.put(tx)
        })
        .unwrap();
        assert!(read(&db, &request).unwrap_err().contains("来源不唯一"));

        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            office.items.last_mut().unwrap().origin = format!("批量集成 · {}", old.id());
            let mut entries = load(tx)?;
            entries[0].report.attempts.last_mut().unwrap().outcome = "regression".into();
            tx.put(
                "office",
                super::super::super::KEY,
                serde_json::to_vec(&entries).unwrap(),
            )?;
            office.put(tx)
        })
        .unwrap();
        let mut forged = old.clone();
        forged.attempts.last_mut().unwrap().outcome = "regression".into();
        let mut damaged = request.clone();
        damaged["body"]["report_sha256"] = json!(fingerprint(&forged).unwrap());
        assert!(read(&db, &damaged).is_err());
    }
}
