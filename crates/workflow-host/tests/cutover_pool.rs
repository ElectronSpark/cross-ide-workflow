//! Isolated end-to-end case. Neither coordinator can issue raw ledger commands.
use workflow_application::resources::{
    self, Budget, Cost, Demand, Gate as Step, Limit, Mode, Priority, Request,
};
use workflow_store::{
    SqliteLedger,
    cutover::{Change, Gate, Plan, Replica},
};

#[test]
fn lost_charge_receipt_blocks_switch_then_original_call_is_reconciled_and_next_job_runs() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("queue");
    let db = SqliteLedger::init(&path, "lab").unwrap();
    let gate = Gate::start(&db, 7, 1).unwrap();
    let old = gate.status().unwrap().0;
    let cost = |fee| Cost {
        calls: 1,
        tokens: 0,
        fee,
    };
    let issued = resources::transact(&gate.port(old, 1), |s| {
        s.pool("seat", &["desk-a", "desk-b"], 1, Mode::Logical)?;
        for limit in [
            Budget::Account,
            Budget::Project(1),
            Budget::Line(1, 1),
            Budget::Job(1),
        ] {
            s.limit(
                limit,
                Limit {
                    concurrent: 1,
                    total: cost(10),
                },
            )?;
        }
        s.submit(
            Request::new(1, 1, Priority::P4, vec![Demand::exclusive("desk-a")]),
            None,
        )?;
        let t = s.reserve()?.unwrap();
        s.confirm(t, "seat", true)?;
        s.gate(t, Step::Safe)?;
        assert!(s.reserve_call(t, 1, cost(10))?);
        s.submit(
            Request::new(2, 2, Priority::P1, vec![Demand::exclusive("desk-b")]),
            None,
        )?;
        assert!(s.reserve()?.is_none());
        Ok(t)
    })
    .unwrap();
    let plan = Plan {
        operation: 5,
        source: old,
        candidate: 8,
        reads_through: 1,
        change: Change::Restart,
    };
    gate.freeze(plan).unwrap();
    let mut replica = Replica::default();
    replica.follow(&db).unwrap();
    assert!(gate.commit(plan, &replica).is_err());
    assert!(resources::transact(&gate.port(old, 1), |s| s.reserve()).is_err());
    gate.cancel(plan).unwrap();
    drop(db);
    let db = SqliteLedger::open(&path, "lab").unwrap();
    let gate = Gate::open(&db).unwrap();
    assert!(gate.is_cancelled(plan).unwrap());
    assert!(gate.freeze(plan).is_err());
    assert!(
        gate.freeze(Plan {
            candidate: 9,
            ..plan
        })
        .is_err()
    );
    resources::transact(&gate.port(old, 1), |s| {
        assert!(s.settle(issued, 1, cost(7))?);
        s.finish(issued, true)?;
        Ok(())
    })
    .unwrap();
    let release = Plan {
        operation: 6,
        ..plan
    };
    gate.freeze(release).unwrap();
    replica.follow(&db).unwrap();
    assert!(gate.commit(release, &replica).is_err());
    gate.cancel(release).unwrap();
    resources::transact(&gate.port(old, 1), |s| s.released(issued, "seat")).unwrap();
    let final_plan = Plan {
        operation: 7,
        ..plan
    };
    gate.freeze(final_plan).unwrap();
    replica.follow(&db).unwrap();
    let new = gate.commit(final_plan, &replica).unwrap();
    assert!(resources::transact(&gate.port(old, 1), |s| s.reserve()).is_err());
    resources::transact(&gate.port(new, 1), |s| {
        assert!(!s.settle(issued, 1, cost(7))?);
        let balance = s.balance(Budget::Account)?;
        assert_eq!(
            (balance.active, balance.spent.fee, balance.remaining.fee),
            (0, 7, 3)
        );
        let next = s.reserve()?.unwrap();
        assert_eq!((next.project, next.job), (2, 2));
        assert!(next.fence > issued.fence);
        s.confirm(next, "seat", true)?;
        assert!(s.writable(next) && !s.writable(issued));
        Ok(())
    })
    .unwrap();
    assert_eq!(gate.commit(final_plan, &replica).unwrap(), new);
}
