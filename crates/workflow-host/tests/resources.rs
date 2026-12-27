//! S5a：宿主可信事件、独立仲裁账本和合成资源。没有硬件及模型调用。
use std::{collections::BTreeMap, sync::Barrier, thread};
use workflow_application::resources::{Priority::*, *};
use workflow_store::SqliteLedger;

fn arbiter(size: u64) -> Arbiter {
    let mut a = Arbiter::default();
    a.pool("device", &["left", "right"], size, Mode::Logical)
        .unwrap();
    a.pool("lane", &[], 8, Mode::Logical).unwrap();
    a
}

fn ask(id: u64, p: Priority, units: u64) -> Request {
    Request::new(id, 1, p, vec![Demand::shared("device", units)])
}

fn take(a: &mut Arbiter, id: u64) -> Ticket {
    let t = a.reserve().unwrap().unwrap();
    assert_eq!(t.job, id);
    while a.phase(id) == Some(Phase::Reserved) {
        let p = a.next_pool(t).unwrap().to_string();
        a.confirm(t, &p, true).unwrap();
    }
    assert!(a.writable(t));
    a.gate(t, Gate::Safe).unwrap();
    t
}

fn done(a: &mut Arbiter, t: Ticket) {
    a.finish(t, true).unwrap();
    while a.phase(t.job) == Some(Phase::Releasing) {
        let p = a.next_pool(t).unwrap().to_string();
        a.released(t, &p).unwrap();
    }
    assert_eq!(a.phase(t.job), Some(Phase::Done));
}

fn fee(amount: u64) -> Cost {
    Cost {
        calls: 1,
        tokens: 10,
        fee: amount,
    }
}

fn funded() -> Arbiter {
    let mut a = arbiter(2);
    for scope in [
        Budget::Account,
        Budget::Project(1),
        Budget::Line(1, 1),
        Budget::Job(1),
        Budget::Job(2),
    ] {
        let cap = if scope == Budget::Project(1) { 15 } else { 20 };
        a.limit(
            scope,
            Limit {
                concurrent: 2,
                total: Cost {
                    calls: 4,
                    tokens: 40,
                    fee: cap,
                },
            },
        )
        .unwrap();
    }
    a
}

#[test]
fn c5_c6_only_a_safe_holder_can_yield_and_old_receipts_cannot_rebill() {
    let mut a = funded();
    a.submit(ask(1, P4, 2), None).unwrap();
    let old = take(&mut a, 1);
    a.submit(ask(2, P1, 1), None).unwrap();
    for gate in [
        Gate::Committing,
        Gate::Reviewing,
        Gate::Handoff,
        Gate::PendingEffect,
        Gate::Unverified,
    ] {
        a.gate(old, gate).unwrap();
        assert!(a.request_yield(2).is_err());
    }
    a.gate(old, Gate::Safe).unwrap();
    a.reserve_call(old, 101, fee(10)).unwrap();
    assert!(a.request_yield(2).is_err());
    assert!(a.finish(old, true).is_err());
    a.settle(old, 101, fee(7)).unwrap();
    assert_eq!(a.request_yield(2).unwrap(), vec![old]);
    a.answer_yield(old, 2, None).unwrap();
    assert!(a.writable(old));
    a.request_yield(2).unwrap();
    let cp = Checkpoint {
        ticket: old,
        digest: [1; 32],
        next: "step-2".into(),
    };
    a.gate(old, Gate::Committing).unwrap();
    assert!(a.answer_yield(old, 2, Some(cp.clone())).is_err());
    a.gate(old, Gate::Safe).unwrap();
    a.answer_yield(old, 2, Some(cp.clone())).unwrap();
    assert!(a.resume(&cp).is_err());
    assert!(!a.writable(old));
    assert_eq!(a.reserve().unwrap(), None);
    a.released(old, "device").unwrap();
    let urgent = take(&mut a, 2);
    let legacy = serde_json::to_vec(&a).unwrap();
    assert!(
        !std::str::from_utf8(&legacy)
            .unwrap()
            .contains("\"recovery\"")
    );
    let mut a: Arbiter = serde_json::from_slice(&legacy).unwrap();
    assert_eq!(serde_json::to_vec(&a).unwrap(), legacy);
    let mut drift = cp.clone();
    drift.digest = [2; 32];
    assert!(a.resume(&drift).is_err());
    a.resume(&cp).unwrap();
    done(&mut a, urgent);
    let new = take(&mut a, 1);
    assert_eq!(new.revision, old.revision);
    assert_eq!(new.attempt, old.attempt + 1);
    assert_eq!(a.checkpoint(1), Some(&cp));
    assert!(!a.writable(old));
    assert!(!a.settle(old, 101, fee(7)).unwrap());
    assert!(a.reserve_call(new, 101, fee(10)).is_err());
    let balance = a.balance(Budget::Account).unwrap();
    assert_eq!(balance.spent, fee(7));
    assert_eq!(balance.active, 0);
}

#[test]
fn c5_multiple_holders_must_all_be_safe_and_other_waiters_keep_their_rank() {
    let mut a = arbiter(2);
    for id in 1..=2 {
        a.submit(ask(id, P4, 1), None).unwrap();
    }
    let t1 = take(&mut a, 1);
    let t2 = take(&mut a, 2);
    a.submit(ask(3, P1, 2), None).unwrap();
    a.gate(t1, Gate::Committing).unwrap();
    assert!(a.request_yield(3).is_err());
    a.gate(t1, Gate::Safe).unwrap();
    a.submit(ask(4, P1, 1), None).unwrap();
    assert!(a.request_yield(3).is_err());
    assert!(a.request_yield(4).is_err());
    a.revoke(4).unwrap();
    assert_eq!(a.request_yield(3).unwrap(), vec![t1, t2]);
    for ticket in [t1, t2] {
        let cp = Checkpoint {
            ticket,
            digest: [1; 32],
            next: "continue".into(),
        };
        a.answer_yield(ticket, 3, Some(cp)).unwrap();
        a.released(ticket, "device").unwrap();
    }
    take(&mut a, 3);
}

fn completed_steps() -> Vec<RecoveryStep> {
    use RecoveryMode::*;
    [
        ("校验包", vec![], Reuse),
        (
            "测试台",
            vec![],
            Reconfigure {
                parameters: [10; 32],
            },
        ),
        ("临时数据", vec![0], Rebuild),
        ("测量", vec![1, 2], Rebuild),
        ("独立对照", vec![0, 1], Reuse),
        ("汇总", vec![3, 4], Rebuild),
    ]
    .into_iter()
    .enumerate()
    .map(|(i, (name, parents, mode))| RecoveryStep {
        name: name.into(),
        parents,
        mode,
        evidence: StepEvidence {
            input: [i as u8 + 1; 32],
            version: 1,
            output: [i as u8 + 21; 32],
        },
    })
    .collect()
}

fn recovery_case() -> (Arbiter, Ticket) {
    let mut a = arbiter(1);
    let mut request = ask(40, P4, 1);
    request.demands.push(Demand::exclusive("lane"));
    a.submit(request, None).unwrap();
    let old = take(&mut a, 40);
    a.submit(ask(41, P1, 1), None).unwrap();
    (a, old)
}

#[test]
fn s78b_yield_refusal_bad_dependencies_and_unreadable_evidence_preserve_the_ticket() {
    let (mut a, old) = recovery_case();
    let mut steps = completed_steps();
    steps[1].parents.push(2);
    assert!(a.prepare_recovery(old, steps, "提交").is_err());
    let mut steps = completed_steps();
    steps[5].mode = RecoveryMode::NonPreemptible;
    a.prepare_recovery(old, steps, "提交").unwrap();
    assert!(a.request_yield(41).is_err());
    let point = a.prepare_recovery(old, completed_steps(), "提交").unwrap();
    assert_eq!(a.request_yield(41).unwrap(), [old]);
    a.answer_yield(old, 41, None).unwrap();
    assert!(a.writable(old));
    assert!(a.answer_yield(old, 41, Some(point.clone())).is_err());
    a.request_yield(41).unwrap();
    let mut drift = point.clone();
    drift.digest[0] ^= 1;
    assert!(a.answer_yield(old, 41, Some(drift)).is_err());
    a.gate(old, Gate::PendingEffect).unwrap();
    assert!(a.answer_yield(old, 41, Some(point)).is_err());
    assert_eq!(a.ticket(40), Some(old));
    assert_eq!(a.phase(40), Some(Phase::Running));
    assert_eq!(a.reserve().unwrap(), None);
}

#[test]
fn s78b_restore_checks_original_effect_and_fresh_bundle_then_redoes_only_dependents() {
    let (mut a, old) = recovery_case();
    let steps = completed_steps();
    let point = a.prepare_recovery(old, steps.clone(), "提交").unwrap();
    a.request_yield(41).unwrap();
    a.answer_yield(old, 41, Some(point.clone())).unwrap();
    assert_eq!(a.released(old, "lane").unwrap(), Phase::Releasing);
    assert!(a.resume_checked(&point, Gate::Safe).is_err());
    assert_eq!(a.reserve().unwrap(), None);
    assert_eq!(a.released(old, "device").unwrap(), Phase::Parked);
    let urgent = take(&mut a, 41);
    let mut a: Arbiter = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert!(a.resume(&point).is_err());
    assert!(a.resume_checked(&point, Gate::PendingEffect).is_err());
    a.stop(true);
    assert!(a.resume_checked(&point, Gate::Safe).is_err());
    a.stop(false);
    assert_eq!(a.phase(40), Some(Phase::Parked));
    a.resume_checked(&point, Gate::Safe).unwrap();
    assert_eq!(a.reserve().unwrap(), None);
    done(&mut a, urgent);
    let new = a.reserve().unwrap().unwrap();
    assert_eq!(
        (new.job, new.revision, new.attempt),
        (40, old.revision, old.attempt + 1)
    );
    assert!(new.fence > old.fence);
    let mut readings = steps
        .iter()
        .map(|s| (s.name.clone(), StepReading::Present(s.evidence)))
        .collect::<BTreeMap<_, _>>();
    a.confirm(new, "device", true).unwrap();
    assert!(a.restore(new, &point, &readings).is_err());
    a.confirm(new, "lane", true).unwrap();
    assert!(a.restore(new, &point, &readings).is_err());
    a.gate(new, Gate::Safe).unwrap();
    assert!(a.restore(old, &point, &readings).is_err());
    assert!(!a.writable(old) && !a.writable(new));
    assert!(a.finish(new, true).is_err());
    let mut intact = a.clone();
    let all = intact.restore(new, &point, &readings).unwrap();
    assert_eq!(all.reuse.len(), 6);
    assert!(all.redo.is_empty() && all.reconfigured.is_empty());
    let mut revoked = a.clone();
    revoked.revoke(40).unwrap();
    assert!(revoked.restore(new, &point, &readings).is_err());
    readings.remove("临时数据");
    assert!(a.restore(new, &point, &readings).is_err());
    readings.insert("临时数据".into(), StepReading::Lost);
    let mut drift = steps[1].evidence;
    drift.output = [99; 32];
    readings.insert("测试台".into(), StepReading::Present(drift));
    assert!(a.restore(new, &point, &readings).is_err());
    for (parameters, measured) in [([11; 32], steps[1].evidence), ([10; 32], drift)] {
        readings.insert(
            "测试台".into(),
            StepReading::Reconfigured {
                parameters,
                measured,
            },
        );
        assert!(a.restore(new, &point, &readings).is_err());
    }
    readings.insert(
        "测试台".into(),
        StepReading::Reconfigured {
            parameters: [10; 32],
            measured: steps[1].evidence,
        },
    );
    readings.insert("校验包".into(), StepReading::Lost);
    assert!(a.restore(new, &point, &readings).is_err());
    assert!(!a.writable(new));
    readings.insert("校验包".into(), StepReading::Present(steps[0].evidence));
    let plan = a.restore(new, &point, &readings).unwrap();
    assert_eq!(plan.reuse, ["校验包", "独立对照"]);
    assert_eq!(plan.reconfigured, ["测试台"]);
    assert_eq!(plan.redo, ["临时数据", "测量", "汇总"]);
    assert_eq!(plan.next, "提交");
    assert!(a.writable(new) && !a.writable(old));
    assert!(a.restore(new, &point, &readings).is_err());
    let a: Arbiter = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert_eq!(a.recovery_plan(new), Some(&plan));
    assert_eq!(a.recovery_plan(old), None);
}

#[test]
fn h2_siblings_share_all_ancestors_and_revoke_preserves_unsettled_calls() {
    let mut a = funded();
    for id in 1..=2 {
        a.submit(ask(id, P2, 1), None).unwrap();
    }
    let t = take(&mut a, 1);
    let other = take(&mut a, 2);
    assert!(a.reserve_call(t, 101, fee(10)).unwrap());
    assert!(!a.reserve_call(t, 101, fee(10)).unwrap());
    assert!(a.reserve_call(other, 101, fee(10)).is_err());
    let before = serde_json::to_vec(&a).unwrap();
    assert!(a.reserve_call(other, 102, fee(6)).is_err());
    assert_eq!(before, serde_json::to_vec(&a).unwrap());
    assert!(
        a.reserve_call(
            other,
            102,
            Cost {
                tokens: 41,
                ..fee(5)
            }
        )
        .is_err()
    );
    a.revoke(1).unwrap();
    assert!(a.reserve_call(t, 103, fee(1)).is_err());
    assert!(a.finish(t, false).is_err());
    assert_eq!(a.balance(Budget::Job(1)).unwrap().held, fee(10));
    a.stop(true);
    assert!(a.settle(other, 101, fee(7)).is_err());
    assert!(a.settle(t, 101, fee(11)).is_err());
    assert!(a.settle(t, 101, fee(7)).unwrap());
    assert!(!a.settle(t, 101, fee(7)).unwrap());
    assert!(a.settle(t, 101, fee(8)).is_err());
    a.finish(t, false).unwrap();
    a.released(t, "device").unwrap();
    a.stop(false);
    assert!(a.reserve_call(other, 102, fee(8)).unwrap());
    a.settle(other, 102, fee(8)).unwrap();
    for scope in [Budget::Account, Budget::Project(1), Budget::Line(1, 1)] {
        let b = a.balance(scope).unwrap();
        assert_eq!(b.active, 0);
        assert_eq!(b.held, Cost::default());
        assert_eq!(
            b.spent,
            Cost {
                calls: 2,
                tokens: 20,
                fee: 15
            }
        );
        assert_eq!(
            b.remaining.fee,
            if scope == Budget::Project(1) { 0 } else { 5 }
        );
    }
    assert_eq!(a.balance(Budget::Job(1)).unwrap().spent, fee(7));
    assert_eq!(a.balance(Budget::Job(2)).unwrap().spent, fee(8));
}

#[test]
fn local_exercise_verifies_real_transitions() {
    let rows = exercise().unwrap();
    assert!(!rows.is_empty());
    for row in rows {
        println!("{row}");
    }
}

#[test]
fn h1_same_numbers_on_another_ledger_do_not_convey_ownership() {
    let temp = tempfile::tempdir().unwrap();
    let init = |dir: &str| {
        let store = SqliteLedger::init(&temp.path().join(dir), "demo").unwrap();
        let ticket = transact(&store, |a| {
            a.pool("device", &[], 1, Mode::Logical)?;
            a.submit(ask(1, P2, 1), None)?;
            Ok(take(a, 1))
        })
        .unwrap();
        (store, ticket)
    };
    let (_left, old) = init("left");
    let (right, current) = init("right");
    assert_eq!(old.fence, current.fence);
    assert_ne!(old, current);
    transact(&right, |a| {
        assert!(!a.writable(old));
        assert!(a.finish(old, true).is_err());
        assert!(a.writable(current));
        Ok(())
    })
    .unwrap();
}

#[test]
fn c3_live_and_reserved_capacity_are_counted_together() {
    let mut a = arbiter(8);
    for id in 1..=4 {
        a.submit(ask(id, P2, if id == 1 { 4 } else { 2 }), None)
            .unwrap();
    }
    let t = take(&mut a, 1);
    let pending = a.reserve().unwrap().unwrap();
    assert_eq!(pending.job, 2);
    take(&mut a, 3);
    assert_eq!(a.reserve().unwrap(), None);
    assert!(a.writable(t));
    a.confirm(pending, "device", false).unwrap();
    take(&mut a, 4);
}

#[test]
fn c1_aging_excludes_pauses_and_emergency_cannot_bypass_a_stop() {
    let mut a = arbiter(1);
    a.submit(ask(1, P4, 1), None).unwrap();
    a.advance(1799).unwrap();
    a.stop(true);
    a.advance(7199).unwrap();
    assert_eq!(a.effective(1), Some(P4));
    let mut proof = Emergency {
        approver: 3,
        project: 2,
        job: 2,
        until: 7201,
    };
    assert!(a.submit(ask(2, P0, 1), Some(proof)).is_err());
    proof.project = 1;
    a.submit(ask(2, P0, 1), Some(proof)).unwrap();
    assert_eq!(a.reserve().unwrap(), None);
    a.stop(false);
    a.advance(7200).unwrap();
    assert_eq!(a.effective(1), Some(P3));
    let t = a.reserve().unwrap().unwrap();
    assert_eq!(t.job, 2);
    a.advance(7201).unwrap();
    assert_eq!(a.confirm(t, "device", true).unwrap(), Phase::Releasing);
    assert!(!a.writable(t));
    a.released(t, "device").unwrap();
    assert!(a.advance(7199).is_err());
    take(&mut a, 1);
}

#[test]
fn c2_transitive_inheritance_is_temporary_and_cycle_is_rejected() {
    let mut a = arbiter(1);
    for (id, p) in [(1, P4), (2, P3), (3, P1)] {
        a.submit(ask(id, p, 1), None).unwrap();
    }
    a.dependencies(2, [1].into()).unwrap();
    a.dependencies(3, [2].into()).unwrap();
    assert_eq!(a.effective(1), Some(P1));
    assert!(a.dependencies(1, [3].into()).is_err());
    a.revoke(3).unwrap();
    assert_eq!(a.effective(1), Some(P3));
    a.dependencies(2, [].into()).unwrap();
    assert_eq!(a.effective(1), Some(P4));
    take(&mut a, 2);
}

#[test]
fn c2_three_actual_bypasses_protect_only_the_starved_pool() {
    let mut a = arbiter(2);
    a.submit(ask(1, P2, 1), None).unwrap();
    let t = take(&mut a, 1);
    a.submit(ask(2, P1, 2), None).unwrap();
    for _ in 0..5 {
        assert_eq!(a.reserve().unwrap(), None);
    }
    for id in 3..6 {
        a.submit(ask(id, P2, 1), None).unwrap();
        let small = take(&mut a, id);
        assert!(a.writable(t));
        done(&mut a, small);
    }
    a.submit(ask(6, P2, 1), None).unwrap();
    assert_eq!(a.reserve().unwrap(), None);
    a.submit(
        Request::new(7, 1, P3, vec![Demand::shared("lane", 1)]),
        None,
    )
    .unwrap();
    take(&mut a, 7);
    done(&mut a, t);
    take(&mut a, 2);
}

#[test]
fn c3_alias_and_ancestor_locks_keep_their_boundaries() {
    let mut a = arbiter(3);
    assert!(a.pool("other", &["left"], 1, Mode::Logical).is_err());
    let mut bad = ask(1, P2, 1);
    bad.demands.push(Demand::shared("left", 2));
    assert!(a.submit(bad, None).is_err());
    let mut bad = ask(1, P2, 1);
    bad.scope = Some("repo/../src".into());
    assert!(a.submit(bad, None).is_err());
    for (id, scope) in [
        (1, "REPO\\src"),
        (2, "repo/src/sub"),
        (3, "repo"),
        (4, "repo/src2"),
    ] {
        let mut req = ask(id, P2, 1);
        req.scope = Some(scope.into());
        req.demands.push(Demand::shared("right", 1));
        a.submit(req, None).unwrap();
    }
    let held = take(&mut a, 1);
    take(&mut a, 4);
    a.submit(ask(5, P3, 1), None).unwrap();
    take(&mut a, 5);
    done(&mut a, held);
    take(&mut a, 2);
}

#[test]
fn c4_partial_failure_compensates_in_reverse_and_lost_release_survives_restart() {
    let mut a = arbiter(1);
    a.pool("sensor", &[], 1, Mode::Observed).unwrap();
    a.pool("test", &[], 1, Mode::Controlled).unwrap();
    a.attest("sensor", 10).unwrap();
    let mut r = ask(1, P2, 1);
    r.demands
        .extend([Demand::exclusive("test"), Demand::exclusive("sensor")]);
    a.submit(r, None).unwrap();
    assert_eq!(a.reserve().unwrap(), None);
    a.attest("test", 100).unwrap();
    let t = a.reserve().unwrap().unwrap();
    a.confirm(t, "device", true).unwrap();
    assert!(a.confirm(t, "device", true).is_err());
    a.confirm(t, "sensor", true).unwrap();
    assert_eq!(a.confirm(t, "test", false).unwrap(), Phase::Releasing);
    assert!(a.released(t, "device").is_err());
    a.released(t, "sensor").unwrap();
    a.disconnect(t).unwrap();
    a.submit(ask(2, P1, 1), None).unwrap();
    let mut b: Arbiter = serde_json::from_slice(&serde_json::to_vec(&a).unwrap()).unwrap();
    assert_eq!(b.reserve().unwrap(), None);
    assert!(!b.writable(t));
    b.released(t, "device").unwrap();
    assert_eq!(b.phase(1), Some(Phase::Cancelled));
    take(&mut b, 2);
    b.attest("test", 0).unwrap();
    b.advance(10).unwrap();
    for (id, p) in [(3, "sensor"), (4, "test")] {
        b.submit(Request::new(id, 1, P2, vec![Demand::exclusive(p)]), None)
            .unwrap();
    }
    assert_eq!(b.reserve().unwrap(), None);
    b.attest("sensor", 11).unwrap();
    take(&mut b, 3);
}

#[test]
fn h1_two_sqlite_clients_cannot_grant_the_same_device_after_disconnect() {
    let parent = tempfile::tempdir().unwrap();
    let dir = parent.path().join("arbiter");
    let store = SqliteLedger::init(&dir, "test").unwrap();
    transact(&store, |a| {
        a.pool("device", &["left", "right"], 1, Mode::Logical)
    })
    .unwrap();
    let barrier = Barrier::new(2);
    let grants = thread::scope(|s| {
        let handles = [(1, "left"), (2, "right")].map(|(id, alias)| {
            let barrier = &barrier;
            let store = &store;
            s.spawn(move || {
                barrier.wait();
                transact(store, |a| {
                    a.submit(
                        Request::new(id, id, P2, vec![Demand::exclusive(alias)]),
                        None,
                    )?;
                    a.reserve()
                })
                .unwrap()
            })
        });
        handles.map(|h| h.join().unwrap())
    });
    let grants = grants.into_iter().flatten().collect::<Vec<_>>();
    assert_eq!(grants.len(), 1);
    let winner = grants[0];
    transact(&store, |a| a.disconnect(winner)).unwrap();
    drop(store);
    let store = SqliteLedger::open(&dir, "test").unwrap();
    transact(&store, |a| {
        assert_eq!(a.ticket(winner.job), Some(winner));
        assert_eq!(a.reserve()?, None);
        assert_eq!(a.confirm(winner, "device", true)?, Phase::Releasing);
        assert_eq!(a.reserve()?, None);
        a.released(winner, "device")?;
        Ok(())
    })
    .unwrap();
    let failed: Result<(), String> = transact(&store, |a| {
        assert!(a.reserve()?.is_some());
        Err("模拟工程提交失败".into())
    });
    assert!(failed.is_err());
    transact(&store, |a| {
        let next = take(a, 3 - winner.job);
        assert!(next.fence > winner.fence);
        assert_ne!(next.project, winner.project);
        assert!(!a.writable(winner));
        assert!(a.released(winner, "device").is_err());
        Ok(())
    })
    .unwrap();
}
