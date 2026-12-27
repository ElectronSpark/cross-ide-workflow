use super::*;

fn run(id: u64, ok: bool) -> Value {
    let stamp = |v| format!("{v:064x}");
    let steps=["scope","format","test","clippy","build","gui","diff","boundary","cleanup"].into_iter().map(|kind|{
        let pass=kind!="test" || ok;
        let key=|s:&str|format!("{:x}",Sha256::digest(s.as_bytes()));
        let cases=if kind=="test"{json!({(key("regression")):ok,(key("adjacent")):true})}else{json!({})};
        json!({"kind":kind,"cases":cases,"plan":stamp(id),"passed":pass,"code":if pass {0}else{101},"program":stamp(32),"input":stamp(id),"output":stamp(id+1)})
    }).collect::<Vec<_>>();
    json!({"id":id,"approval":id,"job":1,"attempt":1,"run":3,"candidate":stamp(31),"review":stamp(30),
        "plan":stamp(id),"tree":stamp(id),"runner":stamp(22),"host":stamp(21),"commit":format!("{id:040x}"),
        "status":if ok {"passed"}else{"failed"},"trusted":true,"unchanged":true,"reclaimed":true,"revoked":false,
        "error":null,"started":id,"ended":id,"until":u64::MAX,"steps":steps})
}
fn catalog() -> Catalog {
    let mut c = Catalog::default();
    for (id, ok) in [
        (1, false),
        (2, true),
        (3, false),
        (4, false),
        (5, false),
        (6, true),
    ] {
        c.proofs.insert(id, Proof::read(&run(id, ok)).unwrap());
        c.cases.insert(id, run(id, ok)["steps"][2]["cases"].clone());
    }
    c
}
fn open(before: u64, cause: &str) -> Change {
    Change::Open(Original {
        job: 1,
        before,
        symptom: "button unavailable".into(),
        input: "press".into(),
        expected: "enabled".into(),
        actual: "disabled".into(),
        cause: cause.into(),
        failed_plan: "refresh".into(),
        guard: "regression".into(),
        adjacent: "adjacent".into(),
        owner: "controller".into(),
        limit: 3,
    })
}
fn record(id: u64, evidence: u64) -> Change {
    Change::Record {
        id,
        version: 1,
        evidence,
        change: "replace stale lookup".into(),
        finding: "stale role".into(),
    }
}
fn link(id: u64, kind: Relation) -> Change {
    Change::Link {
        id,
        version: 1,
        other: 1,
        kind,
        reason: "compared original runs".into(),
    }
}

#[test]
fn expired_approval_is_historical_only_even_for_a_passing_run() {
    let mut b = Book::default();
    let mut c = catalog();
    let mut check = run(2, true);
    check["until"] = json!(5);
    c.proofs.insert(2, Proof::read_at(&check, 4).unwrap());
    b.change(open(1, "stale role"), &c, 2).unwrap();
    b.change(record(1, 2), &c, 3).unwrap();
    assert_eq!(b.cases[0].decision(&c), "verified");
    c.proofs.remove(&2);
    for at in [5, 6] {
        assert!(Proof::read_at(&check, at).is_none());
        assert_eq!(b.cases[0].decision(&c), "hold");
        assert!(b.cases[0].revisions[0].evidence.passed);
    }
    check["until"] = Value::Null;
    assert!(Proof::read_at(&check, 3).is_none());
}

#[test]
fn precedence_and_bounds_are_conservative() {
    assert_eq!(retry_result(0, 0, 3, true, true), "hold");
    assert_eq!(retry_result(2, 3, 3, false, true), "verified");
    for (same, n, max) in [(2, 1, 3), (1, 1, 1), (1, 0, 0), (0, 0, 4)] {
        assert_eq!(retry_result(same, n, max, false, false), "escalate");
    }
    assert_eq!(retry_result(1, 1, 2, false, false), "retry");
}

#[test]
fn command_failures_wrong_revisions_and_missing_controls_are_not_proof() {
    for key in ["trusted", "reclaimed", "unchanged"] {
        let mut r = run(1, false);
        r[key] = json!(false);
        assert!(Proof::read(&r).is_none());
    }
    for (p, v) in [
        ("/revoked", json!(true)),
        ("/error", json!("build failed")),
        ("/steps/2/code", json!(1)),
        ("/steps/2/passed", json!(true)),
        ("/steps/5/passed", json!(false)),
        ("/steps/5/kind", json!("test")),
        ("/job", json!(0)),
    ] {
        let mut r = run(1, false);
        *r.pointer_mut(p).unwrap() = v;
        assert!(Proof::read(&r).is_none());
    }
    let before = run(1, false);
    for key in ["commit", "tree", "approval"] {
        let mut after = run(2, true);
        after[key] = before[key].clone();
        assert!(
            !Proof::read(&after)
                .unwrap()
                .follows(&Proof::read(&before).unwrap())
        );
    }
}

#[test]
fn same_symptom_neither_reopens_nor_proves_a_recurrence() {
    let mut b = Book::default();
    let c = catalog();
    b.change(open(1, "stale role"), &c, 2).unwrap();
    assert!(b.change(open(1, "duplicate"), &c, 2).is_err());
    assert!(b.change(open(2, "successful"), &c, 2).is_err());
    b.change(record(1, 2), &c, 3).unwrap();
    b.change(open(3, "missing permission"), &c, 4).unwrap();
    assert!(b.change(link(2, Relation::Recurrence), &c, 4).is_err());
    b.change(link(2, Relation::DifferentCause), &c, 4).unwrap();
    b.change(open(4, "stale role"), &c, 5).unwrap();
    assert!(b.cases[2].links.is_empty());
    b.change(link(3, Relation::Recurrence), &c, 5).unwrap();
    b.change(open(5, "unrelated"), &c, 6).unwrap();
    b.change(link(4, Relation::Unrelated), &c, 6).unwrap();
    assert_eq!(b.cases[0].decision(&c), "verified");
    assert_eq!(b.cases[0].version, 2);
    assert!(b.cases[0].links.is_empty());
}

#[test]
fn retries_consume_distinct_records_and_stop_on_same_cause() {
    let mut b = Book::default();
    let mut c = catalog();
    b.change(open(1, "stale role"), &c, 1).unwrap();
    assert!(b.change(record(1, 1), &c, 2).is_err());
    b.change(record(1, 3), &c, 4).unwrap();
    assert_eq!(b.cases[0].decision(&c), "escalate");
    let blocked = Change::Record {
        id: 1,
        version: 2,
        evidence: 6,
        change: "third version".into(),
        finding: "result".into(),
    };
    assert!(b.change(blocked, &c, 7).is_err());
    c.proofs.remove(&1);
    assert_eq!(b.cases[0].decision(&c), "hold");
}
