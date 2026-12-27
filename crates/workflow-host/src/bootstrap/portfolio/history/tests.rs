use super::*;

struct Fixture {
    office: Office,
    links: Links,
    records: Vec<Value>,
    requirements: [String; 11],
    goals: [String; 7],
}

impl Fixture {
    fn new() -> Self {
        let mut records = Vec::new();
        let requirements = std::array::from_fn(|i| {
            let id = 9 + i as u64;
            let source = format!("followup/{}", FOLLOWUPS[i].0);
            let sha = digest((id, &source, 1, "同名", "需求正文", "无", "C1 | 首版")).unwrap();
            records.push(json!({"id":id,"source":source,"versions":[{"revision":1,
                "title":"同名","need":"需求正文","exclude":"无","criteria":"C1 | 首版","digest":sha}]}));
            sha
        });
        let mut office = Office::default();
        let goals = GOALS.map(|id| {
            office.items.push(Job {
                id,
                group: id,
                title: "同名".into(),
                detail: "原文".into(),
                state: "done".into(),
                candidate: "历史签收".into(),
                ..Default::default()
            });
            digest((id, id, "同名", "原文")).unwrap()
        });
        // Independent compact UTF-8 JSON fingerprints, using the same method as the original check.
        assert_eq!(
            requirements[0],
            "d212e01fcbe804961cc68664c36e7dfbc8a427f3e611a5b061271c3b331e60d8"
        );
        assert_eq!(
            goals[0],
            "9647930adc6ba3177fda5d51b139972967949e4e0354ae3f4ccb7b787b6dc32c"
        );
        Self {
            office,
            links: Links::default(),
            records,
            requirements,
            goals,
        }
    }

    fn review(&self) -> Value {
        let refs = Originals {
            requirements: self.requirements.each_ref().map(String::as_str),
            goals: self.goals.each_ref().map(String::as_str),
        };
        let v = refs
            .review(&self.office, &self.links, &self.records, "pilot")
            .unwrap();
        assert_eq!(v["mode"], "pilot");
        assert_eq!(v["total"], 11);
        assert_eq!(v["items"].as_array().unwrap().len(), 11);
        assert_eq!(
            v["counts"]
                .as_object()
                .unwrap()
                .values()
                .map(|n| n.as_u64().unwrap())
                .sum::<u64>(),
            11
        );
        assert_eq!(v["goals"].as_array().unwrap().len(), 7);
        v
    }
}

#[test]
fn archived_jobs_do_not_satisfy_followups_or_change_existing_links() {
    let mut f = Fixture::new();
    f.records.reverse();
    f.office.items.reverse();
    let before = f.office.clone();
    let v = f.review();
    assert_eq!(v["counts"]["pending"], 11);
    assert_eq!(v["outcomes"], json!({"missing":11}));
    for (i, row) in v["items"].as_array().unwrap().iter().enumerate() {
        assert_eq!(row["id"], 9 + i);
        assert_eq!(row["source"], format!("followup/{}", FOLLOWUPS[i].0));
        assert_eq!(row["revision"], 1);
        assert_eq!(row["status"], "pending");
    }
    assert!(
        v["goals"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["status"] == "unlinked")
    );
    assert_eq!(f.office, before);
    assert!(f.links.active.is_empty() && f.links.history.is_empty());
    assert!(!v.to_string().contains("需求正文"));
}

#[test]
fn same_titles_or_stored_hashes_never_override_different_originals() {
    let mut f = Fixture::new();
    f.records[0]["versions"][0]["criteria"] = json!("C1 | 新条件");
    f.records[1]["versions"][0]["digest"] = json!("tampered");
    f.records[2]["id"] = json!(99);
    f.records[3]["source"] = json!("followup/s5a-pool");
    let mut alias = f.records[4].clone();
    alias["id"] = json!(98);
    f.records.push(alias);
    f.records[5]["versions"]
        .as_array_mut()
        .unwrap()
        .push(json!({"revision":2}));
    f.records[6]["versions"][0]["job"] = json!(1);
    f.records[7]["versions"][0]["disputed"] = json!({});
    f.records[8]["versions"] = json!([]);
    f.records[9]["versions"][0]["revision"] = json!(2);
    f.records.remove(10);
    let v = f.review();
    assert_eq!(
        v["outcomes"],
        json!({"conflict":6,"deferred":3,"unlinked":2})
    );
    assert_eq!(
        v["counts"],
        json!({"pending":0,"conflict":6,"changed":3,"missing":2})
    );
}

#[test]
fn historical_scope_distinguishes_evidence_from_prior_work() {
    assert_eq!(historical_scope(0, 0, true, 1), "conflict");
    assert_eq!(historical_scope(1, 2, false, 1), "conflict");
    assert_eq!(historical_scope(1, 1, true, 0), "deferred");
    assert_eq!(historical_scope(1, 1, false, 0), "unlinked");
    assert_eq!(historical_scope(1, 0, false, 1), "missing");
    assert_eq!(historical_scope(2, 1, false, 1), "partial");
    assert_eq!(historical_scope(2, 2, false, 1), "documented");
}

#[test]
fn the_seven_goals_have_their_own_identity_and_cannot_expand_by_coincidence() {
    let mut f = Fixture::new();
    f.links.active.insert("old".into(), BTreeSet::from([1]));
    f.office.items[1].group = 1;
    f.office.items[2].detail.push('改');
    f.office.items.push(f.office.items[3].clone());
    f.office.items[4].id = 40;
    let v = f.review();
    assert_eq!(v["counts"]["pending"], 11);
    let states: Vec<_> = v["goals"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        states,
        [
            "linked", "conflict", "conflict", "conflict", "missing", "unlinked", "unlinked"
        ]
    );
    f.records.clear();
    assert_eq!(f.review()["counts"]["missing"], 11);
}

#[test]
fn empty_or_unrelated_installations_do_not_inherit_this_history() {
    let f = Fixture::new();
    for mode in ["selfhost", "pilot"] {
        let empty = json!({"records":[]});
        assert!(
            view(&Office::default(), &f.links, &empty, mode)
                .unwrap()
                .is_null()
        );
        assert!(view(&f.office, &f.links, &empty, mode).unwrap().is_null());
    }
    let data = json!({"records":f.records});
    let v = view(&f.office, &f.links, &data, "pilot").unwrap();
    assert_eq!(v["counts"]["conflict"], 11);
    assert!(
        v["goals"]
            .as_array()
            .unwrap()
            .iter()
            .all(|g| g["status"] == "conflict")
    );
}
