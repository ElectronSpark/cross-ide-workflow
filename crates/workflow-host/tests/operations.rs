//! S2 合成事件、收发件、回执与预演。没有计时器或外部适配器。
use std::sync::{Barrier, Mutex};
use std::thread;
use workflow_application::control::StopScope;
use workflow_application::domain::scheduling::Priority;
use workflow_application::domain::work::{ActorId, Intake};
use workflow_application::operations::{Effect, Intent, Rules, compare_rules};
use workflow_application::query::QueueStage;
use workflow_application::{Action, Caller, CommandId, Error, Ledger, Receipt, Role, Service, Tx};
use workflow_store::MemoryLedger;

const COORD: Caller = Caller {
    actor: ActorId(1),
    role: Role::Coordinator,
};
const WORKER: Caller = Caller {
    actor: ActorId(2),
    role: Role::Worker,
};
const OTHER: Caller = Caller {
    actor: ActorId(3),
    role: Role::Coordinator,
};

fn intake(slot: &str) -> Action {
    Action::Register(Intake {
        source: format!("synthetic/{slot}"),
        slot: slot.into(),
        priority: Priority::P2,
        operation_required: false,
    })
}

fn register<L: Ledger>(service: &Service<L>, id: u64, slot: &str) -> Receipt {
    service.execute(COORD, CommandId(id), intake(slot)).unwrap()
}

#[test]
fn gaps_stop_consumption_and_duplicates_cannot_rewind_a_projection() {
    let service = Service::new(MemoryLedger::default());
    assert_eq!(
        service.execute(WORKER, CommandId(11), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
    let a = register(&service, 12, "a");
    assert_eq!(register(&service, 13, "a"), a);
    let b = register(&service, 14, "b");
    let held = service
        .execute(WORKER, CommandId(15), Action::ClaimNext)
        .unwrap();
    assert_eq!((a.sequence, b.sequence, held.sequence), (1, 2, 3));
    assert_eq!(service.consume(COORD, "online", 1), Ok(true));
    let before = service.inspect().unwrap();
    assert_eq!(service.consume(COORD, "online", 3), Err(Error::Gap));
    assert_eq!(
        service.begin_effect(COORD, 2, Intent::Send),
        Err(Error::Gap)
    );
    assert_eq!(service.cursor(COORD, "effects"), Ok(0));
    assert_eq!(service.effect(COORD, 2), Ok(None));
    assert_eq!(service.inspect().unwrap(), before);
    assert_eq!(service.projection(COORD, "online", b.task), Ok(None));
    assert_eq!(service.cursor(COORD, "online"), Ok(1));
    for seq in 2..=3 {
        assert_eq!(service.consume(COORD, "online", seq), Ok(true));
    }
    let before = service.inspect().unwrap();
    for seq in [3, 1, 2] {
        assert_eq!(service.consume(COORD, "online", seq), Ok(false));
    }
    assert_eq!(service.consume(COORD, "online", 4), Err(Error::Gap));
    assert_eq!(service.inspect().unwrap(), before);
    assert_eq!(service.cursor(COORD, "rebuilt"), Ok(0));
    for seq in 1..=3 {
        assert_eq!(service.consume(COORD, "rebuilt", seq), Ok(true));
    }
    for (task, expected, stage) in [
        (a.task, held, QueueStage::Active),
        (b.task, b, QueueStage::Ready),
    ] {
        let live = service.projection(COORD, "online", task).unwrap().unwrap();
        assert_eq!(
            (live.version, live.stage, live.sequence),
            (expected.version, stage, expected.sequence)
        );
        assert_eq!(service.projection(COORD, "rebuilt", task), Ok(Some(live)));
    }
    assert_eq!(
        service.begin_effect(COORD, 1, Intent::Send),
        Err(Error::StaleVersion)
    );
}

#[test]
fn missing_event_in_a_synthetic_copy_stops_projection_and_effect_until_repaired() {
    let source = MemoryLedger::default();
    let original = Service::new(&source);
    for (id, slot) in [(1, "a"), (2, "b"), (3, "c")] {
        register(&original, id, slot);
    }
    original.consume(COORD, "effects", 1).unwrap();

    // 保留第 2 条发件，但在隔离的测试副本中漏掉对应事件。
    let copy = MemoryLedger::default();
    let key = format!("{:020}", 2);
    let missing = source
        .transact(|tx| {
            copy.transact(|dst| {
                for bucket in tx.buckets()? {
                    for (id, data) in tx.scan(&bucket, None, usize::MAX)? {
                        if bucket != "events" || id != key {
                            dst.put(&bucket, &id, data)?;
                        }
                    }
                }
                tx.get("events", &key)?.ok_or(Error::Gap)
            })
        })
        .unwrap();
    let service = Service::new(&copy);
    let before = service.inspect().unwrap();
    for seq in 2..=3 {
        assert_eq!(service.consume(COORD, "effects", seq), Err(Error::Gap));
        assert_eq!(
            service.begin_effect(COORD, seq, Intent::Send),
            Err(Error::Gap)
        );
    }
    assert_eq!(service.cursor(COORD, "effects"), Ok(1));
    assert_eq!(service.inspect().unwrap(), before);
    copy.transact(|tx| tx.put("events", &key, missing)).unwrap();
    for seq in 2..=3 {
        assert_eq!(service.consume(COORD, "effects", seq), Ok(true));
        assert_eq!(original.consume(COORD, "effects", seq), Ok(true));
    }
    assert_eq!(service.consume(COORD, "effects", 2), Ok(false));
    assert_eq!(service.inspect().unwrap(), original.inspect().unwrap());
}

#[test]
fn simultaneous_starts_allow_one_simulated_call_and_one_receipt_only() {
    let service = Service::new(MemoryLedger::default());
    let seq = register(&service, 1, "a").sequence;
    let barrier = Barrier::new(2);
    let calls = Mutex::new(Vec::new());
    let start = || {
        barrier.wait();
        service.begin_effect(COORD, seq, Intent::Send)?;
        // 模拟端回执丢失。回调发生在事务外，读取已提交的待核记录。
        assert_eq!(service.effect(COORD, seq), Ok(Some(Effect::Pending)));
        calls.lock().unwrap().push(seq);
        Ok(())
    };
    let results = thread::scope(|s| {
        let left = s.spawn(start);
        [start(), left.join().unwrap()]
    });
    assert!(results.contains(&Ok(())) && results.contains(&Err(Error::Pending)));
    assert_eq!(service.cursor(COORD, "effects"), Ok(seq));
    let ack = service
        .seal_receipt(seq, Intent::Send, true, &[7; 32])
        .unwrap();
    let before = service.inspect().unwrap();
    assert_eq!(
        service.begin_effect(OTHER, seq, Intent::Send),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        service.begin_effect(COORD, seq, Intent::Publish),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        service.reconcile_effect(OTHER, seq, Intent::Send, ack),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        service.reconcile_effect(COORD, seq + 1, Intent::Send, ack),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        service.reconcile_effect(COORD, seq, Intent::Charge(7), ack),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        service.reconcile_effect(COORD, seq, Intent::Send, Effect::Pending),
        Err(Error::CommandConflict)
    );
    assert_eq!(service.inspect().unwrap(), before);
    assert_eq!(
        service.reconcile_effect(COORD, seq, Intent::Send, ack),
        Ok(true)
    );
    let after = service.inspect().unwrap();
    assert_eq!(
        service.reconcile_effect(COORD, seq, Intent::Send, ack),
        Ok(false)
    );
    for wrong in [Effect::NotApplied([7; 32]), Effect::Applied([8; 32])] {
        assert_eq!(
            service.reconcile_effect(COORD, seq, Intent::Send, wrong),
            Err(Error::CommandConflict)
        );
    }
    assert_eq!(
        service.begin_effect(COORD, seq, Intent::Send),
        Err(Error::CommandConflict)
    );
    assert_eq!(service.effect(COORD, seq), Ok(Some(ack)));
    assert_eq!(service.inspect().unwrap(), after);
    assert_eq!(calls.into_inner().unwrap(), [seq]);
}

#[test]
fn an_unsettled_effect_blocks_takeover_while_the_stop_permits_reconciliation() {
    let service = Service::new(MemoryLedger::default());
    register(&service, 1, "a");
    let held = service
        .execute(WORKER, CommandId(2), Action::ClaimNext)
        .unwrap();
    let seq = held.sequence;
    let successor = Caller {
        actor: ActorId(4),
        ..WORKER
    };
    let scope = StopScope::Slot("a".into());
    let first = service.stop(scope.clone()).unwrap();
    let intent = Intent::Charge(5);
    assert_eq!(service.consume(COORD, "effects", 1), Ok(true));
    assert_eq!(
        service.begin_effect(COORD, seq, intent),
        Err(Error::Stopped)
    );
    assert_eq!(service.effect(COORD, seq), Ok(None));
    service.release_stop(&first).unwrap();
    assert_eq!(service.effect(COORD, seq), Ok(None));
    service.begin_effect(COORD, seq, intent).unwrap();
    let stop = service.stop(scope).unwrap();
    let ticket = held.ticket.unwrap();
    assert_eq!(
        service.takeover(&stop, ticket, successor, None),
        Err(Error::Pending)
    );
    assert_eq!(service.release_stop(&stop), Err(Error::Pending));
    let ack = service.seal_receipt(seq, intent, false, &[4; 32]).unwrap();
    assert_eq!(service.reconcile_effect(COORD, seq, intent, ack), Ok(true));
    assert_eq!(service.effect(COORD, seq), Ok(Some(ack)));
    assert_eq!(service.active_stops().unwrap(), std::slice::from_ref(&stop));
    let new_ticket = service.takeover(&stop, ticket, successor, None).unwrap();
    assert!(new_ticket.owner_epoch.0 > ticket.owner_epoch.0);
    service.release_stop(&stop).unwrap();
    assert_eq!(
        service.begin_effect(COORD, seq, intent),
        Err(Error::CommandConflict)
    );
}

#[test]
fn revoked_and_read_only_callers_cannot_start_or_acknowledge_effects() {
    let service = Service::new(MemoryLedger::default());
    register(&service, 1, "a");
    register(&service, 2, "b");
    service.begin_effect(COORD, 1, Intent::Send).unwrap();
    service.restrict_writes(COORD.actor).unwrap();
    assert_eq!(service.effect(COORD, 1), Ok(Some(Effect::Pending)));
    assert_eq!(service.cursor(COORD, "effects"), Ok(1));
    let ack = service
        .seal_receipt(1, Intent::Send, true, &[8; 32])
        .unwrap();
    for caller in [WORKER, COORD] {
        assert_eq!(
            service.begin_effect(caller, 2, Intent::Publish),
            Err(Error::NotAuthorized)
        );
        assert_eq!(
            service.consume(caller, "effects", 2),
            Err(Error::NotAuthorized)
        );
        assert_eq!(
            service.reconcile_effect(caller, 1, Intent::Send, ack),
            Err(Error::NotAuthorized)
        );
    }
    service.revoke(COORD.actor).unwrap();
    for caller in [WORKER, COORD] {
        assert_eq!(service.effect(caller, 1), Err(Error::NotAuthorized));
        assert_eq!(service.cursor(caller, "effects"), Err(Error::NotAuthorized));
        assert_eq!(service.preview_input(caller), Err(Error::NotAuthorized));
    }
    assert_eq!(
        service.begin_effect(OTHER, 2, Intent::Publish),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        service.reconcile_effect(OTHER, 1, Intent::Send, ack),
        Ok(true)
    );
    let op = service.operation(OTHER, 1).unwrap().unwrap();
    assert_eq!(
        (op.requested_by, op.confirmed_by, op.result),
        (COORD, Some(OTHER), ack)
    );
}

#[derive(Default)]
struct Faults {
    ledger: MemoryLedger,
    next: Mutex<Option<Error>>,
}

impl Ledger for &Faults {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error> {
        let fault = self.next.lock().unwrap().take();
        let result = self.ledger.transact(|tx| {
            let value = op(tx)?;
            if fault == Some(Error::StoreUnavailable) {
                return Err(Error::StoreUnavailable);
            }
            Ok(value)
        })?;
        fault.map_or(Ok(result), Err)
    }
}

#[test]
fn rollback_discards_staged_inbox_cursor_and_intent_but_a_lost_commit_is_pending() {
    let ledger = Faults::default();
    let service = Service::new(&ledger);
    let empty = service.inspect().unwrap();
    *ledger.next.lock().unwrap() = Some(Error::StoreUnavailable);
    assert_eq!(
        service.execute(COORD, CommandId(1), intake("a")),
        Err(Error::StoreUnavailable)
    );
    assert_eq!(service.inspect().unwrap(), empty);
    register(&service, 1, "a");
    let before = service.inspect().unwrap();
    *ledger.next.lock().unwrap() = Some(Error::StoreUnavailable);
    assert_eq!(
        service.begin_effect(COORD, 1, Intent::Send),
        Err(Error::StoreUnavailable)
    );
    assert_eq!(service.inspect().unwrap(), before);
    assert_eq!(service.cursor(COORD, "effects"), Ok(0));
    *ledger.next.lock().unwrap() = Some(Error::CommitUnknown);
    assert_eq!(
        service.begin_effect(COORD, 1, Intent::Send),
        Err(Error::CommitUnknown)
    );
    assert_eq!(service.effect(COORD, 1), Ok(Some(Effect::Pending)));
    assert_eq!(
        service.begin_effect(COORD, 1, Intent::Send),
        Err(Error::Pending)
    );
    assert_eq!(service.cursor(COORD, "effects"), Ok(1));
    let ack = service
        .seal_receipt(1, Intent::Send, false, &[9; 32])
        .unwrap();
    *ledger.next.lock().unwrap() = Some(Error::CommitUnknown);
    assert_eq!(
        service.reconcile_effect(COORD, 1, Intent::Send, ack),
        Err(Error::CommitUnknown)
    );
    assert_eq!(service.effect(COORD, 1), Ok(Some(ack)));
    assert_eq!(
        service.reconcile_effect(COORD, 1, Intent::Send, ack),
        Ok(false)
    );
}

#[test]
fn preview_replays_the_same_intent_snapshot_without_mutating_ledger_or_spending() {
    let service = Service::new(MemoryLedger::default());
    let intents = [
        Intent::Send,
        Intent::Charge(7),
        Intent::Publish,
        Intent::Charge(4),
    ];
    for (i, intent) in intents.into_iter().enumerate() {
        let seq = register(&service, (i + 10) as u64, &format!("slot{i}")).sequence;
        service.begin_effect(COORD, seq, intent).unwrap();
        if i < 2 {
            service
                .reconcile_effect(
                    COORD,
                    seq,
                    intent,
                    service
                        .seal_receipt(seq, intent, true, &[seq as u8; 32])
                        .unwrap(),
                )
                .unwrap();
        }
    }
    let before = service.inspect().unwrap();
    let input = service.preview_input(COORD).unwrap();
    let balance = 10;
    let old = Rules {
        version: 1,
        send: true,
        charge_limit: 10,
        publish: false,
    };
    let new = Rules {
        version: 2,
        send: false,
        charge_limit: 5,
        publish: true,
    };
    let (left, right) = compare_rules(&input, balance, old, new).unwrap();
    assert_eq!(
        compare_rules(&input, balance, old, old),
        Ok((left.clone(), left.clone()))
    );
    assert_eq!(
        compare_rules(&input, balance, old, new),
        Ok((left.clone(), right.clone()))
    );
    assert_eq!(
        compare_rules(&input, balance, old, Rules { version: 1, ..new }),
        Err(Error::CommandConflict)
    );
    assert_eq!((left.rules, right.rules), (old, new));
    assert_eq!((left.remaining, right.remaining), (3, 6));
    for (preview, expected) in [
        (&left, [true, true, false, false]),
        (&right, [false, false, true, true]),
    ] {
        assert_eq!(preview.decisions.len(), intents.len());
        for (i, decision) in preview.decisions.iter().enumerate() {
            assert_eq!(decision.origin.sequence, (i + 1) as u64);
            assert_eq!(
                (decision.intent, decision.allowed),
                (intents[i], expected[i])
            );
        }
    }
    assert_eq!(service.preview_input(COORD).unwrap(), input);
    assert_eq!(service.inspect().unwrap(), before);
    assert_eq!(service.effect(COORD, 3), Ok(Some(Effect::Pending)));
}
