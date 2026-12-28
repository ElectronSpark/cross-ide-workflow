//! #98 第二轮。一次性私有 SQLite，两个工程、共享仲裁、独立的合成扣费端。
//! 全程同一组原件与当前库身份。没有网络、真实供应商、硬件、模型或发布入口。
use serde_json::{Value, json};
use std::{fs, path::Path, sync::Barrier, thread, time::Instant};
use workflow_adapters::{Endpoint, Ide};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Receipt, Role, Service, WaitReason,
    control::StopScope,
    domain::{
        goals::{Goal, Scope},
        review::{ContextId, Evidence},
        scheduling::Priority,
        supervision as sup,
        work::{ActorId, Change, Intake, Seat, Stage, TaskId, Ticket, Verdict},
    },
    flow::{Lane, Preflight, Revision, Signal, SignalResult, Waiting},
    operations::{Effect, Intent, Rules, compare_rules},
    resources::{self as res, Budget},
};
use workflow_store::{Fault, Head, SqliteLedger, recovery::verify_chain};

#[path = "drill_two/charge.rs"]
mod charge;
#[path = "drill_two/recovery.rs"]
mod recovery;
#[path = "drill_two/versions.rs"]
mod versions;

type App<'a> = Service<&'a SqliteLedger>;
const ADMIN: Caller = who(1, Role::Coordinator);
const ACCEPT: Caller = who(90, Role::Acceptor);
const A: &str = "drill-a";
const B: &str = "drill-b";
const POOL: &str = "drill-pool";
const fn who(n: u64, role: Role) -> Caller {
    Caller {
        actor: ActorId(n),
        role,
    }
}
fn ctx(n: u64) -> ContextId {
    ContextId(1000 + n)
}
fn lane(n: u64, slot: &str) -> Lane {
    Lane {
        actor: ActorId(n),
        context: ctx(n),
        slots: [slot.to_owned()].into(),
        capacity: 1,
    }
}
fn scope(n: u64, slot: &str) -> Scope {
    Scope {
        id: n,
        clause: n,
        criterion: format!("limit-10/{slot}"),
        slot: slot.into(),
        priority: Priority::P2,
        operation_required: false,
        needs: Default::default(),
    }
}
fn only<T: Copy>(values: &[T]) -> T {
    assert_eq!(values.len(), 1);
    values[0]
}
fn claim(s: &App, now: u64, n: u64, slot: &str) -> Ticket {
    only(&s.advance(ADMIN, now, &[lane(n, slot)]).unwrap().claimed)
}
fn seal(s: &App, value: &impl serde::Serialize) -> [u8; 32] {
    s.seal(&serde_json::to_vec(value).unwrap()).unwrap()
}

fn race(s: &App, now: u64) -> Vec<TaskId> {
    let barrier = Barrier::new(2);
    thread::scope(|threads| {
        [1, 7]
            .map(|n| {
                let barrier = &barrier;
                threads.spawn(move || {
                    barrier.wait();
                    s.advance(who(n, Role::Coordinator), now, &[])
                        .unwrap()
                        .registered
                })
            })
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect()
    })
}

type Digest = [u8; 32];

// 受信夹具按已封存摘要只读回查合成原件，执行岗与复核岗均不能直接查询账本。
fn evidence<T: serde::de::DeserializeOwned>(db: &SqliteLedger, digest: Digest) -> T {
    let size = Service::new(db).verify_object(digest).unwrap();
    let key = digest
        .iter()
        .map(|n| format!("{n:02x}"))
        .collect::<String>();
    let bytes = db.transact(|tx| tx.get("objects", &key)).unwrap().unwrap();
    assert_eq!(bytes.len(), size);
    serde_json::from_slice(&bytes).unwrap()
}

// 受管补单没有执行岗签批入口。只把本条撤单号、目标版及条款投送给模拟执行岗。
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
struct Vacancy {
    retired: TaskId,
    goal: u64,
    version: u64,
    scope: Scope,
}
#[derive(serde::Serialize, serde::Deserialize, PartialEq, Debug)]
struct Check {
    worker: Caller,
    context: ContextId,
    material: Vacancy,
}
fn check_vacancy(lane: &Lane, material: Vacancy) -> Result<Check, Error> {
    if lane.capacity == 0
        || !lane.slots.contains(&material.scope.slot)
        || material.scope.criterion.trim().is_empty()
        || !material.scope.needs.is_empty()
    {
        return Err(Error::NotAuthorized);
    }
    Ok(Check {
        worker: Caller {
            actor: lane.actor,
            role: Role::Worker,
        },
        context: lane.context,
        material,
    })
}
fn approve(db: &SqliteLedger, digest: Digest, expected: &Check) -> Result<(), Error> {
    let s = Service::new(db);
    let received: Check = evidence(db, digest);
    if &received != expected {
        return Err(Error::StaleVersion);
    }
    let vacancy = &received.material;
    let current = s.progress(ADMIN)?;
    let row = current
        .rows
        .iter()
        .find(|r| r.scope == vacancy.scope.id)
        .ok_or(Error::InvalidData)?;
    if current.version != vacancy.version
        || row.origin != Some(vacancy.retired)
        || row.wait != Waiting::Approval
        || row.task.is_some()
    {
        return Err(Error::StaleVersion);
    }
    s.allow_replacement(ADMIN, vacancy.retired)
}
fn first(db: &SqliteLedger) -> (Ticket, Digest) {
    let s = &Service::new(db);
    let w = who(2, Role::Worker);
    let empty = Endpoint::bind_checked(s, Ide::Codex, w, ctx(2))
        .issue(CommandId(1), Action::ClaimNext)
        .unwrap();
    assert_eq!(
        (empty.result, empty.wait),
        (Err(Error::NoReadyItem), Some(WaitReason::Empty))
    );
    let goal = Goal {
        id: 1,
        scopes: vec![scope(1, "left"), scope(2, "right")],
    };
    assert_eq!(
        s.set_goal(ADMIN, 1, 0, goal.clone()).unwrap(),
        Revision::Committed(1)
    );
    let original = s.advance(ADMIN, 1, &[]).unwrap().registered;
    assert_eq!(original.len(), 2);
    let retired = original[0];
    assert!(s.cancel_assignment(ADMIN, 1, retired, false).unwrap());
    assert!(race(s, 2).is_empty());
    let pending = s.progress(ADMIN).unwrap();
    assert_eq!(pending.open_approvals, 1);
    assert_eq!(pending.rows[0].wait, Waiting::Approval);
    assert!(pending.covered.is_empty() && !pending.complete);
    // 执行岗未持票时不可查撤单，也无补单批准入口。由协调岗核对并批准。
    assert!(
        s.query_bound(w, Some(ctx(2)), None, 10)
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        s.inspect().unwrap().get(retired).unwrap().stage(),
        Stage::Cancelled
    );
    assert_eq!(s.allow_replacement(w, retired), Err(Error::NotAuthorized));
    let material = || Vacancy {
        retired,
        goal: goal.id,
        version: pending.version,
        scope: goal.scopes[0].clone(),
    };
    assert_eq!(
        check_vacancy(&lane(3, "right"), material()),
        Err(Error::NotAuthorized)
    );
    let check = check_vacancy(&lane(2, "left"), material()).unwrap();
    let digest = seal(s, &check);
    let mut expected = Check {
        worker: w,
        context: ctx(2),
        material: material(),
    };
    expected.material.retired = original[1];
    assert_eq!(approve(db, digest, &expected), Err(Error::StaleVersion));
    assert!(race(s, 2).is_empty());
    expected.material.retired = retired;
    approve(db, digest, &expected).unwrap();
    let replacement = only(&race(s, 3));
    let ready = Instant::now();
    assert_ne!(replacement, retired);
    let status = s.progress(ADMIN).unwrap();
    assert_eq!(status.rows[0].origin, Some(retired));
    assert_eq!(status.rows[0].task, Some(replacement));
    assert_eq!(status.rows[1].task, Some(original[1]));
    assert_eq!(status.open_approvals, 0);
    assert!(status.rows.iter().all(|r| r.wait == Waiting::Ready));
    let before = s.inspect().unwrap();
    assert_eq!(
        Endpoint::bind_checked(s, Ide::Antigravity, w, ctx(2))
            .issue(CommandId(1), Action::ClaimNext),
        Ok(empty)
    );
    assert_eq!(s.inspect().unwrap(), before);
    let t = claim(s, 4, 2, "left");
    let elapsed = ready.elapsed().as_micros();
    assert_eq!(t.task, replacement);
    let observed = s.inspect().unwrap();
    let issued = observed.events().last().unwrap();
    assert_eq!(issued.receipt.ticket, Some(t));
    assert_ne!(issued.command, CommandId(1));
    assert_eq!(
        s.lookup_bound(w, Some(ctx(2)), issued.command)
            .unwrap()
            .unwrap()
            .result,
        Ok(issued.receipt)
    );
    eprintln!(
        "D2_QUEUE A empty=1:{:?} retired={} other={} replacement={} claim_cmd={} event={} ready_to_claim_us={elapsed}",
        empty.wait, retired.0, original[1].0, t.task.0, issued.command.0, issued.receipt.sequence
    );
    assert_eq!(t.owner, check.worker.actor);
    let proof = seal(s, &(digest, t));
    eprintln!(
        "D2_CHECK worker={} scope={} old={} approved_by={} new={} proof={proof:02x?}",
        check.worker.actor.0, check.material.scope.id, retired.0, ADMIN.actor.0, t.task.0
    );
    (t, proof)
}

fn verify_commands(db: &SqliteLedger, name: &str) {
    let s = Service::new(db);
    let state = s.inspect().unwrap();
    let head = db.head().unwrap();
    for c in state.commitments() {
        assert_eq!(
            s.lookup_bound(c.caller, c.context, c.id).unwrap(),
            Some(c.outcome)
        );
        assert_eq!(
            s.issue_bound(c.caller, c.context, c.id, c.action.clone())
                .unwrap(),
            c.outcome
        );
    }
    let claims = state
        .events()
        .iter()
        .filter(|e| matches!(e.action, Action::ClaimNext))
        .map(|e| {
            let t = e.receipt.ticket.unwrap();
            (t.task.0, t.attempt.0, e.command.0)
        })
        .collect::<Vec<_>>();
    // 同一原单只有收到有效退回（含验收退回）才允许再次实领。不能用自然递增的尝试号去重。
    let mut rounds = std::collections::BTreeMap::new();
    let mut unique = std::collections::BTreeSet::new();
    for e in state.events() {
        let round = rounds.entry(e.receipt.task).or_insert(0usize);
        if matches!(e.action, Action::ClaimNext) {
            unique.insert((e.receipt.task, *round));
        } else if e.receipt.stage == Stage::Returned {
            *round += 1;
        }
    }
    assert_eq!(claims.len(), unique.len());
    let publications = state
        .events()
        .iter()
        .filter_map(|e| s.operation(ADMIN, e.receipt.sequence).unwrap())
        .filter(|op| op.intent == Intent::Publish)
        .count();
    assert_eq!(publications, 0);
    assert_eq!(db.head().unwrap(), head);
    eprintln!(
        "D2_AUDIT project={name} revision={} commands={} events={} claims={claims:?} duplicate_claims={} publish_intents={publications}",
        head.revision,
        state.commitments().len(),
        state.events().len(),
        claims.len() - unique.len()
    );
}

#[test]
fn empty_to_reconciled_successor() {
    let temp = tempfile::Builder::new()
        .prefix("wf-drill-two-")
        .tempdir()
        .unwrap();
    let root = temp.path();
    let a = SqliteLedger::init(&root.join(A), A).unwrap();
    let b = SqliteLedger::init(&root.join(B), B).unwrap();
    let pool = SqliteLedger::init(&root.join(POOL), POOL).unwrap();
    let (left, check) = first(&a);
    let sb = Service::new(&b);
    sb.set_goal(
        ADMIN,
        1,
        0,
        Goal {
            id: 2,
            scopes: vec![scope(1, "counterexample")],
        },
    )
    .unwrap();
    let other = claim(&sb, 1, 4, "counterexample");
    let op = charge::lose(root, &a, &pool, left, other, check);
    let first_head = a.head().unwrap();
    let base = a.backup(None).unwrap();
    let cold = Instant::now();
    drop((a, b, pool));
    let a = SqliteLedger::open(&root.join(A), A).unwrap();
    let b = SqliteLedger::open(&root.join(B), B).unwrap();
    let pool = SqliteLedger::open(&root.join(POOL), POOL).unwrap();
    assert_eq!(a.head().unwrap(), first_head);
    let pending = charge::receive(root, &a, left, op);
    pending.reconcile(root, &a, &pool, left, other);
    eprintln!(
        "D2_RECONCILED charge_checkpoint_head={} cold_to_reconciled_us={}",
        first_head.revision,
        cold.elapsed().as_micros()
    );
    let sa = Service::new(&a);
    let sb = Service::new(&b);
    let signed = versions::exercise(&a, &sb, left, other);
    assert!(sa.progress(ADMIN).unwrap().complete);
    assert_eq!(sb.progress(ADMIN).unwrap().rows[0].wait, Waiting::Escalated);
    verify_commands(&a, A);
    verify_commands(&b, B);
    let signed_head = a.head().unwrap();
    let middle = a.backup(Some(first_head)).unwrap();
    let backup = recovery::prepare(&a, signed, signed_head);
    let b_head = b.head().unwrap();
    let pool_head = pool.head().unwrap();
    let balance = charge::balance(&pool);
    eprintln!(
        "D2_BOUNDARY A={}/{}/{} B={} POOL={} pending_B={:?} budget={balance:?}",
        first_head.revision,
        signed_head.revision,
        backup.tip.revision,
        b_head.revision,
        pool_head.revision,
        other.task
    );
    drop((a, b, pool));
    let stop = recovery::interrupt(root, backup.tip);
    let a = backup.restore(root, &base, &middle);
    let b = SqliteLedger::open(&root.join(B), B).unwrap();
    let pool = SqliteLedger::open(&root.join(POOL), POOL).unwrap();
    assert_eq!(b.head().unwrap(), b_head);
    assert_eq!(pool.head().unwrap(), pool_head);
    assert_eq!(
        Service::new(&b).progress(ADMIN).unwrap().rows[0].wait,
        Waiting::Escalated
    );
    assert_eq!(charge::balance(&pool), balance);
    charge::receive(root, &a, left, op).verify(root, &a, &pool);
    versions::verify(&a, left);
    let (receipt, t): (Digest, Ticket) = evidence(&a, check);
    assert_eq!(t, left);
    let checked: Check = evidence(&a, receipt);
    assert_eq!(checked.worker.actor, t.owner);
    assert_eq!(
        Some(checked.material.retired),
        Service::new(&a).progress(ADMIN).unwrap().rows[0].origin
    );
    verify_commands(&a, A);
    verify_commands(&b, B);
    backup.resume(&a, stop);
    verify_commands(&a, A);
    assert_eq!(b.head().unwrap(), b_head);
    assert_eq!(pool.head().unwrap(), pool_head);
}
