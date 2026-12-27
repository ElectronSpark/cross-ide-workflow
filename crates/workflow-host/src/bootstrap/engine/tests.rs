use super::*;

#[test]
fn stale_retry_cannot_retry_new_run_with_same_attempt() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    let w = launch(&db, 0);
    finish(&db, 0, &w, "候选", "a");

    let r = launch(&db, 0);
    finish(&db, 0, &r, "CONTAMINATED", "b");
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
    finish(&db, 0, &r2, "CONTAMINATED", "c");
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
    db.transact(|tx| dispatch(tx, i)).unwrap()
}
fn finish(db: &SqliteLedger, i: usize, r: &Request, text: &str, thread: &str) {
    db.transact(|tx| {
        receive(
            tx,
            i,
            &ResultFile {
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
    finish(db, i, &work, "候选", &format!("author{}", work.run));
    let check = launch(db, i);
    assert!(!check.prompt.contains("约束"));
    let thread = format!("judge{}", check.run);
    finish(db, i, &check, "CLEAN", &thread);
    let review = launch(db, i);
    assert_eq!(review.resume, thread);
    assert!(!review.prompt.contains("核对了具体依据"));
    finish(db, i, &review, status, &thread);
}

#[test]
fn legacy_misgroup_requires_explicit_split_then_separate_retry() {
    let (_temp, c, db) = setup();
    send(&db, &c, 1, "new", 0, 0).unwrap();
    for n in 1..=5 {
        let w = launch(&db, 0);
        finish(
            &db,
            0,
            &w,
            &format!("修订 {n}"),
            &format!("worker{}", w.run),
        );
        let pre = launch(&db, 0);
        let judge = format!("blind{}", pre.run);
        finish(&db, 0, &pre, "CLEAN", &judge);
        let review = launch(&db, 0);
        let old = ResultFile {
            run: review.run,
            thread: judge,
            text: format!("RETURN\n反例 {n}"),
            fault: String::new(),
        };
        db.transact(|tx| receive_classified(tx, 0, &old, |_| "REVIEW".into()))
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
    finish(&db, 0, &r, "绝密候选", "a");
    for (i, text, who) in [(2, "CONTAMINATED", "b"), (3, "CLEAN", "a")] {
        let check = launch(&db, 0);
        assert!(!check.prompt.contains("绝密候选"));
        finish(&db, 0, &check, text, who);
        let s = Office::snapshot(&db).unwrap();
        assert!(s.items[0].binding.is_none());
        assert_eq!(s.items[0].state, "blocked");
        send(&db, &c, i, "retry", 1, 1).unwrap();
    }
    let check = launch(&db, 0);
    finish(&db, 0, &check, "CLEAN", "new");
    let r = launch(&db, 0);
    assert_eq!(r.resume, "new");
    assert!(r.prompt.contains("绝密候选"));
    finish(&db, 0, &r, "PASS\n入侵", "a");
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
    db.transact(|tx| {
        receive(
            tx,
            0,
            &ResultFile {
                run: work.run,
                text: "".into(),
                thread: "".into(),
                fault: "中断".into(),
            },
        )
    })
    .unwrap();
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
