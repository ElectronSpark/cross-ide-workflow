use super::*;
mod identity_tests;
mod receipt_tests;

fn session(n: u64) -> String {
    format!("00000000-0000-4000-8000-{n:012x}")
}

#[test]
fn assignment_only_goes_to_a_work_packet_before_self_check() {
    let mut j = Job {
        title: "test".into(),
        detail: "original requirements".into(),
        phase: "work".into(),
        ..Job::default()
    };
    j.plan.brief = "new scoped brief".into();
    let req = make_request(&j).unwrap();
    assert!(req.prompt.contains(&j.detail) && req.prompt.contains(&j.plan.brief));
    assert!(req.prompt.contains("ESCALATE") && req.prompt.contains("BLOCKED"));
    assert!(req.prompt.contains(WORK_SCOPE) && !req.prompt.contains(REVIEW_SCOPE));
    j.phase = "check".into();
    let check = make_request(&j).unwrap();
    assert!(!check.prompt.contains(&j.detail) && !check.prompt.contains(&j.plan.brief));
    assert!(!check.prompt.contains("ESCALATE") && !check.prompt.contains("BLOCKED"));
    for version in [PromptProtocol::Unversioned, PromptProtocol::Reports] {
        assert_eq!(
            check.prompt,
            make_request_version(&j, version).unwrap().prompt
        );
    }
}

#[test]
fn scoped_review_checks_the_current_contract_and_can_still_return_a_counterexample() {
    let (_temp, cfg, db) = setup();
    send(&db, &cfg, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "仅乙", &session(1));
    let check = launch(&db, 0);
    finish(&db, 0, &check, "CLEAN", &session(2));
    let review = launch(&db, 0);
    for operation in [&work, &check, &review] {
        let reservation = &audit_run(&db, operation.run)[0]["facts"];
        assert_eq!(reservation["escalation_protocol"], 2);
        assert_eq!(
            reservation["input_sha256"],
            recovery::digest(&serde_json::to_vec(operation).unwrap())
        );
    }
    assert_eq!(review.resume, session(2));
    assert!(review.prompt.contains(REVIEW_SCOPE) && !review.prompt.contains(WORK_SCOPE));
    assert!(review.prompt.contains("必须 RETURN") && review.prompt.contains("对应条款"));
    assert!(review.prompt.contains("不得把新增假设") && review.prompt.contains("输入域"));
    let mut j = Office::snapshot(&db).unwrap().items.remove(0);
    j.reason = "作者讨论".into();
    j.review = "旧意见".into();
    j.prior.push(json!({"candidate":"旧候选"}));
    assert_eq!(make_request(&j).unwrap().prompt, review.prompt);
    let verdict = "RETURN\n甲|提供甲|仅乙\n本条款明确列出甲";
    finish(&db, 0, &review, verdict, &session(2));
    let revised = &Office::snapshot(&db).unwrap().items[0];
    assert_eq!(revised.phase, "work");
    assert_eq!(revised.checks, 1);
    assert_eq!(revised.review, verdict);
    assert!(make_request(revised).unwrap().prompt.contains(WORK_SCOPE));

    // Fixed UTF-8 hashes from the pre-v2 host, independent of the recovery builder.
    j.title = "T".into();
    j.detail = "D".into();
    j.plan.brief.clear();
    j.reason = "R".into();
    j.candidate = "C".into();
    for (version, work_hash, review_hash) in [
        (
            PromptProtocol::Unversioned,
            "bdd8a0ed01454d8d09370a86186830686777701abc7a4ed19aca1422077627c5",
            "769c96eb82c826cc96134addf66ecfc2eb6266d3c972996c9eb77497822f4e88",
        ),
        (
            PromptProtocol::Reports,
            "23ce6786f546365d4d60840a7a432d834dc39f03d0374f0d091a9dc88ddce496",
            "6decb17955ebec86b15f7d7296669b8e31093802ee4178464b9cdcbb3abc5d79",
        ),
    ] {
        for (phase, expected) in [("work", work_hash), ("review", review_hash)] {
            j.phase = phase.into();
            let original = make_request_version(&j, version).unwrap();
            assert_eq!(recovery::digest(original.prompt.as_bytes()), expected);
            assert_ne!(original.prompt, make_request(&j).unwrap().prompt);
        }
    }
}

const ESCALATION_REPLY: &str = concat!(
    "ESCALATE\n",
    r#"{"kind":"scope","severity":2,"complexity":"complex","modules":["workflow-host"],"evidence":"此项依赖另一个验收条件","proposal":"请复核当前范围"}"#,
);
const BLOCKED_REPLY: &str = concat!(
    "BLOCKED\n",
    r#"{"kind":"blocked","severity":2,"complexity":"simple","modules":["workflow-host"],"evidence":"原要求缺少验收环境","proposal":"请补充受测环境"}"#,
);

#[test]
fn escalation_work_holds_the_original_task_without_freezing_an_author() {
    let (_temp, cfg, db) = setup();
    send(&db, &cfg, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, ESCALATION_REPLY, &session(1));

    let s = Office::snapshot(&db).unwrap();
    let j = &s.items[0];
    assert_eq!(j.state, "blocked");
    assert_eq!(j.phase, "work");
    assert_eq!(j.owner, REPORT_OWNER);
    assert_eq!(j.run, work.run);
    assert!(j.candidate.is_empty() && j.author.is_empty());
    assert_eq!(s.native.pending(), None);
    assert_eq!(s.native.view("test", false, Some(1))["remaining"], 0);
    assert_eq!(executor_seat(&db).unwrap()["state"], "free");
    db.transact(|tx| {
        assert!(super::super::escalation::pending(tx, 1)?);
        let project = contexts::for_job(tx, &s, j.id)?.inspect()?;
        let task = project.get(TaskId(j.task)).unwrap();
        assert!(task.history().is_empty());
        assert_eq!(task.ticket().unwrap().owner, WORKER.actor);
        Ok(())
    })
    .unwrap();

    let head = db.head().unwrap();
    for (n, op) in ["retry", "accept", "return", "split"]
        .into_iter()
        .enumerate()
    {
        assert!(send(&db, &cfg, (n + 2) as u64, op, j.id, j.attempt).is_err());
    }
    assert_eq!(head, db.head().unwrap());
}

#[test]
fn escalation_review_returns_existing_branch_and_stops_automatic_revision() {
    for thread_matches in [true, false] {
        let (_temp, cfg, db) = setup();
        send(&db, &cfg, 1, "new", 0, 0).unwrap();
        let work = launch(&db, 0);
        finish(&db, 0, &work, "候选", &session(1));
        let check = launch(&db, 0);
        finish(&db, 0, &check, "CLEAN", &session(2));
        let review = launch(&db, 0);
        assert!(review.prompt.contains("PASS") && review.prompt.contains("ESCALATE"));
        let before = Office::snapshot(&db).unwrap();
        let reviewer = if thread_matches {
            session(2)
        } else {
            session(3)
        };
        finish(&db, 0, &review, BLOCKED_REPLY, &reviewer);
        let s = Office::snapshot(&db).unwrap();
        let j = &s.items[0];
        let operations = audit_run(&db, review.run);
        let receipt = &operations.last().unwrap()["facts"];
        assert_eq!(j.candidate, "候选");
        assert_eq!(receipt["valid"], thread_matches);
        db.transact(|tx| {
            assert_eq!(super::super::escalation::pending(tx, j.id)?, thread_matches);
            let project = contexts::for_job(tx, &s, j.id)?.inspect()?;
            let task = project.get(TaskId(j.task)).unwrap();
            let branch = task.history().last().unwrap().reviews.first().unwrap();
            if thread_matches {
                assert!(matches!(
                    branch.decision.as_ref().unwrap().verdict,
                    Verdict::Return(_)
                ));
            } else {
                assert!(branch.open());
            }
            Ok(())
        })
        .unwrap();
        if thread_matches {
            assert_eq!(j.owner, REPORT_OWNER);
            assert_eq!(j.state, "returned");
            assert_eq!(j.phase, "work");
            assert_eq!(j.review, REPORT_REVIEW_NOTE);
            assert_eq!(j.reason, REPORT_REVIEW_NOTE);
            assert_eq!(j.prior[0]["review"], REPORT_REVIEW_NOTE);
            assert!(j.binding.is_none());
            assert_eq!(receipt["binding"], json!(before.items[0].binding));
            assert_eq!(s.native.view("test", false, Some(1))["remaining"], 0);
            assert!(send(&db, &cfg, 2, "retry", j.id, j.attempt).is_err());
        } else {
            assert_eq!(j.state, "blocked");
            assert_eq!(j.phase, "review");
            assert!(j.review.is_empty());
        }
    }
}

#[test]
fn escalation_malformed_signal_is_never_a_work_candidate() {
    let (_temp, cfg, db) = setup();
    send(&db, &cfg, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "ESCALATE\n{}", &session(1));
    let s = Office::snapshot(&db).unwrap();
    let j = &s.items[0];
    assert_eq!(j.state, "blocked");
    assert!(j.error.contains("升级上报格式无效"));
    assert!(j.candidate.is_empty() && j.author.is_empty());
    assert_eq!(s.native.view("test", false, Some(1))["remaining"], 0);
    assert!(
        !db.transact(|tx| super::super::escalation::pending(tx, 1))
            .unwrap()
    );
}

#[test]
fn stale_retry_cannot_retry_new_run_with_same_attempt() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let w = launch(&db, 0);
    finish(&db, 0, &w, "候选", &session(1));

    let r = launch(&db, 0);
    finish(&db, 0, &r, "CONTAMINATED", &session(2));
    let bytes = serde_json::to_vec(&json!({
        "op": "retry",
        "request": "f".repeat(36),
        "id": 1,
        "attempt": 1,
        "run": r.run,
        "reason": "核对"
    }))
    .unwrap();

    send(&db, &c, 2, "retry", 1, 1).unwrap();
    let r2 = launch(&db, 0);
    finish(&db, 0, &r2, "CONTAMINATED", &session(3));
    assert_ne!(r.run, r2.run);

    let before = Office::snapshot(&db).unwrap();
    assert!(command(Path::new("."), &c, &db, &bytes).is_err());
    assert_eq!(before, Office::snapshot(&db).unwrap());
}

#[test]
fn dispatch_interrupted_before_spawn_seals_old_operation() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    db.transact(|tx| {
        let mut state = Office::get(tx)?;
        state.items[0].updated = 1;
        state.put(tx)
    })
    .unwrap();
    pump(&home, &c, &db).unwrap();
    assert_eq!(Office::snapshot(&db).unwrap().items[0].state, "blocked");
    let events = audit_run(&db, work.run);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["event"], "sealed");
    assert_eq!(events[1]["facts"]["retry"], false);
    assert!(codex::launch(&home, &c, &work).is_err());
    send(&db, &c, 2, "retry", 1, 1).unwrap();
    cycle(&db, 0, "PASS\n依据");
    send(&db, &c, 3, "accept", 1, 2).unwrap();
}
#[test]
fn valid_backup_at_stop_and_no_false_replay() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    let data = serde_json::to_vec(&json!({"op":"backup","request":"a".repeat(36)})).unwrap();
    command(&home, &c, &db, &data).unwrap();
    let seq = db.head().unwrap().revision;
    command(&home, &c, &db, &data).unwrap();
    fs::write(
        home.join(format!("backups/snapshot-{seq}/records")),
        b"invalid",
    )
    .unwrap();
    assert!(command(&home, &c, &db, &data).is_err());
    let data = serde_json::to_vec(&json!({"op":"stop","request":"b".repeat(36)})).unwrap();
    assert_eq!(command(&home, &c, &db, &data).unwrap(), "stop");
    let head = db.head().unwrap();
    drop(db);
    restore(&home, head.revision).unwrap();
    assert_eq!(open(&home).unwrap().head().unwrap(), head);
}

fn setup() -> (tempfile::TempDir, Config, SqliteLedger) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("pilot");
    let root = temp.path().join("code");
    fs::create_dir(&root).unwrap();
    init(
        &home,
        "pilot",
        root.to_str().unwrap(),
        &"a".repeat(40),
        17135,
        std::env::current_exe().unwrap().to_str().unwrap(),
    )
    .unwrap();
    let cfg = Config::load(&home).unwrap();
    let db = open(&home).unwrap();
    (temp, cfg, db)
}
fn send(db: &SqliteLedger, c: &Config, id: u64, op: &str, item: u64, n: u64) -> R<String> {
    let run = Office::snapshot(db)?
        .items
        .iter()
        .find(|p| p.id == item)
        .map_or(0, |p| p.run);
    command(Path::new("."),c,db,&serde_json::to_vec(&json!({"op":op,"request":format!("{id:036}"),"id":item,"attempt":n,"run":run,"title":"验证","detail":"约束\n- 甲\n- 乙","reason":"核对了具体依据"})).unwrap())
}
fn launch(db: &SqliteLedger, i: usize) -> Request {
    grant_calls(db, "test");
    db.transact(|tx| dispatch_checked(tx, i, Some("test")))
        .unwrap()
}
fn finish(db: &SqliteLedger, i: usize, r: &Request, text: &str, thread: &str) {
    db.transact(|tx| {
        receive(
            tx,
            i,
            &ResultFile {
                meter: None,
                run: r.run,
                text: text.into(),
                thread: thread.into(),
                fault: String::new(),
            },
        )
    })
    .unwrap()
}
fn cycle(db: &SqliteLedger, i: usize, status: &str) {
    let work = launch(db, i);
    finish(db, i, &work, "候选", &session(work.run));
    let check = launch(db, i);
    assert!(!check.prompt.contains("约束"));
    let thread = session(check.run);
    finish(db, i, &check, "CLEAN", &thread);
    let review = launch(db, i);
    assert_eq!(review.resume, thread);
    assert!(!review.prompt.contains("核对了具体依据"));
    finish(db, i, &review, status, &thread);
}

fn grant_preflight_fixture(db: &SqliteLedger, cfg: &Config, specialized: bool) {
    let input = json!({
        "op":"new","request":format!("{:036}", 1),"title":"模型预检",
        "detail":"核对单项模型预检"
    });
    command(
        Path::new("."),
        cfg,
        db,
        &serde_json::to_vec(&input).unwrap(),
    )
    .unwrap();
    let current = Office::snapshot(db).unwrap();
    assert_eq!(current.items.len(), 1);
    assert_eq!((current.items[0].id, current.items[0].group), (1, 1));
    if !specialized {
        grant_calls(db, "test");
        return;
    }
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        let model_version = resource_center::view(tx, &s, "test")?["models"]["version"]
            .as_u64()
            .ok_or(Error::InvalidData)?;
        let channel_version = s.native.view("test", s.paused, Some(1))["version"]
            .as_u64()
            .ok_or(Error::InvalidData)?;
        let grant = resource_center::models::freeze(
            tx,
            &s,
            &json!({"job":1,"version":model_version,"complexity":"simple","paid_calls":0,
                "allow_failover":false,"allow_revision":false,"runtime_sha256":""}),
            &json!(3),
        )
        .unwrap();
        s.native
            .apply(
                &json!({"op":"codex_budget","version":channel_version,"limit":3,"until":now()+600,
                "evidence":"offline model selection fixture","groups":[1]}),
                "test",
                now(),
                &[1],
            )
            .unwrap();
        s.native.models = Some(grant);
        s.put(tx)
    })
    .unwrap();
}

#[test]
fn preflight_decides_once_per_phase_for_each_channel() {
    use resource_center::models::{LEGACY_DECISIONS, SPECIALIZED_DECISIONS};

    for specialized in [false, true] {
        let (_temp, cfg, db) = setup();
        grant_preflight_fixture(&db, &cfg, specialized);
        let mut check_thread = String::new();
        for (phase, result) in [
            ("work", "候选"),
            ("check", "CLEAN"),
            ("review", "PASS\n已核对候选"),
        ] {
            let before = Office::snapshot(&db).unwrap();
            assert_eq!(before.items[0].phase, phase);
            LEGACY_DECISIONS.with(|count| count.set(0));
            SPECIALIZED_DECISIONS.with(|count| count.set(0));
            let req = db
                .transact(|tx| dispatch_in_tx(tx, 0, Some("test"), Some(&cfg)))
                .unwrap()
                .unwrap();
            LEGACY_DECISIONS
                .with(|count| assert_eq!(count.get(), u32::from(u8::from(!specialized))));
            SPECIALIZED_DECISIONS
                .with(|count| assert_eq!(count.get(), u32::from(u8::from(specialized))));
            let pick = req.selection.as_ref().unwrap();
            assert_eq!(pick.tier, "standard");
            assert_eq!(pick.executor, "codex");
            let audit = audit_run(&db, req.run);
            assert_eq!(audit.len(), 1);
            assert_eq!(audit[0]["event"], "reserved");
            assert_eq!(audit[0]["phase"], phase);
            assert_eq!(audit[0]["facts"]["selection"], json!(pick));
            assert_eq!(executor_seat(&db).unwrap()["state"], "held");
            let thread = match phase {
                "check" => {
                    check_thread = session(req.run);
                    check_thread.clone()
                }
                "review" => {
                    assert_eq!(req.resume, check_thread);
                    check_thread.clone()
                }
                _ => session(req.run),
            };
            finish(&db, 0, &req, result, &thread);
        }
        let after = Office::snapshot(&db).unwrap();
        assert_eq!(after.items[0].state, "acceptance");
        assert_eq!(after.native.view("test", false, Some(1))["used"], 3);
        assert_eq!(after.native.pending(), None);
    }
}

#[test]
fn failed_model_preflight_does_not_reserve() {
    use resource_center::models::{LEGACY_DECISIONS, SPECIALIZED_DECISIONS};

    let (_temp, cfg, db) = setup();
    grant_preflight_fixture(&db, &cfg, true);
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        s.native.models.as_mut().unwrap().role_bindings = None;
        s.put(tx)
    })
    .unwrap();

    let before = Office::snapshot(&db).unwrap();
    let seat = executor_seat(&db).unwrap();
    assert_eq!(seat["state"], "free");
    let audit = || {
        db.transact(|tx| {
            let office = Office::get(tx)?;
            Ok(command_center::view(tx, &office, "test")?["audit"]["operations"].clone())
        })
        .unwrap()
    };
    let operations = audit();
    LEGACY_DECISIONS.with(|count| count.set(0));
    SPECIALIZED_DECISIONS.with(|count| count.set(0));
    assert!(
        db.transact(|tx| dispatch_in_tx(tx, 0, Some("test"), Some(&cfg)))
            .unwrap()
            .is_none()
    );
    LEGACY_DECISIONS.with(|count| assert_eq!(count.get(), 0));
    SPECIALIZED_DECISIONS.with(|count| assert_eq!(count.get(), 1));
    let after = Office::snapshot(&db).unwrap();
    assert_eq!(after.items, before.items);
    assert_eq!(after.native.pending(), None);
    let channel = after.native.view("test", false, Some(1));
    assert_eq!(channel["used"], 0);
    assert_eq!(channel["remaining"], 0);
    assert_eq!(executor_seat(&db).unwrap(), seat);
    assert_eq!(audit(), operations);
    assert!(after.history[0].message.contains("模型预检未通过，未启动"));
}

#[test]
fn legacy_misgroup_requires_explicit_split_then_separate_retry() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    for n in 1..=5 {
        let w = launch(&db, 0);
        finish(&db, 0, &w, &format!("修订 {n}"), &session(w.run));
        let pre = launch(&db, 0);
        let judge = session(pre.run);
        finish(&db, 0, &pre, "CLEAN", &judge);
        let review = launch(&db, 0);
        let old = ResultFile {
            meter: None,
            run: review.run,
            thread: judge,
            text: format!("RETURN\n反例 {n}"),
            fault: String::new(),
        };
        db.transact(|tx| {
            receive_classified(
                tx,
                0,
                &old,
                |_| "REVIEW".into(),
                Delivery::OnTime,
                &Value::Null,
            )
        })
        .unwrap();
        if (2..5).contains(&n) {
            send(&db, &c, n, "retry", 1, n).unwrap();
        }
    }
    assert!(send(&db, &c, 6, "retry", 1, 5).is_err());
    let before = Office::snapshot(&db).unwrap();
    send(&db, &c, 7, "split", 1, 5).unwrap();
    let after = Office::snapshot(&db).unwrap();
    assert_eq!(before.items[0].prior, after.items[0].prior);
    assert_eq!(after.items[0].state, "returned");
    assert!(send(&db, &c, 8, "split", 1, 5).is_err());
    send(&db, &c, 9, "retry", 1, 5).unwrap();
    cycle(&db, 0, "PASS\n核实");
    send(&db, &c, 10, "accept", 1, 6).unwrap();
}
#[test]
fn sequential_replay_reopen_and_next_goal() {
    let (temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let s = Office::snapshot(&db).unwrap();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    assert!(send(&db, &c, 1, "pause", 0, 0).is_err());
    assert_eq!(Office::snapshot(&db).unwrap(), s);
    assert!(db.transact(|tx| dispatch(tx, 1)).is_err());
    cycle(&db, 0, "PASS\n依据");
    drop(db);
    let db = open(&temp.path().join("pilot")).unwrap();
    send(&db, &c, 2, "return", 1, 1).unwrap();
    cycle(&db, 0, "PASS\n再次核对");
    assert!(send(&db, &c, 3, "accept", 1, 1).is_err());
    send(&db, &c, 4, "accept", 1, 2).unwrap();
    send(&db, &c, 4, "accept", 1, 2).unwrap();
    cycle(&db, 1, "PASS\n依据");
    send(&db, &c, 5, "accept", 2, 1).unwrap();
    send(&db, &c, 6, "new", 0, 0).unwrap();
    cycle(&db, 2, "PASS\n依据");
    assert_eq!(Office::snapshot(&db).unwrap().items[2].state, "acceptance");
}
#[test]
fn contaminated_review_gets_no_packet() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let r = launch(&db, 0);
    finish(&db, 0, &r, "绝密候选", &session(1));
    for (i, text, who) in [(2, "CONTAMINATED", session(2)), (3, "CLEAN", session(1))] {
        let check = launch(&db, 0);
        assert!(!check.prompt.contains("绝密候选"));
        finish(&db, 0, &check, text, &who);
        let s = Office::snapshot(&db).unwrap();
        assert!(s.items[0].binding.is_none());
        assert_eq!(s.items[0].state, "blocked");
        send(&db, &c, i, "retry", 1, 1).unwrap();
    }
    let check = launch(&db, 0);
    finish(&db, 0, &check, "CLEAN", &session(3));
    let r = launch(&db, 0);
    assert_eq!(r.resume, session(3));
    assert!(r.prompt.contains("绝密候选"));
    finish(&db, 0, &r, "PASS\n入侵", &session(1));
    assert_eq!(Office::snapshot(&db).unwrap().items[0].state, "blocked");
}
#[test]
fn double_return_requires_intervention() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    cycle(&db, 0, "RETURN\n缺少甲");
    cycle(&db, 0, "RETURN\n缺少乙");
    assert!(db.transact(|tx| dispatch(tx, 0)).is_err());
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].prior.len(), 2);
    assert_eq!(s.items[0].state, "returned");
    send(&db, &c, 2, "retry", 1, 2).unwrap();
    cycle(&db, 0, "PASS\n核实通过");
    send(&db, &c, 3, "accept", 1, 3).unwrap();
}
#[test]
fn failed_execution_reuses_lease() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    let checkpoint = || {
        db.transact(|tx| tx.get("schedule", "progress-1"))
            .unwrap()
            .unwrap()
    };
    let started = checkpoint();
    db.transact(|tx| {
        receive(
            tx,
            0,
            &ResultFile {
                meter: None,
                run: work.run,
                text: "".into(),
                thread: "".into(),
                fault: "中断".into(),
            },
        )
    })
    .unwrap();
    assert_eq!(started, checkpoint());
    send(&db, &c, 2, "retry", 1, 1).unwrap();
    cycle(&db, 0, "PASS\n通过");
    send(&db, &c, 3, "accept", 1, 2).unwrap();
}

#[test]
fn distinct_repro_is_not_a_fifth_occurrence_of_another_failure() {
    assert_eq!(case_label("A | B | C\n补充甲"), case_label("a|b|c\n补充乙"));
    assert_ne!(case_label("a|b|c"), case_label("a|b|d"));
    assert_ne!(case_label("A"), case_label("B"));
}

fn expire_operation(db: &SqliteLedger) {
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        s.items[0].updated = 1;
        s.put(tx)
    })
    .unwrap();
}

fn simulated_worker(home: &Path, db: &SqliteLedger, req: &Request) -> PathBuf {
    db.transact(|tx| {
        let s = Office::get(tx)?;
        let j = s.items.iter().find(|j| j.run == req.run).unwrap();
        operation(
            tx,
            j,
            "launched",
            json!({
                "wrapper":true,"started_sha256":recovery::digest(b"137\n")
            }),
        )
    })
    .unwrap();
    original_files(home, req)
}

fn original_files(home: &Path, req: &Request) -> PathBuf {
    let dir = home.join("runs").join(req.run.to_string());
    fs::create_dir(&dir).unwrap();
    save(&dir.join("input.json"), &serde_json::to_vec(req).unwrap()).unwrap();
    save(&dir.join("started"), b"137\n").unwrap();
    dir
}

fn late_reply(run: u64) -> Vec<u8> {
    serde_json::to_vec(&json!({"run":run,"text":"late","thread":"00000000-0000-4000-8000-000000000aaa","fault":""})).unwrap()
}

fn audit_run(db: &SqliteLedger, run: u64) -> Vec<Value> {
    db.transact(|tx| {
        let office = Office::get(tx)?;
        let model = command_center::view(tx, &office, "test")?;
        let mut rows: Vec<_> = model["audit"]["operations"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|r| r["run"] == run)
            .cloned()
            .collect();
        rows.sort_by_key(|row| row["id"].as_u64().unwrap());
        Ok(rows)
    })
    .unwrap()
}

#[test]
fn audit_rolls_back_with_reservation_and_receipt_and_keeps_the_original_phase() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    grant_calls(&db, "test");
    let before = db.head().unwrap();
    let cancelled = db.transact(|tx| {
        dispatch_checked(tx, 0, Some("test"))?;
        Err::<(), _>(Error::Pending)
    });
    assert!(cancelled.is_err());
    assert_eq!(db.head().unwrap(), before);
    let work = db
        .transact(|tx| dispatch_checked(tx, 0, Some("test")))
        .unwrap();
    let reserved = audit_run(&db, work.run);
    assert_eq!(reserved.len(), 1);
    assert_eq!(reserved[0]["event"], "reserved");
    assert_eq!(reserved[0]["facts"]["fence"], 1);
    assert_eq!(reserved[0]["facts"]["used"], 1);
    assert_eq!(reserved[0]["facts"]["remaining"], 3);
    let file = ResultFile {
        meter: None,
        run: work.run,
        thread: session(1),
        text: "synthetic-private-result".into(),
        fault: String::new(),
    };
    let cancelled = db.transact(|tx| {
        receive(tx, 0, &file)?;
        Err::<(), _>(Error::Pending)
    });
    assert!(cancelled.is_err());
    assert_eq!(audit_run(&db, work.run), reserved);
    assert_eq!(executor_seat(&db).unwrap()["state"], "held");
    db.transact(|tx| receive(tx, 0, &file)).unwrap();
    let events = audit_run(&db, work.run);
    assert_eq!(events.len(), 2);
    assert_eq!(events[1]["event"], "receipt");
    assert_eq!(events[1]["phase"], "work");
    assert_eq!(events[1]["facts"]["valid"], true);
    assert_eq!(
        events[1]["facts"]["digest"],
        format!("{:x}", Sha256::digest(file.text.as_bytes()))
    );
    assert!(!events[1].to_string().contains("synthetic-"));
    assert!(!events[1].to_string().contains(&file.thread));
    assert_eq!(Office::snapshot(&db).unwrap().items[0].phase, "check");
}

#[test]
fn sealed_retry_needs_consent_and_charges_a_distinct_original_exactly_once() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        s.native
            .apply(
                &json!({"op":"codex_budget","version":0,"limit":4,"until":now()+600,
            "evidence":"offline retry","groups":[1],"retry_unstarted":true}),
                "test",
                now(),
                &[1],
            )
            .unwrap();
        s.put(tx)
    })
    .unwrap();
    let dispatch = || db.transact(|tx| dispatch_checked(tx, 0, Some("test")));
    let r = dispatch().unwrap();
    expire_operation(&db);
    let before = Office::snapshot(&db).unwrap();
    let new = recovery::reconcile(&home, &db, 0, "test", &before.items[0], false)
        .unwrap()
        .unwrap();
    let s = Office::snapshot(&db).unwrap();
    let gate = s.native.view("test", false, Some(1));
    assert_eq!(s.items[0].state, "running");
    assert_eq!(gate["retry_left"], 0);
    assert_eq!(gate["remaining"], 2);
    assert_eq!(gate["pending"], new.run);
    assert_eq!(executor_seat(&db).unwrap()["state"], "held");
    assert!(codex::launch(&home, &c, &r).is_err());
    assert!(dispatch().is_err());
    assert!(recovery::reconcile(&home, &db, 0, "test", &before.items[0], false).is_err());
    assert_eq!(s, Office::snapshot(&db).unwrap());
    assert_ne!(r.run, new.run);
    let events = audit_run(&db, r.run);
    assert_eq!(events.len(), 3);
    assert_eq!(events[1]["event"], "sealed");
    assert_eq!(events[2]["event"], "replacement");
    assert_eq!(events[2]["facts"]["replacement"], new.run);
    assert_eq!(audit_run(&db, new.run)[0]["facts"]["fence"], 2);
    assert_eq!(executor_seat(&db).unwrap()["fence"], 2);
    assert_eq!(Office::snapshot(&db).unwrap().items[0].attempt, 2);
    expire_operation(&db);
    pump(&home, &c, &db).unwrap();
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].state, "blocked");
    assert_eq!(s.native.view("test", false, Some(1))["used"], 2);
    assert!(dispatch().is_err());
    pump(&home, &c, &db).unwrap();
    assert_eq!(s, Office::snapshot(&db).unwrap());
}

#[test]
fn invalid_preflight_identity_is_never_automatically_or_manually_bound() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let work = launch(&db, 0);
    finish(&db, 0, &work, "candidate", &session(1));
    let check = launch(&db, 0);
    let dir = simulated_worker(&home, &db, &check);
    let corrupted = json!({"run":check.run,"text":"CLEAN","thread":"bad","fault":""});
    save(
        &dir.join("result.json"),
        &serde_json::to_vec(&corrupted).unwrap(),
    )
    .unwrap();
    pump(&home, &c, &db).unwrap();
    let head = db.head().unwrap();
    let recover = json!({"op":"recover","request":"c".repeat(36),"id":1,"attempt":1,
        "run":check.run,"reason":"模拟错误身份"});
    assert!(command(&home, &c, &db, &serde_json::to_vec(&recover).unwrap()).is_err());
    assert_eq!(head, db.head().unwrap());
    let s = Office::snapshot(&db).unwrap();
    assert!(s.items[0].reviewer.is_empty());
    assert_eq!(s.items[0].state, "uncertain");
    assert_eq!(s.native.pending(), Some(check.run));
}

#[test]
fn late_original_collected_once_even_while_paused() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let r = launch(&db, 0);
    let dir = simulated_worker(&home, &db, &r);
    expire_operation(&db);
    let drive = || super::super::scheduler::drive(&home, &c, &db, "test").unwrap();
    let wait = Some(std::time::Duration::from_secs(2));
    assert_eq!(drive(), wait);
    assert_eq!(executor_seat(&db).unwrap()["state"], "uncertain");
    assert_eq!(watch_until(&db, "new").unwrap(), None);
    let head = db.head().unwrap();
    assert_eq!(drive(), wait);
    assert_eq!(head, db.head().unwrap());
    send(&db, &c, 2, "pause", 0, 0).unwrap();
    save(&dir.join("result.json"), &late_reply(r.run)).unwrap();
    assert_eq!(drive(), None);
    let s = Office::snapshot(&db).unwrap();
    assert!(s.paused);
    assert_eq!(s.items[0].candidate, "late");
    let events = audit_run(&db, r.run);
    assert_eq!(events.len(), 4);
    assert_eq!(events[2]["event"], "uncertain");
    assert_eq!(events[3]["facts"]["source"], "late");
    assert_eq!(
        events[3]["facts"]["result_sha256"],
        recovery::digest(&late_reply(r.run))
    );
    assert_eq!(s.items[0].phase, "check");
    assert_eq!(s.native.pending(), None);
    assert_eq!(executor_seat(&db).unwrap()["state"], "free");
    assert_eq!(drive(), None);
    assert_eq!(s, Office::snapshot(&db).unwrap());
    send(&db, &c, 3, "resume", 0, 0).unwrap();
    let next = db
        .transact(|tx| dispatch_checked(tx, 0, Some("test")))
        .unwrap();
    assert_ne!(next.run, r.run);
    assert_eq!(executor_seat(&db).unwrap()["fence"], 2);
}

#[test]
fn malformed_or_unbound_late_data_cannot_be_replaced_to_trigger_recovery() {
    for bad in [
        "malformed",
        "wrong-run",
        "changed-request",
        "changed-worker",
        "expired",
        "wrong-format",
    ] {
        let (temp, c, db) = setup();
        let home = temp.path().join("pilot");
        send(&db, &c, 1, "new", 0, 0).unwrap();
        let r = launch(&db, 0);
        let dir = simulated_worker(&home, &db, &r);
        expire_operation(&db);
        pump(&home, &c, &db).unwrap();
        let file = dir.join("result.json");
        save(&file, &late_reply(r.run)).unwrap();
        match bad {
            "malformed" => fs::write(&file, b"{").unwrap(),
            "wrong-run" => fs::write(&file, late_reply(r.run + 1)).unwrap(),
            "changed-request" => fs::write(dir.join("input.json"), b"{}").unwrap(),
            "changed-worker" => fs::write(dir.join("started"), b"111").unwrap(),
            "wrong-format" => fs::write(
                &file,
                serde_json::to_vec(
                    &json!({"run":r.run,"text":"candidate","thread":"bad","fault":""}),
                )
                .unwrap(),
            )
            .unwrap(),
            _ => db
                .transact(|tx| {
                    tx.put(
                        "schedule",
                        &format!("late-1-1-{}", r.run),
                        b"[1,137]".to_vec(),
                    )
                })
                .unwrap(),
        }
        pump(&home, &c, &db).unwrap();
        assert_eq!(watch_until(&db, "test").unwrap(), None);
        let head = db.head().unwrap();
        fs::write(&file, late_reply(r.run)).unwrap();
        fs::write(dir.join("started"), b"137\n").unwrap();
        fs::write(dir.join("input.json"), serde_json::to_vec(&r).unwrap()).unwrap();
        pump(&home, &c, &db).unwrap();
        assert_eq!(head, db.head().unwrap());
        let s = Office::snapshot(&db).unwrap();
        assert_eq!(s.native.pending(), Some(r.run));
        assert_eq!(s.items[0].state, "uncertain");
        assert_eq!(executor_seat(&db).unwrap()["fence"], 1);
    }
}

fn grant_calls(db: &SqliteLedger, epoch: &str) {
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        let group = s.items.iter().find(|j| j.state != "done").unwrap().group;
        let channel = s.native.view(epoch, s.paused, Some(group));
        s.native
            .apply(
                &json!({
                    "op":"codex_budget","version":channel["version"],"limit":4,
                    "until":now()+600,"evidence":"离线夹具"
                }),
                epoch,
                now(),
                &[group],
            )
            .unwrap();
        s.put(tx)
    })
    .unwrap();
}

#[test]
fn one_alert_for_stalled_original_across_reopen() {
    let (temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let r = launch(&db, 0);
    let t = Office::snapshot(&db).unwrap().items[0].updated;
    let head = db.head().unwrap();
    super::super::scheduler::record_stall(&db, t + 89).unwrap();
    assert_eq!(head, db.head().unwrap());
    super::super::scheduler::record_stall(&db, t + 90).unwrap();
    let alarm = db.head().unwrap();
    assert_ne!(head, alarm);
    drop(db);
    let db = open(&temp.path().join("pilot")).unwrap();
    super::super::scheduler::record_stall(&db, t + 120).unwrap();
    assert_eq!(alarm, db.head().unwrap());
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items[0].updated, t);
    assert_eq!(s.native.pending(), Some(r.run));
    assert_eq!(executor_seat(&db).unwrap()["fence"], 1);
}

#[test]
fn seat_is_atomic_with_budget_and_each_real_dispatch_phase() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let before = db.head().unwrap();
    let free = executor_seat(&db).unwrap();
    assert_eq!(free["state"], "free");
    assert!(free["fence"].is_null());
    assert!(
        db.transact(|tx| dispatch_checked(tx, 0, Some("one")))
            .is_err()
    );
    assert_eq!(db.head().unwrap(), before);
    grant_calls(&db, "one");
    let dispatch = |i| db.transact(|tx| dispatch_checked(tx, i, Some("one")));
    let work = dispatch(0).unwrap();
    let held = executor_seat(&db).unwrap();
    assert_eq!(held["state"], "held");
    assert_eq!(held["run"], work.run);
    assert_eq!(held["fence"], 1);
    assert!(dispatch(0).is_err());
    assert!(dispatch(1).is_err());
    assert!(
        db.transact(|tx| workflow_application::resources::check_handover(tx))
            .is_err()
    );
    finish(&db, 0, &work, "候选", &session(1));
    let check = dispatch(0).unwrap();
    assert_eq!(executor_seat(&db).unwrap()["fence"], 2);
    finish(&db, 0, &check, "CLEAN", &session(2));
    let review = dispatch(0).unwrap();
    assert_eq!(executor_seat(&db).unwrap()["fence"], 3);
    finish(&db, 0, &review, "PASS\n依据", &session(2));
    send(&db, &c, 2, "accept", 1, 1).unwrap();
    assert_eq!(
        audit_run(&db, review.run).last().unwrap()["event"],
        "accepted"
    );
    let next = dispatch(1).unwrap();
    assert_eq!(executor_seat(&db).unwrap()["fence"], 4);
    let failure = ResultFile {
        meter: None,
        run: next.run,
        fault: "失败".into(),
        text: String::new(),
        thread: String::new(),
    };
    db.transact(|tx| receive(tx, 1, &failure)).unwrap();
    let after = db.head().unwrap();
    assert!(db.transact(|tx| receive(tx, 1, &failure)).is_err());
    assert_eq!(executor_seat(&db).unwrap()["state"], "free");
    assert_eq!(db.head().unwrap(), after);
    db.transact(|tx| workflow_application::resources::check_handover(tx))
        .unwrap();
}

#[test]
fn stale_epoch_keeps_seat_until_original_receipt_even_when_paused() {
    let (temp, c, db) = setup();
    let home = temp.path().join("pilot");
    send(&db, &c, 1, "new", 0, 0).unwrap();
    grant_calls(&db, "old");
    let request = db
        .transact(|tx| dispatch_checked(tx, 0, Some("old")))
        .unwrap();
    let dir = simulated_worker(&home, &db, &request);
    let receipt = json!({"run":request.run,"text":"候选","thread":"00000000-0000-4000-8000-000000000abc","fault":""});
    save(
        &dir.join("result.json"),
        &serde_json::to_vec(&receipt).unwrap(),
    )
    .unwrap();
    drop(db);
    let db = open(&home).unwrap();
    pump_epoch(&home, &c, &db, "new").unwrap();
    let held = executor_seat(&db).unwrap();
    assert_eq!(held["state"], "uncertain");
    assert_eq!(held["run"], request.run);
    let head = db.head().unwrap();
    pump_epoch(&home, &c, &db, "new").unwrap();
    assert_eq!(db.head().unwrap(), head);
    send(&db, &c, 2, "pause", 0, 0).unwrap();
    let recover = serde_json::to_vec(&json!({
        "op":"recover","request":"c".repeat(36),"id":1,"attempt":1,
        "run":request.run,"reason":"已核对"
    }))
    .unwrap();
    command(&home, &c, &db, &recover).unwrap();
    let after = db.head().unwrap();
    command(&home, &c, &db, &recover).unwrap();
    assert_eq!(db.head().unwrap(), after);
    let free = executor_seat(&db).unwrap();
    assert_eq!(free["state"], "free");
    assert_eq!(free["fence"], 1);
    assert_eq!(Office::snapshot(&db).unwrap().items[0].phase, "check");
    let events = audit_run(&db, request.run);
    assert_eq!(events.len(), 4);
    assert_eq!(events[2]["facts"]["same_epoch"], false);
    assert_eq!(events[3]["facts"]["source"], "manual");
}

#[test]
fn synthetic_legacy_settlement_cannot_clear_an_orphaned_new_seat() {
    let (temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    grant_calls(&db, "one");
    let old = db.transact(|tx| dispatch(tx, 0)).unwrap();
    assert_eq!(executor_seat(&db).unwrap()["state"], "conflict");
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        s.native.reserve_for(old.run, "one", 1)?;
        s.put(tx)
    })
    .unwrap();
    assert_eq!(executor_seat(&db).unwrap()["state"], "legacy");
    finish(&db, 0, &old, "候选", &session(1));
    let events = audit_run(&db, old.run);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["event"], "receipt");
    assert!(events[0]["permit"].is_null());
    let check = db
        .transact(|tx| dispatch_checked(tx, 0, Some("one")))
        .unwrap();
    assert_eq!(executor_seat(&db).unwrap()["fence"], 1);
    // 旧程序收取了新程序的在途操作，但不认识逻辑席，不能据此推定席位已释放。
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        s.native.settle(check.run, true)?;
        s.items[0].state = "queued".into();
        s.put(tx)
    })
    .unwrap();
    let before = db.head().unwrap();
    assert_eq!(executor_seat(&db).unwrap()["state"], "conflict");
    assert!(
        db.transact(|tx| dispatch_checked(tx, 0, Some("one")))
            .is_err()
    );
    backup(&db, &temp.path().join("pilot")).unwrap();
    assert_eq!(db.head().unwrap(), before);
}
