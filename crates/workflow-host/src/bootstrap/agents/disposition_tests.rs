use super::*;

fn status() -> Value {
    json!({"team":{"command_center":{"audit":{"ok":true,"operations":[]}},
        "escalations":{"cases":[]}}})
}

fn push(status: &mut Value, run: u64, phase: &str, event: &str, facts: Value) {
    let ops = status["team"]["command_center"]["audit"]["operations"]
        .as_array_mut()
        .unwrap();
    ops.push(
        json!({"run":run,"phase":phase,"job":9,"attempt":2,"time":300,
        "event":event,"facts":facts}),
    );
}

fn read(status: &Value, expected_ok: bool) -> BTreeMap<u64, Value> {
    let mut rows = vec![];
    let (_, ok) = append_hosts(&mut rows, status, 1);
    assert_eq!(ok, expected_ok);
    alerts(&mut rows, 300);
    assert!(!json!(rows).to_string().contains("private"));
    rows.into_iter()
        .map(|r| (r["run"].as_u64().unwrap(), r))
        .collect()
}

#[test]
fn release_is_terminal_without_creating_a_receipt_or_resolving_the_charge() {
    let mut s = status();
    push(
        &mut s,
        2,
        "work",
        "reserved",
        json!({"executor":"deepseek-harness"}),
    );
    push(&mut s, 2, "work", "uncertain", json!({}));
    let rows = read(&s, true);
    assert_eq!(rows[&2]["alerts"], json!(["uncertain"]));
    assert_eq!(rows[&2]["cost_pending"], false);
    push(
        &mut s,
        2,
        "work",
        "cost_pending",
        json!({"process_exited":true,
        "provider":{"charge":"pending","input_tokens":7,"output_tokens":5,"reason":"private"}}),
    );
    push(&mut s, 3, "work", "reserved", json!({"executor":"codex"}));
    push(
        &mut s,
        3,
        "work",
        "receipt",
        json!({"valid":true,"next_state":"queued"}),
    );
    let rows = read(&s, true);
    let row = &rows[&2];
    assert_eq!(row["activity"], "ended");
    assert_eq!(row["liveness"], "ended");
    assert_eq!(row["runner"], false);
    assert_eq!(row["cost_pending"], true);
    assert_eq!(row["alerts"], json!(["cost_pending"]));
    for field in ["progress", "usage", "receipt_state"] {
        assert!(row[field].is_null());
    }
    assert_eq!(rows[&3]["alerts"], json!([]));
    assert_eq!(rows[&3]["cost_pending"], false);
}

#[test]
fn review_report_must_match_original_receipt_and_never_disclose_the_report() {
    let mut s = status();
    push(&mut s, 7, "review", "reserved", json!({}));
    push(
        &mut s,
        7,
        "review",
        "receipt",
        json!({"valid":true,"next_state":"returned"}),
    );
    let case = json!({"id":42,"job":9,"phase":"review","run":7,"attempt":2,
        "state":"open","report":{"proposal":"private"}});
    for (field, bad) in [
        ("job", json!(8)),
        ("run", json!(6)),
        ("attempt", json!(1)),
        ("phase", json!("work")),
        ("state", json!("private")),
    ] {
        let mut invalid = case.clone();
        invalid[field] = bad;
        s["team"]["escalations"]["cases"] = json!([invalid]);
        let rows = read(&s, false);
        assert_eq!(rows[&7]["alerts"], json!([]));
        assert!(rows[&7].get("escalation").is_none());
    }
    s["team"]["escalations"]["cases"] = json!([case]);
    for (state, alerts) in [
        ("open", json!(["decision_pending"])),
        ("planning", json!(["escalation_followup"])),
        ("planned", json!(["escalation_followup"])),
        ("closed", json!([])),
    ] {
        s["team"]["escalations"]["cases"][0]["state"] = json!(state);
        let rows = read(&s, true);
        let row = &rows[&7];
        assert_eq!(row["activity"], "ended");
        assert_eq!(row["receipt_state"], "returned");
        assert_eq!(row["escalation"], json!({"id":42,"state":state}));
        assert_eq!(row["alerts"], alerts);
    }
    s["team"]["command_center"]["audit"]["operations"][1]["facts"]["valid"] = json!(false);
    let rows = read(&s, false);
    assert_eq!(rows[&7]["alerts"], json!(["failed"]));
    assert!(rows[&7].get("escalation").is_none());
    s["team"]["command_center"]["audit"]["ok"] = json!(false);
    assert!(read(&s, false).is_empty());
}

#[test]
fn older_unresolved_operations_survive_the_window_without_flagging_later_runs() {
    let mut s = status();
    push(
        &mut s,
        2,
        "work",
        "reserved",
        json!({"executor":"deepseek-harness"}),
    );
    push(
        &mut s,
        2,
        "work",
        "cost_pending",
        json!({"provider":{"charge":"pending"}}),
    );
    push(&mut s, 3, "work", "reserved", json!({}));
    push(
        &mut s,
        3,
        "work",
        "receipt",
        json!({"valid":true,"next_state":"blocked"}),
    );
    s["team"]["escalations"]["cases"] = json!([{"id":11,"job":9,"phase":"work",
        "run":3,"attempt":2,"state":"open"}]);
    for run in 4..4 + RECENT as u64 {
        push(&mut s, run, "work", "reserved", json!({}));
        push(
            &mut s,
            run,
            "work",
            "receipt",
            json!({"valid":true,"next_state":"queued"}),
        );
    }
    let rows = read(&s, true);
    assert_eq!(rows.len(), RECENT + 2);
    assert_eq!(rows[&2]["alerts"], json!(["cost_pending"]));
    assert_eq!(rows[&3]["alerts"], json!(["decision_pending"]));
    assert_eq!(rows[&4]["alerts"], json!([]));
    s["team"]["escalations"]["cases"][0]["state"] = json!("closed");
    assert!(!read(&s, true).contains_key(&3));
}
