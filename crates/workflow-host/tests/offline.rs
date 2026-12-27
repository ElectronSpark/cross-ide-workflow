//! Synthetic identities and logical slots only. No thread, model or IDE bindings.
use std::sync::Barrier;
use std::thread;

use workflow_adapters::Ide::*;
use workflow_application::domain::review::{ContextId, Evidence, ReviewBinding};
use workflow_application::domain::scheduling::Priority;
use workflow_application::domain::work::{
    ActorId, AttemptId, Change, Intake, OwnerEpoch, RuleError, Seat, Stage, Ticket, Verdict,
};
use workflow_application::{Action, Caller, CommandId, Error, Project, Receipt, Role};
use workflow_host::OfflineHost;

fn as_role(n: u64, role: Role) -> Caller {
    Caller {
        actor: ActorId(n),
        role,
    }
}

fn register(source: &str, slot: &str, priority: Priority) -> Action {
    Action::Register(Intake {
        source: source.into(),
        slot: slot.into(),
        priority,
        operation_required: true,
    })
}

fn update(at: Receipt, change: Change) -> Action {
    Action::Update {
        task: at.task,
        expected_version: at.version,
        change,
    }
}

fn submit(at: Receipt, digest: [u8; 32]) -> Action {
    update(
        at,
        Change::Submit {
            ticket: at.ticket.unwrap(),
            digest,
        },
    )
}

fn take(at: Receipt, digest: [u8; 32]) -> Action {
    Action::TakeReview {
        task: at.task,
        revision: at.revision,
        digest,
    }
}

fn reply(binding: ReviewBinding, verdict: Verdict, proof: u8) -> Action {
    Action::Respond {
        binding,
        evidence: Evidence {
            kind: binding.seat,
            digest: [proof; 32],
        },
        verdict,
    }
}

/// Determinism check only. Never use a command log as a live recovery procedure.
fn check_facts(snapshot: &Project) {
    let new = OfflineHost::default();
    let apply_denials = |position| {
        for (&actor, &watermark) in snapshot.revocations() {
            if watermark == position {
                new.revoke(actor).unwrap();
            }
        }
    };
    apply_denials(0);
    for r in snapshot.commitments() {
        let end = match r.context {
            Some(c) => new.simulate_checked(Antigravity, r.caller, c),
            None => new.simulate(Antigravity, r.caller),
        };
        assert_eq!(end.issue(r.id, r.action.clone()), Ok(r.outcome));
        apply_denials(r.outcome.commit_seq);
    }
    assert_eq!(&new.inspect().unwrap(), snapshot);
}

#[test]
fn identical_receipt_numbers_do_not_hide_event_payload_differences() {
    let history = |source: &str, slot: &str, digest, reason: &str| {
        let host = OfflineHost::default();
        let c = host.simulate(Codex, as_role(1, Role::Coordinator));
        let w = host.simulate(ClaudeCode, as_role(2, Role::Worker));
        let r = host.simulate_checked(
            Antigravity,
            as_role(3, Role::Reviewer(Seat::Blind)),
            ContextId(33),
        );
        let input = register(source, slot, Priority::P2);
        assert_eq!(
            w.send(CommandId(1), Action::ClaimNext),
            Err(Error::NoReadyItem)
        );
        c.send(CommandId(2), input.clone()).unwrap();
        let held = w.send(CommandId(3), Action::ClaimNext).unwrap();
        let at = w.send(CommandId(4), submit(held, digest)).unwrap();
        let seat = r.send(CommandId(5), take(at, digest)).unwrap();
        let binding = r.packet(at.task, seat.branch.unwrap()).unwrap();
        r.send(
            CommandId(6),
            reply(binding, Verdict::Return(reason.into()), 42),
        )
        .unwrap();
        host.revoke(ActorId(3)).unwrap();
        c.send(CommandId(7), input).unwrap();
        assert_eq!(
            c.send(CommandId(8), register(source, slot, Priority::P3)),
            Err(Error::SourceConflict)
        );
        host.revoke(ActorId(3)).unwrap();
        let snapshot = host.inspect().unwrap();
        assert_eq!(snapshot.revocations().get(&ActorId(3)), Some(&6));
        assert_eq!(
            (snapshot.commitments().len(), snapshot.events().len()),
            (8, 5)
        );
        check_facts(&snapshot);
        snapshot.events().to_vec()
    };
    let base = history("a", "x", [1; 32], "first");
    for (other, i) in [
        (history("b", "x", [1; 32], "first"), 0),
        (history("a", "y", [1; 32], "first"), 0),
        (history("a", "x", [2; 32], "first"), 2),
        (history("a", "x", [1; 32], "second"), 4),
    ] {
        assert_eq!(base[i].receipt, other[i].receipt);
        assert_ne!(base[i], other[i]);
    }
}

#[test]
fn empty_claim_is_final_even_after_arrival_and_endpoint_change() {
    let host = OfflineHost::default();
    let caller = as_role(2, Role::Worker);
    let first = host.simulate(Codex, caller);
    let other = host.simulate(Antigravity, caller);
    let id = CommandId(1);
    assert_eq!(first.send(id, Action::ClaimNext), Err(Error::NoReadyItem));
    let registered = host
        .simulate(ClaudeCode, as_role(1, Role::Coordinator))
        .send(CommandId(2), register("new", "slot", Priority::P2))
        .unwrap();
    assert_eq!(other.send(id, Action::ClaimNext), Err(Error::NoReadyItem));
    assert_eq!(host.inspect().unwrap().events().len(), 1);
    assert_eq!(
        other.send(CommandId(3), Action::ClaimNext).unwrap().task,
        registered.task
    );
}

#[test]
fn deterministic_rejection_cannot_turn_into_a_write_on_replay() {
    let host = OfflineHost::default();
    let who = as_role(2, Role::Worker);
    let worker = host.simulate(Codex, who);
    let registered = host
        .simulate(ClaudeCode, as_role(1, Role::Coordinator))
        .send(CommandId(1), register("new", "slot", Priority::P2))
        .unwrap();
    // Use the next synthetic attempt deliberately, so without a recorded rejection
    // this exact command would become valid once the item has been claimed.
    let ticket = Ticket {
        task: registered.task,
        owner: who.actor,
        attempt: AttemptId(2),
        owner_epoch: OwnerEpoch(1),
    };
    let submit = submit(
        Receipt {
            version: 2,
            ticket: Some(ticket),
            ..registered
        },
        [7; 32],
    );
    let id = CommandId(2);
    assert_eq!(worker.send(id, submit.clone()), Err(Error::StaleVersion));
    worker.send(CommandId(3), Action::ClaimNext).unwrap();
    let other = host.simulate(Antigravity, who);
    assert_eq!(other.send(id, submit.clone()), Err(Error::StaleVersion));
    let rejected = other.lookup(id).unwrap().unwrap();
    assert_eq!(
        (rejected.observed_version, rejected.event_before),
        (Some(1), 1)
    );
    assert_eq!(host.inspect().unwrap().events().len(), 2);
    assert_eq!(
        other.send(CommandId(4), submit).unwrap().stage,
        Stage::Reviewing
    );
}

#[test]
fn one_owner_even_when_two_endpoints_race() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(ClaudeCode, as_role(1, Role::Coordinator));
    let item = coordinator
        .send(CommandId(1), register("input", "common", Priority::P2))
        .unwrap();
    let barrier = Barrier::new(2);
    let race = |ide, n| {
        let worker = host.simulate(ide, as_role(n, Role::Worker));
        barrier.wait();
        worker.send(CommandId(n), Action::ClaimNext)
    };
    let results = thread::scope(|s| {
        let x = s.spawn(|| race(Codex, 2));
        let y = s.spawn(|| race(Antigravity, 3));
        [x.join().unwrap(), y.join().unwrap()]
    });
    assert_eq!(
        results
            .iter()
            .filter(|r| **r == Err(Error::NoReadyItem))
            .count(),
        1
    );
    let winner = results.into_iter().find_map(Result::ok).unwrap();
    assert_eq!(winner.task, item.task);
    assert_eq!(host.inspect().unwrap().events().len(), 2);
}

#[test]
fn receipt_and_source_survive_endpoint_changes_without_reexecution() {
    let host = OfflineHost::default();
    let coordinator = as_role(1, Role::Coordinator);
    let first = host.simulate(Codex, coordinator);
    let other = host.simulate(Antigravity, coordinator);
    let action = register("a", "slot", Priority::P2);
    let original = first.send(CommandId(1), action.clone()).unwrap();
    let worker = as_role(2, Role::Worker);
    let held = host
        .simulate(ClaudeCode, worker)
        .send(CommandId(2), Action::ClaimNext)
        .unwrap();
    assert_eq!(other.send(CommandId(1), action.clone()), Ok(original));
    assert_eq!(other.send(CommandId(3), action), Ok(original));
    assert_eq!(
        host.simulate(Codex, worker)
            .send(CommandId(2), Action::ClaimNext),
        Ok(held)
    );
    assert_eq!(
        other.send(CommandId(1), register("b", "slot", Priority::P2)),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        other.send(CommandId(4), register("a", "slot", Priority::P1)),
        Err(Error::SourceConflict)
    );
    assert_eq!(host.inspect().unwrap().events().len(), 2);
}

#[test]
fn busy_slot_does_not_drop_intake_or_block_an_independent_slot() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(Codex, as_role(1, Role::Coordinator));
    let worker = host.simulate(Antigravity, as_role(2, Role::Worker));
    let other = host.simulate(ClaudeCode, as_role(3, Role::Worker));
    let waiting = coordinator
        .send(CommandId(1), register("a", "independent", Priority::P4))
        .unwrap();
    let urgent = coordinator
        .send(CommandId(2), register("b", "shared", Priority::P1))
        .unwrap();
    assert_eq!(
        worker.send(CommandId(3), Action::ClaimNext).unwrap().task,
        urgent.task
    );
    let blocked = coordinator
        .send(CommandId(4), register("c", "shared", Priority::P2))
        .unwrap();
    assert_eq!(
        other.send(CommandId(5), Action::ClaimNext).unwrap().task,
        waiting.task
    );
    assert_eq!(
        other.send(CommandId(6), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
    let snapshot = host.inspect().unwrap();
    assert_eq!(snapshot.get(blocked.task).unwrap().stage(), Stage::Ready);
    assert_eq!(snapshot.events().len(), 5);
}

#[test]
fn roles_and_reserved_priority_are_checked_before_entry() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(Codex, as_role(1, Role::Coordinator));
    let worker = host.simulate(Codex, as_role(2, Role::Worker));
    assert_eq!(
        coordinator.send(CommandId(1), register("a", "slot", Priority::P0)),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        worker.send(CommandId(2), register("a", "slot", Priority::P2)),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        coordinator.send(CommandId(3), Action::ClaimNext),
        Err(Error::NotAuthorized)
    );
    assert!(host.inspect().unwrap().events().is_empty());
}

#[test]
fn rejection_revision_two_seats_acceptance_and_next_claim() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(Codex, as_role(1, Role::Coordinator));
    let author = host.simulate(Antigravity, as_role(2, Role::Worker));
    let review = |n| {
        host.simulate_checked(
            ClaudeCode,
            as_role(n, Role::Reviewer(Seat::Blind)),
            ContextId(n),
        )
    };
    let operate = |n| {
        host.simulate_checked(
            Codex,
            as_role(n, Role::Reviewer(Seat::Operation)),
            ContextId(10 + n),
        )
    };
    let acceptor = host.simulate(ClaudeCode, as_role(7, Role::Acceptor));
    let first = coordinator
        .send(CommandId(1), register("a", "one", Priority::P1))
        .unwrap();
    let next = coordinator
        .send(CommandId(2), register("b", "one", Priority::P3))
        .unwrap();
    let held = author.send(CommandId(3), Action::ClaimNext).unwrap();
    let submitted = author.send(CommandId(4), submit(held, [1; 32])).unwrap();
    let conflict = Err(Error::Rejected(RuleError::ParticipationConflict));
    assert_eq!(
        review(2).send(CommandId(5), take(submitted, [1; 32])),
        conflict
    );
    assert_eq!(
        author.send(CommandId(6), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
    let objection = Verdict::Return("counterexample".into());
    let initial = review(3)
        .send(CommandId(20), take(submitted, [1; 32]))
        .unwrap();
    let original = review(3)
        .packet(first.task, initial.branch.unwrap())
        .unwrap();
    let original_reply = reply(original, objection.clone(), 33);
    let rejected = review(3)
        .send(CommandId(7), original_reply.clone())
        .unwrap();
    assert_eq!(rejected.stage, Stage::Returned);
    let revised = author.send(CommandId(8), Action::ClaimNext).unwrap();
    assert_eq!((revised.task, revised.revision), (first.task, 1));
    assert_ne!(
        held.ticket.unwrap().attempt,
        revised.ticket.unwrap().attempt
    );
    assert_eq!(revised.ticket.unwrap().owner_epoch, OwnerEpoch(2));
    assert_eq!(
        author.send(CommandId(9), submit(revised, [1; 32])),
        Err(Error::Rejected(RuleError::RepeatedContent))
    );
    let paused = author
        .send(
            CommandId(21),
            update(revised, Change::Release(revised.ticket.unwrap())),
        )
        .unwrap();
    assert_eq!((paused.stage, paused.revision), (Stage::Returned, 1));
    let resumed = author.send(CommandId(22), Action::ClaimNext).unwrap();
    assert_eq!(
        (resumed.revision, resumed.ticket.unwrap().owner_epoch),
        (1, OwnerEpoch(3))
    );
    let old = author.send(CommandId(8), Action::ClaimNext).unwrap();
    assert_eq!(old, revised);
    assert_eq!(
        author.send(
            CommandId(23),
            submit(
                Receipt {
                    version: resumed.version,
                    ..old
                },
                [2; 32]
            )
        ),
        Err(Error::Rejected(RuleError::WrongOwner))
    );
    let candidate = author
        .send(CommandId(10), submit(resumed, [2; 32]))
        .unwrap();
    assert_eq!(candidate.revision, 2);
    assert_eq!(
        review(3).send(CommandId(7), original_reply.clone()),
        Ok(rejected)
    );
    assert!(review(3).send(CommandId(24), original_reply).is_err());
    assert_eq!(
        host.inspect().unwrap().get(first.task).unwrap().version(),
        candidate.version
    );
    assert_eq!(
        review(4).send(CommandId(11), take(submitted, [1; 32])),
        Err(Error::Rejected(RuleError::BindingMismatch))
    );
    assert_eq!(
        review(3).send(CommandId(12), take(candidate, [2; 32])),
        conflict
    );
    let blind = review(4)
        .send(CommandId(25), take(candidate, [2; 32]))
        .unwrap();
    let binding = review(4).packet(first.task, blind.branch.unwrap()).unwrap();
    let checked = review(4)
        .send(CommandId(13), reply(binding, Verdict::Pass, 44))
        .unwrap();
    assert_eq!(
        acceptor.send(CommandId(14), update(checked, Change::Accept)),
        Err(Error::Rejected(RuleError::WrongStage))
    );
    assert_eq!(
        operate(4).send(CommandId(15), take(candidate, [2; 32])),
        conflict
    );
    let op = operate(5)
        .send(CommandId(26), take(candidate, [2; 32]))
        .unwrap();
    let binding = operate(5).packet(first.task, op.branch.unwrap()).unwrap();
    let passed = operate(5)
        .send(CommandId(16), reply(binding, Verdict::Pass, 55))
        .unwrap();
    assert_eq!(
        host.simulate(Codex, as_role(2, Role::Acceptor))
            .send(CommandId(17), update(passed, Change::Accept)),
        conflict
    );
    let accepted = acceptor
        .send(CommandId(18), update(passed, Change::Accept))
        .unwrap();
    assert_eq!(accepted.stage, Stage::Delivered);
    assert_eq!(
        author.send(CommandId(19), Action::ClaimNext).unwrap().task,
        next.task
    );
    let snapshot = host.inspect().unwrap();
    let history = snapshot.get(first.task).unwrap().history();
    assert_eq!(history.len(), 2);
    assert_eq!(
        history[0].reviews[0].decision.as_ref().unwrap().verdict,
        objection
    );
    assert_eq!((history[0].digest, history[1].digest), ([1; 32], [2; 32]));
    assert_eq!(history[1].reviews.len(), 2);
    assert_eq!(snapshot.events().len(), 16);
    check_facts(&snapshot);
}
