//! S3。固定种子的交错输入，独立核对业务不变量、两种账本与同槽并发。
use proptest::{
    prelude::*,
    test_runner::{RngAlgorithm, RngSeed},
};
use std::sync::Barrier;
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Project, Role, Service,
    control::StopScope,
    domain::{
        goals::{Goal, Scope},
        health::Presence,
        review::ContextId,
        supervision::{Action as Advice, Capability, Checkpoint, Inspection, Probe, Round, Wait},
        work::ActorId,
    },
    flow::{Lane, Report, Revision, Run, Signal, Waiting},
};
use workflow_store::{MemoryLedger, SqliteLedger};

const ADMIN: Caller = Caller {
    actor: ActorId(1),
    role: Role::Coordinator,
};
const WORKER: Caller = Caller {
    actor: ActorId(2),
    role: Role::Worker,
};

fn goal() -> Goal {
    let scope = |id, slot: &str, needs| Scope {
        id,
        clause: id,
        criterion: format!("condition-{id}"),
        slot: slot.into(),
        priority: Default::default(),
        operation_required: false,
        needs,
    };
    Goal {
        id: 7,
        scopes: vec![
            scope(1, "a", Default::default()),
            scope(2, "b", Default::default()),
            scope(3, "c", [1].into()),
        ],
    }
}

fn lane(actor: u64, slot: &str) -> Lane {
    Lane {
        actor: ActorId(actor),
        context: ContextId(actor + 100),
        slots: [slot.to_owned()].into(),
        capacity: 1,
    }
}

#[derive(Debug, Clone, Copy)]
enum Step {
    Replay,
    Race(bool),
    ToggleStop,
    Cancel(bool),
    Approve,
    Save,
    Probe(Presence),
}

fn step() -> impl Strategy<Value = Step> {
    prop_oneof![
        1 => Just(Step::Replay),
        2 => any::<bool>().prop_map(Step::Race),
        1 => Just(Step::ToggleStop),
        1 => any::<bool>().prop_map(Step::Cancel),
        1 => Just(Step::Approve),
        1 => Just(Step::Save),
        2 => Just(Step::Probe(Presence::Idle)),
        1 => Just(Step::Probe(Presence::Busy)),
        1 => Just(Step::Probe(Presence::NotLoaded)),
        1 => Just(Step::Probe(Presence::Unknown)),
    ]
}

#[derive(Debug, PartialEq, Eq, Default)]
struct Trace {
    runs: Vec<Run>,
    probes: Vec<Inspection>,
    reports: Vec<Report>,
}

// 甲由两个执行岗竞争，保持持票。乙留在队列中，反复撤单及补单。丙依赖未交付的甲。
// 这里使用独立的预期状态，避免仅靠两个存储实现相互比较而漏掉共同的规则错误。
fn play<L: Ledger + Copy>(ledger: L, reverse: bool, steps: &[Step]) -> (Trace, Project) {
    let app = Service::new(ledger);
    let watermark = || ledger.transact(|tx| Ok(tx.revision())).unwrap();
    let mut trace = Trace::default();
    let empty = app.issue(WORKER, CommandId(1), Action::ClaimNext).unwrap();
    assert_eq!(empty.result, Err(Error::NoReadyItem));
    let set_goal = || app.set_goal(ADMIN, 1, 0, goal());
    assert_eq!(set_goal(), Ok(Revision::Committed(1)));
    let mut lanes = [lane(2, "a"), lane(3, "a")];
    if reverse {
        lanes.reverse();
    }
    let run = app.advance(ADMIN, 10, &lanes).unwrap();
    let [a, original] = run.registered[..] else {
        panic!("only the two independent scopes can be ready")
    };
    let [ticket] = run.claimed[..] else {
        panic!("the two lanes must have one winner")
    };
    assert_eq!(ticket.task, a);
    let binding = lanes
        .iter()
        .find(|l| l.actor == ticket.owner)
        .unwrap()
        .context
        .0;
    trace.runs.push(run);
    let digest = app.seal(b"s3 offline checkpoint").unwrap();
    let mut checkpoint = 0;
    let mut stopped = None;
    let mut current = original;
    // None 表示乙仍在队列。Some(false) 待批，Some(true) 已获补单许可。
    let mut cancelled = None;
    let mut reminded = false;
    let mut diagnosed = false;
    let prefix = [
        Step::Save,
        Step::ToggleStop,
        Step::Probe(Presence::Idle),
        Step::Cancel(false),
        Step::Race(true),
        Step::Approve,
        Step::ToggleStop,
        Step::Race(false),
        Step::Replay,
    ];
    let suffix = [
        Step::Save,
        Step::Probe(Presence::Idle),
        Step::Probe(Presence::Idle),
    ];
    let mut now = 10;
    for (index, &input) in prefix.iter().chain(steps).chain(&suffix).enumerate() {
        let event = index as u64 + 1;
        // 末段解除仍生效的停令，确保每例都真正达到一次提示条件。
        if index == prefix.len() + steps.len()
            && let Some(stop) = stopped.take()
        {
            app.release_stop(&stop).unwrap();
        }
        match input {
            Step::Replay => {
                let before = watermark();
                assert_eq!(set_goal(), Ok(Revision::Committed(1)));
                assert_eq!(
                    app.issue(WORKER, CommandId(1), Action::ClaimNext),
                    Ok(empty)
                );
                assert_eq!(watermark(), before);
            }
            Step::ToggleStop => {
                if let Some(stop) = stopped.take() {
                    app.release_stop(&stop).unwrap();
                    assert!(app.release_stop(&stop).is_err());
                } else {
                    stopped = Some(app.stop(StopScope::Slot("a".into())).unwrap());
                }
            }
            Step::Race(swap) => {
                if swap {
                    lanes.reverse();
                }
                now += 10;
                let run = app.advance(ADMIN, now, &lanes).unwrap();
                assert!(run.claimed.is_empty());
                if cancelled == Some(true) {
                    let [new] = run.registered[..] else {
                        panic!("expected exactly one replacement")
                    };
                    assert!(new.0 > current.0);
                    assert_eq!(
                        app.cancel_assignment(ADMIN, 1, current, true),
                        Err(Error::StaleVersion)
                    );
                    current = new;
                    cancelled = None;
                } else {
                    assert!(run.registered.is_empty());
                }
                trace.runs.push(run);
                let before = watermark();
                assert_eq!(app.advance(ADMIN, now, &lanes), Ok(Run::default()));
                assert_eq!(watermark(), before, "stationary advance must not commit");
            }
            Step::Cancel(allow) => {
                let cancel = || app.cancel_assignment(ADMIN, 1, current, allow);
                if let Some(old) = cancelled {
                    assert_eq!(
                        cancel(),
                        if allow == old {
                            Ok(false)
                        } else {
                            Err(Error::CommandConflict)
                        }
                    );
                } else {
                    assert_eq!(cancel(), Ok(true));
                    assert_eq!(cancel(), Ok(false));
                    cancelled = Some(allow);
                }
            }
            Step::Approve => {
                let grant = app.allow_replacement(ADMIN, current);
                if cancelled == Some(false) {
                    grant.unwrap();
                    cancelled = Some(true);
                } else {
                    assert_eq!(grant, Err(Error::StaleVersion));
                }
            }
            Step::Save if stopped.is_none() => {
                checkpoint = event;
                app.signal(
                    ADMIN,
                    ticket,
                    Signal::Save(Checkpoint {
                        id: checkpoint,
                        goal: 7,
                        goal_version: 1,
                        revision: 1,
                        watermark: watermark(),
                        evidence: vec![digest],
                        pending: vec![],
                        remaining: 2,
                        boundary: "a".into(),
                        next: "submit".into(),
                    }),
                )
                .unwrap();
            }
            Step::Save => {
                let before = watermark();
                assert_eq!(app.signal(ADMIN, ticket, Signal::Lost), Err(Error::Stopped));
                assert_eq!(watermark(), before);
            }
            Step::Probe(presence) => {
                let round = |id| Round {
                    id,
                    binding,
                    at: now,
                    expires: now + 1,
                    presence,
                };
                let probe = Probe {
                    event,
                    now,
                    due: now,
                    cause: 4,
                    // 岗位只由宿主绑定。调用方换号不能重置一次停滞的提示额度。
                    role: event,
                    binding,
                    checkpoint,
                    rounds: [round(event * 2), round(event * 2 + 1)],
                    wait: None,
                    capability: Capability::Wake,
                    authorized: true,
                };
                for _ in 0..2 {
                    let result = app.diagnose(ADMIN, ticket, probe).unwrap();
                    let expected = match presence {
                        _ if stopped.is_some() => Advice::Hold(Wait::Stopped),
                        Presence::NotLoaded => Advice::CheckBinding,
                        Presence::Busy => Advice::Busy,
                        Presence::Idle if !reminded => Advice::Remind,
                        Presence::Idle => Advice::AlreadyReminded,
                        Presence::Unknown => Advice::Hold(Wait::Unknown),
                    };
                    assert_eq!(result.decision, expected);
                    assert_eq!(result.diagnose, !diagnosed);
                    diagnosed = true;
                    reminded |= expected == Advice::Remind;
                    trace.probes.push(result);
                }
            }
        }
        let report = app.progress(ADMIN).unwrap();
        let [first, second, third] = &report.rows[..] else {
            panic!("scope count changed")
        };
        assert_eq!(first.holder, Some(ticket.owner));
        assert_eq!(
            first.wait,
            if stopped.is_some() {
                Waiting::Stopped
            } else {
                Waiting::Active
            }
        );
        assert_eq!(second.origin, Some(original));
        assert_eq!(second.task, cancelled.is_none().then_some(current));
        assert_eq!(
            second.wait,
            match cancelled {
                None => Waiting::Ready,
                Some(false) => Waiting::Approval,
                Some(true) => Waiting::Planning,
            }
        );
        assert_eq!(report.open_approvals, usize::from(cancelled == Some(false)));
        assert_eq!(third.task, None);
        assert_eq!(third.wait, Waiting::Dependency);
        assert!(!report.complete && !report.integration_eligible && report.covered.is_empty());
        trace.reports.push(report);
    }
    let watch = app.observe_task(ADMIN, a).unwrap().status;
    assert_eq!((watch.reminders, watch.last_progress), (1, Some(10)));
    let snapshot = app.inspect().unwrap();
    assert_eq!(snapshot.get(a).unwrap().ticket(), Some(ticket));
    assert_eq!(
        snapshot
            .events()
            .iter()
            .filter(|e| e.action == Action::ClaimNext)
            .count(),
        1
    );
    (trace, snapshot)
}

fn schedule_config(cases: u32) -> ProptestConfig {
    ProptestConfig {
        cases,
        rng_seed: RngSeed::Fixed(0x5303_2026),
        rng_algorithm: RngAlgorithm::ChaCha,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(schedule_config(24))]
    #[test]
    fn longer_schedules_keep_ownership_and_dependency_invariants(
        reverse in any::<bool>(), steps in prop::collection::vec(step(), 16..33)
    ) {
        play(&MemoryLedger::default(), reverse, &steps);
    }
}

proptest! {
    #![proptest_config(schedule_config(4))]
    #[test]
    fn mixed_schedules_match_memory_sqlite_and_reopen(
        reverse in any::<bool>(), steps in prop::collection::vec(step(), 8..17)
    ) {
        let expected = play(&MemoryLedger::default(), reverse, &steps);
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("private");
        let db = SqliteLedger::init(&root, "flow").unwrap();
        let actual = play(&db, reverse, &steps);
        prop_assert_eq!(&actual, &expected);
        drop(db);
        let reopened = SqliteLedger::open(&root, "flow").unwrap();
        prop_assert_eq!(reopened.snapshot().unwrap(), expected.1);
    }
}

fn race<L: Ledger + Sync>(app: Service<L>) {
    assert_eq!(
        app.set_goal(ADMIN, 1, 0, goal()),
        Ok(Revision::Committed(1))
    );
    let barrier = Barrier::new(2);
    let run = |id| {
        barrier.wait();
        app.advance(ADMIN, 10, &[lane(id, "a")]).unwrap()
    };
    let runs = std::thread::scope(|s| {
        let other = s.spawn(|| run(2));
        [run(3), other.join().unwrap()]
    });
    let tickets: Vec<_> = runs.iter().flat_map(|r| &r.claimed).collect();
    assert_eq!(tickets.len(), 1);
    let row = &app.progress(ADMIN).unwrap().rows[0];
    assert_eq!(
        (row.task, row.holder),
        (Some(tickets[0].task), Some(tickets[0].owner))
    );
    assert_eq!(runs.iter().map(|r| r.registered.len()).sum::<usize>(), 2);
}

#[test]
fn concurrent_advance_grants_a_single_ticket_on_both_ledgers() {
    race(Service::new(MemoryLedger::default()));
    let temp = tempfile::tempdir().unwrap();
    race(Service::new(
        SqliteLedger::init(&temp.path().join("private"), "race").unwrap(),
    ));
}
