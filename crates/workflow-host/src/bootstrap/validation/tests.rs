use super::*;
use workflow_store::MemoryLedger;

#[test]
fn strict_commands_reject_paths_and_ambiguous_ids() {
    assert!(
        check_call(br#"{"body":{"op":"revoke","approval":1,"approval":2,"reason":"test"}}"#)
            .is_err()
    );
    assert!(
        check_call(br#"{"body":{"op":"revoke","approval":1,"path":"../","reason":"test"}}"#)
            .is_err()
    );
}

fn sample() -> Store {
    let d = digest(b"fixture");
    let a = Approval {
        approval: 1,
        job: 1,
        group: 1,
        attempt: 1,
        run: Some(9),
        candidate: Some(d.clone()),
        profile: PROFILE.into(),
        scope: d.clone(),
        plan: d.clone(),
        commit: "a".repeat(40),
        tree: d.clone(),
        runner: d.clone(),
        host: d.clone(),
        steps: STEPS.map(String::from).to_vec(),
        timeout_secs: 100,
        parallel: 1,
        at: 100,
        until: 200,
        reason: "proof".into(),
        revoked: false,
        revocation: None,
        ticket: Some(1),
    };
    let r = Run {
        id: 1,
        job: 1,
        group: 1,
        attempt: 1,
        run: 9,
        approval: 1,
        candidate: d.clone(),
        review: d.clone(),
        plan: d.clone(),
        commit: a.commit.clone(),
        tree: d.clone(),
        runner: d.clone(),
        host: d.clone(),
        status: "passed".into(),
        trusted: true,
        started: 110,
        ended: Some(120),
        interrupted: None,
        reclaimed: true,
        unchanged: true,
        error: None,
        steps: STEPS
            .iter()
            .map(|k| StepResult {
                kind: (*k).into(),
                cases: BTreeMap::new(),
                plan: d.clone(),
                program: d.clone(),
                input: d.clone(),
                output: d.clone(),
                code: Some(0),
                elapsed_ms: 1,
                passed: true,
            })
            .collect(),
    };
    Store {
        approvals: vec![a],
        runs: vec![r],
    }
}

#[test]
fn exact_steps_require_a_single_frozen_plan() {
    let s = sample();
    let a = &s.approvals[0];
    let mut steps = s.runs[0]
        .steps
        .iter()
        .map(|n| (n.kind.clone(), n.plan.clone(), true))
        .collect::<Vec<_>>();
    steps.reverse();
    let check = |rows: &[(String, String, bool)]| queue::checks_passed(&a.steps, rows, &a.plan);
    assert!(check(&steps));
    assert!(!check(&steps[1..]));
    steps[0].2 = false;
    assert!(!check(&steps));
    steps[0].2 = true;
    steps[0].1 = digest(b"other");
    assert!(!check(&steps));
    steps[0] = steps[1].clone();
    assert!(!check(&steps));
}

#[test]
fn only_a_real_regression_is_usable_as_negative_evidence() {
    let mut s = sample();
    assert!(s.validate().is_ok());
    let r = &mut s.runs[0];
    r.status = "failed".into();
    r.steps[2].passed = false;
    r.steps[2].code = Some(101);
    assert!(r.verified());
    r.error = Some("environment".into());
    assert!(!r.verified());
    r.error = None;
    r.steps[2].code = Some(1);
    assert!(!r.verified());
    r.steps[2].code = Some(101);
    r.reclaimed = false;
    assert!(!r.verified());
    r.reclaimed = true;
    r.steps[0].plan = digest(b"new");
    assert!(s.validate().is_err());
}

#[test]
fn ledger_loss_and_cross_job_substitution_are_not_legacy() {
    let mut s = sample();
    MemoryLedger::default()
        .transact(|tx| {
            s.save(tx)?;
            assert_eq!(verification_records(tx, 1)?.len(), 1);
            assert!(verification_records(tx, 2)?.is_empty());
            tx.put("office", TIP, b"damaged".to_vec())?;
            assert!(Store::load(tx).is_err());
            Ok(())
        })
        .unwrap();
    s.runs[0].job = 2;
    assert!(s.validate().is_err());
    s.runs[0].job = 1;
    s.approvals[0].parallel = 2;
    assert!(s.validate().is_err());
    s.approvals[0].parallel = 1;
    s.approvals[0].ticket = None;
    assert!(s.validate().is_err());
}
