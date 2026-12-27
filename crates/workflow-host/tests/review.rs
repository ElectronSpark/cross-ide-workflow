//! S1 · 双席先各自取件，交回时不刷新工单行版本。
use std::{sync::Barrier, thread};
use workflow_adapters::{Endpoint, Ide::*};
use workflow_application::domain::review::{BranchId, ContextId, Evidence, ReviewBinding};
use workflow_application::domain::scheduling::Priority;
use workflow_application::domain::work::{
    ActorId, Change, Intake, Seat, Seat::*, Stage, TaskId, Verdict, Verdict::*,
};
use workflow_application::{Action, Caller, CommandId, Error, Project, Receipt, Role};
use workflow_host::OfflineHost;
use workflow_store::MemoryLedger;

fn caller(n: u64, role: Role) -> Caller {
    Caller {
        actor: ActorId(n),
        role,
    }
}

fn update(at: Receipt, change: Change) -> Action {
    Action::Update {
        task: at.task,
        expected_version: at.version,
        change,
    }
}

fn decide(host: &OfflineHost, id: u64, at: Receipt, change: Change) -> Result<Receipt, Error> {
    let acceptor = host.simulate(Antigravity, caller(7, Role::Acceptor));
    acceptor.send(CommandId(id), update(at, change))
}

fn submit(host: &OfflineHost, id: u64, digest: [u8; 32]) -> Receipt {
    let author = host.simulate(Codex, caller(2, Role::Worker));
    let held = author.send(CommandId(id), Action::ClaimNext).unwrap();
    let change = Change::Submit {
        ticket: held.ticket.unwrap(),
        digest,
    };
    author
        .send(CommandId(id + 1), update(held, change))
        .unwrap()
}

fn fixture() -> (OfflineHost, Receipt) {
    let host = OfflineHost::default();
    let register = Action::Register(Intake {
        source: "case".into(),
        slot: "slot".into(),
        priority: Priority::P2,
        operation_required: true,
    });
    host.simulate(Codex, caller(1, Role::Coordinator))
        .send(CommandId(1), register)
        .unwrap();
    let frozen = submit(&host, 2, [1; 32]);
    (host, frozen)
}

fn reviewer(host: &OfflineHost, n: u64, seat: Seat) -> Endpoint<'_, MemoryLedger> {
    host.simulate_checked(
        ClaudeCode,
        caller(n, Role::Reviewer(seat)),
        ContextId(1000 + n),
    )
}

fn request(at: Receipt) -> Action {
    Action::TakeReview {
        task: at.task,
        revision: at.revision,
        digest: [at.revision as u8; 32],
    }
}

fn take(host: &OfflineHost, at: Receipt, n: u64, seat: Seat) -> ReviewBinding {
    let end = reviewer(host, n, seat);
    let receipt = end.send(CommandId(100 + n), request(at)).unwrap();
    let branch = receipt.branch.unwrap();
    let binding = end.packet(at.task, branch).unwrap();
    assert_eq!(
        binding,
        ReviewBinding {
            task: at.task,
            revision: at.revision,
            digest: [at.revision as u8; 32],
            branch,
            reviewer: ActorId(n),
            seat,
            context: ContextId(1000 + n),
        }
    );
    binding
}

fn pair(host: &OfflineHost, at: Receipt) -> [ReviewBinding; 2] {
    [take(host, at, 3, Blind), take(host, at, 4, Operation)]
}

fn response(binding: ReviewBinding, verdict: Verdict) -> Action {
    with_evidence(
        binding,
        verdict,
        binding.seat,
        [binding.reviewer.0 as u8; 32],
    )
}

fn with_evidence(binding: ReviewBinding, verdict: Verdict, kind: Seat, digest: [u8; 32]) -> Action {
    Action::Respond {
        binding,
        evidence: Evidence { kind, digest },
        verdict,
    }
}

fn send(host: &OfflineHost, b: ReviewBinding, verdict: Verdict) -> Result<Receipt, Error> {
    reviewer(host, b.reviewer.0, b.seat).send(CommandId(200 + b.reviewer.0), response(b, verdict))
}

fn unchanged(host: &OfflineHost, task: TaskId, before: &Project) {
    let after = host.inspect().unwrap();
    assert_eq!(after.get(task), before.get(task));
    assert_eq!(after.events(), before.events());
}

#[test]
fn both_orders_and_concurrent_responses_agree_for_all_verdict_pairs() {
    let objection = || Return("1 + 1 yielded 3".into());
    for (blind, operation, expected) in [
        (Pass, Pass, Stage::AwaitingAcceptance),
        (Pass, objection(), Stage::Returned),
        (objection(), Pass, Stage::Returned),
        (objection(), objection(), Stage::Returned),
    ] {
        for first in [Some(Blind), Some(Operation), None] {
            let (host, at) = fixture();
            let [b, o] = pair(&host, at);
            let before = host.inspect().unwrap();
            let barrier = Barrier::new(2);
            let reply = |binding, verdict: &Verdict| {
                if first.is_none() {
                    barrier.wait();
                }
                send(&host, binding, verdict.clone())
            };
            let (x, y) = match first {
                Some(Blind) => (reply(b, &blind), reply(o, &operation)),
                Some(Operation) => (reply(o, &operation), reply(b, &blind)),
                None => thread::scope(|s| {
                    let x = s.spawn(|| reply(b, &blind));
                    let y = s.spawn(|| reply(o, &operation));
                    (x.join().unwrap(), y.join().unwrap())
                }),
            };
            let after = host.inspect().unwrap();
            let records = &after.commitments()[before.commitments().len()..];
            assert_eq!(records.len(), 2);
            // 首个退回立即关闭另一席。按实际入账顺序断言，不能假定线程顺序。
            let Action::Respond { verdict, .. } = &records[0].action else {
                panic!("missing first response");
            };
            let closed = matches!(verdict, Return(_));
            let stage = if closed {
                Stage::Returned
            } else {
                Stage::Reviewing
            };
            let changes = if closed { 1 } else { 2 };
            assert_eq!(usize::from(x.is_ok()) + usize::from(y.is_ok()), changes);
            assert_eq!(after.events().len(), before.events().len() + changes);
            assert_eq!(after.get(at.task).unwrap().stage(), expected);
            assert_eq!(records[0].outcome.result.unwrap().stage, stage);
            assert_eq!(records[1].outcome.result.is_err(), closed);
        }
    }
}

#[test]
fn taking_a_packet_reserves_the_person_seat_and_context_before_any_verdict() {
    let (host, at) = fixture();
    let before = host.inspect().unwrap();
    let raw = host.simulate(Antigravity, caller(3, Role::Reviewer(Blind)));
    assert!(raw.send(CommandId(4), request(at)).is_err());
    let author = reviewer(&host, 2, Blind);
    assert!(author.send(CommandId(5), request(at)).is_err());
    let blind = reviewer(&host, 3, Blind);
    for (id, revision, digest) in [(6, 2, [1; 32]), (7, 1, [2; 32])] {
        let action = Action::TakeReview {
            task: at.task,
            revision,
            digest,
        };
        assert!(blind.send(CommandId(id), action).is_err());
    }
    unchanged(&host, at.task, &before);
    let b = take(&host, at, 3, Blind);
    let before = host.inspect().unwrap();
    let checked = |n, seat, context| {
        host.simulate_checked(Antigravity, caller(n, Role::Reviewer(seat)), context)
    };
    let others = [
        checked(3, Operation, ContextId(50)),
        checked(4, Blind, b.context),
        checked(3, Blind, ContextId(51)),
        checked(4, Blind, ContextId(52)),
        checked(4, Operation, b.context),
        checked(3, Operation, b.context),
    ];
    for (i, end) in (10..).zip(others) {
        assert!(end.packet(b.task, b.branch).is_err());
        assert!(end.send(CommandId(i), request(at)).is_err());
        assert!(end.send(CommandId(10 + i), response(b, Pass)).is_err());
    }
    assert!(raw.packet(b.task, b.branch).is_err());
    assert!(raw.send(CommandId(30), response(b, Pass)).is_err());
    unchanged(&host, at.task, &before);
    take(&host, at, 4, Operation);
}

#[test]
fn each_binding_field_and_evidence_kind_is_checked() {
    let (host, at) = fixture();
    let [b, o] = pair(&host, at);
    let end = reviewer(&host, 3, Blind);
    let before = host.inspect().unwrap();
    let invalid = [
        ReviewBinding {
            task: TaskId(90),
            ..b
        },
        ReviewBinding { revision: 2, ..b },
        ReviewBinding {
            digest: [9; 32],
            ..b
        },
        ReviewBinding {
            branch: BranchId(90),
            ..b
        },
        ReviewBinding {
            branch: o.branch,
            ..b
        },
        ReviewBinding {
            reviewer: o.reviewer,
            ..b
        },
        ReviewBinding {
            seat: Operation,
            ..b
        },
        ReviewBinding {
            context: o.context,
            ..b
        },
    ];
    for (id, binding) in (10..).zip(invalid) {
        let action = with_evidence(binding, Pass, Blind, [3; 32]);
        assert!(end.send(CommandId(id), action).is_err(), "{binding:?}");
    }
    let wrong = with_evidence(b, Pass, Operation, [3; 32]);
    assert!(end.send(CommandId(20), wrong).is_err());
    let candidate = with_evidence(b, Pass, Blind, b.digest);
    assert!(end.send(CommandId(21), candidate).is_err());
    unchanged(&host, at.task, &before);
    assert_eq!(send(&host, b, Pass).unwrap().stage, Stage::Reviewing);
}

#[test]
fn same_branch_or_same_evidence_can_never_fill_two_seats() {
    let (host, at) = fixture();
    let [b, o] = pair(&host, at);
    let accepted = send(&host, b, Pass).unwrap();
    let before = host.inspect().unwrap();
    assert_eq!(send(&host, b, Pass), Ok(accepted));
    let blind = reviewer(&host, 3, Blind);
    assert!(blind.packet(at.task, b.branch).is_err());
    let changed = with_evidence(b, Return("new objection".into()), Blind, [8; 32]);
    assert!(blind.send(CommandId(4), changed).is_err());
    let duplicate = with_evidence(o, Pass, Operation, [3; 32]);
    let operation = reviewer(&host, 4, Operation);
    assert!(operation.send(CommandId(5), duplicate).is_err());
    unchanged(&host, at.task, &before);
    assert_eq!(
        send(&host, o, Pass).unwrap().stage,
        Stage::AwaitingAcceptance
    );
}

#[test]
fn old_revision_replay_and_late_evidence_leave_the_replacement_intact() {
    let (host, at) = fixture();
    let [b, o] = pair(&host, at);
    let objection = Return("reproducible failure".into());
    let returned = send(&host, b, objection.clone()).unwrap();
    assert_eq!(returned.stage, Stage::Returned);
    // 操作席未曾交回，但取件即留下参与史，不能换端制作或再审。
    let worker = host.simulate(Antigravity, caller(4, Role::Worker));
    assert!(worker.send(CommandId(4), Action::ClaimNext).is_err());
    let next = submit(&host, 5, [2; 32]);
    assert_eq!((next.task, next.revision), (at.task, 2));
    let fresh = host.simulate_checked(Antigravity, caller(4, Role::Reviewer(Blind)), ContextId(88));
    assert!(fresh.send(CommandId(7), request(next)).is_err());
    let left = take(&host, next, 5, Blind);
    let right = take(&host, next, 6, Operation);
    send(&host, left, Pass).unwrap();
    let before = host.inspect().unwrap();
    assert_eq!(send(&host, b, objection), Ok(returned));
    let old = reviewer(&host, 4, Operation);
    assert!(old.packet(o.task, o.branch).is_err());
    let late = send(&host, o, Pass);
    assert!(late.is_err());
    assert_eq!(send(&host, o, Pass), late);
    unchanged(&host, at.task, &before);
    let after = host.inspect().unwrap();
    assert_eq!(after.commitments().len(), before.commitments().len() + 1);
    let record = after.commitments().last().unwrap();
    assert_eq!(record.action, response(o, Pass));
    assert_eq!(record.outcome.result, late);
    let passed = send(&host, right, Pass).unwrap();
    let accepted = decide(&host, 8, passed, Change::Accept).unwrap();
    assert_eq!(accepted.stage, Stage::Delivered);
}

#[test]
fn losing_one_approval_requires_only_that_seat_again_on_the_same_revision() {
    let (host, at) = fixture();
    let [b, o] = pair(&host, at);
    send(&host, b, Pass).unwrap();
    let passed = send(&host, o, Pass).unwrap();
    assert_eq!(passed.stage, Stage::AwaitingAcceptance);
    let invalidate = Change::Invalidate {
        branch: b.branch,
        reason: "tainted context".into(),
    };
    let reopened = decide(&host, 4, passed, invalidate).unwrap();
    assert_eq!(
        (reopened.stage, reopened.revision),
        (Stage::Reviewing, at.revision)
    );
    let before = host.inspect().unwrap();
    assert!(decide(&host, 5, reopened, Change::Accept).is_err());
    let other = reviewer(&host, 5, Operation);
    let original = reviewer(&host, 3, Blind);
    let tainted = host.simulate_checked(Codex, caller(5, Role::Reviewer(Blind)), b.context);
    assert!(other.send(CommandId(6), request(at)).is_err());
    assert!(original.send(CommandId(7), request(at)).is_err());
    assert!(tainted.send(CommandId(9), request(at)).is_err());
    unchanged(&host, at.task, &before);
    let replacement = take(&host, at, 5, Blind);
    assert_ne!(replacement.branch, b.branch);
    let passed = send(&host, replacement, Pass).unwrap();
    assert_eq!(
        (passed.stage, passed.revision),
        (Stage::AwaitingAcceptance, at.revision)
    );
    let accepted = decide(&host, 8, passed, Change::Accept).unwrap();
    assert_eq!(accepted.stage, Stage::Delivered);
    let after = host.inspect().unwrap();
    assert_eq!(after.get(at.task).unwrap().history().len(), 1);
}

#[test]
fn revocation_blocks_old_and_reconnected_endpoints_even_on_replay() {
    let (host, at) = fixture();
    let original = reviewer(&host, 3, Blind);
    let b = take(&host, at, 3, Blind);
    assert!(original.lookup(CommandId(103)).unwrap().is_some());
    host.revoke(b.reviewer).unwrap();
    let before = host.inspect().unwrap();
    let reconnected =
        host.simulate_checked(Antigravity, caller(3, Role::Reviewer(Blind)), b.context);
    for end in [original, reconnected] {
        assert!(end.lookup(CommandId(103)).is_err());
        assert!(end.send(CommandId(103), request(at)).is_err());
        assert!(end.packet(b.task, b.branch).is_err());
        assert!(end.send(CommandId(4), response(b, Pass)).is_err());
    }
    unchanged(&host, at.task, &before);
    assert_eq!(host.inspect().unwrap().commitments(), before.commitments());
}

#[test]
fn maker_context_cannot_be_relabelled_as_an_independent_reviewer() {
    let host = OfflineHost::default();
    let input = Intake {
        source: "one".into(),
        slot: "x".into(),
        priority: Priority::P2,
        operation_required: false,
    };
    host.simulate(Codex, caller(1, Role::Coordinator))
        .send(CommandId(1), Action::Register(input))
        .unwrap();
    let worker = host.simulate_checked(Codex, caller(2, Role::Worker), ContextId(1003));
    let held = worker.send(CommandId(2), Action::ClaimNext).unwrap();
    let submit = Change::Submit {
        ticket: held.ticket.unwrap(),
        digest: [1; 32],
    };
    let at = worker.send(CommandId(3), update(held, submit)).unwrap();
    assert!(
        reviewer(&host, 3, Blind)
            .send(CommandId(4), request(at))
            .is_err()
    );
    assert!(
        reviewer(&host, 4, Operation)
            .send(CommandId(5), request(at))
            .is_err()
    );
    let b = take(&host, at, 5, Blind);
    assert_eq!(
        send(&host, b, Pass).unwrap().stage,
        Stage::AwaitingAcceptance
    );
}

#[test]
fn superseded_candidates_and_late_proofs_are_not_new_evidence() {
    let (host, at) = fixture();
    let [b, o] = pair(&host, at);
    send(&host, b, Return("bad input".into())).unwrap();
    let next = submit(&host, 5, [2; 32]);
    // A fabricated packet must not reserve the proof of a real replacement.
    let forged = ReviewBinding {
        revision: next.revision,
        ..o
    };
    let fake = with_evidence(forged, Pass, Operation, [6; 32]);
    assert!(
        reviewer(&host, 4, Operation)
            .send(CommandId(7), fake)
            .is_err()
    );
    assert!(send(&host, o, Pass).is_err());
    let another = with_evidence(o, Pass, Operation, [65; 32]);
    assert!(
        reviewer(&host, 4, Operation)
            .send(CommandId(8), another)
            .is_err()
    );
    let replacement = take(&host, next, 6, Operation);
    let receiver = reviewer(&host, 6, Operation);
    let before = host.inspect().unwrap();
    for (id, hash) in [(20, [1; 32]), (21, [4; 32]), (22, [3; 32]), (23, [65; 32])] {
        assert!(
            receiver
                .send(
                    CommandId(id),
                    with_evidence(replacement, Pass, Operation, hash)
                )
                .is_err(),
            "{id}"
        );
    }
    unchanged(&host, next.task, &before);
    assert_eq!(
        send(&host, replacement, Pass).unwrap().stage,
        Stage::Reviewing
    );
}

#[test]
fn an_invalidated_open_branch_cannot_supply_a_same_version_replacement() {
    let (host, at) = fixture();
    let old = take(&host, at, 3, Blind);
    let endpoint = reviewer(&host, 3, Blind);
    let initial = endpoint
        .lookup(CommandId(103))
        .unwrap()
        .unwrap()
        .result
        .unwrap();
    let invalidate = Change::Invalidate {
        branch: old.branch,
        reason: "lost binding".into(),
    };
    let reopened = decide(&host, 4, initial, invalidate.clone()).unwrap();
    let new = take(&host, reopened, 5, Blind);
    let current = reviewer(&host, 5, Blind)
        .lookup(CommandId(105))
        .unwrap()
        .unwrap()
        .result
        .unwrap();
    let before = host.inspect().unwrap();
    assert_eq!(endpoint.send(CommandId(103), request(at)), Ok(initial));
    assert!(endpoint.packet(old.task, old.branch).is_err());
    assert!(send(&host, old, Pass).is_err());
    assert!(decide(&host, 5, current, invalidate).is_err());
    unchanged(&host, at.task, &before);
    assert_eq!(send(&host, new, Pass).unwrap().stage, Stage::Reviewing);
}
