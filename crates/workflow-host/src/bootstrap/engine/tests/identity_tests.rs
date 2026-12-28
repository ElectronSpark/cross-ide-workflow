//! Synthetic receipts only. Dispatch returns a request without launching a process.
use super::*;

const AUTHOR: &str = "bbbbbbbb-0000-4000-8000-000000000001";
const DIRTY: &str = "cccccccc-0000-4000-8000-000000000002";
const CLEAN: &str = "dddddddd-0000-4000-8000-000000000003";
const SECOND: &str = "eeeeeeee-0000-4000-8000-000000000004";

fn no_packet(db: &SqliteLedger, who: &str, reply: &str) {
    let check = launch(db, 0);
    assert!(check.resume.is_empty());
    assert!(!check.prompt.contains("私有"));
    finish(db, 0, &check, reply, who);
    let s = Office::snapshot(db).unwrap();
    let j = &s.items[0];
    assert_eq!(j.state, "blocked");
    assert!(j.binding.is_none() && j.reviewer.is_empty());
    let before = db.head().unwrap();
    assert!(
        db.transact(|tx| dispatch_checked(tx, 0, Some("test")))
            .is_err()
    );
    assert_eq!(before, db.head().unwrap());
}

fn after_contamination(reopen: bool, who: &str) {
    let (temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "私有候选", AUTHOR);
    no_packet(&db, DIRTY, "CONTAMINATED");
    let db = if reopen {
        drop(db);
        open(&temp.path().join("pilot")).unwrap()
    } else {
        db
    };
    send(&db, &c, 2, "retry", 1, 1).unwrap();
    no_packet(&db, who, "CLEAN");
}

#[test]
fn contamination_survives_retry() {
    after_contamination(false, DIRTY);
}

#[test]
fn contamination_survives_case_change_and_cold_open() {
    after_contamination(true, &DIRTY.to_ascii_uppercase());
}

#[test]
fn case_changed_author_cannot_become_reviewer() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "私有候选", AUTHOR);
    no_packet(&db, &AUTHOR.to_ascii_uppercase(), "CLEAN");
}

#[test]
fn prior_reviewer_cannot_take_revised_candidate() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "私有原稿", AUTHOR);
    let check = launch(&db, 0);
    finish(&db, 0, &check, "CLEAN", CLEAN);
    let review = launch(&db, 0);
    finish(&db, 0, &review, "RETURN\n私有意见", CLEAN);
    let work = launch(&db, 0);
    finish(&db, 0, &work, "私有修订", SECOND);
    no_packet(&db, &CLEAN.to_ascii_uppercase(), "CLEAN");
    send(&db, &c, 2, "retry", 1, 2).unwrap();
    no_packet(&db, &AUTHOR.to_ascii_uppercase(), "CLEAN");
    send(&db, &c, 3, "retry", 1, 2).unwrap();
    let check = launch(&db, 0);
    assert!(check.resume.is_empty() && !check.prompt.contains("私有"));
    let fresh = session(42);
    finish(&db, 0, &check, "CLEAN", &fresh);
    let review = launch(&db, 0);
    assert_eq!(review.resume, fresh);
    assert!(review.prompt.ends_with("冻结候选：\n私有修订"));
    assert!(!review.prompt.contains("私有原稿") && !review.prompt.contains("私有意见"));
    let proof = &audit_run(&db, check.run)[1]["facts"];
    let packet = &audit_run(&db, review.run)[0]["facts"];
    assert!(proof["valid"] == true && proof["binding"].is_object());
    assert_eq!(packet["binding"], proof["binding"]);
    assert_eq!(packet["session_sha256"], proof["session_sha256"]);
    assert_eq!(
        packet["session_sha256"],
        format!("{:x}", Sha256::digest(&fresh))
    );
    assert!(!packet.to_string().contains("私有"));
    assert!(!packet.to_string().contains(&fresh));
}

#[test]
fn missing_identity_and_substituted_reviewer_stop_before_the_next_charge() {
    let (temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "私有候选", AUTHOR);
    let check = launch(&db, 0);
    finish(&db, 0, &check, "CLEAN", CLEAN);
    drop(db);
    let db = open(&temp.path().join("pilot")).unwrap();
    grant_calls(&db, "test");
    let before = db.head().unwrap();
    for replacement in [SECOND, "?", AUTHOR, ""] {
        assert!(
            db.transact(|tx| {
                let mut s = Office::get(tx)?;
                s.items[0].reviewer = replacement.into();
                s.put(tx)?;
                dispatch_checked(tx, 0, Some("test"))
            })
            .is_err()
        );
        assert_eq!(db.head().unwrap(), before);
    }
    assert!(
        db.transact(|tx| {
            tx.put("office", "review_sessions", b"[]".to_vec())?;
            dispatch_checked(tx, 0, Some("test"))
        })
        .is_err()
    );
    assert_eq!(db.head().unwrap(), before);
    let req = db
        .transact(|tx| dispatch_checked(tx, 0, Some("test")))
        .unwrap();
    assert_eq!(req.resume, CLEAN);
}

#[test]
fn failed_self_check_is_project_wide_and_audited_without_session_plaintext() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "私有候选", AUTHOR);
    no_packet(&db, DIRTY, "CONTAMINATED");
    let run = Office::snapshot(&db).unwrap().items[0].run;
    let facts = &audit_run(&db, run)[1]["facts"];
    assert_eq!(
        facts["session_sha256"],
        format!("{:x}", Sha256::digest(DIRTY))
    );
    assert!(facts["valid"] == false && facts["binding"].is_null());
    assert!(!facts.to_string().contains(DIRTY));
    send(&db, &c, 2, "retry", 1, 1).unwrap();
    let check = launch(&db, 0);
    finish(&db, 0, &check, "CLEAN", CLEAN);
    let review = launch(&db, 0);
    finish(&db, 0, &review, "PASS\n通过", CLEAN);
    send(&db, &c, 3, "accept", 1, 1).unwrap();
    let work = launch(&db, 1);
    finish(&db, 1, &work, "私有新稿", SECOND);
    let check = launch(&db, 1);
    finish(&db, 1, &check, "CLEAN", &DIRTY.to_ascii_uppercase());
    let job = &Office::snapshot(&db).unwrap().items[1];
    assert!(job.binding.is_none() && job.state == "blocked");
}

#[test]
fn legacy_failure_without_session_only_blocks_the_affected_job() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "私有候选", AUTHOR);
    db.transact(|tx| {
        let mut old = Office::get(tx)?.items[0].clone();
        old.run = 100;
        old.id = 2;
        operation(
            tx,
            &old,
            "receipt",
            json!({"transport_ok":true,"valid":false}),
        )
    })
    .unwrap();
    let check = launch(&db, 0);
    finish(&db, 0, &check, "CLEAN", CLEAN);
    let review = launch(&db, 0);
    finish(&db, 0, &review, "PASS\n通过", CLEAN);
    send(&db, &c, 2, "accept", 1, 1).unwrap();
    let work = launch(&db, 1);
    finish(&db, 1, &work, "私有新稿", SECOND);
    let check = launch(&db, 1);
    finish(&db, 1, &check, "CLEAN", &session(42));
    let job = &Office::snapshot(&db).unwrap().items[1];
    assert!(job.binding.is_none() && job.state == "blocked");
}

#[test]
fn legacy_prior_without_register_and_malformed_identifiers_fail_closed() {
    let db = workflow_store::MemoryLedger::default();
    let mut s = Office::default();
    let mut current = Job {
        id: 2,
        attempt: 1,
        phase: "check".into(),
        author: SECOND.into(),
        ..Job::default()
    };
    s.items.push(Job {
        id: 1,
        state: "done".into(),
        prior: vec![json!({"author":AUTHOR,"reviewer":CLEAN})],
        ..Job::default()
    });
    let old_author = AUTHOR.to_ascii_uppercase();
    let old_reviewer = CLEAN.to_ascii_uppercase();
    for id in [
        old_author.as_str(),
        old_reviewer.as_str(),
        "",
        "00000000-0000-0000-0000-000000000000",
        "bbbbbbb-b0000-4000-8000-000000000001",
        "bbbbbbbb-0000-4000-8000-00000000000g",
    ] {
        current.run += 1;
        let f = ResultFile {
            meter: None,
            run: current.run,
            thread: id.into(),
            text: "CLEAN".into(),
            fault: String::new(),
        };
        let key = identities::fingerprint(id);
        assert!(
            !db.transact(|tx| identities::record(tx, &s, &current, &f, key.as_deref()))
                .unwrap()
        );
    }
}

#[test]
fn failed_review_and_legacy_binding_hold_only_the_original_before_recharge() {
    for failed in [false, true] {
        let (temp, c, db) = setup();
        send(&db, &c, 1, "new", 0, 0).unwrap();
        let work = launch(&db, 0);
        finish(&db, 0, &work, "私有候选", AUTHOR);
        let check = launch(&db, 0);
        finish(&db, 0, &check, "CLEAN", CLEAN);
        if failed {
            let review = launch(&db, 0);
            let fault = ResultFile {
                meter: None,
                run: review.run,
                thread: String::new(),
                text: String::new(),
                fault: "进程中断".into(),
            };
            db.transact(|tx| receive(tx, 0, &fault)).unwrap();
            send(&db, &c, 2, "retry", 1, 1).unwrap();
        } else {
            db.transact(|tx| tx.put("office", "review_sessions", b"[]".to_vec()))
                .unwrap();
        }
        grant_calls(&db, "test");
        let before = Office::snapshot(&db).unwrap();
        assert!(
            db.transact(|tx| dispatch_checked(tx, 0, Some("test")))
                .is_err()
        );
        let home = temp.path().join("pilot");
        pump(&home, &c, &db).unwrap();
        let held = Office::snapshot(&db).unwrap();
        assert_eq!(held.native, before.native);
        assert_eq!(held.items[0].state, "blocked");
        assert_eq!(held.items[0].binding, before.items[0].binding);
        assert_eq!(held.items[0].candidate, before.items[0].candidate);
        assert_eq!(held.items[0].run, before.items[0].run);
        assert_eq!(held.items[1], before.items[1]);
        let head = db.head().unwrap();
        pump(&home, &c, &db).unwrap();
        assert_eq!(db.head().unwrap(), head);
    }
}
