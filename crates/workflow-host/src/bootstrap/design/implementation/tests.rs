use super::*;
use workflow_store::MemoryLedger;

fn sample() -> (Record, Office, Decisions) {
    let mut book = Register::default();
    let mut s = Office::default();
    book.update(
        &s,
        &json!({"op":"create","source":"pilot","title":"offline",
        "need":"one","exclude":"local\n- never split","criteria":"C1 | exact"}),
        1,
    )
    .unwrap();
    let mut r = book.records.pop().unwrap();
    let v = &mut r.versions[0];
    let detail = format!("Legacy request {}", v.digest);
    let options: Vec<_> = ["x","y"].into_iter().map(|name| json!({
        "name":name,"approach":"local","tradeoffs":"time","interfaces":"file","prototype":"mock"
    })).collect();
    let candidate = json!({"options":options,"chosen":"x","recommendation":"cost","risks":"time",
        "steps":[{"clause":"C1","work":"one\n- never split","test":"test","expected":"ok","evidence":"report"}]}).to_string();
    s.items.push(Job {
        id:1,group:1,task:1,run:3,attempt:1,detail:detail.clone(),candidate,
        review:"PASS\nindependent".into(),author:"author".into(),reviewer:"reviewer".into(),
        state:"done".into(),binding:Some(serde_json::from_value(json!({
            "task":1,"revision":1,"digest":vec![0u8;32],"branch":1,"reviewer":2,"seat":"Blind","context":1
        })).unwrap()),..Job::default()
    });
    v.request = Some(detail);
    v.job = Some(1);
    v.proposal = Some(options::candidate(&s, v).unwrap());
    let sign = json!({"job":1,"option":"x","clear":true,"reason":"cost","resolution":"none",
        "digest":v.proposal.as_ref().unwrap()["candidate_digest"]});
    baseline::freeze(&s, v, &sign, 2).unwrap();
    v.plan = Some(plan::derive(1, &s, v).unwrap());
    let d = MemoryLedger::default().transact(|tx| load(tx)).unwrap();
    (r, s, d)
}

fn authorize(r: &Record, s: &mut Office, d: &mut Decisions, at: u64) -> Value {
    let scope = d.scope(r, &r.versions[0], s, at).unwrap();
    let request = json!({"op":"implement_approve","id":1,"revision":1,"digest":scope["digest"],
        "card":"D1-v1-C1","until":at+100,"reason":"trial"});
    let reply = d.change(s, &request, &scope, at).unwrap();
    s.revision += 1;
    d.digest = hash(&d.records).unwrap();
    json!({"op":"implement_create","id":1,"revision":1,"digest":scope["digest"],
        "card":"D1-v1-C1","approval":reply["approval"]})
}

#[test]
fn strict_implementation_requests_preserve_preexisting_operations() {
    check_call(br#"{"body":{"op":"generate","id":1,"revision":1,"digest":"ok"}}"#).unwrap();
    let good = r#"{"body":{"op":"implement_create","id":1,"revision":1,"digest":"ok","card":"C","approval":8}}"#;
    check_call(good.as_bytes()).unwrap();
    for field in [
        r#""approval":3"#,
        r#""card":"old""#,
        r#""op":"generate""#,
        r#""groups":[9]"#,
    ] {
        let bad = good.replace(r#""op":"#, &format!(r#"{field},"op":"#));
        assert!(check_call(bad.as_bytes()).is_err());
    }
    assert!(check_call(br#"{"body":{"op":"implement_approve","op":"generate"}}"#).is_err());
}

#[test]
fn state_summary_and_read_only_source() {
    assert_eq!(implementation_state(1, None, None, false, None), "baseline");
    assert_eq!(
        implementation_state(2, Some(1), Some(1), false, Some(8)),
        "baseline"
    );
    assert_eq!(
        implementation_state(1, Some(1), None, false, None),
        "decision"
    );
    assert_eq!(
        implementation_state(1, Some(1), Some(1), true, None),
        "withdrawn"
    );
    assert_eq!(
        implementation_state(1, Some(1), Some(1), false, None),
        "ready"
    );
    assert_eq!(
        implementation_state(1, Some(1), Some(1), false, Some(0)),
        "invalid"
    );
    assert_eq!(
        implementation_state(1, Some(1), Some(1), false, Some(8)),
        "linked"
    );
    assert!(read_only("roadmap/S7d") && read_only("roadmap/S7D") && read_only("S7d"));
    assert!(!read_only("other/S7d") && !read_only("roadmap/S7D2"));
}

#[test]
fn missing_original_or_rewritten_plan_cannot_create() {
    let (r, mut s, mut d) = sample();
    authorize(&r, &mut s, &mut d, 200);
    let v = &r.versions[0];
    let mut altered = v.clone();
    altered.plan = None;
    assert!(d.scope(&r, &altered, &s, 201).is_err());
    let mut altered = v.clone();
    altered.plan.as_mut().unwrap()["cards"][0]["test"] = json!("changed");
    assert!(d.scope(&r, &altered, &s, 201).is_err());
    let mut altered = v.clone();
    altered.title.push('!');
    assert!(d.scope(&r, &altered, &s, 201).is_err());
    let mut altered = s.clone();
    altered.items[0].binding = None;
    assert!(d.scope(&r, v, &altered, 201).is_err());
    d.records[0].until += 10;
    assert!(d.scope(&r, v, &s, 201).is_err());
    d.records[0].card_digest = "changed".into();
    d.digest = hash(&d.records).unwrap();
    assert!(d.scope(&r, v, &s, 201).is_err());
}

#[test]
fn revoked_and_expired_approvals_cannot_overlap_even_after_clock_change() {
    let (r, mut s, mut d) = sample();
    let mut revoke = authorize(&r, &mut s, &mut d, 200);
    let v = &r.versions[0];
    let scope = d.scope(&r, v, &s, 210).unwrap();
    revoke["op"] = json!("implement_revoke");
    revoke["reason"] = json!("stop");
    d.change(&mut s, &revoke, &scope, 210).unwrap();
    d.digest = hash(&d.records).unwrap();
    let scope = d.scope(&r, v, &s, 205).unwrap();
    let retry = json!({"op":"implement_approve","id":1,"revision":1,"digest":scope["digest"],
        "card":"D1-v1-C1","until":400,"reason":"new"});
    assert!(d.change(&mut s, &retry, &scope, 205).is_err());
    assert_eq!(d.records.len(), 1);
    let mut create = authorize(&r, &mut s, &mut d, 210);
    let scope = d.scope(&r, v, &s, 309).unwrap();
    assert!(d.change(&mut s, &create, &scope, 310).is_err());
    create["approval"] = json!(1);
    assert!(d.change(&mut s, &create, &scope, 309).is_err());
    assert_eq!(s.items.len(), 1);
}

#[test]
fn created_requires_the_unique_unchanged_job_and_never_revives_the_grant() {
    let (r, mut s, mut d) = sample();
    let create = authorize(&r, &mut s, &mut d, 200);
    let v = &r.versions[0];
    let scope = d.scope(&r, v, &s, 210).unwrap();
    d.change(&mut s, &create, &scope, 210).unwrap();
    d.digest = hash(&d.records).unwrap();
    let scope = d.scope(&r, v, &s, 400).unwrap();
    let before = s.clone();
    assert_eq!(
        d.change(&mut s, &create, &scope, 400).unwrap()["unchanged"],
        true
    );
    assert_eq!(before, s);
    assert_eq!(s.items.len(), 2);
    for kind in ["missing", "child", "text", "origin", "duplicate"] {
        let mut altered = s.clone();
        match kind {
            "missing" => {
                altered.items.pop();
            }
            "child" => altered.items[1].group = 1,
            "text" => altered.items[1].detail.push('!'),
            "origin" => altered.items[1].origin.clear(),
            _ => altered.items.push(Job {
                id: 3,
                group: 2,
                ..Job::default()
            }),
        }
        assert!(d.scope(&r, v, &altered, 400).is_err());
        let dispute = d.view(&r, v, &altered, 400);
        assert_eq!(dispute["cards"][0]["state"], "disputed");
        assert_eq!(dispute["cards"][0]["group"], 2);
        assert_eq!(pending(&dispute), 0);
    }
    d.records.clear();
    d.digest = hash(&d.records).unwrap();
    assert!(d.scope(&r, v, &s, 400).is_err());
}

#[test]
fn partial_restore_never_revives_a_revoked_decision() {
    let (r, mut s, _) = sample();
    let digest = &r.versions[0].baseline.as_ref().unwrap()["digest"];
    let base = json!({"id":1,"revision":1,"card":"D1-v1-C1","digest":digest});
    let mut approve = base.clone();
    approve["op"] = json!("implement_approve");
    approve["reason"] = json!("once");
    approve["until"] = json!(now() + 300);
    let mut create = base;
    create["op"] = json!("implement_create");
    let designs = serde_json::to_vec(&Register {
        records: vec![r.clone()],
    })
    .unwrap();
    let original = MemoryLedger::default();
    let (before, after, tip) = original
        .transact(|tx| {
            tx.put("office", "designs", designs.clone())?;
            let result = apply(tx, &mut s, &approve)?.unwrap();
            s.put(tx)?;
            let before = tx.get("office", "implementation")?.unwrap();
            create["approval"] = result["approval"].clone();
            let mut revoke = create.clone();
            revoke["op"] = json!("implement_revoke");
            revoke["reason"] = json!("withdraw");
            apply(tx, &mut s, &revoke)?.unwrap();
            s.put(tx)?;
            let after = tx.get("office", "implementation")?.unwrap();
            let tip = tx.get("office", TIP)?.unwrap();
            assert_ne!(before, after);
            let view = implementation_scope(tx, &s, 1, 1)?.unwrap();
            assert_eq!(view["cards"][0]["state"], "revoked");
            Ok((before, after, tip))
        })
        .unwrap();
    for (records, head) in [
        (Some(before), Some(tip.clone())),
        (None, Some(tip)),
        (Some(after), None),
    ] {
        let db = MemoryLedger::default();
        db.transact(|tx| {
            tx.put("office", "designs", designs.clone())?;
            if let Some(bytes) = records.clone() {
                tx.put("office", "implementation", bytes)?;
            }
            if let Some(bytes) = head.clone() {
                tx.put("office", TIP, bytes)?;
            }
            assert!(implementation_scope(tx, &s, 1, 1)?.is_err());
            assert!(apply(tx, &mut s, &create)?.is_err());
            assert!(apply(tx, &mut s, &approve)?.is_err());
            assert_eq!(s.items.len(), 1);
            assert_eq!(tx.get("office", TIP)?, head);
            assert_eq!(tx.get("office", "implementation")?, records);
            Ok(())
        })
        .unwrap();
    }
}
