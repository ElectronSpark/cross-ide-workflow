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

fn register_paid_fixture(home: &Path, cfg: &Config, db: &SqliteLedger, job: u64) {
    command(
        home,
        cfg,
        db,
        &serde_json::to_vec(&json!({
            "op":"new","request":format!("{job:036}"),"title":format!("pilot {job}"),
            "detail":format!("paid fixture {job}")
        }))
        .unwrap(),
    )
    .unwrap();
}

fn permit_fixture(s: &mut Office, job: u64) {
    let gate = s.native.view("test", false, Some(job));
    s.native
        .apply(
            &json!({"op":"codex_budget","version":gate["version"],"limit":3,
                "until":now()+600,"evidence":"offline fixture","groups":[job]}),
            "test",
            now(),
            &[job],
        )
        .unwrap();
}

fn route_fixture(job: u64) -> deepseek::Route {
    deepseek::parse(&json!({"job":job,"maker":"deepseek-harness",
        "review":"codex","model":deepseek::MODEL,"paid_calls":1,"max_tokens":2048,
        "runtime_sha256":"a".repeat(64),"disconnect_after_save":true}))
    .unwrap()
}

fn reserve_paid_fixture(db: &SqliteLedger, idx: usize, job: u64) -> Request {
    db.transact(|tx| {
        let mut office = Office::get(tx)?;
        permit_fixture(&mut office, job);
        office.native.dual = Some(route_fixture(job));
        office.put(tx)?;
        dispatch_checked(tx, idx, Some("test"))
    })
    .unwrap()
}

fn account_view(db: &SqliteLedger) -> Value {
    db.transact(|tx| Ok(resource_center::view(tx, &Office::get(tx)?, "test")?["models"].clone()))
        .unwrap()
}

#[test]
fn early_stream_observation_needs_the_original_ticket_and_exited_processes() {
    let (temp, cfg, db) = setup();
    let home = temp.path().join("pilot");
    register_paid_fixture(&home, &cfg, &db, 1);
    let req = reserve_paid_fixture(&db, 0, 1);
    let dir = simulated_worker(&home, &db, &req);
    let job = &Office::snapshot(&db).unwrap().items[0];
    let mut note = json!({"job":1,"run":req.run,"cause":"missing_usage",
        "input_sha256":recovery::digest(&serde_json::to_vec(&req).unwrap()),
        "started_sha256":recovery::digest(b"137\n")});
    let write = |note: &Value| {
        fs::write(
            dir.join("maker-fault.json"),
            serde_json::to_vec(note).unwrap(),
        )
        .unwrap();
    };
    let never: fn(u32) -> bool = |_| panic!("cannot probe an unbound or non-stream failure");
    let early = |probe: fn(u32) -> bool| recovery::terminated_maker(&home, &db, "test", job, probe);
    assert!(!early(never));
    for cause in [
        "preflight_expired",
        "no_reply",
        "protocol",
        "timeout",
        "private",
    ] {
        note["cause"] = json!(cause);
        write(&note);
        assert!(!early(never));
    }
    note["cause"] = json!("missing_usage");
    for key in ["input_sha256", "started_sha256"] {
        let mut wrong = note.clone();
        wrong[key] = json!("a".repeat(64));
        write(&wrong);
        assert!(!early(never));
    }
    write(&note);
    assert!(!recovery::terminated_maker(&home, &db, "new", job, never));
    assert!(!early(|_| false));
    assert!(!result_present(&home, job).unwrap());
    assert!(early(|pid| pid == 137));
    let before = now();
    assert!(
        recovery::reconcile(&home, &db, 0, "test", job, false)
            .unwrap()
            .is_none()
    );
    pending(&db, req.run);
    assert!(watch_until(&db, "test").unwrap().unwrap() >= before + 120);
    assert_eq!(Office::snapshot(&db).unwrap().native.deepseek_used, 1);
}

#[test]
fn maker_diagnostic_does_not_wake_release_or_override_the_original_outbox() {
    let (temp, cfg, db) = setup();
    let home = temp.path().join("pilot");
    register_paid_fixture(&home, &cfg, &db, 1);
    let req = reserve_paid_fixture(&db, 0, 1);
    let dir = simulated_worker(&home, &db, &req);
    let note = json!({"job":1,"run":req.run,"cause":"missing_usage",
        "input_sha256":recovery::digest(&serde_json::to_vec(&req).unwrap()),
        "started_sha256":recovery::digest(b"137\n")});
    save(
        &dir.join("maker-fault.json"),
        &serde_json::to_vec(&note).unwrap(),
    )
    .unwrap();
    pump(&home, &cfg, &db).unwrap();
    assert_eq!(Office::snapshot(&db).unwrap().items[0].state, "running");
    expire_operation(&db);
    pump(&home, &cfg, &db).unwrap();
    pending(&db, req.run);
    let events = audit_run(&db, req.run);
    let facts = &events.last().unwrap()["facts"];
    assert_eq!(facts["present"], false);
    assert_eq!(facts["maker_fault"]["cause"], "missing_usage");
    assert_eq!(facts["maker_fault"]["generation"], "unconfirmed");
    assert!(watch_until(&db, "test").unwrap().is_some());
    deepseek::run(&cfg, &dir, &req, req.maker.as_ref().unwrap()).unwrap();
    pump(&home, &cfg, &db).unwrap();
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].candidate, "candidate-S7-A1");
    assert_eq!(s.native.deepseek_used, 1);
    assert!(audit_run(&db, req.run).last().unwrap()["facts"]["provider"]["maker_fault"].is_null());
}

#[test]
fn outbox_arriving_during_the_exit_probe_wins_over_early_observation() {
    let (temp, cfg, db) = setup();
    let home = temp.path().join("pilot");
    register_paid_fixture(&home, &cfg, &db, 1);
    let req = reserve_paid_fixture(&db, 0, 1);
    let dir = simulated_worker(&home, &db, &req);
    let job = &Office::snapshot(&db).unwrap().items[0];
    let note = json!({"job":1,"run":req.run,"cause":"stream_expired",
        "input_sha256":recovery::digest(&serde_json::to_vec(&req).unwrap()),
        "started_sha256":recovery::digest(b"137\n")});
    save(
        &dir.join("maker-fault.json"),
        &serde_json::to_vec(&note).unwrap(),
    )
    .unwrap();
    assert!(!recovery::terminated_maker(&home, &db, "test", job, |_| {
        deepseek::run(&cfg, &dir, &req, req.maker.as_ref().unwrap()).unwrap();
        true
    }));
    assert!(result_present(&home, job).unwrap());
    pump(&home, &cfg, &db).unwrap();
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].candidate, "candidate-S7-A1");
    assert_eq!(s.native.deepseek_used, 1);
    assert!(
        audit_run(&db, req.run)
            .iter()
            .all(|v| v["event"] != "uncertain")
    );
}

#[test]
fn independent_jobs_can_each_reserve_once_until_account_exhaustion() {
    let (temp, cfg, db) = setup();
    let home = temp.path().join("pilot");
    for (idx, job) in (1..=3_u64).enumerate() {
        register_paid_fixture(&home, &cfg, &db, job);
        let req = reserve_paid_fixture(&db, idx, job);
        assert_eq!(account_view(&db)["paid_starts"], job);
        assert!(
            db.transact(|tx| dispatch_checked(tx, idx, Some("test")))
                .is_err()
        );
        let dir = simulated_worker(&home, &db, &req);
        deepseek::run(&cfg, &dir, &req, req.maker.as_ref().unwrap()).unwrap();
        pump(&home, &cfg, &db).unwrap();

        let check = db
            .transact(|tx| dispatch_checked(tx, idx, Some("test")))
            .unwrap();
        assert!(check.maker.is_none());
        let thread = session(check.run);
        finish(&db, idx, &check, "CLEAN", &thread);
        let review = db
            .transact(|tx| dispatch_checked(tx, idx, Some("test")))
            .unwrap();
        assert!(review.maker.is_none());
        finish(&db, idx, &review, "PASS\n已核对候选", &thread);
        send(&db, &cfg, 10 + job, "accept", job, 1).unwrap();
        let view = account_view(&db);
        assert_eq!(view["paid_budget"], "account");
        assert_eq!(view["account_status"], "unknown");
        assert_eq!(view["paid_starts"], job);
        assert!(view["account_balance"].is_null());
    }
}

#[test]
fn original_exhaustion_survives_reopen_and_gates_only_paid_production() {
    let (temp, cfg, db) = setup();
    let home = temp.path().join("pilot");
    register_paid_fixture(&home, &cfg, &db, 1);
    let req = reserve_paid_fixture(&db, 0, 1);
    let t = req.maker.as_ref().unwrap();
    let dir = simulated_worker(&home, &db, &req);
    expire_operation(&db);
    pump(&home, &cfg, &db).unwrap();
    pending(&db, req.run);
    assert_eq!(account_view(&db)["account_status"], "unknown");

    // The same wrapper saves the terminal reply, then loses the result transport.
    deepseek::save_exhaustion(&dir, t).unwrap();
    assert!(!dir.join("result.json").exists());
    pump(&home, &cfg, &db).unwrap();
    let proof = json!({"job":1,"run":req.run,"operation":json!(t)["operation"]});
    let events = audit_run(&db, req.run);
    assert_eq!(events.len(), 4);
    let receipt = events.last().unwrap();
    assert_eq!(receipt["event"], "receipt");
    assert_eq!(receipt["facts"]["source"], "late");
    assert_eq!(receipt["facts"]["provider"]["account_exhaustion"], proof);
    assert_eq!(receipt["facts"]["reconnected"], true);
    assert_eq!(receipt["facts"]["valid"], false);
    drop(db);

    let db = open(&home).unwrap();
    let office = Office::snapshot(&db).unwrap();
    assert_eq!(office.items[0].state, "blocked");
    assert_eq!(office.items[0].run, req.run);
    assert_eq!(office.native.pending(), None);
    assert_eq!(executor_seat(&db).unwrap()["state"], "free");
    let view = account_view(&db);
    assert_eq!(view["paid_budget"], "account");
    assert_eq!(view["account_status"], "exhausted");
    assert_eq!(view["account_exhaustion"], proof);
    assert_eq!(view["paid_starts"], 1);
    assert!(view["account_balance"].is_null());

    register_paid_fixture(&home, &cfg, &db, 2);
    db.transact(|tx| {
        let mut office = Office::get(tx)?;
        permit_fixture(&mut office, 2);
        let queued = &office.items[1];
        office.native.dual = Some(route_fixture(2));
        assert_eq!(
            resource_center::models::legacy(tx, &office, queued).unwrap_err(),
            deepseek::ACCOUNT_EXHAUSTED
        );
        office.native.dual = None;
        assert_eq!(resource_center::models::legacy(tx, &office, queued).unwrap().executor, "codex");
        for (paid_calls, allow_failover) in [(1, false), (1, true), (0, false)] {
            let grant = resource_center::models::freeze(tx, &office, &json!({"job":2,"version":0,
                "complexity":"simple","paid_calls":paid_calls,"allow_failover":allow_failover,
                "allow_revision":false,"runtime_sha256":if paid_calls==1 {"a".repeat(64)} else {String::new()}
            }), &json!(3)).unwrap();
            let pick = grant.choose(tx, &office, queued, &cfg);
            if paid_calls == 1 && !allow_failover {
                assert_eq!(pick.unwrap_err(), deepseek::ACCOUNT_EXHAUSTED);
            } else {
                let pick = pick.unwrap();
                assert_eq!(pick.executor, "codex");
                assert_eq!(pick.fallback, allow_failover);
            }
        }
        office.put(tx)
    })
    .unwrap();
    assert_eq!(account_view(&db)["account_exhaustion"], proof);
    assert_eq!(account_view(&db)["paid_starts"], 1);
    assert_eq!(audit_run(&db, req.run), events);
}

#[test]
fn rate_limit_does_not_exhaust_account_and_unbound_exhaustion_cannot_settle() {
    for fault in [
        "DeepSeek 暂时限流，禁止自动重发",
        deepseek::ACCOUNT_EXHAUSTED,
    ] {
        let (temp, cfg, db) = setup();
        let home = temp.path().join("pilot");
        register_paid_fixture(&home, &cfg, &db, 1);
        let req = reserve_paid_fixture(&db, 0, 1);
        let dir = simulated_worker(&home, &db, &req);
        save(
            &dir.join("result.json"),
            &serde_json::to_vec(&ResultFile {
                meter: None,
                run: req.run,
                thread: String::new(),
                text: String::new(),
                fault: fault.into(),
            })
            .unwrap(),
        )
        .unwrap();
        pump(&home, &cfg, &db).unwrap();
        if fault == deepseek::ACCOUNT_EXHAUSTED {
            pending(&db, req.run);
        } else {
            let office = Office::snapshot(&db).unwrap();
            assert_eq!(office.items[0].state, "blocked");
            assert_eq!(office.native.pending(), None);
            assert_eq!(office.items[0].error, fault);
        }
        let view = account_view(&db);
        assert_eq!(view["account_status"], "unknown");
        assert_eq!(view["paid_starts"], 1);
        assert!(view["account_exhaustion"].is_null());
    }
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
