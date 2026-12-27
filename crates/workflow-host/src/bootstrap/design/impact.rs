//! Impact is stored as evidence of a comparison, never as an authorization.
use super::*;
use std::collections::BTreeMap;

fn change_kind(before: Option<&str>, after: Option<&str>) -> &'static str {
    match (before, after) {
        (None, None) => "absent",
        (None, Some(_)) => "added",
        (Some(_), None) => "removed",
        (Some(a), Some(b)) if a == b => "unchanged",
        (Some(_), Some(_)) => "changed",
    }
}

fn terms(v: &Version) -> R<BTreeMap<&str, &str>> {
    v.criteria.lines().map(clause).collect()
}

pub(super) fn compare(id: u64, s: &Office, old: &Version, next: &Version) -> R<Value> {
    let before = terms(old)?;
    let after = terms(next)?;
    let mut keys: Vec<_> = before.keys().chain(after.keys()).copied().collect();
    keys.sort_unstable_by_key(|k| (k.len(), *k));
    keys.dedup();
    let global = old.title != next.title || old.need != next.need || old.exclude != next.exclude;
    // Only trust references derived from an intact baseline and its original job.
    let plan = old
        .plan
        .as_ref()
        .filter(|saved| plan::derive(id, s, old).is_ok_and(|p| **saved == p));
    let manual = plan.is_none();
    let cards = plan.and_then(|p| p["cards"].as_array());
    let mut rows = Vec::new();
    for key in keys {
        let a = before.get(key).copied();
        let b = after.get(key).copied();
        let kind = change_kind(a, b);
        let card = cards.and_then(|items| items.iter().find(|c| c["clause"] == key));
        rows.push(json!({
            "clause":key,"kind":kind,"before":a,"after":b,
            "affected":manual || global || kind!="unchanged",
            "id":card.map(|c|&c["id"]), "check_id":card.map(|c|&c["check_id"]),
            "test":card.map(|c|&c["test"]), "evidence":card.map(|c|&c["evidence"])
        }));
    }
    Ok(json!({
        "from":old.revision,"to":next.revision,"baseline":plan.map(|p|&p["baseline"]),
        "source":old.digest,"target":next.digest,"reason":next.reason,"title":next.title,
        "need":next.need,"exclude":next.exclude,"criteria":next.criteria,
        "global":global,"manual":manual,"rows":rows
    }))
}

pub(super) fn preview(r: &mut Record, s: &Office, b: &Value) -> R<Value> {
    if s.paused {
        return Err("暂停期间不登记变更评估".into());
    }
    let next = Version::from_body(r, b, now())?;
    let v = r.versions.last_mut().ok_or("设计没有版本")?;
    let report = compare(r.id, s, v, &next)?;
    if report["manual"] != false || report["baseline"] != b["digest"] {
        return Err("请核对已签认的基线及对应计划".into());
    }
    let unchanged = v.changes.contains(&report);
    if !unchanged {
        v.changes.push(report);
    }
    Ok(json!({"id":r.id,"revision":v.revision,"unchanged":unchanged}))
}

// Recheck a saved comparison against later evidence without overwriting its original decision.
fn recheck(report: &mut Value, old: Option<&Value>, new: Option<&Value>, disputed: bool) {
    fn chosen(p: &Value) -> Option<&Value> {
        p["options"]
            .as_array()?
            .iter()
            .find(|opt| opt["name"] == p["chosen"])
    }
    fn step<'a>(p: &'a Value, key: &Value) -> Option<&'a Value> {
        p["steps"]
            .as_array()?
            .iter()
            .find(|item| item["clause"] == *key)
    }
    let pair = old.zip(new);
    let strategy = pair.is_some_and(|(a, b)| chosen(a) != chosen(b));
    if disputed {
        report["manual"] = json!(true);
        report["disputed"] = json!(true);
    }
    if strategy {
        report["global"] = json!(true);
        report["strategy_changed"] = json!(true);
    }
    if let Some(rows) = report["rows"].as_array_mut() {
        for row in rows {
            let key = &row["clause"];
            if row["kind"] == "unchanged" && pair.is_some_and(|(a, b)| step(a, key) != step(b, key))
            {
                row["step_changed"] = json!(true);
                row["affected"] = json!(true);
            }
            if disputed || strategy {
                row["affected"] = json!(true);
            }
        }
    }
}

pub(super) fn project(
    row: &mut Value,
    previous: Option<&Version>,
    v: &Version,
    prior_disputed: bool,
    disputed: bool,
) {
    if let Some(report) = row.get_mut("impact") {
        recheck(
            report,
            previous.and_then(|p| p.proposal.as_ref()),
            v.proposal.as_ref(),
            prior_disputed || disputed,
        );
    }
    if disputed && let Some(changes) = row.get_mut("changes").and_then(Value::as_array_mut) {
        for report in changes {
            recheck(report, None, None, true);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn proposal_drift_expands_the_review_scope() {
        let p = json!({"options":[{"name":"A"},{"name":"B"}],"chosen":"A",
                     "steps":[{"clause":"C1","test":"ping"},{"clause":"C2","test":"render"}]});
        let mut q = p.clone();
        q["steps"][1]["test"] = json!("new method");
        let mut report = json!({"global":false,"rows":[
           {"clause":"C1","kind":"unchanged","affected":false},{"clause":"C2","kind":"unchanged","affected":false}]});
        recheck(&mut report, Some(&p), Some(&q), false);
        assert_eq!(report["rows"][0]["affected"], false);
        assert_eq!(report["rows"][1]["step_changed"], true);
        assert_eq!(report["rows"][1]["affected"], true);
        q["chosen"] = json!("B");
        recheck(&mut report, Some(&p), Some(&q), false);
        assert_eq!(report["strategy_changed"], true);
        assert_eq!(report["rows"][0]["affected"], true);
        assert_eq!(report["global"], true);
    }

    #[test]
    fn presence_and_exact_changes() {
        assert_eq!(change_kind(None, None), "absent");
        assert_eq!(change_kind(None, Some("")), "added");
        assert_eq!(change_kind(Some(""), None), "removed");
        assert_eq!(change_kind(Some(" a"), Some("a")), "changed");
        assert_eq!(change_kind(Some("C"), Some("c")), "changed");
        assert_eq!(change_kind(Some("同じ"), Some("同じ")), "unchanged");
    }

    #[test]
    fn unverified_history_needs_manual_review() {
        let mut data = Register::default();
        let mut office = Office::default();
        let mut b = json!({"op":"create","title":"plan","need":"example","source":"sample","exclude":"no","criteria":"C10|x\nC3|y\nC1|z"});
        change(&mut data, &mut office, &b).unwrap();
        b["id"] = json!(1);
        b["revision"] = json!(1);
        b["op"] = json!("impact");
        b["criteria"] = json!("C3|y\nC10|new\nC11|extra");
        b["reason"] = json!("review");
        assert!(change(&mut data, &mut office, &b).is_err());
        b["op"] = json!("revise");
        change(&mut data, &mut office, &b).unwrap();
        let report = data.records[0].versions[1].impact.as_ref().unwrap();
        let rows = report["rows"].as_array().unwrap();
        assert_eq!(report["manual"], true);
        assert!(
            rows.iter()
                .all(|r| r["affected"] == true && r["id"].is_null())
        );
        assert_eq!(
            rows.iter()
                .map(|r| r["kind"].as_str().unwrap())
                .collect::<Vec<_>>(),
            ["removed", "unchanged", "changed", "added"]
        );
    }
}
