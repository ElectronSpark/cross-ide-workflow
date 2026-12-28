use super::*;

fn apply(db: &SqliteLedger, value: Value, epoch: &str, at: u64) -> R<Value> {
    write(db, &serde_json::to_vec(&value).unwrap(), epoch, at)
}

fn setup(db: &SqliteLedger) {
    let mut office = Office::default();
    office.items.push(Job {
        id: 5,
        group: 5,
        title: "Synthetic".into(),
        ..Job::default()
    });
    db.transact(|tx| office.put(tx)).unwrap();
}

fn registration(seq: u64) -> Value {
    json!({
        "op": "register", "request": format!("{seq:032x}"), "role": "worker",
        "provider": "codex", "model": "gpt-5.4", "activity": "running", "job": 5
    })
}

fn change(seq: u64, op: &str, id: &str, version: u64, activity: &str) -> Value {
    json!({
        "op": op, "request": format!("{seq:032x}"), "id": id,
        "version": version, "activity": activity
    })
}

#[test]
fn durable_observation_replay_epoch_clock_and_office_scope() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    let db = SqliteLedger::init(&path, "registry-test").unwrap();
    setup(&db);
    let raw_office = || db.transact(|tx| tx.get("office", "v1")).unwrap();
    let office = raw_office();
    assert_eq!(
        apply(&db, registration(1), "epoch-a", 10).unwrap(),
        result(0, 1)
    );
    let mut progress = change(2, "progress", "A1", 1, "waiting");
    progress["usage"] = json!(14);
    assert_eq!(
        apply(&db, progress.clone(), "epoch-a", 20).unwrap(),
        result(0, 2)
    );
    let head = db.head().unwrap();
    assert_eq!(
        apply(&db, progress.clone(), "epoch-b", 200).unwrap(),
        result(0, 2)
    );
    assert_eq!(
        apply(&db, registration(1), "epoch-b", 200).unwrap(),
        result(0, 1)
    );
    progress["usage"] = json!(15);
    assert!(apply(&db, progress, "epoch-b", 200).is_err());
    assert!(apply(&db, change(3, "heartbeat", "A1", 1, "idle"), "epoch-b", 200).is_err());
    assert!(apply(&db, change(3, "heartbeat", "A1", 2, "idle"), "epoch-b", 19).is_err());
    assert_eq!(rows(&db, "epoch-a", 110).unwrap()[0]["liveness"], "fresh");
    assert_eq!(rows(&db, "epoch-a", 111).unwrap()[0]["liveness"], "stale");
    assert_eq!(rows(&db, "epoch-a", 19).unwrap()[0]["liveness"], "stale");
    assert_eq!(rows(&db, "epoch-b", 20).unwrap()[0]["liveness"], "stale");
    assert_eq!(db.head().unwrap(), head);
    assert_eq!(raw_office(), office);
    drop(db);

    let db = SqliteLedger::open(&path, "registry-test").unwrap();
    let mut heartbeat = change(3, "heartbeat", "A1", 2, "idle");
    heartbeat["usage"] = json!(13);
    assert!(apply(&db, heartbeat, "epoch-b", 21).is_err());
    assert_eq!(
        apply(&db, change(3, "heartbeat", "A1", 2, "idle"), "epoch-b", 21).unwrap(),
        result(0, 3)
    );
    let row = &rows(&db, "epoch-b", 22).unwrap()[0];
    assert_eq!(row["liveness"], "fresh");
    assert_eq!(row["heartbeat"], 21);
    assert_eq!(row["progress"], 20);
    assert_eq!(row["usage"], 14);
}

#[test]
fn hierarchy_and_input_rejections_leave_records_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteLedger::init(&root.path().join("db"), "registry-test").unwrap();
    setup(&db);
    apply(&db, registration(1), "epoch", 1).unwrap();
    for i in 1..MAX_DEPTH {
        let mut child = registration(i as u64 + 1);
        child["parent"] = json!(id(i - 1));
        apply(&db, child, "epoch", 1).unwrap();
    }
    let mut oversized = registration(20);
    oversized["parent"] = json!(id(MAX_DEPTH - 1));
    let head = db.head().unwrap();
    assert!(apply(&db, oversized, "epoch", 1).is_err());
    assert!(apply(&db, change(20, "finish", "A1", 1, "ended"), "epoch", 2).is_err());
    for (field, value) in [
        ("branch", json!("refs/heads/private")),
        ("worktree", json!("C:\\private")),
        ("resource", json!("sk-likely-secret")),
        ("detail", json!("free text")),
        ("job", json!(99)),
        ("request", json!("A0000000000000000000000000000000")),
    ] {
        let mut request = registration(20);
        request[field] = value;
        assert!(apply(&db, request, "epoch", 1).is_err());
    }
    assert_eq!(db.head().unwrap(), head);

    let leaf = id(MAX_DEPTH - 1);
    apply(&db, change(20, "finish", &leaf, 1, "failed"), "epoch", 2).unwrap();
    assert!(
        apply(
            &db,
            change(21, "heartbeat", &leaf, 2, "running"),
            "epoch",
            3
        )
        .is_err()
    );
    let mut child = registration(21);
    child["parent"] = json!(leaf);
    assert!(apply(&db, child, "epoch", 3).is_err());
    assert_eq!(
        rows(&db, "restart", 300).unwrap()[MAX_DEPTH - 1]["liveness"],
        "ended"
    );
}

#[test]
fn rejects_invalid_persisted_record_without_replacing_it() {
    let root = tempfile::tempdir().unwrap();
    let db = SqliteLedger::init(&root.path().join("db"), "registry-test").unwrap();
    setup(&db);
    apply(&db, registration(1), "epoch", 1).unwrap();
    assert_eq!(rows(&db, "epoch", 2).unwrap()[0]["version"], 1);
    let corrupt = db
        .transact(|tx| {
            let raw = tx.get(BUCKET, &key(0))?.unwrap();
            let mut row: Value = serde_json::from_slice(&raw).unwrap();
            row["unexpected"] = json!(true);
            let corrupt = serde_json::to_vec(&row).unwrap();
            tx.put(BUCKET, &key(0), corrupt.clone())?;
            Ok(corrupt)
        })
        .unwrap();
    let head = db.head().unwrap();
    assert!(rows(&db, "epoch", 2).is_err());
    assert!(apply(&db, change(2, "heartbeat", "A1", 1, "idle"), "epoch", 2).is_err());
    assert_eq!(db.head().unwrap(), head);
    assert_eq!(
        db.transact(|tx| tx.get(BUCKET, &key(0))).unwrap(),
        Some(corrupt)
    );
}

#[test]
fn old_request_cannot_be_repurposed_after_new_updates_or_restart() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    let db = SqliteLedger::init(&path, "registry-test").unwrap();
    setup(&db);
    let original = registration(1);
    let old = change(2, "heartbeat", "A1", 1, "running");
    apply(&db, original.clone(), "epoch", 1).unwrap();
    apply(&db, old.clone(), "epoch", 2).unwrap();
    apply(&db, change(3, "progress", "A1", 2, "waiting"), "epoch", 3).unwrap();
    drop(db);

    let db = SqliteLedger::open(&path, "registry-test").unwrap();
    let head = db.head().unwrap();
    let before = rows(&db, "new-epoch", 4).unwrap();
    assert_eq!(apply(&db, original, "new-epoch", 4).unwrap(), result(0, 1));
    assert_eq!(apply(&db, old, "new-epoch", 4).unwrap(), result(0, 2));
    assert!(apply(&db, registration(2), "new-epoch", 4).is_err());
    assert!(
        apply(
            &db,
            change(2, "heartbeat", "A1", 3, "running"),
            "new-epoch",
            4
        )
        .is_err()
    );
    assert_eq!(rows(&db, "new-epoch", 4).unwrap(), before);
    assert_eq!(db.head().unwrap(), head);
    db.transact(|tx| {
        let plain_id = format!("{:032x}", 2);
        let records = tx.scan(BUCKET, None, CAPACITY)?;
        let receipts = tx.scan(REQUESTS, None, CAPACITY)?;
        assert_eq!(receipts.len(), 3);
        assert!(
            receipts
                .iter()
                .any(|(key, _)| key == &request_key(&plain_id))
        );
        assert!(records.iter().chain(&receipts).all(|(key, raw)| {
            !key.contains(&plain_id) && !String::from_utf8_lossy(raw).contains(&plain_id)
        }));
        Ok(())
    })
    .unwrap();
}
