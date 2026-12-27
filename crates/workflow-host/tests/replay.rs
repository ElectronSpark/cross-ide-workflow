//! Exercise the public command boundary with synthetic callers and a volatile ledger.
use std::sync::{Barrier, Mutex};
use std::thread;
use workflow_adapters::Ide::{Antigravity, ClaudeCode, Codex};
use workflow_application::domain::scheduling::Priority;
use workflow_application::domain::work::{ActorId, Intake, Stage};
use workflow_application::{
    Action::{self, ClaimNext, Register},
    Caller, CommandId, Error, Ledger, Outcome, Project, Role, Service, WaitReason,
};
use workflow_host::OfflineHost;
use workflow_store::MemoryLedger;

const COORDINATOR: Caller = Caller {
    actor: ActorId(1),
    role: Role::Coordinator,
};
const WORKER: Caller = Caller {
    actor: ActorId(2),
    role: Role::Worker,
};
const OTHER: Caller = Caller {
    actor: ActorId(3),
    role: Role::Worker,
};

fn intake(source: &str, slot: &str) -> Intake {
    Intake {
        source: source.into(),
        slot: slot.into(),
        priority: Priority::P2,
        operation_required: true,
    }
}

fn watermarks(state: &Project, commits: usize, events: usize) {
    assert_eq!(state.commitments().len(), commits);
    assert_eq!(state.events().len(), events);
    for (i, record) in state.commitments().iter().enumerate() {
        assert_eq!(record.outcome.commit_seq, i as u64 + 1);
    }
    for (i, event) in state.events().iter().enumerate() {
        assert_eq!(event.receipt.sequence, i as u64 + 1);
        let record = state
            .commitments()
            .iter()
            .find(|c| c.id == event.command)
            .unwrap();
        assert_eq!(record.caller, event.caller);
        assert_eq!(record.action, event.action);
        assert_eq!(record.outcome.result, Ok(event.receipt));
        assert_eq!(record.outcome.event_before, i as u64);
    }
}

fn race_claims(host: &OfflineHost, a: (Caller, CommandId), b: (Caller, CommandId)) -> [Outcome; 2] {
    let barrier = Barrier::new(2);
    let claim = |ide, (caller, id)| {
        let endpoint = host.simulate(ide, caller);
        barrier.wait();
        endpoint.issue(id, ClaimNext).unwrap()
    };
    thread::scope(|scope| {
        let left = scope.spawn(|| claim(Codex, a));
        let right = claim(Antigravity, b);
        [left.join().unwrap(), right]
    })
}

#[test]
fn simultaneous_empty_claims_keep_the_original_basis_after_arrival() {
    let host = OfflineHost::default();
    let id = CommandId(90);
    let [first, second] = race_claims(&host, (WORKER, id), (WORKER, id));
    assert_eq!(first, second);
    assert_eq!(first.result, Err(Error::NoReadyItem));
    assert_eq!(first.wait, Some(WaitReason::Empty));
    assert_eq!((first.commit_seq, first.event_before), (1, 0));
    watermarks(&host.inspect().unwrap(), 1, 0);

    let ready = host
        .simulate(Codex, COORDINATOR)
        .send(CommandId(10), Register(intake("a", "x")))
        .unwrap();
    let worker = host.simulate(ClaudeCode, WORKER);
    assert_eq!(worker.lookup(id), Ok(Some(first)));
    assert_eq!(worker.issue(id, ClaimNext), Ok(first));
    let state = host.inspect().unwrap();
    watermarks(&state, 2, 1);
    assert_eq!(state.get(ready.task).unwrap().stage(), Stage::Ready);
    assert_eq!(
        worker.send(CommandId(11), ClaimNext).unwrap().task,
        ready.task
    );
    watermarks(&host.inspect().unwrap(), 3, 2);
}

#[test]
fn same_id_and_caller_can_only_claim_one_of_two_available_slots() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(ClaudeCode, COORDINATOR);
    let a = coordinator
        .send(CommandId(1), Register(intake("a", "x")))
        .unwrap();
    let b = coordinator
        .send(CommandId(2), Register(intake("b", "y")))
        .unwrap();
    let command = (WORKER, CommandId(3));
    let [first, second] = race_claims(&host, command, command);
    assert_eq!(first, second);
    assert_eq!(first.result.unwrap().task, a.task);
    let state = host.inspect().unwrap();
    watermarks(&state, 3, 3);
    assert_eq!(
        state.get(a.task).unwrap().stage(),
        Stage::Active(WORKER.actor)
    );
    assert_eq!(state.get(b.task).unwrap().stage(), Stage::Ready);
    let remaining = host
        .simulate(Codex, OTHER)
        .send(CommandId(4), ClaimNext)
        .unwrap();
    assert_eq!(remaining.task, b.task);
    watermarks(&host.inspect().unwrap(), 4, 4);
}

#[test]
fn distinct_claims_commit_both_decisions_but_only_one_owner() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(ClaudeCode, COORDINATOR);
    let item = coordinator
        .send(CommandId(1), Register(intake("a", "x")))
        .unwrap();
    let contenders = [(WORKER, CommandId(2)), (OTHER, CommandId(3))];
    let outcomes = race_claims(&host, contenders[0], contenders[1]);
    let winner = outcomes.iter().position(|o| o.result.is_ok()).unwrap();
    let held = outcomes[winner].result.unwrap();
    assert_eq!(held.task, item.task);
    assert_eq!(held.stage, Stage::Active(contenders[winner].0.actor));
    let lost = outcomes[1 - winner];
    assert_eq!(lost.result, Err(Error::NoReadyItem));
    assert_eq!(lost.wait, Some(WaitReason::NoEligibleItem));
    assert_eq!((lost.commit_seq, lost.event_before), (3, 2));
    watermarks(&host.inspect().unwrap(), 3, 2);

    let (caller, id) = contenders[1 - winner];
    let loser = host.simulate(ClaudeCode, caller);
    let blocked = coordinator
        .send(CommandId(4), Register(intake("b", "x")))
        .unwrap();
    let busy = loser.issue(CommandId(5), ClaimNext).unwrap();
    assert_eq!(busy.wait, Some(WaitReason::Occupied));
    assert_eq!(busy.result, Err(Error::NoReadyItem));
    let free = coordinator
        .send(CommandId(6), Register(intake("c", "y")))
        .unwrap();
    assert_eq!(loser.issue(id, ClaimNext), Ok(lost));
    assert_eq!(loser.issue(CommandId(5), ClaimNext), Ok(busy));
    assert_eq!(loser.send(CommandId(7), ClaimNext).unwrap().task, free.task);
    let state = host.inspect().unwrap();
    watermarks(&state, 7, 5);
    assert_eq!(state.get(blocked.task).unwrap().stage(), Stage::Ready);
}

#[test]
fn rejection_and_alias_retain_the_observed_version_and_original_receipt() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(Codex, COORDINATOR);
    let original = Register(intake("a", "x"));
    let changed = Register(intake("a", "y"));
    let ready = coordinator.issue(CommandId(1), original.clone()).unwrap();
    let rejected = coordinator.issue(CommandId(2), changed.clone()).unwrap();
    assert_eq!(rejected.result, Err(Error::SourceConflict));
    assert_eq!(
        rejected.observed_version,
        Some(ready.result.unwrap().version)
    );
    assert_eq!((rejected.commit_seq, rejected.event_before), (2, 1));
    watermarks(&host.inspect().unwrap(), 2, 1);

    let held = host
        .simulate(ClaudeCode, WORKER)
        .send(CommandId(3), ClaimNext)
        .unwrap();
    let other = host.simulate(Antigravity, COORDINATOR);
    assert_eq!(other.issue(CommandId(2), changed.clone()), Ok(rejected));
    assert_eq!(
        other.issue(CommandId(2), original.clone()),
        Err(Error::CommandConflict)
    );
    assert_eq!(other.lookup(CommandId(2)), Ok(Some(rejected)));
    let alias = other.issue(CommandId(4), original.clone()).unwrap();
    assert_eq!(alias.result, ready.result);
    assert_eq!(alias.observed_version, Some(held.version));
    assert_eq!((alias.commit_seq, alias.event_before), (4, 2));
    assert_eq!(coordinator.issue(CommandId(4), original.clone()), Ok(alias));
    assert_eq!(
        coordinator.issue(CommandId(4), changed),
        Err(Error::CommandConflict)
    );
    assert_eq!(coordinator.issue(CommandId(1), original), Ok(ready));
    let state = host.inspect().unwrap();
    watermarks(&state, 4, 2);
    assert_eq!(state.get(held.task).unwrap().stage(), held.stage);
}

#[test]
fn unauthorized_attempts_leave_ids_free_and_other_callers_cannot_read_or_replace_results() {
    let host = OfflineHost::default();
    let coordinator = host.simulate(Codex, COORDINATOR);
    let worker = host.simulate(ClaudeCode, WORKER);
    let id = CommandId(1);
    let action = Register(intake("a", "x"));
    assert_eq!(worker.issue(id, action.clone()), Err(Error::NotAuthorized));
    let reserved = Register(Intake {
        priority: Priority::P0,
        ..intake("a", "x")
    });
    assert_eq!(coordinator.issue(id, reserved), Err(Error::NotAuthorized));
    assert_eq!(coordinator.lookup(id), Ok(None));
    watermarks(&host.inspect().unwrap(), 0, 0);

    let registered = coordinator.issue(id, action.clone()).unwrap();
    let stranger = host.simulate(
        Antigravity,
        Caller {
            actor: OTHER.actor,
            ..COORDINATOR
        },
    );
    assert_eq!(stranger.lookup(id), Ok(None));
    assert_eq!(stranger.issue(id, action), Err(Error::CommandConflict));
    assert_eq!(coordinator.lookup(id), Ok(Some(registered)));
    watermarks(&host.inspect().unwrap(), 1, 1);
}

#[test]
fn revoked_caller_cannot_use_an_old_endpoint_or_rebind_to_probe_command_ids() {
    let host = OfflineHost::default();
    let old = host.simulate(Codex, WORKER);
    let coordinator = host.simulate(ClaudeCode, COORDINATOR);
    coordinator
        .send(CommandId(1), Register(intake("a", "x")))
        .unwrap();
    let issued = old.issue(CommandId(2), ClaimNext).unwrap();
    assert!(issued.result.is_ok());
    let free = coordinator
        .send(CommandId(3), Register(intake("b", "y")))
        .unwrap();
    host.revoke(WORKER.actor).unwrap();
    let before = host.inspect().unwrap();
    for endpoint in [old, host.simulate(Antigravity, WORKER)] {
        for id in [CommandId(1), CommandId(2), CommandId(4)] {
            assert_eq!(endpoint.lookup(id), Err(Error::NotAuthorized));
            assert_eq!(endpoint.issue(id, ClaimNext), Err(Error::NotAuthorized));
            assert_eq!(endpoint.send(id, ClaimNext), Err(Error::NotAuthorized));
        }
    }
    let after = host.inspect().unwrap();
    assert_eq!(after.commitments(), before.commitments());
    assert_eq!(after.events(), before.events());
    assert_eq!(after.get(free.task).unwrap().stage(), Stage::Ready);
    assert_eq!(
        host.simulate(Codex, OTHER)
            .send(CommandId(4), ClaimNext)
            .unwrap()
            .task,
        free.task
    );
}

enum Fault {
    BeforeCommit,
    AfterCommit,
}

#[derive(Default)]
struct FaultLedger {
    inner: MemoryLedger,
    next: Mutex<Option<Fault>>,
}

impl FaultLedger {
    fn inject(&self, fault: Fault) {
        *self.next.lock().unwrap() = Some(fault);
    }
}

impl Ledger for &FaultLedger {
    fn transact<T>(
        &self,
        op: impl FnOnce(&mut dyn workflow_application::Tx) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let fault = self.next.lock().unwrap().take();
        let result = self.inner.transact(|state| {
            let result = op(state)?;
            // Run the real operation before asking the memory ledger to discard its writes.
            if matches!(fault, Some(Fault::BeforeCommit)) {
                return Err(Error::StoreUnavailable);
            }
            Ok(result)
        })?;
        if matches!(fault, Some(Fault::AfterCommit)) {
            return Err(Error::CommitUnknown);
        }
        Ok(result)
    }

    fn snapshot(&self) -> Result<Project, Error> {
        self.inner.snapshot()
    }
}

#[test]
fn known_rollback_leaves_no_claim_and_allows_the_same_request_to_retry() {
    let ledger = FaultLedger::default();
    let service = Service::new(&ledger);
    let ready = service
        .execute(COORDINATOR, CommandId(1), Register(intake("a", "x")))
        .unwrap();
    let id = CommandId(2);
    ledger.inject(Fault::BeforeCommit);
    assert_eq!(
        service.issue(WORKER, id, ClaimNext),
        Err(Error::StoreUnavailable)
    );
    assert_eq!(service.lookup(WORKER, id), Ok(None));
    let state = ledger.inner.snapshot().unwrap();
    watermarks(&state, 1, 1);
    assert_eq!(state.get(ready.task).unwrap().stage(), Stage::Ready);
    let held = service.execute(WORKER, id, ClaimNext).unwrap();
    assert_eq!(held.task, ready.task);
    assert_eq!(held.stage, Stage::Active(WORKER.actor));
    watermarks(&ledger.inner.snapshot().unwrap(), 2, 2);
}

#[test]
fn lost_replies_are_resolved_by_lookup_for_empty_success_and_rejection() {
    let ledger = FaultLedger::default();
    let service = Service::new(&ledger);
    let lose_reply = |caller, id, action: Action| {
        ledger.inject(Fault::AfterCommit);
        assert_eq!(service.issue(caller, id, action), Err(Error::CommitUnknown));
    };
    lose_reply(WORKER, CommandId(1), ClaimNext);
    lose_reply(COORDINATOR, CommandId(2), Register(intake("a", "x")));
    lose_reply(COORDINATOR, CommandId(3), Register(intake("a", "y")));
    let before = ledger.inner.snapshot().unwrap();
    watermarks(&before, 3, 1);

    let empty = service.lookup(WORKER, CommandId(1)).unwrap().unwrap();
    assert_eq!(empty.result, Err(Error::NoReadyItem));
    assert_eq!(empty.wait, Some(WaitReason::Empty));
    let original = service.lookup(COORDINATOR, CommandId(2)).unwrap().unwrap();
    assert_eq!(original.result, Ok(before.events()[0].receipt));
    let rejected = service.lookup(COORDINATOR, CommandId(3)).unwrap().unwrap();
    assert_eq!(rejected.result, Err(Error::SourceConflict));
    assert_eq!(
        rejected.observed_version,
        Some(original.result.unwrap().version)
    );
    for (outcome, record) in [empty, original, rejected].iter().zip(before.commitments()) {
        assert_eq!(*outcome, record.outcome);
    }
    let after = ledger.inner.snapshot().unwrap();
    assert_eq!(after.commitments(), before.commitments());
    assert_eq!(after.events(), before.events());
}
