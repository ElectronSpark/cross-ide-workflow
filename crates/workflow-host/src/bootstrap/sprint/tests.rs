use super::*;

#[test]
fn implementation_evidence_requires_the_frozen_clause_and_original_acceptance() {
    let mut s = office();
    s.items[0].origin = "实施 · fixture".into();
    s.items[0].phase = "review".into();
    let mut board = json!({"deliveries":[{"read_only":false,"cards":[
        {"id":"D4-v1-C1","group":1,"signed":true,"joint":true,"covered":false}
    ]}]});
    let mut c = ctx(&s);
    c.c = report::Coverage::from(&s, &board);
    let mut input = draft();
    input["jobs"] = json!([1]);
    input["budget"] = Value::Null;
    let mut book = Book::default();
    for body in [input, step("freeze", 1), step("start", 2)] {
        book.execute(&body, &c).unwrap();
    }
    let j = &s.items[0];
    book.record(j, "reserved", &mut json!({}), 21).unwrap();
    book.record(j, "receipt", &mut json!({"source":"on_time"}), 22)
        .unwrap();
    assert!(c.c.covered(&book.rows[0]).is_empty());
    book.record(j, "accepted", &mut json!({}), 23).unwrap();
    assert!(c.c.covered(&book.rows[0]).is_empty());
    board["deliveries"][0]["cards"][0]["covered"] = json!(true);
    assert_eq!(
        report::Coverage::from(&s, &board).covered(&book.rows[0]),
        BTreeSet::from([1])
    );
    board["deliveries"][0]["cards"][0]["id"] = json!("D4-v2-C1");
    assert!(
        report::Coverage::from(&s, &board)
            .covered(&book.rows[0])
            .is_empty()
    );
    assert!(
        report::Coverage::from(&s, &json!({}))
            .covered(&book.rows[0])
            .is_empty()
    );
}

#[test]
fn sealed_retry_spends_another_charge_and_preserves_the_original() {
    let s = office();
    let mut book = active(&s);
    book.rows[0].budget = Some(2);
    let mut j = s.items[0].clone();
    book.record(&j, "reserved", &mut json!({}), 21).unwrap();
    book.record(&j, "sealed", &mut json!({}), 22).unwrap();
    j.run += 1;
    book.record(&j, "reserved", &mut json!({}), 23).unwrap();
    let result = book.rows[0].report(&ctx(&s).c, 24).unwrap();
    assert_eq!(result["used"], 2);
    assert_eq!(result["settled"], 1);
    assert_eq!(result["pending"], 1);
    assert_eq!(result["retries"], 1);
    assert_eq!(result["reasons"], json!(["budget"]));
}

fn office() -> Office {
    Office {
        items: (1..=4)
            .map(|id| Job {
                id,
                group: id,
                run: id * 5,
                attempt: 1,
                phase: "work".into(),
                state: "queued".into(),
                ..Job::default()
            })
            .collect(),
        ..Office::default()
    }
}
fn ctx(s: &Office) -> actions::Context<'_> {
    actions::Context {
        s,
        c: report::Coverage::from(s, &json!({})),
        at: 20,
        floor: gates::Floor::default(),
        request: "trial",
    }
}
fn draft() -> Value {
    json!({"op":"draft","name":"合成","owner":"主控","goal":"核对","jobs":[1,2],"references":[4],
        "unit":"dispatch","target":true,"deadline":30,"zone":"+08:00","budget":1})
}
fn step(op: &str, version: u64) -> Value {
    json!({"op":op,"id":1,"version":version,"approved":true,"reason":"fixture"})
}
fn active(s: &Office) -> Book {
    let mut book = Book::default();
    let c = ctx(s);
    for b in [draft(), step("freeze", 1), step("start", 2)] {
        book.execute(&b, &c).unwrap();
    }
    assert!(book.consistent());
    book
}

#[test]
fn time_goal_budget_and_simultaneous_boundaries_stop_on_the_first_hit() {
    assert!(boundary(9, Some(10), 1, Some(2), Some(false)).is_empty());
    assert_eq!(boundary(10, Some(10), 1, None, None), ["time"]);
    assert_eq!(boundary(9, None, 0, None, Some(true)), ["goal"]);
    assert_eq!(boundary(9, None, 2, Some(2), None), ["budget"]);
    let all = boundary(10, Some(10), 2, Some(2), Some(true));
    assert_eq!(all.len(), 3);
    assert!(["time", "budget", "goal"].iter().all(|r| all.contains(r)));
    let s = office();
    let mut book = active(&s);
    let r = &mut book.rows[0];
    r.observe(35, false);
    r.observe(40, true);
    assert_eq!(r.stopped_at, Some(30));
    assert_eq!(r.reasons, ["time"]);
}

#[test]
fn prepaid_run_cannot_be_settled_twice_or_closed_before_return() {
    let s = office();
    let mut book = active(&s);
    let j = &s.items[0];
    let mut facts = json!({});
    assert!(book.record(j, "reserved", &mut facts, 23).unwrap());
    assert_eq!(facts["sprint"]["id"], 1);
    assert!(!book.record(j, "reserved", &mut facts, 23).unwrap());
    assert_eq!(book.rows[0].reasons, ["budget"]);
    assert!(
        book.record(&s.items[1], "reserved", &mut json!({}), 24)
            .is_err()
    );
    let mut close = step("close", 4);
    close["carry"] = json!([1]);
    close["backlog"] = json!([2]);
    assert!(book.execute(&close, &ctx(&s)).is_err());
    let mut receipt = json!({"source":"manual"});
    assert!(book.record(j, "receipt", &mut receipt, 31).unwrap());
    assert!(!book.record(j, "receipt", &mut receipt, 32).unwrap());
    close["version"] = json!(5);
    book.execute(&close, &ctx(&s)).unwrap();
    let report = book.rows[0].report(&ctx(&s).c, 40).unwrap();
    assert_eq!(report["reasons"], json!(["budget"]));
    assert_eq!(report["used"], 1);
    assert_eq!(report["settled"], 1);
    assert_eq!(report["handoffs"], 1);
    assert_eq!(report["late"], 1);
    assert_eq!(report["covered"], 0);
    assert_eq!(report["missing"], json!([1, 2]));
    assert!(book.mapping[&1].line == Line::Carry && book.mapping[&1].renew.is_some());
    assert!(book.mapping[&2].line == Line::Backlog && book.mapping[&2].renew.is_some());
    assert!(book.consistent());
}

#[test]
fn changes_preserve_the_denominator_and_references_never_charge() {
    let s = office();
    let mut book = active(&s);
    let c = ctx(&s);
    let mut amend = step("amend", 3);
    amend["add"] = json!([3]);
    amend["remove"] = json!([]);
    amend["approved"] = json!(false);
    assert!(book.execute(&amend, &c).is_err());
    amend["approved"] = json!(true);
    book.execute(&amend, &c).unwrap();
    let report = book.rows[0].report(&c.c, 20).unwrap();
    assert_eq!(report["initial_total"], 2);
    assert_eq!(report["total"], 3);
    assert!(
        !book
            .record(&s.items[3], "reserved", &mut json!({}), 22)
            .unwrap()
    );
    assert!(book.execute(&draft(), &c).is_err());
    assert!(book.execute(&amend, &c).is_err());
    assert!(book.consistent());
}

#[test]
fn empty_or_unknown_controls_do_not_grant_a_scope() {
    let s = office();
    let mut book = Book::default();
    let c = ctx(&s);
    for (field, bad) in [
        ("jobs", json!([])),
        ("jobs", json!([1, 1])),
        ("jobs", json!([4])),
        ("zone", json!("+14:01")),
        ("zone", json!("UTC")),
        ("budget", json!(0)),
        ("unit", json!("money")),
        ("deadline", json!(20)),
        ("auth", json!(true)),
    ] {
        let mut d = draft();
        d[field] = bad;
        assert!(book.execute(&d, &c).is_err());
    }
    assert!(book.rows.is_empty());
    assert!(book.execute(&step("start", 1), &c).is_err());
}
