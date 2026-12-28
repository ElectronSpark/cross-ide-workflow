//! S5a 的独立仲裁库。外部扣费由第三方合成流水模拟，宿主不以预扣推定实耗。
use super::*;
use res::{Cost, Demand, Gate, Limit, Mode, Phase, Request, transact};
use rusqlite::{Connection, params};
const FEE: u64 = 7;
const CHILD: u64 = 15;
fn fee(fee: u64) -> Cost {
    Cost {
        fee,
        calls: 1,
        tokens: 0,
    }
}
fn vendor(root: &Path) -> Connection {
    Connection::open(root.join("simulated-meter.sqlite")).unwrap()
}
fn job(project: u64, t: Ticket) -> u64 {
    project * 1000 + t.task.0
}
pub(super) fn balance(db: &SqliteLedger) -> res::Balance {
    transact(db, |arb| arb.balance(Budget::Account)).unwrap()
}
// 合成收件端独立落盘。原工作票和操作号共同定位，主管库只封存证据，不替代收件。
#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct Pending {
    lost: Ticket,
    child: u64,
    bytes: Vec<u8>,
    requested: sup::Checkpoint,
    held: res::Ticket,
    seq: u64,
    late: [u8; 32],
    pool_head: Head,
    checkpoint: sup::Checkpoint,
}

fn inbox(root: &Path) -> Connection {
    Connection::open(root.join("signals.sqlite")).unwrap()
}
fn supervision(a: &SqliteLedger) -> sup::Supervision {
    a.transact(|tx| Ok(serde_json::from_slice(&tx.get("flow", "supervision")?.unwrap()).unwrap()))
        .unwrap()
}
pub(super) fn receive(root: &Path, a: &SqliteLedger, left: Ticket, seq: u64) -> Pending {
    let db = inbox(root);
    let query = |ticket: Ticket, n: u64| {
        db.query_row(
            "SELECT body, proof FROM inbox WHERE ticket=? AND op=?",
            params![serde_json::to_vec(&ticket).unwrap(), n],
            |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, Vec<u8>>(1)?)),
        )
    };
    assert!(matches!(
        query(left, seq + 1),
        Err(rusqlite::Error::QueryReturnedNoRows)
    ));
    assert!(matches!(
        query(
            Ticket {
                owner: ActorId(99),
                ..left
            },
            seq
        ),
        Err(rusqlite::Error::QueryReturnedNoRows)
    ));
    let (body, proof) = query(left, seq).unwrap();
    let record: Pending = serde_json::from_slice(&body).unwrap();
    let frozen: Pending = evidence(a, proof.try_into().unwrap());
    assert_eq!(serde_json::to_vec(&frozen).unwrap(), body);
    assert_eq!((record.lost, record.seq, record.child), (left, seq, CHILD));
    assert_eq!(record.requested.id, record.checkpoint.id + 1);
    assert_eq!(record.checkpoint.pending, [seq]);
    assert!(record.requested.pending.is_empty());
    assert!(record.requested.evidence.contains(&record.late));
    let original: (String, Ticket, u64, u64) = evidence(a, record.late);
    assert_eq!(serde_json::to_vec(&original).unwrap(), record.bytes);
    assert_eq!(original, ("late".into(), left, CHILD, seq));
    let state = a.snapshot().unwrap();
    let event = state
        .events()
        .iter()
        .find(|e| e.receipt.sequence == seq)
        .unwrap();
    assert_eq!(event.receipt.ticket, Some(left));
    record
}

pub(super) fn lose(
    root: &Path,
    a: &SqliteLedger,
    pool: &SqliteLedger,
    left: Ticket,
    other: Ticket,
    check: Digest,
) -> u64 {
    let s = Service::new(a);
    let seq = s
        .inspect()
        .unwrap()
        .events()
        .last()
        .unwrap()
        .receipt
        .sequence;
    let requests = [
        (1, left, Priority::P2, "device-a"),
        (2, other, Priority::P3, "device-b"),
    ];
    transact(pool, |arb| {
        arb.pool("device", &["device-a", "device-b"], 1, Mode::Logical)?;
        let limit = Limit {
            concurrent: 1,
            total: Cost {
                calls: 2,
                tokens: 0,
                fee: 10,
            },
        };
        arb.limit(Budget::Account, limit)?;
        for (project, t, priority, alias) in requests {
            let id = job(project, t);
            for scope in [
                Budget::Project(project),
                Budget::Line(project, 1),
                Budget::Job(id),
            ] {
                arb.limit(scope, limit)?;
            }
            arb.submit(
                Request::new(id, project, priority, vec![Demand::exclusive(alias)]),
                None,
            )?;
        }
        Ok(())
    })
    .unwrap();
    let gate = Barrier::new(2);
    let winners = thread::scope(|threads| {
        [1, 2]
            .map(|_| {
                threads.spawn(|| {
                    gate.wait();
                    transact(pool, |arb| arb.reserve()).unwrap()
                })
            })
            .into_iter()
            .filter_map(|j| j.join().unwrap())
            .collect::<Vec<_>>()
    });
    let held = only(&winners);
    assert_eq!((held.project, held.job), (1, job(1, left)));
    transact(pool, |arb| {
        assert_eq!(arb.confirm(held, "device", true)?, Phase::Running);
        arb.gate(held, Gate::Safe)?;
        assert!(arb.reserve_call(held, seq, fee(10))?);
        arb.gate(held, Gate::PendingEffect)
    })
    .unwrap();
    let mut checkpoint = sup::Checkpoint {
        id: 1,
        goal: 1,
        goal_version: 1,
        revision: 1,
        watermark: a.head().unwrap().revision,
        evidence: vec![seal(&s, &left), check],
        pending: vec![],
        remaining: 1,
        boundary: "before simulated charge".into(),
        next: "confirm by operation".into(),
    };
    s.signal(ADMIN, left, Signal::Save(checkpoint.clone()))
        .unwrap();
    s.signal(
        ADMIN,
        left,
        Signal::Start(sup::Child {
            id: CHILD,
            actor: ActorId(CHILD),
            session: CHILD,
            context: ctx(CHILD),
            role: 1,
            branch: 1,
            revision: 1,
        }),
    )
    .unwrap();
    checkpoint.id = 2;
    checkpoint.pending.push(seq);
    checkpoint.evidence.push(seal(&s, &(held, seq)));
    checkpoint.boundary = "reserved, query original only".into();
    checkpoint.watermark = a.head().unwrap().revision;
    s.signal(ADMIN, left, Signal::Save(checkpoint.clone()))
        .unwrap();
    for n in 1..seq {
        assert!(s.consume(ADMIN, "effects", n).unwrap());
    }
    s.begin_effect(ADMIN, seq, Intent::Charge(FEE)).unwrap();
    // 独立提交后丢失回执。此处不读回，也不向宿主结算。
    let meter = vendor(root);
    meter
        .execute_batch(
            "CREATE TABLE debits(op INTEGER PRIMARY KEY, job INTEGER, fence INTEGER, fee INTEGER)",
        )
        .unwrap();
    assert_eq!(
        meter
            .execute(
                "INSERT INTO debits VALUES(?,?,?,?)",
                params![seq, held.job, held.fence, FEE]
            )
            .unwrap(),
        1
    );
    drop(meter);
    // 未决操作冻结同槽的监督写入。断线和迟到原件在收件侧保留，核账后再记入监督。
    let bytes = serde_json::to_vec(&("late", left, CHILD, seq)).unwrap();
    let late = s.seal(&bytes).unwrap();
    let mut requested = checkpoint.clone();
    requested.id += 1;
    requested.boundary = "only after original charge and late child have been reconciled".into();
    requested.next = "submit".into();
    requested.pending.clear();
    requested.evidence.push(late);
    requested.watermark = a.head().unwrap().revision;
    let pending = Pending {
        held,
        seq,
        late,
        bytes,
        lost: left,
        child: CHILD,
        requested,
        pool_head: pool.head().unwrap(),
        checkpoint,
    };
    let db = inbox(root);
    db.execute_batch(
        "CREATE TABLE inbox(ticket BLOB,op INTEGER,body BLOB,proof BLOB,PRIMARY KEY(ticket,op))",
    )
    .unwrap();
    let proof = seal(&s, &pending);
    let save = || {
        db.execute(
            "INSERT INTO inbox VALUES(?,?,?,?)",
            params![
                serde_json::to_vec(&left).unwrap(),
                seq,
                serde_json::to_vec(&pending).unwrap(),
                proof.as_slice()
            ],
        )
    };
    assert_eq!(save().unwrap(), 1);
    assert_eq!(
        save().unwrap_err().sqlite_error_code(),
        Some(rusqlite::ErrorCode::ConstraintViolation)
    );
    drop(db);
    let head = a.head().unwrap();
    assert_eq!(s.signal(ADMIN, left, Signal::Lost), Err(Error::Pending));
    assert_eq!(
        s.signal(ADMIN, left, Signal::Save(pending.requested.clone())),
        Err(Error::Pending)
    );
    assert_eq!(
        s.signal(ADMIN, left, Signal::Return(CHILD, late)),
        Err(Error::Pending)
    );
    assert_eq!(
        s.begin_effect(ADMIN, seq, Intent::Charge(FEE)),
        Err(Error::Pending)
    );
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Pending);
    assert_eq!(a.head().unwrap(), head);
    eprintln!(
        "D2_LOST A={} B={} jobs={}/{} winner={} fence={} pending_op={} child={} checkpoint={} budget={:?}",
        left.task.0,
        other.task.0,
        held.job,
        job(2, other),
        held.project,
        held.fence,
        seq,
        CHILD,
        pending.checkpoint.id,
        balance(pool)
    );
    // 不把未决载荷、迟到摘要、票据映射或换点请求从进程内交给冷开路径。
    seq
}

impl Pending {
    fn lookup(&self, root: &Path) -> (u64, u64, u64, u64) {
        let m = vendor(root);
        let row: (u64, u64, u64, u64) = m
            .query_row(
                "SELECT op, job, fence, fee FROM debits WHERE op=?",
                [self.seq],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(row, (self.seq, self.held.job, self.held.fence, FEE));
        assert_eq!(
            m.query_row("SELECT count(*) FROM debits", [], |r| r.get::<_, u64>(0))
                .unwrap(),
            1
        );
        row
    }

    pub(super) fn reconcile(
        &self,
        root: &Path,
        a: &SqliteLedger,
        pool: &SqliteLedger,
        left: Ticket,
        other: Ticket,
    ) {
        let s = Service::new(a);
        let held = self.held;
        let seq = self.seq;
        let op = s.operation(ADMIN, seq).unwrap().unwrap();
        assert_eq!(
            (op.origin.task, op.result, op.intent),
            (left.task, Effect::Pending, Intent::Charge(FEE))
        );
        let watch = supervision(a);
        assert_eq!(watch.checkpoint(left.task), Some(&self.checkpoint));
        assert_eq!(watch.status(left.task).children, 1);
        assert!(!watch.status(left.task).parent_lost);
        assert!(s.verify_object(self.late).unwrap() > 0);
        assert_eq!(pool.head().unwrap(), self.pool_head);
        transact(pool, |arb| {
            assert_eq!(arb.ticket(held.job), Some(held));
            assert_eq!(arb.phase(job(2, other)), Some(Phase::Waiting));
            assert!(arb.reserve()?.is_none());
            assert!(!arb.reserve_call(held, seq, fee(10))?);
            assert!(arb.finish(held, true).is_err());
            let b = arb.balance(Budget::Account)?;
            assert_eq!(
                (b.active, b.held, b.spent.fee, b.remaining.fee),
                (1, fee(10), 0, 0)
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(pool.head().unwrap(), self.pool_head);
        let row = self.lookup(root);
        let proof = s
            .seal_receipt(seq, op.intent, true, &serde_json::to_vec(&row).unwrap())
            .unwrap();
        assert!(s.reconcile_effect(ADMIN, seq, op.intent, proof).unwrap());
        assert!(!s.reconcile_effect(ADMIN, seq, op.intent, proof).unwrap());
        transact(pool, |arb| {
            assert!(arb.settle(held, seq, fee(row.3))?);
            assert!(!arb.settle(held, seq, fee(row.3))?);
            arb.gate(held, Gate::Safe)?;
            arb.finish(held, true)?;
            assert!(arb.reserve()?.is_none());
            assert_eq!(arb.released(held, "device")?, Phase::Done);
            let second = arb.reserve()?.unwrap();
            assert_eq!((second.project, second.job), (2, job(2, other)));
            assert!(second.fence > held.fence);
            arb.confirm(second, "device", true)?;
            assert!(!arb.writable(held) && arb.writable(second));
            assert!(
                arb.reserve_call(second, seq + 1, fee(4))
                    .unwrap_err()
                    .contains("account")
            );
            arb.gate(second, Gate::Safe)?;
            arb.finish(second, true)?;
            assert_eq!(arb.released(second, "device")?, Phase::Done);
            eprintln!(
                "D2_FENCE holder=A:{} successor=B:{} over_budget=blocked",
                held.fence, second.fence
            );
            Ok(())
        })
        .unwrap();
        s.signal(ADMIN, self.lost, Signal::Lost).unwrap();
        assert_eq!(
            s.signal(ADMIN, left, Signal::Return(self.child, self.late)),
            Ok(SignalResult::Returned(sup::Receipt::Late))
        );
        assert_eq!(
            s.signal(ADMIN, left, Signal::Reconnect(true)),
            Err(Error::Pending)
        );
        assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Checkpoint);
        assert_eq!(
            s.signal(ADMIN, left, Signal::Return(self.child, self.late)),
            Ok(SignalResult::Returned(sup::Receipt::Duplicate))
        );
        assert!(s.observe_task(ADMIN, left.task).unwrap().status.parent_lost);
        s.signal(
            ADMIN,
            left,
            Signal::Release {
                child: CHILD,
                reconciled: true,
                released: true,
            },
        )
        .unwrap();
        s.signal(ADMIN, left, Signal::Reconnect(true)).unwrap();
        assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Active);
        let status = s.observe_task(ADMIN, left.task).unwrap().status;
        assert!(!status.parent_lost && status.children == 0);
        assert_eq!(s.effect(ADMIN, seq), Ok(Some(proof)));
        assert_eq!(balance(pool).active, 0);
        assert_eq!(
            s.signal(ADMIN, left, Signal::Save(self.requested.clone())),
            Ok(SignalResult::Saved)
        );
        self.verify(root, a, pool);
        eprintln!(
            "D2_INBOX op={seq} restored_ticket={} requested={} saved={} original_bytes={} pending_after={}",
            self.lost.task.0,
            self.requested.id,
            supervision(a).checkpoint(left.task).unwrap().id,
            self.bytes.len(),
            self.requested.pending.len()
        );
        eprintln!(
            "D2_CHILD A={} child={} pending_signals=blocked late=Late replay=Duplicate resumed=Active debits=1 fee={}",
            left.task.0, CHILD, row.3
        );
    }

    pub(super) fn verify(&self, root: &Path, a: &SqliteLedger, pool: &SqliteLedger) {
        let row = self.lookup(root);
        assert_eq!(
            supervision(a).checkpoint(self.lost.task),
            Some(&self.requested)
        );
        let s = Service::new(a);
        let head = a.head().unwrap();
        let intent = Intent::Charge(row.3);
        let proof = s
            .seal_receipt(self.seq, intent, true, &serde_json::to_vec(&row).unwrap())
            .unwrap();
        assert_eq!(s.effect(ADMIN, self.seq), Ok(Some(proof)));
        assert_eq!(
            s.begin_effect(ADMIN, self.seq, intent),
            Err(Error::CommandConflict)
        );
        assert!(!s.reconcile_effect(ADMIN, self.seq, intent, proof).unwrap());
        assert_eq!(a.head().unwrap(), head);
        let b = balance(pool);
        assert_eq!(
            (b.active, b.held.fee, b.spent, b.remaining.fee),
            (0, 0, fee(row.3), 3)
        );
        assert!(!transact(pool, |arb| arb.settle(self.held, self.seq, fee(row.3))).unwrap());
    }
}
