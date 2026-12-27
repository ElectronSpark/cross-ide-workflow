//! I4。只用合成身份和逻辑槽。停写与交还通过宿主单独办理。
use workflow_application::control::StopScope;
use workflow_application::domain::review::{ContextId, Evidence};
use workflow_application::domain::work::{
    ActorId, Change, Intake, RuleError, Seat, Stage, Ticket, Verdict,
};
use workflow_application::operations::Intent;
use workflow_application::{Action, Caller, CommandId, Error, Receipt, Role, Service};
use workflow_store::MemoryLedger;

type Host = Service<MemoryLedger>;

fn caller(id: u64, role: Role) -> Caller {
    Caller {
        actor: ActorId(id),
        role,
    }
}

fn slot(name: &str) -> StopScope {
    StopScope::Slot(name.into())
}

fn register(service: &Host, id: u64, name: &str) -> Receipt {
    service
        .execute(
            caller(1, Role::Coordinator),
            CommandId(id),
            Action::Register(Intake {
                source: format!("request-{id}"),
                slot: name.into(),
                priority: Default::default(),
                operation_required: false,
            }),
        )
        .unwrap()
}

fn claim(service: &Host, id: u64, worker: Caller) -> Receipt {
    service
        .execute(worker, CommandId(id), Action::ClaimNext)
        .unwrap()
}

fn submit(ticket: Ticket, version: u64, digest: [u8; 32]) -> Action {
    Action::Update {
        task: ticket.task,
        expected_version: version,
        change: Change::Submit { ticket, digest },
    }
}

#[test]
fn local_handoff_fences_the_previous_ticket_without_resuming_either_line() {
    let service = Service::new(MemoryLedger::default());
    let old = caller(2, Role::Worker);
    let next = caller(3, Role::Worker);
    register(&service, 1, "A");
    register(&service, 2, "B");
    let a = claim(&service, 3, old);
    let b = claim(&service, 4, old);
    let digest = service.seal(b"candidate A").unwrap();
    let other_digest = service.seal(b"candidate B").unwrap();
    let original = a.ticket.unwrap();
    let stop_a = service.stop(slot("A")).unwrap();
    let stop_b = service.stop(slot("B")).unwrap();
    assert_eq!(
        service.takeover(&stop_b, original, next, None),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        service.execute(old, CommandId(5), submit(original, a.version, digest)),
        Err(Error::Stopped)
    );
    let replacement = service
        .takeover(&stop_a, original, next, Some(ContextId(33)))
        .unwrap();
    assert_eq!(replacement.owner, next.actor);
    assert_eq!(replacement.task, original.task);
    assert_eq!(replacement.attempt, original.attempt);
    assert_eq!(replacement.owner_epoch.0, original.owner_epoch.0 + 1);
    let visible = service
        .query_bound(next, Some(ContextId(33)), None, 5)
        .unwrap();
    assert_eq!(visible.items[0].task, a.task);
    assert!(
        service
            .query_bound(next, None, None, 5)
            .unwrap()
            .items
            .is_empty()
    );
    let old_view = service.query_bound(old, None, None, 5).unwrap();
    assert_eq!(old_view.items.len(), 1);
    assert_eq!(old_view.items[0].task, b.task);
    assert_eq!(
        service.takeover(&stop_a, original, next, None),
        Err(Error::Rejected(RuleError::WrongOwner))
    );
    let version = a.version + 1;
    assert_eq!(
        service
            .issue_bound(
                next,
                Some(ContextId(33)),
                CommandId(6),
                submit(replacement, version, digest)
            )
            .and_then(|outcome| outcome.result),
        Err(Error::Stopped)
    );
    service.release_stop(&stop_a).unwrap();
    assert_eq!(service.active_stops().unwrap(), vec![stop_b.clone()]);
    let after = service.inspect().unwrap();
    let current = after.get(a.task).unwrap();
    assert_eq!(current.stage(), Stage::Active(next.actor));
    assert_eq!(current.version(), version);
    assert_eq!(current.revision(), a.revision);
    assert_eq!(current.ticket(), Some(replacement));
    assert_eq!(after.get(b.task).unwrap().ticket(), b.ticket);
    assert_eq!(
        service.takeover(&stop_a, replacement, old, None),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        service.execute(old, CommandId(7), submit(original, version, digest)),
        Err(Error::Rejected(RuleError::WrongOwner))
    );
    assert_eq!(
        service.execute(
            old,
            CommandId(8),
            submit(b.ticket.unwrap(), b.version, other_digest)
        ),
        Err(Error::Stopped)
    );
    let submitted = service
        .issue_bound(
            next,
            Some(ContextId(33)),
            CommandId(9),
            submit(replacement, version, digest),
        )
        .unwrap()
        .result
        .unwrap();
    assert_eq!(submitted.stage, Stage::Reviewing);
    // 原办理者和新办理者接触过的上下文都不能据此获得独验资格。
    for (id, reviewer, context) in [(10, 2, 22), (11, 4, 33)] {
        let result = service
            .issue_bound(
                caller(reviewer, Role::Reviewer(Seat::Blind)),
                Some(ContextId(context)),
                CommandId(id),
                Action::TakeReview {
                    task: submitted.task,
                    revision: submitted.revision,
                    digest,
                },
            )
            .unwrap();
        assert_eq!(
            result.result,
            Err(Error::Rejected(RuleError::ParticipationConflict))
        );
    }
    service.release_stop(&stop_b).unwrap();
    assert_eq!(
        service
            .execute(
                old,
                CommandId(12),
                submit(b.ticket.unwrap(), b.version, other_digest)
            )
            .unwrap()
            .stage,
        Stage::Reviewing
    );
}

#[test]
fn layered_orders_require_individual_release_and_never_auto_claim() {
    let service = Service::new(MemoryLedger::default());
    let worker = caller(2, Role::Worker);
    let a = register(&service, 1, "global");
    let b = register(&service, 2, "B");
    let first = service.stop(slot("global")).unwrap();
    let second = service.stop(slot("global")).unwrap();
    assert_ne!(first, second);
    let global = service.stop(StopScope::Global).unwrap();
    service.release_stop(&first).unwrap();
    assert_eq!(service.release_stop(&first), Err(Error::NotAuthorized));
    assert_eq!(
        service.execute(worker, CommandId(3), Action::ClaimNext),
        Err(Error::Stopped)
    );
    service.release_stop(&global).unwrap();
    assert_eq!(service.active_stops().unwrap(), vec![second.clone()]);
    assert_eq!(claim(&service, 4, worker).task, b.task);
    service.release_stop(&second).unwrap();
    let later = service.stop(slot("global")).unwrap();
    assert!(later.order() > second.order());
    assert_eq!(service.release_stop(&second), Err(Error::NotAuthorized));
    assert_eq!(service.active_stops().unwrap(), vec![later.clone()]);
    service.release_stop(&later).unwrap();
    assert!(service.active_stops().unwrap().is_empty());
    let snapshot = service.inspect().unwrap();
    assert_eq!(snapshot.get(a.task).unwrap().stage(), Stage::Ready);
    assert_eq!(snapshot.get(a.task).unwrap().ticket(), None);
    assert_eq!(claim(&service, 5, worker).task, a.task);
}

#[test]
fn invalid_scope_or_successor_cannot_modify_control_or_ownership() {
    let service = Service::new(MemoryLedger::default());
    for name in ["", " A", "A "] {
        assert_eq!(
            service.stop(slot(name)),
            Err(Error::Rejected(RuleError::InvalidInput))
        );
    }
    register(&service, 1, "A");
    let held = claim(&service, 2, caller(2, Role::Worker));
    let original = held.ticket.unwrap();
    let token = service.stop(StopScope::Global).unwrap();
    service.revoke(ActorId(3)).unwrap();
    service.restrict_writes(ActorId(5)).unwrap();
    for invalid in [
        caller(3, Role::Worker),
        caller(4, Role::Acceptor),
        caller(5, Role::Worker),
    ] {
        assert_eq!(
            service.takeover(&token, original, invalid, None),
            Err(Error::NotAuthorized)
        );
    }
    assert_eq!(service.active_stops().unwrap(), vec![token.clone()]);
    let state = service.inspect().unwrap();
    let item = state.get(held.task).unwrap();
    assert_eq!(item.ticket(), held.ticket);
    assert_eq!(item.version(), held.version);
    service.release_stop(&token).unwrap();
    assert_eq!(
        service.execute(caller(3, Role::Worker), CommandId(3), Action::ClaimNext),
        Err(Error::NotAuthorized)
    );
}

#[test]
fn an_unsettled_effect_blocks_global_release_but_not_an_independent_handoff() {
    let service = Service::new(MemoryLedger::default());
    let coordinator = caller(1, Role::Coordinator);
    let worker = caller(2, Role::Worker);
    let next = caller(3, Role::Worker);
    register(&service, 1, "A");
    register(&service, 2, "B");
    let a = claim(&service, 3, worker);
    let b = claim(&service, 4, worker);
    let digest = service.seal(b"independent candidate").unwrap();
    for seq in 1..a.sequence {
        service.consume(coordinator, "effects", seq).unwrap();
    }
    service
        .begin_effect(coordinator, a.sequence, Intent::Send)
        .unwrap();
    let all = service.stop(StopScope::Global).unwrap();
    let local = service.stop(slot("B")).unwrap();
    assert_eq!(service.release_stop(&all), Err(Error::Pending));
    assert_eq!(
        service.takeover(&all, a.ticket.unwrap(), next, None),
        Err(Error::Pending)
    );
    let new_b = service
        .takeover(&local, b.ticket.unwrap(), next, None)
        .unwrap();
    service.release_stop(&local).unwrap();
    assert_eq!(service.active_stops().unwrap(), vec![all.clone()]);
    assert_eq!(
        service.execute(next, CommandId(5), submit(new_b, b.version + 1, digest)),
        Err(Error::Stopped)
    );
    let proof = service
        .seal_receipt(a.sequence, Intent::Send, true, &[42; 32])
        .unwrap();
    service
        .reconcile_effect(coordinator, a.sequence, Intent::Send, proof)
        .unwrap();
    assert_eq!(service.active_stops().unwrap(), vec![all.clone()]);
    service
        .takeover(&all, a.ticket.unwrap(), next, None)
        .unwrap();
    service.release_stop(&all).unwrap();
    assert!(service.active_stops().unwrap().is_empty());
    assert_eq!(
        service.effect(coordinator, a.sequence).unwrap(),
        Some(proof)
    );
}

#[test]
fn identical_orders_from_separate_ledgers_are_not_interchangeable() {
    let left = Service::new(MemoryLedger::default());
    let right = Service::new(MemoryLedger::default());
    let other = left.stop(slot("A")).unwrap();
    let mine = right.stop(slot("A")).unwrap();
    assert_eq!(other.order(), mine.order());
    assert_eq!(other.scope(), mine.scope());
    assert_eq!(right.release_stop(&other), Err(Error::NotAuthorized));
    assert_eq!(right.active_stops().unwrap(), vec![mine]);
}

#[test]
fn a_returned_candidate_retains_review_exclusions_and_even_same_owner_needs_a_new_ticket() {
    let service = Service::new(MemoryLedger::default());
    let worker = caller(2, Role::Worker);
    let reviewer = caller(3, Role::Reviewer(Seat::Blind));
    let context = Some(ContextId(30));
    let task = register(&service, 1, "A").task;
    let first = claim(&service, 2, worker);
    let digest = service.seal(b"original").unwrap();
    let submitted = service
        .execute(
            worker,
            CommandId(3),
            submit(first.ticket.unwrap(), first.version, digest),
        )
        .unwrap();
    let seat = service
        .issue_bound(
            reviewer,
            context,
            CommandId(4),
            Action::TakeReview {
                task,
                digest,
                revision: submitted.revision,
            },
        )
        .unwrap()
        .result
        .unwrap();
    let binding = service
        .packet(reviewer, context, task, seat.branch.unwrap())
        .unwrap();
    service
        .issue_bound(
            reviewer,
            context,
            CommandId(5),
            Action::Respond {
                binding,
                evidence: Evidence {
                    kind: Seat::Blind,
                    digest: service.seal(b"counterexample").unwrap(),
                },
                verdict: Verdict::Return("missing case".into()),
            },
        )
        .unwrap()
        .result
        .unwrap();
    let held = claim(&service, 6, worker);
    let old = held.ticket.unwrap();
    let order = service.stop(slot("A")).unwrap();
    for (actor, context) in [(3, None), (4, context)] {
        assert_eq!(
            service.takeover(&order, old, caller(actor, Role::Worker), context),
            Err(Error::Rejected(RuleError::ParticipationConflict))
        );
    }
    let fresh = service.takeover(&order, old, worker, None).unwrap();
    assert_eq!(fresh.owner, old.owner);
    assert_eq!(fresh.attempt, old.attempt);
    assert_eq!(fresh.owner_epoch.0, old.owner_epoch.0 + 1);
    service.release_stop(&order).unwrap();
    let release = |ticket| Action::Update {
        task,
        expected_version: held.version + 1,
        change: Change::Release(ticket),
    };
    assert_eq!(
        service.execute(worker, CommandId(7), release(old)),
        Err(Error::Rejected(RuleError::WrongOwner))
    );
    let returned = service
        .execute(worker, CommandId(8), release(fresh))
        .unwrap();
    assert_eq!(returned.stage, Stage::Returned);
    assert_eq!(returned.revision, submitted.revision);
    assert_eq!(
        service
            .inspect()
            .unwrap()
            .get(task)
            .unwrap()
            .history()
            .len(),
        1
    );
}
