use super::*;
use workflow_store::MemoryLedger;

#[test]
fn numeric_pages_reject_collisions_and_never_reverse_stable_ties() {
    let rows = [(13, 2), (9, 1), (11, 2), (2, 2)];
    assert_eq!(page_ids(&rows, 0, 2, true), Some(vec![2, 11]));
    assert_eq!(page_ids(&rows, 2, 2, true), Some(vec![13, 9]));
    assert_eq!(page_ids(&rows, 99, 2, true), Some(vec![]));
    assert_eq!(page_ids(&[(1, 2), (1, 2)], 0, 1, true), None);
    assert_eq!(page_ids(&[(0, 1)], 0, 1, true), None);
    assert_eq!(page_ids(&rows, 0, 101, true), None);
}

#[test]
fn nested_unknown_does_not_satisfy_negation_or_swallow_bad_fields() {
    let fields = [language::Field::new("state", "enum", &["queued", "done"])];
    let pred = json!({"not":{"any":[{"field":"state","op":"eq","value":"queued"}]}});
    let q = Predicate::parse(&pred, &fields, 1, &mut 0).unwrap();
    assert_eq!(q.evaluate(&json!({})), None);
    assert_eq!(q.evaluate(&json!({"state":"done"})), Some(true));
    let mut deep = pred;
    for _ in 0..6 {
        deep = json!({"not":deep});
    }
    assert!(Predicate::parse(&deep, &fields, 1, &mut 0).is_err());
    assert!(strict(br#"{"filter":{"any":[{"op":"eq","op":"ne"}]}}"#).is_err());
    assert!(strict(br#"{"value":null,"enabled":true,"fields":["x",0]}"#).is_ok());
}

#[test]
fn pages_and_full_results_share_scope_and_watermark() {
    let db = MemoryLedger::default();
    db.transact(|tx| {
        let mut s = Office {
            items: (1..=5)
                .map(|id| Job {
                    id,
                    group: id,
                    state: "queued".into(),
                    phase: "work".into(),
                    title: format!("job-{id}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        s.put(tx)?;
        let spec = json!({"schema":1,"kind":"job","limit":2,"sort":[{"field":"base","desc":true}]});
        let full = all(tx, 1, "origin", true, false, &spec)?.unwrap();
        let mut page = query(tx, 1, "origin", true, false, &spec)?.unwrap();
        assert_eq!(full["total"], 5);
        let mut rows = Vec::new();
        loop {
            assert_eq!(page["watermark"], full["watermark"]);
            rows.extend_from_slice(page["rows"].as_array().unwrap());
            if page["next"].is_null() {
                break;
            }
            let mut next = spec.clone();
            next["cursor"] = page["next"].clone();
            assert!(all(tx, 1, "origin", true, false, &next)?.is_err());
            assert!(query(tx, 1, "different", true, false, &next)?.is_err());
            page = query(tx, 1, "origin", true, false, &next)?.unwrap();
        }
        assert_eq!(full["rows"], json!(rows));
        assert_eq!(s, Office::get(tx)?);
        Ok(())
    })
    .unwrap();
}
