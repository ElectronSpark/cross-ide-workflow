//! F2、I1、I3、I4、I5。只用本次合成工程和私有临时目录。
use std::{fs, sync::Barrier, thread};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Project, Role, Service,
    control::StopScope,
    domain::{
        review::{ContextId, Evidence},
        scheduling::Priority,
        work::{ActorId, Change, Intake, Seat, Stage, TaskId, Verdict},
    },
    operations::{Effect, Intent, Rules, compare_rules},
};
use workflow_store::{Fault, MemoryLedger, SqliteLedger};

const ADMIN: Caller = Caller {
    actor: ActorId(1),
    role: Role::Coordinator,
};
const WORKER: Caller = Caller {
    actor: ActorId(2),
    role: Role::Worker,
};
fn entry(source: &str, slot: &str) -> Action {
    Action::Register(Intake {
        source: source.into(),
        slot: slot.into(),
        operation_required: false,
        priority: Priority::P2,
    })
}

#[test]
fn explicit_private_initialization_and_distinct_cold_failures() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("book");
    assert!(matches!(
        SqliteLedger::open(&root, "A"),
        Err(Fault::Missing)
    ));
    assert!(!root.exists());
    assert!(matches!(
        SqliteLedger::open(tmp.path(), "A"),
        Err(Fault::Uninitialized)
    ));
    let sync = tmp.path().join("OneDrive - synthetic");
    fs::create_dir(&sync).unwrap();
    assert!(matches!(
        SqliteLedger::init(&sync.join("bad"), "A"),
        Err(Fault::UnsafeLocation)
    ));
    assert!(!sync.join("bad").exists());
    let db = SqliteLedger::init(&root, "A").unwrap();
    assert!(matches!(SqliteLedger::open(&root, "A"), Err(Fault::Busy)));
    assert!(matches!(
        SqliteLedger::init(&root, "B"),
        Err(Fault::AlreadyExists)
    ));
    drop(db);
    assert!(matches!(
        SqliteLedger::open(&root, "B"),
        Err(Fault::WrongProject)
    ));
    let file = root.join("ledger-1.sqlite");
    fs::rename(&file, root.join("preserved")).unwrap();
    assert!(matches!(
        SqliteLedger::open(&root, "A"),
        Err(Fault::Missing)
    ));
    assert!(!file.exists());
    fs::write(&file, []).unwrap();
    assert!(matches!(
        SqliteLedger::open(&root, "A"),
        Err(Fault::Uninitialized)
    ));
    fs::write(&file, b"broken ledger").unwrap();
    assert!(matches!(
        SqliteLedger::open(&root, "A"),
        Err(Fault::Corrupt)
    ));
    assert_eq!(fs::read(file).unwrap(), b"broken ledger");
}

fn scenario<L: Ledger>(app: Service<L>) -> Project {
    assert_eq!(
        app.execute(WORKER, CommandId(10), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
    let first = app
        .execute(ADMIN, CommandId(11), entry("one", "x"))
        .unwrap();
    let alias = app
        .execute(ADMIN, CommandId(12), entry("one", "x"))
        .unwrap();
    assert_eq!(alias, first);
    assert_eq!(
        app.execute(ADMIN, CommandId(13), entry("one", "y")),
        Err(Error::SourceConflict)
    );
    let context = Some(ContextId(111));
    let held = app
        .issue_bound(WORKER, context, CommandId(14), Action::ClaimNext)
        .unwrap()
        .result
        .unwrap();
    let ticket = held.ticket.unwrap();
    let update = |digest| Action::Update {
        task: first.task,
        expected_version: held.version,
        change: Change::Submit { ticket, digest },
    };
    let no_bytes = app.inspect().unwrap();
    assert_eq!(
        app.issue_bound(WORKER, context, CommandId(15), update([9; 32])),
        Err(Error::MissingEvidence)
    );
    assert_eq!(app.inspect().unwrap(), no_bytes);
    let digest = app.seal(b"v1").unwrap();
    assert_eq!(app.seal(b"v1"), Ok(digest));
    assert_eq!(
        app.issue_bound(WORKER, None, CommandId(15), update(digest)),
        Err(Error::NotAuthorized)
    );
    let at = app
        .issue_bound(WORKER, context, CommandId(15), update(digest))
        .unwrap()
        .result
        .unwrap();
    let reviewer = Caller {
        actor: ActorId(3),
        role: Role::Reviewer(Seat::Blind),
    };
    let clean = Some(ContextId(202));
    let take = Action::TakeReview {
        task: at.task,
        revision: at.revision,
        digest,
    };
    let packet = app
        .issue_bound(reviewer, clean, CommandId(16), take)
        .unwrap()
        .result
        .unwrap();
    let binding = app
        .packet(reviewer, clean, at.task, packet.branch.unwrap())
        .unwrap();
    let evidence = Evidence {
        kind: Seat::Blind,
        digest: app.seal(b"review").unwrap(),
    };
    let response = Action::Respond {
        binding,
        evidence,
        verdict: Verdict::Pass,
    };
    let outcome = app
        .issue_bound(reviewer, clean, CommandId(17), response.clone())
        .unwrap();
    assert_eq!(
        app.issue_bound(reviewer, clean, CommandId(17), response),
        Ok(outcome)
    );
    assert_eq!(outcome.result.unwrap().stage, Stage::AwaitingAcceptance);
    app.execute(ADMIN, CommandId(18), entry("two", "y"))
        .unwrap();
    for seq in 1..=6 {
        app.consume(ADMIN, "view", seq).unwrap();
    }
    assert_eq!(app.consume(ADMIN, "view", 6), Ok(false));
    for seq in 1..6 {
        app.consume(ADMIN, "effects", seq).unwrap();
    }
    app.begin_effect(ADMIN, 6, Intent::Publish).unwrap();
    app.revoke(reviewer.actor).unwrap();
    app.stop(StopScope::Slot("x".into())).unwrap();
    assert_eq!(
        app.lookup(reviewer, CommandId(17)),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        app.execute(WORKER, CommandId(10), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
    assert_eq!(
        app.query_bound(ADMIN, None, None, 5).unwrap().items.len(),
        2
    );
    app.inspect().unwrap()
}

#[test]
fn same_input_same_results_cold_and_full_backup_match_every_bucket() {
    let baseline = scenario(Service::new(MemoryLedger::default()));
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("private");
    let db = SqliteLedger::init(&root, "A").unwrap();
    assert_eq!(scenario(Service::new(&db)), baseline);
    let tip = db.head().unwrap();
    let data = db.backup(None).unwrap();
    drop(db);
    let cold = SqliteLedger::open(&root, "A").unwrap();
    assert_eq!(cold.snapshot().unwrap(), baseline);
    drop(cold);
    let restored = SqliteLedger::restore(&root, "A", tip, &[&data]).unwrap();
    assert_eq!(restored.snapshot().unwrap(), baseline);
    let app = Service::new(&restored);
    assert_eq!(app.effect(ADMIN, 6), Ok(Some(Effect::Pending)));
    assert_eq!(app.active_stops().unwrap().len(), 1);
    let ledger = app.inspect().unwrap();
    let candidate = &ledger.get(TaskId(1)).unwrap().history()[0];
    assert_eq!(app.verify_object(candidate.digest), Ok(2));
    assert_eq!(
        app.verify_object(
            candidate.reviews[0]
                .decision
                .as_ref()
                .unwrap()
                .evidence
                .digest
        ),
        Ok(6)
    );
    assert_eq!(app.cursor(ADMIN, "view"), Ok(6));
    assert_eq!(restored.head(), Ok(tip));
    let stop = app.active_stops().unwrap().remove(0);
    app.release_stop(&stop).unwrap();
    let proof = app
        .seal_receipt(6, Intent::Publish, false, b"not performed")
        .unwrap();
    app.reconcile_effect(ADMIN, 6, Intent::Publish, proof)
        .unwrap();
    let acceptor = Caller {
        actor: ActorId(9),
        role: Role::Acceptor,
    };
    let accept = Action::Update {
        task: TaskId(1),
        expected_version: ledger.get(TaskId(1)).unwrap().version(),
        change: Change::Accept,
    };
    assert_eq!(
        app.execute(acceptor, CommandId(19), accept).unwrap().stage,
        Stage::Delivered
    );
    let started = std::time::Instant::now();
    let next = app
        .execute(WORKER, CommandId(20), Action::ClaimNext)
        .unwrap();
    assert_eq!(
        (next.task, next.stage),
        (TaskId(6), Stage::Active(WORKER.actor))
    );
    eprintln!("S2_TIMING claim {}", started.elapsed().as_micros());
}

#[test]
fn projection_can_be_rebuilt_but_a_missing_journal_entry_blocks_open() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("book");
    let db = SqliteLedger::init(&root, "A").unwrap();
    let expected = scenario(Service::new(&db));
    let tip = db.head().unwrap();
    let full = db.backup(None).unwrap();
    drop(db);
    let file = root.join("ledger-1.sqlite");
    let edit = |sql| {
        rusqlite::Connection::open(&file)
            .unwrap()
            .execute_batch(sql)
            .unwrap();
    };
    edit(
        "DELETE FROM kv WHERE bucket IN ('events','cursors','inbox','revoked','objects','stops','projection')",
    );
    let recovered = SqliteLedger::open(&root, "A").unwrap();
    assert_eq!(recovered.snapshot().unwrap(), expected);
    assert_eq!(
        Service::new(&recovered).consume(ADMIN, "view", 6),
        Ok(false)
    );
    assert_eq!(recovered.head(), Ok(tip));
    drop(recovered);
    edit("DELETE FROM journal WHERE seq=3");
    assert!(matches!(SqliteLedger::open(&root, "A"), Err(Fault::Gap)));
    let damaged = fs::read(&file).unwrap();
    assert!(matches!(
        SqliteLedger::restore(&root, "A", tip, &[&full[..full.len() - 1]]),
        Err(Fault::Corrupt)
    ));
    let ok = SqliteLedger::restore(&root, "A", tip, &[&full]).unwrap();
    assert_eq!(ok.snapshot().unwrap(), expected);
    assert_eq!(fs::read(&file).unwrap(), damaged);
}

#[test]
fn incremental_recovery_rejects_missing_middle_tail_reordering_foreign_and_stale_backups() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("book");
    let db = SqliteLedger::init(&root, "A").unwrap();
    let app = Service::new(&db);
    app.execute(ADMIN, CommandId(1), entry("one", "a")).unwrap();
    let first = db.head().unwrap();
    let prefix = db.backup(None).unwrap();
    app.revoke(WORKER.actor).unwrap();
    let middle = db.head().unwrap();
    let changes = db.backup(Some(first)).unwrap();
    app.begin_effect(ADMIN, 1, Intent::Send).unwrap();
    let ack = app
        .seal_receipt(1, Intent::Send, true, b"external-one")
        .unwrap();
    assert_eq!(app.reconcile_effect(ADMIN, 1, Intent::Send, ack), Ok(true));
    let tail = db.backup(Some(middle)).unwrap();
    let tip = db.head().unwrap();
    let expected = app.inspect().unwrap();
    let foreign = SqliteLedger::init(&tmp.path().join("foreign"), "A").unwrap();
    assert!(db.backup(Some(foreign.head().unwrap())).is_err());
    let alien = foreign.backup(None).unwrap();
    drop(db);
    let file = root.join("ledger-1.sqlite");
    fs::write(&file, b"damaged").unwrap();
    for parts in [
        vec![&prefix[..], &tail],
        vec![&prefix, &changes],
        vec![&tail, &changes, &prefix],
        vec![&alien, &changes, &tail],
    ] {
        assert!(SqliteLedger::restore(&root, "A", tip, &parts).is_err());
        assert!(!root.join("ledger-2.sqlite").exists());
    }
    assert!(SqliteLedger::restore(&root, "A", first, &[&prefix]).is_err());
    let recovered = SqliteLedger::restore(&root, "A", tip, &[&prefix, &changes, &tail]).unwrap();
    assert_eq!(fs::read(file).unwrap(), b"damaged");
    assert_eq!(recovered.head(), Ok(tip));
    assert_eq!(recovered.snapshot().unwrap(), expected);
    let app = Service::new(&recovered);
    assert_eq!(app.lookup(WORKER, CommandId(1)), Err(Error::NotAuthorized));
    assert_eq!(app.effect(ADMIN, 1), Ok(Some(ack)));
    assert_eq!(
        app.begin_effect(ADMIN, 1, Intent::Send),
        Err(Error::CommandConflict)
    );
    assert_eq!(app.reconcile_effect(ADMIN, 1, Intent::Send, ack), Ok(false));
}

#[test]
fn non_event_suffixes_are_required_even_when_the_business_watermark_does_not_move() {
    for case in ["empty", "refusal", "alias", "stop"] {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join(case);
        let db = SqliteLedger::init(&root, "A").unwrap();
        let app = Service::new(&db);
        if case != "empty" {
            app.execute(ADMIN, CommandId(1), entry("one", "x")).unwrap();
        }
        let prefix = db.backup(None).unwrap();
        let before = db.head().unwrap();
        let events = app.inspect().unwrap().events().len();
        match case {
            "empty" => assert_eq!(
                app.execute(WORKER, CommandId(2), Action::ClaimNext),
                Err(Error::NoReadyItem)
            ),
            "refusal" => assert_eq!(
                app.execute(ADMIN, CommandId(2), entry("one", "y")),
                Err(Error::SourceConflict)
            ),
            "alias" => assert_eq!(
                app.execute(ADMIN, CommandId(2), entry("one", "x"))
                    .unwrap()
                    .sequence,
                1
            ),
            _ => {
                app.stop(StopScope::Global).unwrap();
            }
        }
        let after = db.head().unwrap();
        assert_eq!(after.revision, before.revision + 1);
        let tail = db.backup(Some(before)).unwrap();
        let expected = app.inspect().unwrap();
        assert_eq!(expected.events().len(), events);
        drop(db);
        assert!(SqliteLedger::restore(&root, "A", after, &[&prefix]).is_err());
        let restored = SqliteLedger::restore(&root, "A", after, &[&prefix, &tail]).unwrap();
        assert_eq!(restored.snapshot().unwrap(), expected);
    }
}

#[test]
fn two_workers_only_one_wins_and_a_stopped_handoff_survives_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("book");
    let db = SqliteLedger::init(&root, "A").unwrap();
    let app = Service::new(&db);
    app.execute(ADMIN, CommandId(1), entry("one", "a")).unwrap();
    let barrier = Barrier::new(2);
    let claim = |n| {
        let worker = Caller {
            actor: ActorId(n),
            ..WORKER
        };
        barrier.wait();
        app.execute(worker, CommandId(n), Action::ClaimNext)
    };
    let got = thread::scope(|s| {
        let a = s.spawn(|| claim(2));
        [claim(3), a.join().unwrap()]
    });
    assert_eq!(got.iter().filter(|r| r.is_ok()).count(), 1);
    let ticket = got.into_iter().flatten().next().unwrap().ticket.unwrap();
    let token = app.stop(StopScope::Slot("a".into())).unwrap();
    let other = app.stop(StopScope::Slot("b".into())).unwrap();
    let replacement = Caller {
        actor: ActorId(4),
        ..WORKER
    };
    let new = app.takeover(&token, ticket, replacement, None).unwrap();
    assert!(new.owner_epoch.0 > ticket.owner_epoch.0);
    drop(db);
    let db = SqliteLedger::open(&root, "A").unwrap();
    let app = Service::new(&db);
    assert_eq!(app.active_stops().unwrap(), [token.clone(), other.clone()]);
    app.release_stop(&token).unwrap();
    assert!(app.release_stop(&token).is_err());
    assert_eq!(app.active_stops().unwrap(), [other]);
    assert_eq!(
        app.inspect().unwrap().get(ticket.task).unwrap().ticket(),
        Some(new)
    );
    assert_eq!(app.inspect().unwrap().events().len(), 2);
}

#[test]
fn offline_comparison_has_no_side_effects_and_a_receipt_cannot_move_between_operations() {
    let tmp = tempfile::tempdir().unwrap();
    let db = SqliteLedger::init(&tmp.path().join("book"), "A").unwrap();
    let app = Service::new(&db);
    for (seq, intent) in [
        (1, Intent::Send),
        (2, Intent::Charge(3)),
        (3, Intent::Publish),
    ] {
        let slot = seq.to_string();
        app.execute(ADMIN, CommandId(seq), entry(&slot, &slot))
            .unwrap();
        app.begin_effect(ADMIN, seq, intent).unwrap();
    }
    let result = app.seal_receipt(1, Intent::Send, true, b"one").unwrap();
    assert_eq!(
        app.reconcile_effect(ADMIN, 1, Intent::Send, Effect::Applied([0; 32])),
        Err(Error::MissingEvidence)
    );
    assert_eq!(
        app.reconcile_effect(ADMIN, 3, Intent::Publish, result),
        Err(Error::CommandConflict)
    );
    // S2-03 还要证明拒绝路径没有提前放开任何一个操作。
    assert_eq!(app.effect(ADMIN, 1), Ok(Some(Effect::Pending)));
    assert_eq!(app.effect(ADMIN, 3), Ok(Some(Effect::Pending)));
    let Effect::Applied(digest) = result else {
        panic!()
    };
    assert_eq!(
        app.reconcile_effect(ADMIN, 1, Intent::Send, Effect::NotApplied(digest)),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        app.reconcile_effect(ADMIN, 1, Intent::Send, result),
        Ok(true)
    );
    let before = db.backup(None).unwrap();
    let snapshot = app.preview_input(ADMIN).unwrap();
    let old = Rules {
        version: 1,
        send: true,
        charge_limit: 5,
        publish: false,
    };
    let new = Rules {
        version: 2,
        send: false,
        charge_limit: 1,
        publish: true,
    };
    let comparison = compare_rules(&snapshot, 10, old, new).unwrap();
    assert_eq!(comparison.0.remaining, 7);
    assert_eq!(comparison.1.remaining, 10);
    assert_eq!(comparison.0.decisions.len(), 3);
    for _ in 0..5 {
        assert_eq!(compare_rules(&snapshot, 10, old, new).unwrap(), comparison);
    }
    assert_eq!(db.backup(None).unwrap(), before);
}

#[test]
fn copied_directory_cannot_become_a_second_writer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("book");
    let copy = tmp.path().join("copy");
    let db = SqliteLedger::init(&root, "A").unwrap();
    let tip = db.head().unwrap();
    let archive = db.backup(None).unwrap();
    drop(db);
    fs::create_dir(&copy).unwrap();
    for entry in fs::read_dir(&root).unwrap() {
        let file = entry.unwrap();
        fs::copy(file.path(), copy.join(file.file_name())).unwrap();
    }
    let original = SqliteLedger::open(&root, "A").unwrap();
    assert!(matches!(
        SqliteLedger::open(&copy, "A"),
        Err(Fault::WrongProject)
    ));
    assert!(matches!(
        SqliteLedger::restore(&copy, "A", tip, &[&archive]),
        Err(Fault::WrongProject)
    ));
    assert_eq!(original.head(), Ok(tip));
}

#[test]
fn wrong_context_and_global_stop_precede_version_and_unknown_task_rejections() {
    let tmp = tempfile::tempdir().unwrap();
    let db = SqliteLedger::init(&tmp.path().join("private"), "A").unwrap();
    let app = Service::new(&db);
    app.execute(ADMIN, CommandId(1), entry("a", "x")).unwrap();
    let held = app
        .issue_bound(WORKER, Some(ContextId(1)), CommandId(2), Action::ClaimNext)
        .unwrap()
        .result
        .unwrap();
    let before = db.head().unwrap();
    let attempt = Action::Update {
        task: held.task,
        expected_version: 0,
        change: Change::Release(held.ticket.unwrap()),
    };
    assert_eq!(
        app.issue_bound(WORKER, Some(ContextId(2)), CommandId(3), attempt),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        app.lookup_bound(WORKER, Some(ContextId(2)), CommandId(3)),
        Ok(None)
    );
    assert_eq!(db.head(), Ok(before));
    let stop = app.stop(StopScope::Global).unwrap();
    let tip = db.head().unwrap();
    let acceptor = Caller {
        actor: ActorId(9),
        role: Role::Acceptor,
    };
    let action = Action::Update {
        task: TaskId(999),
        expected_version: 1,
        change: Change::Accept,
    };
    assert_eq!(
        app.issue(acceptor, CommandId(3), action.clone()),
        Err(Error::Stopped)
    );
    assert_eq!(db.head(), Ok(tip));
    app.release_stop(&stop).unwrap();
    assert_eq!(
        app.execute(acceptor, CommandId(3), action),
        Err(Error::UnknownTask)
    );
}
