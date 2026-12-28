//! Read-only accounting of every original. No write API or model calls.
use super::sha;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

pub fn inspect(s: &Value, p: &Value) -> Result<Value, String> {
    let mut by_id = BTreeMap::new();
    let mut seen = BTreeSet::new();
    let mut done = 0;
    let mut rows = vec![];
    let mut unknown = vec![];
    let mut unresolved = vec![];
    let mut scheduled = 0;
    let mut waiting = 0;
    let mut held = 0;
    let empty = json!([]);
    for field in ["jobs", "observations", "deferred"] {
        let list = p
            .get(field)
            .unwrap_or(&empty)
            .as_array()
            .ok_or("invalid coverage list")?;
        for r in list {
            let id = if field == "deferred" { r } else { &r["id"] }
                .as_u64()
                .ok_or("bad original")?;
            if id == 0 || by_id.insert(id, (field, r)).is_some() {
                return Err("overlapping coverage".into());
            }
        }
    }
    for j in s["items"].as_array().ok_or("missing originals")? {
        let id = j["id"].as_u64().ok_or("bad job")?;
        if !seen.insert(id) {
            return Err("duplicate original".into());
        }
        let entry = by_id.remove(&id);
        if j["state"] == "uncertain" {
            unresolved
                .push(json!({"job":id,"operation":j["run"],"phase":j["phase"],"retry":false}));
        }
        if j["state"] == "done" {
            done += 1;
            continue;
        }
        let mut row = json!({"job":id,"state":j["state"],"phase":j["phase"]});
        if j["plan"]["held"] == true
            || j["plan"]["cancelled"] == true
            || matches!(entry, Some(("deferred", _)))
        {
            held += 1;
            row["scope"] = json!("preserved");
        } else if let Some((kind, rule)) = entry {
            let fp = sha(format!(
                "{}\n{}",
                j["title"].as_str().ok_or("missing title")?,
                j["detail"].as_str().ok_or("missing detail")?
            ));
            if rule["fingerprint"] != fp || rule["group"] != j["group"] {
                return Err(format!("coverage drift #{id}"));
            }
            if kind == "jobs" {
                scheduled += 1;
                row["scope"] = json!("managed");
            } else {
                let reason = rule["needs"]
                    .as_str()
                    .filter(|x| !x.trim().is_empty() && x.chars().count() <= 180)
                    .ok_or("missing dependency")?;
                waiting += 1;
                row["scope"] = json!("awaiting_evidence");
                row["needs"] = json!(reason);
            }
        } else {
            unknown.push(id);
            row["scope"] = json!("unclassified");
        }
        rows.push(row);
    }
    if !by_id.is_empty() {
        return Err("original no longer present".into());
    }
    Ok(
        json!({"revision":s["revision"],"accepted":done,"managed":scheduled,"preserved":held,
        "awaiting_evidence":waiting,"unclassified":unknown,"unresolved":unresolved,"open":rows}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn incomplete_is_neither_deferred_nor_approved() {
        let mut s = json!({"items":[{"id":1,"state":"done"},{"id":2,"plan":{"held":true}},
            {"id":3,"group":3,"title":"A","detail":"B","state":"queued"},{"id":4}]});
        let mut p = json!({"observations":[{"id":3,"group":3,"fingerprint":sha("A\nB"),"needs":"site receipt"}]});
        let out = inspect(&s, &p).unwrap();
        for k in ["preserved", "accepted", "awaiting_evidence"] {
            assert_eq!(out[k], 1)
        }
        assert_eq!(out["unclassified"], json!([4]));
        assert_eq!(out["managed"], 0);
        s["items"][2]["state"] = json!("uncertain");
        s["items"][2]["run"] = json!(41);
        let updated = inspect(&s, &p).unwrap();
        assert_eq!(updated["unresolved"][0]["operation"], 41);
        assert_eq!(updated["unresolved"][0]["retry"], false);
        s["items"][2]["detail"] = json!("changed");
        assert!(inspect(&s, &p).is_err());
        s["items"][2]["detail"] = json!("B");
        p["deferred"] = json!([3]);
        assert!(inspect(&s, &p).is_err());
    }
}
