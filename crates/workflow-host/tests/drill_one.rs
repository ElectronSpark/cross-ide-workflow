//! #98 round 1. One fenced SQLite project, real local Git and child processes.
//! IDE identities, review observations, authority to schedule, and costs are synthetic.
//! The trusted test controller binds S3 work to S4 collaboration and S5 resources.
#[path = "drill_one/restart.rs"]
mod restart;
#[path = "drill_one/team.rs"]
mod team;
#[path = "drill_one/tree.rs"]
mod tree;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, path::Path, time::Instant};
use workflow_adapters::{Endpoint, Ide::*};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Receipt, Role, Service,
    domain::{
        goals::{Goal, Scope},
        review::{ContextId, Evidence, ReviewBinding},
        supervision as sup,
        work::{ActorId, Change, Seat, Stage, TaskId, Ticket, Verdict},
    },
    flow::{Lane, Preflight, Signal, SignalResult, Waiting},
    resources::{self as res, Budget, Priority},
};
use workflow_host::driver::{Driver, Trigger};
use workflow_store::{
    Fault, SqliteLedger,
    cutover::{Authority, Change as Switch, Gate, Plan, Preview, Replica},
    recovery::verify_chain,
};

const GOAL: u64 = 98;
const PROJECT: &str = "round-one";
const ADMIN: Caller = who(1, Role::Coordinator);
const CALL: u64 = 101;
const POOL: &str = "seat";
const fn who(n: u64, role: Role) -> Caller {
    Caller {
        actor: ActorId(n),
        role,
    }
}
fn ctx(n: u64) -> ContextId {
    ContextId(1000 + n)
}
fn hex(d: [u8; 32]) -> String {
    use std::fmt::Write;
    d.iter().fold(String::with_capacity(64), |mut out, byte| {
        write!(out, "{byte:02x}").unwrap();
        out
    })
}
fn lane(n: u64, slot: &str) -> Lane {
    Lane {
        actor: ActorId(n),
        context: ctx(n),
        slots: [slot.to_owned()].into(),
        capacity: 1,
    }
}
fn goal() -> Goal {
    let scope = |id, slot: &str, priority, needs: &[u64]| Scope {
        id,
        clause: id,
        criterion: format!("verify {slot}"),
        slot: slot.into(),
        priority,
        operation_required: id == 2,
        needs: needs.iter().copied().collect(),
    };
    Goal {
        id: GOAL,
        scopes: vec![
            scope(1, "background", Priority::P4, &[]),
            scope(2, "report", Priority::P1, &[]),
            scope(3, "observe", Priority::P2, &[2]),
        ],
    }
}
fn cost(fee: u64) -> res::Cost {
    res::Cost {
        fee,
        calls: 1,
        tokens: 10,
    }
}
fn request(task: TaskId, priority: Priority, slot: &str) -> res::Request {
    let mut r = res::Request::new(task.0, GOAL, priority, vec![res::Demand::exclusive(POOL)]);
    r.scope = Some(slot.to_owned());
    r
}
fn acquire(a: &mut res::Arbiter, task: TaskId) -> Result<res::Ticket, String> {
    let t = a.reserve()?.unwrap();
    assert_eq!(t.job, task.0);
    a.confirm(t, POOL, true)?;
    a.gate(t, res::Gate::Safe)?;
    assert!(a.writable(t));
    Ok(t)
}
fn board(s: &Service<impl Ledger>) -> workflow_application::query::Page {
    let a = Endpoint::bind(s, Codex, ADMIN).query(None, 100).unwrap();
    let b = Endpoint::bind(s, Antigravity, ADMIN)
        .query(None, 100)
        .unwrap();
    assert_eq!(a, b);
    assert!(a.next.is_none());
    b
}
fn setup(
    port: &(impl Ledger + Sync),
    s: &Service<impl Ledger>,
    originals: &mut Originals,
    first_actor: Option<u64>,
) -> (Ticket, Ticket, res::Ticket) {
    // The trusted host starts a goal with the same identity it binds to the
    // simulated origin. Endpoints may only look up their own registration receipts.
    let launch = |ide, coordinator, request, goal| {
        let origin = Endpoint::bind(s, ide, coordinator);
        assert!(origin.query(None, 10).unwrap().items.is_empty());
        let run = Driver {
            service: s,
            coordinator,
            roster: &[lane(2, "background")],
        }
        .start(request, goal, 1)
        .unwrap();
        let observer = Endpoint::bind(s, ClaudeCode, coordinator);
        let snapshot = s.inspect().unwrap();
        for task in &run.registered {
            let event = snapshot
                .events()
                .iter()
                .find(|e| e.receipt.task == *task && matches!(e.action, Action::Register(_)))
                .unwrap();
            assert_eq!(event.caller, coordinator);
            let receipt = origin.lookup(event.command).unwrap().unwrap();
            assert_eq!(receipt.result, Ok(event.receipt));
            assert_eq!(observer.lookup(event.command).unwrap(), Some(receipt));
        }
        assert_eq!(
            origin.query(None, 10).unwrap(),
            observer.query(None, 10).unwrap()
        );
        run
    };
    let first = launch(Codex, ADMIN, 1, goal());
    let [bg_task, urgent] = first.registered[..] else {
        panic!("{first:?}")
    };
    let [bg] = first.claimed[..] else {
        panic!("{first:?}")
    };
    assert_eq!(bg.task, bg_task);
    let old = res::transact(port, |a| {
        a.pool(POOL, &[], 1, res::Mode::Logical)?;
        for b in [
            Budget::Account,
            Budget::Project(GOAL),
            Budget::Line(GOAL, 1),
            Budget::Job(bg.task.0),
        ] {
            a.limit(
                b,
                res::Limit {
                    concurrent: 1,
                    total: cost(10),
                },
            )?;
        }
        a.submit(request(bg.task, Priority::P4, "background"), None)?;
        acquire(a, bg.task)
    })
    .unwrap();
    let worker = who(bg.owner.0, Role::Worker);
    let observe = |ide| {
        Endpoint::bind_checked(s, ide, worker, ctx(bg.owner.0))
            .query(None, 10)
            .unwrap()
    };
    let page = observe(Codex);
    assert_eq!(page, observe(Antigravity));
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0].task, bg.task);
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].holder, Some(bg.owner));
    assert_eq!(board(s).items.len(), 2);
    println!(
        "01 goal={GOAL} bg={bg:?} second={urgent:?} lease={} head={}",
        old.fence, page.watermark
    );
    res::transact(port, |a| {
        a.submit(request(urgent, Priority::P1, "report"), None)?;
        assert!(a.reserve_call(old, CALL, cost(10))?);
        a.gate(old, res::Gate::PendingEffect)?;
        assert!(a.request_yield(urgent.0).is_err());
        assert!(a.reserve()?.is_none());
        Ok(())
    })
    .unwrap();
    let ready = Instant::now();
    let winner = team::race(port, urgent, first_actor);
    let receipt = originals.seal(s, &serde_json::to_vec(&(old, CALL, cost(7))).unwrap());
    res::transact(port, |a| {
        assert_eq!(a.balance(Budget::Account)?.held, cost(10));
        a.gate(old, res::Gate::Safe)?;
        assert!(a.request_yield(urgent.0).is_err());
        assert!(a.settle(old, CALL, cost(7))?);
        assert_eq!(a.request_yield(urgent.0)?, vec![old]);
        Ok(())
    })
    .unwrap();
    let cp = sup::Checkpoint {
        id: 1,
        goal: GOAL,
        goal_version: 1,
        revision: 1,
        watermark: board(s).watermark,
        evidence: vec![receipt],
        pending: vec![],
        remaining: 1,
        boundary: "after receipt".into(),
        next: "resume background".into(),
    };
    let digest = originals.seal(s, &serde_json::to_vec(&cp).unwrap());
    s.signal(ADMIN, bg, Signal::Save(cp.clone())).unwrap();
    let SignalResult::Blocked(block) = s
        .signal(ADMIN, bg, Signal::Block(sup::Wait::Manual))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(block.checkpoint, Some(cp.id));
    let active = res::transact(port, |a| {
        let checkpoint = res::Checkpoint {
            ticket: old,
            digest,
            next: cp.next,
        };
        a.answer_yield(old, urgent.0, Some(checkpoint))?;
        assert!(a.reserve()?.is_none());
        assert_eq!(a.released(old, POOL)?, res::Phase::Parked);
        let active = acquire(a, urgent)?;
        assert!(!a.writable(old) && a.reserve()?.is_none());
        Ok(active)
    })
    .unwrap();
    team::start(port, winner, active);
    let rows = [lane(winner, "report")];
    let run = s.advance(ADMIN, 4, &rows).unwrap();
    println!("02 request_to_claim_us={}", ready.elapsed().as_micros());
    let [work] = run.claimed[..] else {
        panic!("{run:?}")
    };
    assert_eq!((work.task, work.owner), (urgent, ActorId(winner)));
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Checkpoint);
    println!(
        "02 pending+unsettled refused yield call={CALL} settled=7 cp={} work={work:?} fence={}",
        hex(digest),
        active.fence
    );
    (bg, work, active)
}

fn submit(
    s: &Service<impl Ledger>,
    t: Ticket,
    id: u64,
    bytes: &[u8],
    originals: &mut Originals,
) -> Receipt {
    let digest = originals.seal(s, bytes);
    let version = s.inspect().unwrap().get(t.task).unwrap().version();
    Endpoint::bind_checked(s, Codex, who(t.owner.0, Role::Worker), ctx(t.owner.0))
        .send(
            CommandId(id),
            Action::Update {
                task: t.task,
                expected_version: version,
                change: Change::Submit { ticket: t, digest },
            },
        )
        .unwrap()
}

fn take(s: &Service<impl Ledger>, r: Receipt, n: u64, seat: Seat) -> ReviewBinding {
    let digest = s
        .inspect()
        .unwrap()
        .get(r.task)
        .unwrap()
        .history()
        .last()
        .unwrap()
        .digest;
    let caller = who(n, Role::Reviewer(seat));
    assert_eq!(
        s.preflight(ADMIN, r.task, caller, ctx(n), Preflight::Clean, digest),
        Ok(Preflight::Clean)
    );
    let e = Endpoint::bind_checked(
        s,
        if seat == Seat::Blind {
            ClaudeCode
        } else {
            Antigravity
        },
        caller,
        ctx(n),
    );
    let review = e
        .send(
            CommandId(100 + n),
            Action::TakeReview {
                task: r.task,
                revision: r.revision,
                digest,
            },
        )
        .unwrap();
    let b = e.packet(r.task, review.branch.unwrap()).unwrap();
    assert_eq!(
        (b.task, b.revision, b.digest, b.seat, b.reviewer),
        (r.task, r.revision, digest, seat, caller.actor)
    );
    b
}
fn response(
    s: &Service<impl Ledger>,
    b: ReviewBinding,
    bytes: &[u8],
    originals: &mut Originals,
) -> Action {
    assert_eq!(b.digest, <[u8; 32]>::from(Sha256::digest(bytes)));
    let passes = if b.seat == Seat::Blind {
        bytes.starts_with(format!("goal={GOAL} task={} ", b.task.0).as_bytes())
    } else {
        bytes.ends_with(b"END\n")
    };
    let evidence = Evidence {
        kind: b.seat,
        digest: originals.seal(s, &serde_json::to_vec(&(b, passes)).unwrap()),
    };
    Action::Respond {
        binding: b,
        evidence,
        verdict: if passes {
            Verdict::Pass
        } else {
            Verdict::Return("END|missing terminator".into())
        },
    }
}
fn reviewer<L: Ledger>(s: &Service<L>, a: &Action) -> (Caller, ContextId) {
    let Action::Respond { binding: b, .. } = a else {
        panic!()
    };
    s.verify_object(b.digest).unwrap();
    (who(b.reviewer.0, Role::Reviewer(b.seat)), b.context)
}

fn review(
    root: &Path,
    port: &impl Ledger,
    s: &Service<impl Ledger>,
    first: Ticket,
    originals: &mut Originals,
) -> Action {
    let mut t = first;
    let mut returned = None;
    for rev in 1..=2 {
        let bytes = tree::candidate(root, t, rev);
        let r = submit(s, t, 10 + rev, &bytes, originals);
        assert_eq!((r.task, r.revision), (first.task, rev));
        let blind = take(s, r, 3 + 2 * rev, Seat::Blind);
        let operator = take(s, r, 4 + 2 * rev, Seat::Operation);
        team::consult(port, [blind, operator]);
        let left = response(s, blind, &bytes, originals);
        let right = response(s, operator, &bytes, originals);
        let send = |action: &Action, id| {
            let (caller, c) = reviewer(s, action);
            s.issue_bound(caller, Some(c), CommandId(id), action.clone())
                .unwrap()
                .result
                .unwrap()
        };
        assert_eq!(send(&left, 20 + rev).stage, Stage::Reviewing);
        team::review(port, &left, 4 + rev);
        if rev == 2 {
            let (a, old) = returned.unwrap();
            let head = board(s);
            assert_eq!(send(&a, 31), old);
            assert_eq!(board(s), head);
            assert_eq!(team::view(port, 12)["advice"], "keep");
            assert_eq!(team::view(port, 12)["gate"], "pending");
            assert_eq!(
                s.progress(ADMIN).unwrap().rows[1].responsible,
                Role::Reviewer(Seat::Operation)
            );
            println!(
                "03 original RETURN unchanged, revision 2 advice=keep required_operator=pending branches={:?}/{:?}",
                blind.branch, operator.branch
            );
            return right;
        }
        let rejection = send(&right, 31);
        assert_eq!(rejection.stage, Stage::Returned);
        team::review(port, &right, 5);
        assert_eq!(team::view(port, 5)["gate"], "returned");
        returned = Some((right, rejection));
        let retry = s.advance(ADMIN, 6, &[lane(t.owner.0, "report")]).unwrap();
        let [next] = retry.claimed[..] else {
            panic!("{retry:?}")
        };
        assert_eq!(next.task, t.task);
        assert_ne!(next.attempt, t.attempt);
        println!("03 returned={rejection:?} retry={next:?}");
        t = next;
    }
    unreachable!()
}

fn migrate(db: &SqliteLedger, gate: &Gate<'_>, source: Authority, manifest: [u8; 32]) -> Authority {
    let plan = Plan {
        operation: 101,
        source,
        candidate: source.instance + 1,
        reads_through: 1,
        change: Switch::Relocate { manifest },
    };
    gate.freeze(plan).unwrap();
    let mut replica = Replica::default();
    let head = replica.follow(db).unwrap();
    assert_eq!(gate.preview(plan, &replica).unwrap(), Preview::Ready);
    let owner = gate.commit(plan, &replica).unwrap();
    assert_eq!(gate.lookup(plan), Ok(Some(owner)));
    assert_eq!(owner.generation, source.generation + 1);
    assert!(owner.fence > source.fence);
    let state: Value = db
        .transact(|tx| Ok(serde_json::from_slice(&tx.get("cutover", "live")?.unwrap()).unwrap()))
        .unwrap();
    assert_eq!(state["mapping"], json!(manifest));
    assert_eq!(db.head().unwrap().revision, head.revision + 1);
    println!(
        "04 migration op={} digest={} generation={} head={} -> {}",
        plan.operation,
        hex(manifest),
        owner.generation,
        head.revision,
        head.revision + 1
    );
    owner
}

fn finish(
    s: &Service<impl Ledger>,
    port: &impl Ledger,
    r: Receipt,
    bg: Ticket,
    lease: res::Ticket,
    originals: &mut Originals,
) -> Ticket {
    team::accept(port);
    assert_eq!(r.task.0, lease.job);
    let accepted = Endpoint::bind(s, Antigravity, who(90, Role::Acceptor))
        .send(
            CommandId(40),
            Action::Update {
                task: r.task,
                expected_version: r.version,
                change: Change::Accept,
            },
        )
        .unwrap();
    assert_eq!((accepted.stage, accepted.revision), (Stage::Delivered, 2));
    let delivery = Instant::now();
    let proof = res::transact(port, |a| Ok(a.checkpoint(bg.task.0).unwrap().clone())).unwrap();
    s.verify_object(proof.digest).unwrap();
    let block = s
        .observe_task(ADMIN, bg.task)
        .unwrap()
        .status
        .blocked
        .unwrap();
    let resumed = res::transact(port, |a| {
        a.finish(lease, true)?;
        assert_eq!(a.released(lease, POOL)?, res::Phase::Done);
        let mut bad = proof.clone();
        bad.digest[0] ^= 1;
        assert!(a.resume(&bad).is_err());
        a.resume(&proof)?;
        let active = acquire(a, bg.task)?;
        assert_eq!(active.attempt, proof.ticket.attempt + 1);
        assert!(!a.writable(lease) && !a.writable(proof.ticket));
        assert!(!a.settle(proof.ticket, CALL, cost(7))?);
        Ok(active)
    })
    .unwrap();
    let unblock = Instant::now();
    s.signal(ADMIN, bg, Signal::Unblock(block)).unwrap();
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Active);
    let background = submit(
        s,
        bg,
        41,
        b"background resumed after reconciliation",
        originals,
    );
    let restored = unblock.elapsed();
    assert_eq!(background.stage, Stage::Reviewing);
    res::transact(port, |a| {
        a.finish(resumed, true)?;
        assert_eq!(a.released(resumed, POOL)?, res::Phase::Done);
        Ok(())
    })
    .unwrap();
    let run = s.advance(ADMIN, 16, &[]).unwrap();
    assert!(run.claimed.is_empty());
    assert_eq!(run.deliveries.len(), 3);
    assert!(
        run.deliveries
            .values()
            .all(|v| v.as_slice() == [accepted.sequence])
    );
    let [next] = run.registered[..] else {
        panic!("{run:?}")
    };
    let ready = Instant::now();
    let next_lease = res::transact(port, |a| {
        a.submit(request(next, Priority::P2, "observe"), None)?;
        acquire(a, next)
    })
    .unwrap();
    let run = s.advance(ADMIN, 17, &[lane(12, "observe")]).unwrap();
    println!(
        "05 unblock_to_submission_us={} delivery_to_claim_us={} ready_to_claim_us={}",
        restored.as_micros(),
        delivery.elapsed().as_micros(),
        ready.elapsed().as_micros()
    );
    let [ticket] = run.claimed[..] else {
        panic!("{run:?}")
    };
    assert_eq!((ticket.task, ticket.owner), (next, ActorId(12)));
    assert!(
        s.advance(ADMIN, 17, &[lane(12, "observe")])
            .unwrap()
            .claimed
            .is_empty()
    );
    println!(
        "05 delivered={accepted:?} background_fence={} -> {} resumed_event={} next={ticket:?} lease={}",
        proof.ticket.fence, resumed.fence, background.sequence, next_lease.fence
    );
    ticket
}

fn verify(
    db: &SqliteLedger,
    gate: &Gate<'_>,
    owner: Authority,
    originals: &Originals,
    next: Ticket,
) {
    let original = db.head().unwrap();
    let backup = db.backup(None).unwrap();
    let chain = verify_chain(PROJECT, original, &[&backup]).unwrap();
    let port = gate.port(owner, 1);
    let s = Service::new(gate.port(owner, 1));
    let snapshot = port.snapshot().unwrap();
    assert_eq!(snapshot, chain.snapshot().unwrap());
    let balance = |a: &mut res::Arbiter| a.balance(Budget::Account);
    let current = res::transact(&port, balance).unwrap();
    assert_eq!(current, res::transact(&chain, balance).unwrap());
    assert_eq!(
        (
            current.active,
            current.held.fee,
            current.spent.fee,
            current.remaining.fee
        ),
        (0, 0, 7, 3)
    );
    assert_eq!(team::view(&port, 17), team::view(&chain, 17));
    originals.check(&port);
    originals.check(&chain);
    let running = port
        .transact(|tx| res::logical_seat(tx, POOL))
        .unwrap()
        .unwrap();
    assert_eq!(running.1, res::Phase::Running);
    assert_eq!(
        chain.transact(|tx| res::logical_seat(tx, POOL)).unwrap(),
        Some(running)
    );
    let replay = Service::new(chain);
    for bytes in originals.0.values() {
        let digest = Sha256::digest(bytes).into();
        assert_eq!(s.verify_object(digest), Ok(bytes.len()));
        assert_eq!(replay.verify_object(digest), Ok(bytes.len()));
    }
    assert_eq!(board(&s), board(&replay));
    assert_eq!(s.progress(ADMIN), replay.progress(ADMIN));
    assert_eq!(
        Driver {
            service: &replay,
            coordinator: ADMIN,
            roster: &[]
        }
        .notify(Trigger::HistoryReplay, 17)
        .unwrap(),
        Default::default()
    );
    permissions(&s, next);
    permissions(&replay, next);
    let mut commands = Vec::new();
    for cmd in snapshot.commitments() {
        commands.push((cmd.id.0, cmd.outcome.result.map(|r| r.sequence)));
        assert_eq!(
            replay
                .lookup_bound(cmd.caller, cmd.context, cmd.id)
                .unwrap(),
            Some(cmd.outcome)
        );
        assert_eq!(
            s.issue_bound(cmd.caller, cmd.context, cmd.id, cmd.action.clone())
                .unwrap(),
            cmd.outcome
        );
    }
    permissions(&s, next);
    permissions(&replay, next);
    originals.check(&port);
    println!(
        "05 pre/post permissions current={next:?} prior_claims_closed=3 reviews_closed=4 proof_use=7 references={} command_to_event={commands:?}",
        originals.0.len()
    );
    assert_eq!(port.snapshot().unwrap(), snapshot);
    assert_eq!(db.head().unwrap(), original);
    println!(
        "05 replay heads={} -> {} journal={} events={} commands={} objects={} balance={current:?} board={:?}",
        original.revision,
        db.head().unwrap().revision,
        hex(original.digest),
        snapshot.events().len(),
        snapshot.commitments().len(),
        originals.0.len(),
        board(&s).items
    );
}

#[test]
fn round_one() {
    let winner = exercise(None);
    let other = exercise(Some(7 - winner));
    assert_ne!(winner, other);
}
fn exercise(first_actor: Option<u64>) -> u64 {
    let mut originals = Originals::default();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("ledger");
    let db = SqliteLedger::init(&path, PROJECT).unwrap();
    let gate = Gate::start(&db, 1, 1).unwrap();
    assert!(matches!(
        SqliteLedger::open(&path, PROJECT),
        Err(Fault::Busy)
    ));
    let old = gate.status().unwrap().0;
    let port = gate.port(old, 1);
    let s = Service::new(gate.port(old, 1));
    let (bg, work, lease) = setup(&port, &s, &mut originals, first_actor);
    let pending = review(root, &port, &s, work, &mut originals);
    tree::preview(root);
    let manifest = tree::manifest(root, &s, work.task);
    let digest = originals.seal(&s, &manifest);
    println!("04 preflight {}", String::from_utf8_lossy(&manifest));
    let (restarted, r) = restart::switch(&db, &gate, pending, lease, digest);
    let live = Service::new(gate.port(restarted, 1));
    assert_eq!(tree::manifest(root, &live, work.task), manifest);
    let owner = migrate(&db, &gate, restarted, digest);
    for stale in [old, restarted] {
        assert_eq!(
            gate.port(stale, 1).transact(|_| Ok(())),
            Err(Error::InvalidData)
        );
    }
    let migrated = Service::new(gate.port(owner, 1));
    assert_eq!(tree::manifest(root, &migrated, work.task), manifest);
    let next = finish(
        &migrated,
        &gate.port(owner, 1),
        r,
        bg,
        lease,
        &mut originals,
    );
    verify(&db, &gate, owner, &originals, next);
    work.owner.0
}

// Record the expected byte inventory at the inputs to Service::seal. Comparing
// two scans alone would accept the same missing object on both sides.
#[derive(Default)]
struct Originals(BTreeMap<String, Vec<u8>>);
impl Originals {
    fn seal(&mut self, s: &Service<impl Ledger>, bytes: &[u8]) -> [u8; 32] {
        let digest = Sha256::digest(bytes).into();
        assert!(self.0.insert(hex(digest), bytes.to_vec()).is_none());
        assert_eq!(s.seal(bytes), Ok(digest));
        digest
    }
    fn check(&self, port: &impl Ledger) {
        let (objects, index, mapping) = port
            .transact(|tx| {
                let cutover: Value =
                    serde_json::from_slice(&tx.get("cutover", "live")?.unwrap()).unwrap();
                let mapping: [u8; 32] = serde_json::from_value(cutover["mapping"].clone()).unwrap();
                Ok((
                    tx.scan("objects", None, usize::MAX)?,
                    tx.scan("proof_use", None, usize::MAX)?,
                    mapping,
                ))
            })
            .unwrap();
        let mut referenced = std::collections::BTreeSet::new();
        let mut expected = BTreeMap::new();
        let snapshot = port.snapshot().unwrap();
        for event in snapshot.events() {
            let r = event.receipt;
            let (d, kind) = match &event.action {
                Action::Update {
                    change: Change::Submit { digest, .. },
                    ..
                } => (*digest, json!("candidate")),
                Action::Respond {
                    binding,
                    evidence,
                    verdict,
                } => {
                    assert_eq!((binding.task, binding.revision), (r.task, r.revision));
                    assert!(referenced.contains(&binding.digest));
                    assert_eq!(
                        self.0[&hex(evidence.digest)],
                        serde_json::to_vec(&(binding, matches!(verdict, Verdict::Pass))).unwrap()
                    );
                    (evidence.digest, json!(evidence.kind))
                }
                _ => continue,
            };
            assert!(referenced.insert(d));
            expected.insert(
                format!("{d:02x?}"),
                serde_json::to_vec(&(r.task, r.sequence, kind)).unwrap(),
            );
        }
        // Three submissions and four review decisions. The other three objects
        // are the transfer manifest, checkpoint and original charge receipt.
        assert_eq!(expected.len(), 7);
        assert_eq!(index, expected.into_iter().collect::<Vec<_>>());
        let bg = snapshot
            .events()
            .iter()
            .find_map(|e| e.receipt.ticket)
            .unwrap();
        let proof = res::transact(port, |a| Ok(a.checkpoint(bg.task.0).unwrap().clone())).unwrap();
        let cp: sup::Checkpoint = serde_json::from_slice(&self.0[&hex(proof.digest)]).unwrap();
        assert_eq!((cp.goal, cp.next, cp.evidence.len()), (GOAL, proof.next, 1));
        assert_eq!(
            self.0[&hex(cp.evidence[0])],
            serde_json::to_vec(&(proof.ticket, CALL, cost(7))).unwrap()
        );
        referenced.extend([proof.digest, cp.evidence[0], mapping]);
        assert_eq!(referenced.len(), 10);
        assert_eq!(objects.len(), self.0.len());
        assert_eq!(self.0.len(), referenced.len());
        for digest in referenced {
            let key = hex(digest);
            let bytes = &self.0[&key];
            assert_eq!(<[u8; 32]>::from(Sha256::digest(bytes)), digest);
            let position = objects
                .binary_search_by_key(&key, |(k, _)| k.clone())
                .unwrap();
            assert_eq!(&objects[position].1, bytes);
        }
    }
}

fn permissions(s: &Service<impl Ledger>, next: Ticket) {
    let snapshot = s.inspect().unwrap();
    let mut closed = 0;
    let mut claims = 0;
    for event in snapshot.events() {
        match &event.action {
            Action::ClaimNext => {
                let ticket = event.receipt.ticket.unwrap();
                let who = who(ticket.owner.0, Role::Worker);
                let context = ctx(ticket.owner.0);
                assert_eq!((event.caller, event.context), (who, Some(context)));
                let holder = Endpoint::bind_checked(s, Antigravity, who, context);
                let wrong = Endpoint::bind_checked(s, Codex, who, ContextId(context.0 + 100));
                assert_eq!(
                    holder.lookup(event.command).unwrap().unwrap().result,
                    Ok(event.receipt)
                );
                assert!(wrong.lookup(event.command).unwrap().is_none());
                assert!(wrong.query(None, 10).unwrap().items.is_empty());
                let page = holder.query(None, 10).unwrap();
                if ticket == next {
                    assert_eq!(page.items.len(), 1);
                    assert_eq!(page.items[0].task, next.task);
                    assert_eq!(snapshot.get(next.task).unwrap().ticket(), Some(next));
                } else {
                    assert!(page.items.is_empty());
                    assert!(snapshot.get(ticket.task).unwrap().ticket().is_none());
                }
                claims += 1;
            }
            Action::Respond { binding: b, .. } => {
                let reviewer = Endpoint::bind_checked(s, ClaudeCode, event.caller, b.context);
                assert_eq!(
                    reviewer.lookup(event.command).unwrap().unwrap().result,
                    Ok(event.receipt)
                );
                assert_eq!(reviewer.packet(b.task, b.branch), Err(Error::NotAuthorized));
                assert!(reviewer.query(None, 10).unwrap().items.is_empty());
                closed += 1;
            }
            _ => {}
        }
    }
    assert_eq!((claims, closed), (4, 4));
}
