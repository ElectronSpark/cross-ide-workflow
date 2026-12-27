//! 实际账本、进程与签收边界。角色、时钟、成果及预检均为合成输入。
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use workflow_adapters::{Endpoint, Ide};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Receipt, Role, Service,
    control::StopScope,
    domain::{
        goals::{Goal, Scope},
        health::Presence,
        review::{ContextId, Evidence, ReviewBinding},
        scheduling::Priority,
        supervision as sup,
        work::{ActorId, Change, Intake, Seat, Stage, TaskId, Ticket, Verdict},
    },
    flow::{Lane, Preflight, Revision, Run, Signal, SignalResult, Waiting},
};
use workflow_host::driver::{Driver, Trigger};
use workflow_store::{MemoryLedger, SqliteLedger};

const ADMIN: Caller = who(1, Role::Coordinator);
const ACCEPT: Caller = who(90, Role::Acceptor);
const fn who(id: u64, role: Role) -> Caller {
    Caller {
        actor: ActorId(id),
        role,
    }
}
fn ctx(actor: u64) -> ContextId {
    ContextId(actor + 1000)
}
fn lane(actor: u64, slot: &str) -> Lane {
    Lane {
        actor: ActorId(actor),
        context: ctx(actor),
        slots: [slot.into()].into(),
        capacity: 1,
    }
}
fn team() -> [Lane; 2] {
    [lane(2, "a"), lane(3, "b")]
}
fn scope(id: u64, slot: &str, needs: &[u64]) -> Scope {
    Scope {
        id,
        clause: id,
        criterion: format!("check-{id}"),
        slot: slot.into(),
        priority: Priority::P2,
        operation_required: false,
        needs: needs.iter().copied().collect(),
    }
}
fn goal() -> Goal {
    Goal {
        id: 1,
        scopes: vec![scope(1, "a", &[]), scope(2, "b", &[]), scope(3, "a", &[1])],
    }
}
fn one() -> Goal {
    Goal {
        id: 1,
        scopes: vec![scope(1, "a", &[])],
    }
}
fn driver<'a, L: Ledger>(s: &'a Service<L>, roster: &'a [Lane]) -> Driver<'a, L> {
    Driver {
        service: s,
        coordinator: ADMIN,
        roster,
    }
}
fn worker(t: Ticket) -> Caller {
    Caller {
        actor: t.owner,
        role: Role::Worker,
    }
}
fn send(s: &Service<impl Ledger>, t: Ticket, id: u64) -> Result<Receipt, Error> {
    let version = s.inspect()?.get(t.task).unwrap().version();
    let digest = s.seal(format!("candidate/{id}").as_bytes())?;
    let e = Endpoint::bind_checked(
        s,
        if t.owner.0 == 2 {
            Ide::Codex
        } else {
            Ide::Antigravity
        },
        worker(t),
        ctx(t.owner.0),
    );
    e.send(
        CommandId(id),
        Action::Update {
            task: t.task,
            expected_version: version,
            change: Change::Submit { ticket: t, digest },
        },
    )
}
fn take(
    s: &Service<impl Ledger>,
    task: TaskId,
    reviewer: u64,
    seat: Seat,
    id: u64,
) -> ReviewBinding {
    let project = s.inspect().unwrap();
    let c = project.get(task).unwrap().history().last().unwrap();
    let r = who(reviewer, Role::Reviewer(seat));
    let ctx = ctx(reviewer);
    assert_eq!(
        s.preflight(ADMIN, task, r, ctx, Preflight::Clean, c.digest),
        Ok(Preflight::Clean)
    );
    let e = Endpoint::bind_checked(s, Ide::ClaudeCode, r, ctx);
    let b = e
        .send(
            CommandId(id),
            Action::TakeReview {
                task,
                revision: c.revision,
                digest: c.digest,
            },
        )
        .unwrap();
    e.packet(task, b.branch.unwrap()).unwrap()
}
fn respond(s: &Service<impl Ledger>, b: ReviewBinding, id: u64, v: Verdict) -> (Action, Receipt) {
    let evidence = Evidence {
        kind: b.seat,
        digest: s.seal(format!("evidence/{id}").as_bytes()).unwrap(),
    };
    let a = Action::Respond {
        binding: b,
        evidence,
        verdict: v,
    };
    let r = s
        .issue_bound(
            Caller {
                actor: b.reviewer,
                role: Role::Reviewer(b.seat),
            },
            Some(b.context),
            CommandId(id),
            a.clone(),
        )
        .unwrap()
        .result
        .unwrap();
    (a, r)
}
fn pass(s: &Service<impl Ledger>, task: TaskId, id: u64) -> Receipt {
    let b = take(s, task, id + 5000, Seat::Blind, id);
    respond(s, b, id + 1, Verdict::Pass).1
}
fn accept_action(r: Receipt) -> Action {
    Action::Update {
        task: r.task,
        expected_version: r.version,
        change: Change::Accept,
    }
}
fn deliver(s: &Service<impl Ledger>, t: Ticket, id: u64) -> Receipt {
    send(s, t, id).unwrap();
    let ok = pass(s, t.task, id + 1);
    s.execute(ACCEPT, CommandId(id + 3), accept_action(ok))
        .unwrap()
}
fn basis(s: &Service<impl Ledger>) -> Vec<(TaskId, u64)> {
    let project = s.inspect().unwrap();
    s.progress(ADMIN)
        .unwrap()
        .rows
        .into_iter()
        .map(|r| {
            let t = r.task.unwrap();
            (t, project.get(t).unwrap().version())
        })
        .collect()
}
fn child() -> sup::Child {
    sup::Child {
        id: 4,
        actor: ActorId(4),
        session: 4,
        context: ctx(4),
        role: 1,
        branch: 1,
        revision: 1,
    }
}
fn lost_child(s: &Service<impl Ledger>, t: Ticket) {
    s.signal(ADMIN, t, Signal::Lost).unwrap();
    let d = s.seal(b"orphan").unwrap();
    assert_eq!(
        s.signal(ADMIN, t, Signal::Return(4, d)),
        Ok(SignalResult::Returned(sup::Receipt::Late))
    );
    assert_eq!(send(s, t, 100), Err(Error::Pending));
    assert!(s.signal(ADMIN, t, Signal::Reconnect(true)).is_err());
    s.signal(
        ADMIN,
        t,
        Signal::Release {
            child: 4,
            reconciled: true,
            released: true,
        },
    )
    .unwrap();
    s.signal(ADMIN, t, Signal::Reconnect(true)).unwrap();
}

fn crash_site(root: &Path) {
    let db = SqliteLedger::open(&root.join("db"), "flow").unwrap();
    let s = Service::new(&db);
    let empty = who(2, Role::Worker);
    assert_eq!(
        s.execute(empty, CommandId(1), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
    let lanes = team();
    let d = driver(&s, &lanes);
    let first = d.start(1, goal(), 1).unwrap();
    assert_eq!(first.claimed.len(), 2);
    let (a, b) = (first.claimed[0], first.claimed[1]);
    assert_eq!(
        s.execute(empty, CommandId(1), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
    s.signal(ADMIN, a, Signal::Start(child())).unwrap();
    lost_child(&s, a);
    send(&s, b, 10).unwrap();
    let blind = take(&s, b.task, 10, Seat::Blind, 11);
    let objection = Action::Respond {
        binding: blind,
        evidence: Evidence {
            kind: Seat::Blind,
            digest: s.seal(b"miss").unwrap(),
        },
        verdict: Verdict::Return("X|first".into()),
    };
    let from = (
        Ide::ClaudeCode,
        who(10, Role::Reviewer(Seat::Blind)),
        ctx(10),
    );
    let (returned, run) = d.reply(from, CommandId(12), objection.clone(), 2).unwrap();
    assert_eq!(returned.result.unwrap().stage, Stage::Returned);
    let retry = run.unwrap().claimed[0];
    assert_eq!(retry.task, b.task);
    assert_ne!(retry.attempt, b.attempt);
    let re = d.reply(from, CommandId(12), objection, 2).unwrap();
    assert_eq!(re.0, returned);
    assert_eq!(re.1, Ok(Run::default()));
    assert_eq!(deliver(&s, retry, 20).revision, 2);
    let next = d.notify(Trigger::ConditionsChanged, 3).unwrap();
    assert!(next.claimed.is_empty());
    let delivery = deliver(&s, a, 30);
    assert_eq!(
        s.cursor(ADMIN, "flow/schedule").unwrap(),
        delivery.sequence - 4
    );
    assert_eq!(d.status().unwrap().rows[2].task, None);
    let marker = root.join("accepted.pending");
    std::fs::write(&marker, delivery.sequence.to_string()).unwrap();
    std::fs::rename(marker, root.join("accepted")).unwrap();
    std::thread::sleep(Duration::from_secs(45));
    panic!("parent did not terminate the subprocess");
}

#[test]
fn normal_delivery_triggers_followup_without_a_manual_claim_or_timer() {
    let app = Service::new(MemoryLedger::default());
    let lanes = team();
    let d = driver(&app, &lanes);
    let mut g = one();
    g.scopes.push(scope(2, "b", &[1]));
    let a = d.start(1, g, 1).unwrap().claimed[0];
    send(&app, a, 10).unwrap();
    let accepted = pass(&app, a.task, 11);
    let from = (Ide::Codex, ACCEPT, ctx(90));
    let (first, run) = d
        .reply(from, CommandId(13), accept_action(accepted), 2)
        .unwrap();
    let run = run.unwrap();
    assert_eq!(run.claimed.len(), 1);
    assert_eq!(run.deliveries.len(), 3);
    let b = run.claimed[0];
    assert_eq!(b.owner, ActorId(3));
    let before = app.inspect().unwrap();
    let second = d
        .reply(from, CommandId(13), accept_action(accepted), 8)
        .unwrap();
    assert_eq!(second, (first, Ok(Run::default())));
    assert_eq!(app.inspect().unwrap(), before);
    send(&app, b, 15).unwrap();
    let final_pass = pass(&app, b.task, 16);
    let (_, last) = d
        .reply(from, CommandId(18), accept_action(final_pass), 3)
        .unwrap();
    assert!(last.unwrap().claimed.is_empty());
    let digest = app.seal(b"both").unwrap();
    assert!(app.integrate(ACCEPT, 1, &basis(&app), digest).unwrap());
    assert!(!app.integrate(ACCEPT, 1, &basis(&app), digest).unwrap());
    assert!(d.status().unwrap().complete);
    let completed = app.inspect().unwrap();
    assert_eq!(d.notify(Trigger::ConditionsChanged, 3), Ok(Run::default()));
    assert_eq!(app.inspect().unwrap(), completed);
}

#[test]
fn one_goal_two_lines_and_kill_after_accept_before_consumers() {
    if let Some(dir) = std::env::var_os("WF_FLOW_KILL") {
        return crash_site(Path::new(&dir));
    }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    drop(SqliteLedger::init(&path, "flow").unwrap());
    let mut proc = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "one_goal_two_lines_and_kill_after_accept_before_consumers",
            "--nocapture",
        ])
        .env("WF_FLOW_KILL", root.path())
        .spawn()
        .unwrap();
    let started = Instant::now();
    let marker = root.path().join("accepted");
    while !marker.exists() {
        if let Some(status) = proc.try_wait().unwrap() {
            panic!("early exit {status}")
        }
        if started.elapsed() > Duration::from_secs(30) {
            let _ = proc.kill();
            let _ = proc.wait();
            panic!("boundary timeout");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let observed = Instant::now();
    proc.kill().unwrap();
    assert!(!proc.wait().unwrap().success());
    let seq = std::fs::read_to_string(marker)
        .unwrap()
        .parse::<u64>()
        .unwrap();
    let reopening = Instant::now();
    let db = SqliteLedger::open(&path, "flow").unwrap();
    let s = Service::new(&db);
    let lanes = team();
    let d = driver(&s, &lanes);
    let before = db.head().unwrap();
    assert_eq!(d.notify(Trigger::HistoryReplay, 4), Ok(Run::default()));
    assert_eq!(db.head(), Ok(before));
    let run = d.notify(Trigger::ColdStart, 4).unwrap();
    let cold_us = reopening.elapsed().as_micros();
    let resume_us = observed.elapsed().as_micros();
    let [c] = run.claimed.as_slice() else {
        panic!("{run:?}")
    };
    assert_eq!(run.registered, [c.task]);
    assert_eq!(run.deliveries.len(), 3);
    for consumer in ["flow/coverage", "flow/integration", "flow/schedule"] {
        assert_eq!(run.deliveries[consumer], [seq]);
        assert_eq!(s.cursor(ADMIN, consumer).unwrap(), seq + 2);
        assert_eq!(s.consume(ADMIN, consumer, seq), Err(Error::NotAuthorized));
    }
    let head = db.head().unwrap();
    assert_eq!(d.notify(Trigger::ColdStart, 4), Ok(Run::default()));
    assert_eq!(db.head(), Ok(head));
    deliver(&s, *c, 40);
    assert!(!d.status().unwrap().integration_eligible);
    d.notify(Trigger::ConditionsChanged, 5).unwrap();
    assert!(d.status().unwrap().integration_eligible);
    assert!(!d.status().unwrap().complete);
    s.integrate(ACCEPT, 1, &basis(&s), s.seal(b"joint test").unwrap())
        .unwrap();
    assert!(d.status().unwrap().complete);
    let state = s.inspect().unwrap();
    assert_eq!(
        state
            .events()
            .iter()
            .filter(|e| matches!(e.action, Action::ClaimNext) && e.receipt.task == c.task)
            .count(),
        1
    );
    eprintln!(
        "S3_CRASH seq={seq} consumers=3 goal=1 tasks=3 returns=1 successor_claims=1 cold_us={cold_us} marker_to_claim_us={resume_us}"
    );
}

#[test]
fn f3_current_coverage_rolls_back_and_only_one_replacement_survives() {
    let s = Service::new(MemoryLedger::default());
    let lanes = team();
    let d = driver(&s, &lanes);
    let t = d.start(1, one(), 1).unwrap().claimed[0];
    let first = deliver(&s, t, 10);
    s.advance(ADMIN, 2, &[]).unwrap();
    let old = basis(&s);
    let joint = s.seal(b"integrated").unwrap();
    s.integrate(ACCEPT, 1, &old, joint).unwrap();
    assert!(d.status().unwrap().complete);
    let branch = s.inspect().unwrap().get(t.task).unwrap().history()[0].reviews[0]
        .binding
        .branch;
    s.execute(
        ACCEPT,
        CommandId(20),
        Action::Update {
            task: t.task,
            expected_version: first.version,
            change: Change::Invalidate {
                branch,
                reason: "lost evidence".into(),
            },
        },
    )
    .unwrap();
    assert!(d.status().unwrap().covered.is_empty());
    assert!(!d.status().unwrap().complete);
    assert!(s.advance(ADMIN, 3, &lanes).unwrap().registered.is_empty());
    let fixed = pass(&s, t.task, 21);
    assert_eq!(fixed.revision, first.revision);
    s.execute(ACCEPT, CommandId(23), accept_action(fixed))
        .unwrap();
    s.advance(ADMIN, 4, &[]).unwrap();
    assert_eq!(
        s.integrate(ACCEPT, 1, &old, joint),
        Err(Error::StaleVersion)
    );
    assert!(s.integrate(ACCEPT, 1, &basis(&s), joint).is_err());
    assert!(
        s.integrate(ACCEPT, 1, &basis(&s), s.seal(b"candidate/10").unwrap())
            .is_err()
    );
    assert!(s.cancel_assignment(ADMIN, 1, t.task, false).unwrap());
    assert!(!s.cancel_assignment(ADMIN, 1, t.task, false).unwrap());
    for _ in 0..2 {
        assert_eq!(s.advance(ADMIN, 4, &lanes), Ok(Run::default()));
        assert_eq!(d.status().unwrap().open_approvals, 1);
        assert!(d.status().unwrap().covered.is_empty());
    }
    s.allow_replacement(ADMIN, t.task).unwrap();
    let barrier = std::sync::Barrier::new(2);
    let runs = std::thread::scope(|threads| {
        let (barrier, s, lanes) = (&barrier, &s, &lanes);
        [1, 7]
            .map(|a| {
                threads.spawn(move || {
                    barrier.wait();
                    s.advance(who(a, Role::Coordinator), 5, lanes).unwrap()
                })
            })
            .map(|j| j.join().unwrap())
    });
    assert_eq!(runs.iter().map(|r| r.registered.len()).sum::<usize>(), 1);
    assert_eq!(runs.iter().map(|r| r.claimed.len()).sum::<usize>(), 1);
    let row = &d.status().unwrap().rows[0];
    assert_eq!(row.origin, Some(t.task));
    assert_ne!(row.task, row.origin);
    assert!(!d.status().unwrap().complete);
    assert!(s.cancel_assignment(ADMIN, 1, t.task, true).is_err());
}
#[test]
fn f4_conflicting_goal_edits_invalidate_the_old_plan_and_obey_stops() {
    let s = Service::new(MemoryLedger::default());
    for bad in [
        vec![scope(1, "a", &[2]), scope(2, "b", &[1])],
        vec![scope(1, "a", &[2])],
        vec![scope(1, "a", &[]), scope(1, "b", &[])],
        vec![],
    ] {
        assert!(
            s.set_goal(ADMIN, 1, 0, Goal { id: 1, scopes: bad })
                .is_err()
        );
    }
    let original = one();
    s.set_goal(ADMIN, 1, 0, original.clone()).unwrap();
    let old = s.advance(ADMIN, 1, &[]).unwrap().registered[0];
    let results = std::thread::scope(|threads| {
        let r = &s;
        [2, 3]
            .map(|n| {
                threads.spawn(move || {
                    let mut g = one();
                    g.scopes[0].criterion = format!("new-{n}");
                    r.set_goal(who(n, Role::Coordinator), n, 1, g).unwrap()
                })
            })
            .map(|j| j.join().unwrap())
    });
    assert!(results.contains(&Revision::Committed(2)));
    assert!(results.contains(&Revision::Conflict {
        current: 2,
        scopes: [1].into()
    }));
    assert_eq!(
        s.set_goal(ADMIN, 1, 0, original),
        Ok(Revision::Committed(1))
    );
    let stop = s.stop(StopScope::Slot("a".into())).unwrap();
    assert_eq!(s.advance(ADMIN, 2, &team()), Ok(Run::default()));
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Stopped);
    s.release_stop(&stop).unwrap();
    let new = s.advance(ADMIN, 3, &team()).unwrap();
    assert_eq!(new.registered.len(), 1);
    assert_ne!(new.claimed[0].task, old);
    assert_eq!(
        s.inspect().unwrap().get(old).unwrap().stage(),
        Stage::Cancelled
    );
    assert_eq!(s.set_goal(ADMIN, 10, 2, one()), Err(Error::Pending));
    assert_eq!(s.advance(ADMIN, 2, &team()), Err(Error::InvalidData));
}
#[test]
fn r7_return_requeues_behind_equal_waiter_and_aging_excludes_stop() {
    let s = Service::new(MemoryLedger::default());
    let reg = |n, p| {
        s.execute(
            ADMIN,
            CommandId(n),
            Action::Register(Intake {
                source: format!("m{n}"),
                slot: "s".into(),
                priority: p,
                operation_required: false,
            }),
        )
        .unwrap()
    };
    let w = who(2, Role::Worker);
    let a = reg(1, Priority::P2);
    let t = s.execute(w, CommandId(2), Action::ClaimNext).unwrap();
    assert_eq!(t.task, a.task);
    let b = reg(3, Priority::P2);
    let digest = s.seal(b"example").unwrap();
    let submitted = s
        .execute(
            w,
            CommandId(4),
            Action::Update {
                task: t.task,
                expected_version: t.version,
                change: Change::Submit {
                    ticket: t.ticket.unwrap(),
                    digest,
                },
            },
        )
        .unwrap();
    let reviewer = who(3, Role::Reviewer(Seat::Blind));
    let e = Endpoint::bind_checked(&s, Ide::ClaudeCode, reviewer, ctx(3));
    let taken = e
        .send(
            CommandId(5),
            Action::TakeReview {
                task: a.task,
                revision: submitted.revision,
                digest,
            },
        )
        .unwrap();
    let binding = e.packet(a.task, taken.branch.unwrap()).unwrap();
    respond(&s, binding, 6, Verdict::Return("bad".into()));
    assert_eq!(
        s.execute(w, CommandId(7), Action::ClaimNext).unwrap().task,
        b.task
    );

    for pause in [false, true] {
        let s = Service::new(MemoryLedger::default());
        let mut g = one();
        g.scopes[0].priority = Priority::P4;
        g.scopes.push(scope(2, "b", &[]));
        s.set_goal(ADMIN, 1, 0, g).unwrap();
        let jobs = s.advance(ADMIN, 1, &[]).unwrap().registered;
        let mut l = lane(2, "a");
        l.slots.insert("b".into());
        let stop = if pause {
            Some(s.stop(StopScope::Slot("a".into())).unwrap())
        } else {
            None
        };
        let stopped = s.stop(StopScope::Slot("b".into())).unwrap();
        s.advance(ADMIN, 5401, &[]).unwrap();
        if let Some(t) = stop {
            s.release_stop(&t).unwrap();
        }
        s.release_stop(&stopped).unwrap();
        let r = s.advance(ADMIN, 5401, &[l.clone()]).unwrap();
        assert_eq!(r.claimed.len(), 1);
        assert_eq!(r.claimed[0].task, jobs[usize::from(pause)]);
        l.capacity = 2;
        assert_eq!(s.advance(ADMIN, 5401, &[l]).unwrap().claimed.len(), 1);
    }
}

#[test]
fn a5_b3_g2_g3_taint_drift_and_seat_reuse_cannot_authorize_materials() {
    let s = Service::new(MemoryLedger::default());
    let mut g = one();
    g.scopes[0].operation_required = true;
    let t = driver(&s, &team()).start(1, g, 1).unwrap().claimed[0];
    send(&s, t, 10).unwrap();
    let task = t.task;
    let digest = s.seal(b"candidate/10").unwrap();
    let take_action = Action::TakeReview {
        task,
        revision: 1,
        digest,
    };
    let b = |a| who(a, Role::Reviewer(Seat::Blind));
    let inspect = |a, c, exp, d| s.preflight(ADMIN, task, b(a), ctx(c), exp, d).unwrap();
    assert_eq!(
        inspect(2, 55, Preflight::Clean, digest),
        Preflight::Participant
    );
    assert_eq!(
        inspect(6, 2, Preflight::Clean, digest),
        Preflight::Participant
    );
    assert_eq!(
        inspect(6, 6, Preflight::AuthorHistory, digest),
        Preflight::AuthorHistory
    );
    assert_ne!(inspect(6, 66, Preflight::Clean, digest), Preflight::Clean);
    assert_eq!(
        inspect(7, 7, Preflight::OldConclusion, digest),
        Preflight::OldConclusion
    );
    for ide in [Ide::Codex, Ide::Antigravity, Ide::ClaudeCode] {
        assert_eq!(
            Endpoint::bind_checked(&s, ide, b(6), ctx(6)).send(CommandId(11), take_action.clone()),
            Err(Error::NotAuthorized)
        );
    }
    assert_eq!(
        s.progress(ADMIN).unwrap().rows[0].wait,
        Waiting::NoIndependentSeat
    );
    assert_eq!(inspect(8, 8, Preflight::Clean, digest), Preflight::Clean);
    let drift = s.seal(b"modified on disk").unwrap();
    assert_eq!(inspect(8, 8, Preflight::Clean, drift), Preflight::Drift);
    assert_eq!(
        s.issue_bound(b(8), Some(ctx(8)), CommandId(11), take_action),
        Err(Error::NotAuthorized)
    );
    let stale = take(&s, task, 9, Seat::Blind, 12);
    inspect(9, 9, Preflight::OldConclusion, digest);
    assert!(s.packet(b(9), Some(ctx(9)), task, stale.branch).is_err());
    let i = s.inspect().unwrap();
    s.execute(
        ACCEPT,
        CommandId(13),
        Action::Update {
            task,
            expected_version: i.get(task).unwrap().version(),
            change: Change::Invalidate {
                branch: stale.branch,
                reason: "taint".into(),
            },
        },
    )
    .unwrap();
    let blind = take(&s, task, 10, Seat::Blind, 14);
    let (answer, partial) = respond(&s, blind, 15, Verdict::Pass);
    assert!(
        s.execute(ACCEPT, CommandId(16), accept_action(partial))
            .is_err()
    );
    let op = |a| who(a, Role::Reviewer(Seat::Operation));
    assert_ne!(
        s.preflight(ADMIN, task, op(10), ctx(110), Preflight::Clean, digest),
        Ok(Preflight::Clean)
    );
    let checked = take(&s, task, 11, Seat::Operation, 17);
    let Action::Respond { evidence, .. } = answer else {
        unreachable!()
    };
    let reuse = Action::Respond {
        binding: checked,
        evidence: Evidence {
            kind: Seat::Operation,
            digest: evidence.digest,
        },
        verdict: Verdict::Pass,
    };
    assert!(
        s.issue_bound(op(11), Some(ctx(11)), CommandId(18), reuse)
            .unwrap()
            .result
            .is_err()
    );
    let passed = respond(&s, checked, 19, Verdict::Pass).1;
    assert_eq!(
        s.execute(ACCEPT, CommandId(20), accept_action(passed))
            .unwrap()
            .stage,
        Stage::Delivered
    );
}

fn cp(s: &Service<impl Ledger>, id: u64) -> sup::Checkpoint {
    sup::Checkpoint {
        id,
        goal: 1,
        goal_version: 1,
        revision: 1,
        watermark: 1,
        evidence: vec![s.seal(b"cp").unwrap()],
        pending: vec![],
        remaining: 1,
        boundary: "before submit".into(),
        next: "submit".into(),
    }
}
fn probe(a: u64, n: u64, p: Presence) -> sup::Probe {
    let binding = ctx(a).0;
    sup::Probe {
        event: n,
        now: 10,
        due: 5,
        cause: 15,
        role: 1,
        binding,
        checkpoint: 1,
        rounds: [1, 2].map(|id| sup::Round {
            id: n * 2 + id,
            binding,
            at: 5 + id,
            expires: 11,
            presence: p,
        }),
        wait: None,
        capability: sup::Capability::Wake,
        authorized: true,
    }
}

#[test]
fn a3_f6_g3_cold_resume_original_stall_survives_new_checkpoint_and_session() {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("db");
    let successor = {
        let db = SqliteLedger::init(&path, "f6").unwrap();
        let s = Service::new(&db);
        let t = driver(&s, &team()).start(1, one(), 1).unwrap().claimed[0];
        s.signal(ADMIN, t, Signal::Save(cp(&s, 1))).unwrap();
        let block = || {
            let SignalResult::Blocked(b) = s
                .signal(ADMIN, t, Signal::Block(sup::Wait::Approval))
                .unwrap()
            else {
                panic!()
            };
            b
        };
        let first = block();
        s.signal(ADMIN, t, Signal::Unblock(first)).unwrap();
        let second = block();
        assert!(s.signal(ADMIN, t, Signal::Unblock(first)).is_err());
        assert!(send(&s, t, 10).is_err());
        s.signal(ADMIN, t, Signal::Unblock(second)).unwrap();
        s.advance(ADMIN, 10, &team()).unwrap();
        let q = probe(2, 1, Presence::Idle);
        let pull = sup::Probe {
            capability: sup::Capability::Pull,
            ..q
        };
        assert_eq!(
            s.diagnose(ADMIN, t, pull).unwrap().decision,
            sup::Action::AwaitPickup
        );
        assert_eq!(
            s.diagnose(ADMIN, t, q).unwrap().decision,
            sup::Action::Remind
        );
        let replacement = cp(&s, 2);
        s.signal(ADMIN, t, Signal::Save(replacement.clone()))
            .unwrap();
        let token = s.stop(StopScope::Slot("a".into())).unwrap();
        let next = who(7, Role::Worker);
        assert!(s.takeover(&token, t, next, Some(ctx(7))).is_err());
        assert!(
            s.takeover_checked(&token, t, next, Some(ctx(7)), Some(&cp(&s, 1)))
                .is_err()
        );
        let ticket = s
            .takeover_checked(&token, t, next, Some(ctx(7)), Some(&replacement))
            .unwrap();
        s.release_stop(&token).unwrap();
        assert!(send(&s, t, 11).is_err());
        ticket
    };
    let db = SqliteLedger::open(&path, "f6").unwrap();
    let s = Service::new(&db);
    assert_eq!(
        s.diagnose(
            ADMIN,
            successor,
            sup::Probe {
                checkpoint: 2,
                ..probe(7, 4, Presence::Idle)
            }
        )
        .unwrap()
        .decision,
        sup::Action::AlreadyReminded
    );
    let status = s.observe_task(ADMIN, successor.task).unwrap().status;
    assert_eq!(status.reminders, 1);
    assert_eq!(status.last_progress, Some(1));
    deliver(&s, successor, 20);
    assert!(
        s.observe_task(ADMIN, successor.task)
            .unwrap()
            .status
            .stall
            .is_none()
    );
}

#[test]
fn b6_g1_double_outage_coalesces_but_requires_two_business_recoveries() {
    let s = Service::new(MemoryLedger::default());
    let mut g = goal();
    g.scopes.push(scope(4, "b", &[2]));
    let lanes = team();
    let d = driver(&s, &lanes);
    let initial = d.start(1, g, 1).unwrap();
    let (a, b) = (initial.claimed[0], initial.claimed[1]);
    s.signal(ADMIN, a, Signal::Save(cp(&s, 1))).unwrap();
    s.signal(ADMIN, b, Signal::Start(child())).unwrap();
    s.advance(ADMIN, 10, &lanes).unwrap();
    let first = s
        .diagnose(ADMIN, a, probe(2, 1, Presence::NotLoaded))
        .unwrap();
    let second = s.diagnose(ADMIN, b, probe(3, 2, Presence::Idle)).unwrap();
    assert!(first.diagnose && !second.diagnose);
    assert_eq!(first.decision, sup::Action::CheckBinding);
    assert_eq!(second.decision, sup::Action::Hold(sup::Wait::InFlight));
    for wait in [
        sup::Wait::Received,
        sup::Wait::Absent,
        sup::Wait::Manual,
        sup::Wait::Approval,
    ] {
        let p = sup::Probe {
            wait: Some(wait),
            ..probe(2, 3, Presence::Idle)
        };
        assert_eq!(
            s.diagnose(ADMIN, a, p).unwrap().decision,
            sup::Action::Hold(wait)
        );
    }
    let stop = s.stop(StopScope::Slot("a".into())).unwrap();
    assert_eq!(
        s.diagnose(ADMIN, a, probe(2, 4, Presence::Idle))
            .unwrap()
            .decision,
        sup::Action::Hold(sup::Wait::Stopped)
    );
    assert!(send(&s, a, 10).is_err());
    assert_eq!(s.advance(ADMIN, 10, &lanes), Ok(Run::default()));
    lost_child(&s, b);
    deliver(&s, b, 20);
    let b_next = s.advance(ADMIN, 11, &lanes).unwrap();
    assert_eq!(b_next.claimed.len(), 1);
    assert_eq!(b_next.claimed[0].owner, b.owner);
    assert!(
        s.observe_task(ADMIN, a.task)
            .unwrap()
            .status
            .stall
            .is_some()
    );
    s.release_stop(&stop).unwrap();
    deliver(&s, a, 30);
    let a_next = s.advance(ADMIN, 12, &lanes).unwrap();
    assert_eq!(a_next.claimed.len(), 1);
    assert_eq!(a_next.claimed[0].owner, a.owner);
    for t in [a, b] {
        assert!(
            s.observe_task(ADMIN, t.task)
                .unwrap()
                .status
                .stall
                .is_none()
        );
    }
    assert_eq!(s.advance(ADMIN, 12, &lanes), Ok(Run::default()));
    assert_eq!(
        s.inspect()
            .unwrap()
            .events()
            .iter()
            .filter(|e| matches!(e.action, Action::ClaimNext))
            .count(),
        4
    );
}

#[test]
fn f5_repeated_reason_changes_response_across_real_revisions_and_stops() {
    let s = Service::new(MemoryLedger::default());
    let mut t = driver(&s, &team()).start(1, one(), 1).unwrap().claimed[0];
    for (n, step) in [
        sup::Step::Repair,
        sup::Step::Change,
        sup::Step::Diagnose,
        sup::Step::Replan,
        sup::Step::Escalate,
    ]
    .into_iter()
    .enumerate()
    {
        let n = n as u64 + 1;
        let start = n * 10;
        let submitted = send(&s, t, start).unwrap();
        assert_eq!(submitted.revision, n);
        let b = take(&s, t.task, 100 + n, Seat::Blind, start + 1);
        let (a, receipt) = respond(
            &s,
            b,
            start + 2,
            Verdict::Return(format!("X|explanation {n}")),
        );
        let replay = s
            .issue_bound(
                who(100 + n, Role::Reviewer(Seat::Blind)),
                Some(ctx(100 + n)),
                CommandId(start + 2),
                a,
            )
            .unwrap();
        assert_eq!(replay.result, Ok(receipt));
        let answer = s.observe_task(ADMIN, t.task).unwrap().response.unwrap();
        assert_eq!((answer.count, answer.step, answer.first), (n, step, true));
        if (2..=4).contains(&n) {
            assert!(s.advance(ADMIN, n + 1, &team()).unwrap().claimed.is_empty());
            assert_eq!(
                s.progress(ADMIN).unwrap().rows[0].wait,
                Waiting::Correct(receipt.sequence, step)
            );
            let proof = s.seal(format!("correction/{n}").as_bytes()).unwrap();
            assert!(
                s.correction(worker(t), t.task, receipt.sequence, proof)
                    .is_err()
            );
            s.correction(
                if n == 3 { ACCEPT } else { ADMIN },
                t.task,
                receipt.sequence,
                proof,
            )
            .unwrap();
        }
        let r = s.advance(ADMIN, n + 1, &team()).unwrap();
        if n < 5 {
            t = r.claimed[0]
        } else {
            assert!(r.claimed.is_empty())
        }
    }
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Escalated);
    let mut g = one();
    g.scopes.push(scope(4, "b", &[]));
    s.set_goal(ADMIN, 3, 1, g).unwrap();
    let fresh = s.advance(ADMIN, 10, &team()).unwrap();
    assert_eq!(fresh.claimed.len(), 1);
    assert_eq!(fresh.claimed[0].owner, ActorId(3));
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Escalated);
}

#[test]
fn f3_replacement_requires_descendants_to_drain_and_recheck_new_inputs() {
    let s = Service::new(MemoryLedger::default());
    let lanes = team();
    let mut g = one();
    g.scopes.push(scope(2, "a", &[1]));
    let a = driver(&s, &lanes).start(1, g, 1).unwrap().claimed[0];
    deliver(&s, a, 10);
    let b = s.advance(ADMIN, 2, &lanes).unwrap().claimed[0];
    send(&s, b, 20).unwrap();
    assert_eq!(
        s.cancel_assignment(ADMIN, 1, a.task, true),
        Err(Error::Pending)
    );
    let passed = pass(&s, b.task, 21);
    s.execute(ACCEPT, CommandId(23), accept_action(passed))
        .unwrap();
    s.cancel_assignment(ADMIN, 1, a.task, true).unwrap();
    let next = s.advance(ADMIN, 3, &[lane(8, "a")]).unwrap().claimed[0];
    send(&s, next, 30).unwrap();
    let author = who(2, Role::Reviewer(Seat::Blind));
    assert_eq!(
        s.preflight(
            ADMIN,
            next.task,
            author,
            ctx(80),
            Preflight::Clean,
            s.seal(b"candidate/30").unwrap()
        ),
        Ok(Preflight::Participant)
    );
    let fresh = pass(&s, next.task, 31);
    let last = s
        .execute(ACCEPT, CommandId(33), accept_action(fresh))
        .unwrap();
    s.advance(ADMIN, 4, &lanes).unwrap();
    let report = s.progress(ADMIN).unwrap();
    assert_eq!(report.covered.len(), 1);
    assert_eq!(report.rows[1].wait, Waiting::Dependency);
    let proof = s.seal(b"retest").unwrap();
    assert_eq!(
        s.revalidate_inputs(ACCEPT, b.task, &[(a.task, last.version)], proof),
        Err(Error::StaleVersion)
    );
    s.revalidate_inputs(ACCEPT, b.task, &[(next.task, last.version)], proof)
        .unwrap();
    assert!(s.progress(ADMIN).unwrap().integration_eligible);
}

#[test]
fn replay_time_authority_and_policy_changes_do_not_bypass_original_binding() {
    let s = Service::new(MemoryLedger::default());
    let lanes = team();
    driver(&s, &[]).start(1, one(), 10).unwrap();
    s.set_goal(ADMIN, 2, 1, goal()).unwrap();
    let d = driver(&s, &lanes);
    let before = s.inspect().unwrap();
    assert_eq!(d.start(1, one(), 1000), Ok(Run::default()));
    assert_eq!(s.inspect().unwrap(), before);
    let t = d.notify(Trigger::ColdStart, 11).unwrap().claimed[0];
    let action = Action::Update {
        task: t.task,
        expected_version: 2,
        change: Change::Release(t),
    };
    assert_eq!(
        d.reply((Ide::Codex, worker(t), ctx(2)), CommandId(10), action, 10),
        Err(Error::InvalidData)
    );
    assert_eq!(s.inspect().unwrap().get(t.task).unwrap().ticket(), Some(t));
    s.signal(ADMIN, t, Signal::Start(child())).unwrap();
    s.revoke(ActorId(4)).unwrap();
    let before = s.observe_task(ADMIN, t.task).unwrap();
    assert!(
        s.signal(ADMIN, t, Signal::Return(4, s.seal(b"revoked").unwrap()))
            .is_err()
    );
    assert_eq!(s.observe_task(ADMIN, t.task).unwrap(), before);
    let policy = sup::Thresholds {
        version: 2,
        change: 3,
        diagnose: 4,
        replan: 5,
        escalate: 6,
    };
    assert!(s.set_thresholds(ADMIN, policy).unwrap());
    assert_eq!(s.set_thresholds(ADMIN, policy), Ok(false));
    assert!(s.set_thresholds(ADMIN, sup::Thresholds::default()).is_err());
}
