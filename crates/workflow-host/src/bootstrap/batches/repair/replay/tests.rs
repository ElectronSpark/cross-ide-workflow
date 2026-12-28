use super::*;
use crate::batch::{Batch, Observation as Probe, integrate};
use crate::bootstrap::{Job, Ledger, PROJECT, SqliteLedger, batches};

fn report(base: &str, head: &str, fails: bool) -> Report {
    integrate(
        &Batch {
            base: base.into(),
            changes: vec![Change {
                pr: 1,
                jobs: vec![1],
                head: head.into(),
                needs: vec![],
            }],
        },
        &"f".repeat(64),
        |prs| {
            Ok(Probe {
                prs: prs.to_vec(),
                outcome: if fails && !prs.is_empty() {
                    "regression"
                } else {
                    "passed"
                }
                .into(),
                commit: Some(if prs.is_empty() {
                    base.into()
                } else if fails {
                    "3".repeat(40)
                } else {
                    "4".repeat(40)
                }),
                proof: "e".repeat(64),
            })
        },
    )
    .unwrap()
}

fn dispatch(db: &SqliteLedger, body: &Value) -> R<Value> {
    db.transact(|tx| {
        let mut office = Office::get(tx)?;
        let result = batches::apply(tx, &mut office, body)?;
        if result.is_ok() {
            office.put(tx)?;
        }
        Ok(result)
    })
    .unwrap()
}

fn fixture() -> (tempfile::TempDir, SqliteLedger, Value, Value) {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteLedger::init(&root.path().join("db"), PROJECT).unwrap();
    db.transact(|tx| {
        Office {
            items: vec![Job {
                id: 1,
                group: 1,
                ..Job::default()
            }],
            ..Office::default()
        }
        .put(tx)
    })
    .unwrap();
    let old = report(&"a".repeat(40), &"1".repeat(40), true);
    let next = report(old.tip.as_deref().unwrap(), &"2".repeat(40), false);
    let original = dispatch(
        &db,
        &json!({"op":"record","id":old.id(),"report":old,"reason":"fixture"}),
    )
    .unwrap();
    dispatch(
        &db,
        &json!({"op":"record","id":next.id(),"report":next,"reason":"fixture"}),
    )
    .unwrap();
    let link = json!({"op":"link_repair","old":old.id(),"next":next.id(),"issue":original["issue"],
                      "reason":"fixture link"});
    let replay = json!({
        "op":"report_replay","id":old.id(),"report_sha256":fingerprint(&old).unwrap(),
        "issue":original["issue"],"next":next.id(),"next_sha256":fingerprint(&next).unwrap(),
        "observation":{"kind":"unresolved"}
    });
    (root, db, link, replay)
}

fn observed(replay: &Value, digest: Value) -> Value {
    let mut body = replay.clone();
    body["observation"] = json!({"kind":"observed","observed_sha256":digest});
    body
}

fn gates(db: &SqliteLedger, replay: &Value, accepts: bool) {
    db.transact(|tx| {
        let office = Office::get(tx)?;
        for job in &office.items {
            assert_eq!(
                before_accept(tx, &office, job)?.is_ok(),
                job.id != replay["issue"].as_u64().unwrap() || accepts
            );
        }
        Ok(())
    })
    .unwrap();
}

#[test]
fn replay_is_bound_once_and_projects_both_cards_without_accepting() {
    let (_root, db, link, replay) = fixture();
    let before = db.head().unwrap();
    assert!(dispatch(&db, &replay).is_err());
    assert_eq!(db.head().unwrap(), before);
    dispatch(&db, &link).unwrap();
    gates(&db, &replay, true);
    for field in ["id", "report_sha256", "next", "next_sha256", "issue"] {
        let mut forged = replay.clone();
        forged[field] = if field == "issue" {
            json!(99)
        } else {
            json!("b".repeat(64))
        };
        let before = db.head().unwrap();
        assert!(dispatch(&db, &forged).is_err(), "accepted forged {field}");
        assert_eq!(db.head().unwrap(), before);
    }
    let unresolved = dispatch(&db, &replay).unwrap();
    assert_eq!(unresolved["state"], "unresolved");
    assert_eq!(unresolved["observed_sha256"], Value::Null);
    assert_eq!(dispatch(&db, &replay).unwrap()["unchanged"], true);
    gates(&db, &replay, false);
    let matched = observed(&replay, replay["next_sha256"].clone());
    let result = dispatch(&db, &matched).unwrap();
    assert_eq!(result["state"], "matched");
    assert_eq!(result["source"], "controller_reported_replay");
    gates(&db, &replay, true);
    let before = db.head().unwrap();
    assert!(dispatch(&db, &replay).is_err());
    assert!(dispatch(&db, &observed(&replay, json!("c".repeat(64)))).is_err());
    assert_eq!(db.head().unwrap(), before);
    db.transact(|tx| {
        let office = Office::get(tx)?;
        let cards = batches::view(tx, &office)?;
        for card in cards.as_array().unwrap() {
            assert_eq!(card["replay"], result);
            assert_eq!(card["repair"]["source"], LINK_SOURCE);
        }
        assert_ne!(
            office
                .items
                .iter()
                .find(|job| Some(job.id) == replay["issue"].as_u64())
                .unwrap()
                .state,
            "done"
        );
        Ok(())
    })
    .unwrap();
}

#[test]
fn different_is_terminal_and_closed_original_cannot_get_a_new_report() {
    let (_root, db, link, replay) = fixture();
    dispatch(&db, &link).unwrap();
    db.transact(|tx| {
        let mut office = Office::get(tx)?;
        office
            .items
            .iter_mut()
            .find(|job| Some(job.id) == replay["issue"].as_u64())
            .unwrap()
            .state = "done".into();
        assert!(batches::apply(tx, &mut office, &replay)?.is_err());
        assert!(tx.get("office", KEY)?.is_none());
        Ok(())
    })
    .unwrap();
    let different = observed(&replay, json!("c".repeat(64)));
    assert_eq!(dispatch(&db, &different).unwrap()["state"], "different");
    gates(&db, &replay, false);
    assert_eq!(dispatch(&db, &different).unwrap()["unchanged"], true);
    assert!(dispatch(&db, &observed(&replay, replay["next_sha256"].clone())).is_err());
}

#[test]
fn malformed_and_partial_state_is_refused() {
    let (_root, db, link, replay) = fixture();
    dispatch(&db, &link).unwrap();
    dispatch(&db, &replay).unwrap();
    let before = db.head().unwrap();
    let result: Result<(), Error> = db.transact(|tx| {
        let store = tx.get("office", KEY)?.unwrap();
        let rows: Value = serde_json::from_slice(&store).unwrap();
        let mut missing = rows.clone();
        missing[0].as_object_mut().unwrap().remove("observation");
        let mut wrong = rows.clone();
        wrong[0]["next_sha256"] = json!("b".repeat(64));
        let mut extra = rows.clone();
        extra[0]["observation"]["observed_sha256"] = json!("e".repeat(64));
        for invalid in [json!([]), missing, wrong, extra, json!([rows[0], rows[0]])] {
            tx.put("office", KEY, serde_json::to_vec(&invalid).unwrap())?;
            assert!(Office::get(tx).is_err());
        }
        tx.put("office", KEY, store)?;
        assert!(Office::get(tx).is_ok());
        let mut old: Value = serde_json::from_slice(&tx.get("office", "v1")?.unwrap()).unwrap();
        old["reader_features"]["features"]
            .as_array_mut()
            .unwrap()
            .retain(|feature| feature != "batch-replay-reports-v1");
        tx.put("office", "v1", serde_json::to_vec(&old).unwrap())?;
        assert!(Office::get(tx).is_err());
        Err(Error::InvalidData)
    });
    assert!(result.is_err());
    assert_eq!(db.head().unwrap(), before);
}

#[test]
fn rejects_nonobject_duplicate_and_extra_observation_fields() {
    let (_root, _db, _link, replay) = fixture();
    for invalid in [
        Value::Null,
        json!(["unresolved"]),
        json!({"kind":"unresolved","observed_sha256":"e".repeat(64)}),
        json!({"kind":"unresolved","extra":true}),
        json!({"kind":"observed","observed_sha256":"e".repeat(64),"extra":true}),
    ] {
        let mut body = replay.clone();
        body["observation"] = invalid;
        let wire = serde_json::to_vec(&json!({"area":"integration","body":body})).unwrap();
        assert!(
            batches::check_call(&wire, &body, true).is_err(),
            "accepted {body}"
        );
    }
    let wire = json!({"area":"integration","body":replay}).to_string();
    assert!(batches::check_call(wire.as_bytes(), &replay, true).is_ok());
    assert!(batches::check_call(wire.as_bytes(), &replay, false).is_err());
    let duplicate = wire.replacen(
        r#""kind":"unresolved""#,
        r#""kind":"unresolved","kind":"unresolved""#,
        1,
    );
    assert_ne!(wire, duplicate);
    assert!(batches::check_call(duplicate.as_bytes(), &replay, true).is_err());
}
