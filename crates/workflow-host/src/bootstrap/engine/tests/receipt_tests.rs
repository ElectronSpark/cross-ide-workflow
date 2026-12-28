//! Original-file checks at the scheduler and Web command boundaries, using only synthetic workers.
use super::*;

fn recover(run: u64) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "op":"recover","request":"c".repeat(36),"id":1,"attempt":1,
        "run":run,"reason":"已核对原操作与本机记录"
    }))
    .unwrap()
}

fn pending(db: &SqliteLedger, run: u64) {
    let s = Office::snapshot(db).unwrap();
    assert_eq!(s.items[0].state, "uncertain");
    assert_eq!(s.native.pending(), Some(run));
    assert_eq!(s.native.view("test", false, Some(1))["used"], 1);
    assert!(s.items[0].candidate.is_empty());
    let held = executor_seat(db).unwrap();
    assert_eq!(held["run"], run);
    assert_eq!(held["occupied"], 1);
    assert!(audit_run(db, run).iter().all(|v| v["event"] != "receipt"));
    assert!(
        db.transact(|tx| dispatch_checked(tx, 0, Some("test")))
            .is_err()
    );
}

#[test]
fn escalation_recovery_uses_the_original_late_or_manual_receipt() {
    for manual in [false, true] {
        let (temp, cfg, db) = setup();
        let home = temp.path().join("pilot");
        send(&db, &cfg, 1, "new", 0, 0).unwrap();
        let req = launch(&db, 0);
        let dir = simulated_worker(&home, &db, &req);
        expire_operation(&db);
        pump(&home, &cfg, &db).unwrap();
        pending(&db, req.run);
        let wire = serde_json::to_vec(&ResultFile {
            run: req.run,
            thread: session(1),
            text: ESCALATION_REPLY.into(),
            fault: String::new(),
            meter: None,
        })
        .unwrap();
        save(&dir.join("result.json"), &wire).unwrap();
        if manual {
            command(&home, &cfg, &db, &recover(req.run)).unwrap();
        } else {
            pump(&home, &cfg, &db).unwrap();
        }
        let s = Office::snapshot(&db).unwrap();
        assert_eq!(s.items[0].state, "blocked");
        assert_eq!(s.items[0].owner, REPORT_OWNER);
        assert!(s.items[0].candidate.is_empty());
        assert_eq!(s.native.pending(), None);
        assert_eq!(s.native.view("test", false, Some(1))["remaining"], 0);
        assert!(
            db.transact(|tx| crate::bootstrap::escalation::pending(tx, 1))
                .unwrap()
        );
        let events = audit_run(&db, req.run);
        let receipt = events.last().unwrap();
        assert_eq!(receipt["event"], "receipt");
        let facts = &receipt["facts"];
        assert_eq!(facts["source"], if manual { "manual" } else { "late" });
        assert_eq!(facts["result_sha256"], recovery::digest(&wire));
        assert_eq!(facts["valid"], true);
    }
}

#[test]
fn late_paid_outbox_reuses_original_and_failed_preflight_clears_final_slot() {
    let (temp, cfg, db) = setup();
    let home = temp.path().join("pilot");
    command(
        &home,
        &cfg,
        &db,
        &serde_json::to_vec(&json!({
            "op":"new","request":"c".repeat(36),"title":"pilot","detail":"S7-A1"
        }))
        .unwrap(),
    )
    .unwrap();
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        let gate = s.native.view("test", false, Some(1));
        s.native
            .apply(
                &json!({"op":"codex_budget","version":gate["version"],"limit":3,
            "until":now()+600,"evidence":"pilot"}),
                "test",
                now(),
                &[1],
            )
            .unwrap();
        s.native.dual = Some(
            deepseek::parse(&json!({"job":1,"maker":"deepseek-harness",
           "review":"codex","model":deepseek::MODEL,"paid_calls":1,"max_tokens":2048,
           "runtime_sha256":"a".repeat(64),"disconnect_after_save":true}))
            .unwrap(),
        );
        s.put(tx)
    })
    .unwrap();
    let req = db
        .transact(|tx| dispatch_checked(tx, 0, Some("test")))
        .unwrap();
    let dir = simulated_worker(&home, &db, &req);
    expire_operation(&db);
    pump(&home, &cfg, &db).unwrap();
    pending(&db, req.run);
    deepseek::run(&cfg, &dir, &req, req.maker.as_ref().unwrap()).unwrap();
    assert!(!dir.join("result.json").exists());
    pump(&home, &cfg, &db).unwrap();
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].phase, "check");
    assert_eq!(s.items[0].candidate, "candidate-S7-A1");
    assert_eq!(s.native.deepseek_used, 1);
    assert_eq!(
        audit_run(&db, req.run).last().unwrap()["facts"]["reconnected"],
        true
    );
    let check = db
        .transact(|tx| dispatch_checked(tx, 0, Some("test")))
        .unwrap();
    finish(&db, 0, &check, "CONTAMINATED", &session(check.run));
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].state, "blocked");
    assert!(!s.native.ready_for("test", 1));
    assert_eq!(s.items[0].candidate, "candidate-S7-A1");
}

#[test]
fn cross_epoch_cannot_substitute_a_same_number_result_or_marker_after_cold_open() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let r = launch(&db, 0);
    let dir = simulated_worker(&home, &db, &r);
    let result = dir.join("result.json");
    let original = late_reply(r.run);
    save(&result, &original).unwrap();
    pump_epoch(&home, &c, &db, "new").unwrap();
    drop(db);
    let db = open(&home).unwrap();
    let before = db.head().unwrap();
    for (path, bytes) in [
        (result.clone(), [original.as_slice(), b" "].concat()),
        (dir.join("started"), b"138\n".to_vec()),
        (dir.join("input.json"), b"{}".to_vec()),
    ] {
        let old = fs::read(&path).unwrap();
        fs::write(&path, bytes).unwrap();
        assert!(command(&home, &c, &db, &recover(r.run)).is_err());
        pending(&db, r.run);
        assert_eq!(db.head().unwrap(), before);
        fs::write(path, old).unwrap();
    }
    command(&home, &c, &db, &recover(r.run)).unwrap();
    let head = db.head().unwrap();
    command(&home, &c, &db, &recover(r.run)).unwrap();
    assert_eq!(db.head().unwrap(), head);
    assert_eq!(executor_seat(&db).unwrap()["state"], "free");
    assert_eq!(Office::snapshot(&db).unwrap().items[0].candidate, "late");
    let ops = audit_run(&db, r.run);
    assert_eq!(ops.len(), 4);
    let proof = &ops[3]["facts"];
    assert_eq!(ops[3]["event"], "receipt");
    assert_eq!(proof["source"], "manual");
    assert_eq!(proof["epoch"], "test");
    assert_eq!(proof["actor"], 1);
    assert_eq!(proof["fence"], 1);
    assert_eq!(proof["input_sha256"], ops[0]["facts"]["input_sha256"]);
    assert_eq!(proof["started_sha256"], ops[1]["facts"]["started_sha256"]);
    assert_eq!(proof["result_sha256"], recovery::digest(&original));
    assert_eq!(proof["result_sha256"], ops[2]["facts"]["result_sha256"]);
    assert_eq!(
        proof["reason_sha256"],
        recovery::digest("已核对原操作与本机记录".as_bytes())
    );
    assert!(!proof.to_string().contains("已核对原操作与本机记录"));
}

#[test]
fn manual_cannot_bypass_a_missing_sealed_or_malformed_worker_or_wrong_input() {
    for problem in [
        "absent",
        "sealed",
        "zero",
        "changed-request",
        "malformed",
        "replaced-pid",
        "unlogged",
    ] {
        let (temp, c, db) = setup();
        let home = temp.path().join("pilot");
        send(&db, &c, 1, "new", 0, 0).unwrap();
        let r = launch(&db, 0);
        let dir = if problem == "unlogged" {
            original_files(&home, &r)
        } else {
            simulated_worker(&home, &db, &r)
        };
        let marker = dir.join("started");
        match problem {
            "absent" => fs::remove_file(marker).unwrap(),
            "sealed" => fs::write(marker, b"sealed").unwrap(),
            "zero" => fs::write(marker, b"0\n").unwrap(),
            "changed-request" => fs::write(dir.join("input.json"), b"{}").unwrap(),
            "replaced-pid" => fs::write(marker, b"138\n").unwrap(),
            "unlogged" => (),
            _ => fs::write(marker, b"137x\n").unwrap(),
        }
        save(&dir.join("result.json"), &late_reply(r.run)).unwrap();
        pump(&home, &c, &db).unwrap();
        let head = db.head().unwrap();
        assert!(
            command(&home, &c, &db, &recover(r.run)).is_err(),
            "{problem}"
        );
        pending(&db, r.run);
        assert_eq!(head, db.head().unwrap());
    }
}

#[test]
fn malformed_or_wrong_number_then_replaced_never_becomes_the_original() {
    for late in [false, true] {
        for wrong_number in [false, true] {
            let (temp, c, db) = setup();
            let home = temp.path().join("pilot");
            send(&db, &c, 1, "new", 0, 0).unwrap();
            let r = launch(&db, 0);
            let dir = simulated_worker(&home, &db, &r);
            if late {
                expire_operation(&db);
                pump(&home, &c, &db).unwrap();
            }
            let path = dir.join("result.json");
            let bad = if wrong_number {
                late_reply(r.run + 1)
            } else {
                vec![b'{']
            };
            save(&path, &bad).unwrap();
            pump(&home, &c, &db).unwrap();
            pending(&db, r.run);
            assert!(command(&home, &c, &db, &recover(r.run)).is_err());
            fs::write(&path, late_reply(r.run)).unwrap();
            assert!(command(&home, &c, &db, &recover(r.run)).is_err());
            pending(&db, r.run);
        }
    }
}

#[test]
fn changed_input_cannot_be_treated_as_a_clean_seal_for_an_unused_retry() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let req = db
        .transact(|tx| {
            let mut s = Office::get(tx)?;
            s.native
                .apply(
                    &json!({"op":"codex_budget","version":0,"limit":4,
            "until":now()+600,"evidence":"isolated","groups":[1],"retry_unstarted":true}),
                    "test",
                    now(),
                    &[1],
                )
                .unwrap();
            s.put(tx)?;
            dispatch_checked(tx, 0, Some("test"))
        })
        .unwrap();
    let dir = home.join("runs").join(req.run.to_string());
    fs::create_dir(&dir).unwrap();
    save(&dir.join("input.json"), b"{}").unwrap();
    expire_operation(&db);
    let s = Office::snapshot(&db).unwrap();
    assert!(
        recovery::reconcile(&home, &db, 0, "test", &s.items[0], false)
            .unwrap()
            .is_none()
    );
    pending(&db, req.run);
}

#[test]
fn legacy_pending_without_a_reserved_ticket_cannot_be_accepted_or_reissued() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    grant_calls(&db, "test");
    let r = db
        .transact(|tx| {
            let r = dispatch(tx, 0)?;
            let mut s = Office::get(tx)?;
            s.native.reserve_for(r.run, "test", 1)?;
            s.put(tx)?;
            Ok(r)
        })
        .unwrap();
    let dir = simulated_worker(&home, &db, &r);
    save(&dir.join("result.json"), &late_reply(r.run)).unwrap();
    pump(&home, &c, &db).unwrap();
    assert!(command(&home, &c, &db, &recover(r.run)).is_err());
    pending(&db, r.run);
}

#[test]
fn first_bad_arrival_seen_manually_is_quarantined_even_before_the_next_poll() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let r = launch(&db, 0);
    let dir = simulated_worker(&home, &db, &r);
    expire_operation(&db);
    pump(&home, &c, &db).unwrap();
    assert!(watch_until(&db, "test").unwrap().is_some());
    let path = dir.join("result.json");
    save(&path, b"{").unwrap();
    assert!(command(&home, &c, &db, &recover(r.run)).is_err());
    pending(&db, r.run);
    assert_eq!(watch_until(&db, "test").unwrap(), None);
    let log = audit_run(&db, r.run);
    let event = log.last().unwrap();
    assert_eq!(event["event"], "quarantined");
    assert_eq!(event["facts"]["actor"], 1);
    assert_eq!(event["facts"]["result_sha256"], recovery::digest(b"{"));
    let head = db.head().unwrap();
    drop(db);
    let db = open(&home).unwrap();
    fs::write(path, late_reply(r.run)).unwrap();
    pump(&home, &c, &db).unwrap();
    assert!(command(&home, &c, &db, &recover(r.run)).is_err());
    pending(&db, r.run);
    assert_eq!(db.head().unwrap(), head);
}

#[test]
fn launched_worker_with_no_marker_and_no_result_stays_pending() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let r = launch(&db, 0);
    let dir = simulated_worker(&home, &db, &r);
    fs::remove_file(dir.join("started")).unwrap();
    expire_operation(&db);
    pump(&home, &c, &db).unwrap();
    pending(&db, r.run);
    assert!(!dir.join("started").exists());
    assert_eq!(watch_until(&db, "test").unwrap(), None);
}

#[test]
fn old_reservation_with_original_ticket_and_launch_can_still_be_confirmed() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    grant_calls(&db, "test");
    let r = db
        .transact(|tx| {
            let before = Office::get(tx)?;
            dispatch(tx, 0)?;
            let mut s = Office::get(tx)?;
            let job = &s.items[0];
            let req = make_request_version(job, PromptProtocol::Unversioned)?;
            let fence = seat::reserve(tx, &before, job)?;
            s.native.reserve_for(req.run, "test", job.group)?;
            operation(
                tx,
                job,
                "reserved",
                json!({"epoch":"test","fence":fence,
            "used":1,"remaining":3,"version":2}),
            )?;
            operation(tx, job, "launched", json!({"wrapper":true}))?;
            s.put(tx)?;
            Ok(req)
        })
        .unwrap();
    let dir = original_files(&home, &r);
    save(&dir.join("result.json"), &late_reply(r.run)).unwrap();
    pump_epoch(&home, &c, &db, "new").unwrap();
    pending(&db, r.run);
    command(&home, &c, &db, &recover(r.run)).unwrap();
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].candidate, "late");
    assert_eq!(s.native.pending(), None);
    assert_eq!(s.native.view("new", false, Some(1))["enabled"], false);
}

#[test]
fn cold_recovery_requires_the_declared_prompt_generation_and_matching_bytes() {
    for (declared, actual, hashed, allowed) in [
        (None, PromptProtocol::Unversioned, true, true),
        (Some(json!(1)), PromptProtocol::Reports, true, true),
        (Some(json!(2)), PromptProtocol::Scoped, true, true),
        (Some(json!(1)), PromptProtocol::Scoped, true, false),
        (Some(json!(2)), PromptProtocol::Reports, true, false),
        (Some(json!(1)), PromptProtocol::Reports, false, false),
        (Some(json!(2)), PromptProtocol::Scoped, false, false),
        (Some(json!(3)), PromptProtocol::Scoped, true, false),
        (Some(json!(0)), PromptProtocol::Unversioned, true, false),
        (Some(json!("2")), PromptProtocol::Scoped, true, false),
        (Some(Value::Null), PromptProtocol::Unversioned, true, false),
    ] {
        let (temp, cfg, db) = setup();
        let home = temp.path().join("pilot");
        send(&db, &cfg, 1, "new", 0, 0).unwrap();
        grant_calls(&db, "test");
        let req = db
            .transact(|tx| {
                let before = Office::get(tx)?;
                dispatch(tx, 0)?;
                let mut s = Office::get(tx)?;
                let j = &s.items[0];
                let req = make_request_version(j, actual)?;
                let fence = seat::reserve(tx, &before, j)?;
                s.native.reserve_for(req.run, "test", j.group)?;
                let mut facts =
                    json!({"epoch":"test","fence":fence,"used":1,"remaining":3,"version":2});
                if let Some(protocol) = declared {
                    facts["escalation_protocol"] = protocol;
                }
                if hashed {
                    facts["input_sha256"] =
                        json!(recovery::digest(&serde_json::to_vec(&req).unwrap()));
                }
                operation(tx, j, "reserved", facts)?;
                s.put(tx)?;
                Ok(req)
            })
            .unwrap();
        let dir = simulated_worker(&home, &db, &req);
        save(&dir.join("result.json"), &late_reply(req.run)).unwrap();
        pump_epoch(&home, &cfg, &db, "new").unwrap();
        pending(&db, req.run);
        let head = db.head().unwrap();
        let outcome = command(&home, &cfg, &db, &recover(req.run));
        assert_eq!(outcome.is_ok(), allowed);
        if allowed {
            let s = Office::snapshot(&db).unwrap();
            assert_eq!(s.items[0].candidate, "late");
            assert_eq!(s.native.pending(), None);
            assert_eq!(s.native.view("new", false, Some(1))["used"], 1);
        } else {
            pending(&db, req.run);
            assert_eq!(db.head().unwrap(), head);
        }
    }
}
