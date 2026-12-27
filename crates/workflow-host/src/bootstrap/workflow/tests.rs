use super::*;
use workflow_store::MemoryLedger;

#[test]
fn frozen_version_is_never_replaced_by_the_new_default() {
    assert_eq!(instance_version(None, 2, &[1, 2]), Some(2));
    assert_eq!(instance_version(Some(1), 2, &[1, 2]), Some(1));
    assert_eq!(instance_version(Some(1), 2, &[2]), None);
    assert_eq!(instance_version(Some(1), 2, &[1, 1, 2]), None);
    assert_eq!(instance_version(Some(0), 2, &[0, 2]), None);
}

fn prepared(tx: &mut dyn Tx) -> Result<Office, Error> {
    let mut s = Office::default();
    s.items.push(Job {
        id: 1,
        group: 1,
        phase: "work".into(),
        state: "queued".into(),
        ..Job::default()
    });
    let definition = domain::example();
    let preview = view::preview(&Store::default(), &s, 0, 0, &definition, None).unwrap();
    let publish = json!({"op":"publish","id":0,"base":0,"definition":definition,
                        "preview":preview["preview"],"reason":"example"});
    apply(tx, &mut s, "pilot", &publish)?.unwrap();
    let check = view::binding(&Store::load(tx)?, &s, "pilot", 1, 1, 1).unwrap();
    let approve = json!({"op":"approve","job":1,"id":1,"version":1,"digest":check["digest"],
                        "binding":check["binding"],"until":now()+100,"reason":"scope"});
    apply(tx, &mut s, "pilot", &approve)?.unwrap();
    let bind =
        json!({"op":"bind","job":1,"id":1,"version":1,"digest":check["digest"],"approval":1});
    apply(tx, &mut s, "pilot", &bind)?.unwrap();
    s.put(tx)?;
    assert_eq!(Office::get(tx)?, s);
    assert!(admit(tx, &s, &s.items[0]).is_ok());
    Ok(s)
}

#[test]
fn cold_missing_or_corrupt_definition_cannot_reserve_or_rebind() {
    let db = MemoryLedger::default();
    db.transact(|tx| {
        prepared(tx)?;
        let mut store = Store::load(tx)?;
        store.templates[0].versions.clear();
        store.save(tx)?;
        Ok(())
    })
    .unwrap();
    db.transact(|tx| {
        let s = Office::get(tx)?;
        let j = &s.items[0];
        assert!(admit(tx, &s, j).is_err());
        assert!(view::binding(&Store::load(tx)?, &s, "pilot", 1, 1, 1).is_err());
        assert!(annotate(tx, j, "reserved", &mut json!({})).is_err());
        tx.put("office", TIP, b"bad".to_vec())?;
        assert!(Store::load(tx).is_err());
        assert!(admit(tx, &s, j).is_err());
        let unrelated = Job {
            id: 2,
            ..Job::default()
        };
        assert!(admit(tx, &s, &unrelated).is_ok());
        Ok(())
    })
    .unwrap()
}

#[test]
fn evidence_expiry_identity_input_and_attempt_are_checked_independently() {
    MemoryLedger::default()
        .transact(|tx| {
            let s = prepared(tx)?;
            let store = Store::load(tx)?;
            let a = &store.approvals[0];
            let j = &s.items[0];
            let blocked =
                |job: &Job, ops: &[Value]| gates::blocked(&store, job, ops, a.at).is_some();
            assert!(!blocked(j, &[]));
            assert!(gates::blocked(&store, j, &[], a.until).is_some());
            assert!(gates::blocked(&store, j, &[], a.at - 1).is_some());
            let mut changed = j.clone();
            changed.workflow = None;
            assert!(blocked(&changed, &[]));
            changed = j.clone();
            changed.detail = "changed".into();
            assert!(blocked(&changed, &[]));
            changed = j.clone();
            changed.attempt = 2;
            assert!(blocked(&changed, &[]));
            changed.attempt = 1;
            changed.run = 55;
            changed.phase = "check".into();
            assert!(blocked(&changed, &[]));
            let mut facts = json!({"valid":true});
            annotate(tx, j, "reserved", &mut facts)?;
            let reserved = json!({"job":1,"group":1,"attempt":1,"phase":"work","run":55,
            "event":"reserved","facts":facts});
            let mut receipt = reserved.clone();
            receipt["event"] = json!("receipt");
            assert!(blocked(&changed, &[receipt.clone()]));
            assert!(!blocked(&changed, &[reserved.clone(), receipt.clone()]));
            receipt["facts"]["workflow"]["approval"] = json!(2);
            assert!(blocked(&changed, &[reserved, receipt]));
            Ok(())
        })
        .unwrap()
}

#[test]
fn duplicate_fields_and_ambiguous_commands_do_not_reach_the_store() {
    assert!(
        check_call(br#"{"body":{"op":"revoke","approval":1,"approval":2,"reason":"why"}}"#)
            .is_err()
    );
    assert!(
        check_call(br#"{"body":{"op":"revoke","approval":1,"reason":"why","dispatch":true}}"#)
            .is_err()
    );
}
