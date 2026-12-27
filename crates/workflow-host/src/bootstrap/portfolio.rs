//! Read-only plan overlay and explicit references to real goals. No dispatch side effects.
use super::*;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Default)]
struct Links {
    active: BTreeMap<String, BTreeSet<u64>>,
    history: Vec<Value>,
}

fn plan_progress(phase: &str, goals: &[&serde_json::Value]) -> &'static str {
    if goals.is_empty() {
        return match phase {
            "历史" => "history",
            "待议" => "decision",
            "延期" => "deferred",
            _ => "planned",
        };
    }

    let mut all_closable = true;
    let mut all_closed = true;

    for goal in goals {
        let Some(fields) = goal.as_object() else {
            return "conflict";
        };

        if !fields.values().all(serde_json::Value::is_boolean) {
            return "conflict";
        }

        let (Some(integrated), Some(closable), Some(closed)) = (
            fields
                .get("integrated")
                .and_then(serde_json::Value::as_bool),
            fields.get("closable").and_then(serde_json::Value::as_bool),
            fields.get("closed").and_then(serde_json::Value::as_bool),
        ) else {
            return "conflict";
        };

        if (closed && !closable) || (closable && !integrated) {
            return "conflict";
        }

        all_closable &= closable;
        all_closed &= closed;
    }

    if !all_closable {
        "active"
    } else if !all_closed {
        "closable"
    } else {
        "done"
    }
}

// The preview and import share one immutable source. No workspace file is read.
pub(super) fn snapshot() -> Result<&'static [Value], Error> {
    static ROWS: std::sync::OnceLock<Option<Vec<Value>>> = std::sync::OnceLock::new();
    ROWS.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../docs/design/bootstrap.json")).ok()
    })
    .as_deref()
    .ok_or(Error::InvalidData)
}

fn catalog(s: &Office) -> Vec<Value> {
    let mut rows = s.backlog.clone();
    let extra: Vec<Value> = serde_json::from_str(include_str!("../../../../docs/design/s7.json"))
        .expect("built-in plan");
    for row in extra {
        if !rows.iter().any(|r| r["id"] == row["id"]) {
            rows.push(row)
        }
    }
    rows
}

fn load(tx: &dyn Tx) -> Result<Links, Error> {
    tx.get("office", "plan_links")?
        .map(|raw| serde_json::from_slice(&raw).map_err(|_| Error::InvalidData))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn apply(tx: &mut dyn Tx, s: &Office, b: &Value) -> Result<R<Value>, Error> {
    let mut links = load(tx)?;
    let (Some(plan), Some(group)) = (b["plan"].as_str(), b["group"].as_u64()) else {
        return Ok(Err("请指定清单项与目标".into()));
    };
    if !catalog(s).iter().any(|r| r["id"] == plan)
        || !s.items.iter().any(|j| j.id == group && j.group == group)
    {
        return Ok(Err("清单或目标不存在".into()));
    }
    let Some(reason) = b["reason"]
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty() && t.chars().count() <= 512)
    else {
        return Ok(Err("请填写依据，最多 512 字".into()));
    };
    let ids = links.active.entry(plan.to_owned()).or_default();
    match b["op"].as_str() {
        Some("attach") if ids.insert(group) => {}
        Some("detach") if ids.remove(&group) => {}
        _ => return Ok(Err("关联已存在或请求无效".into())),
    }
    links
        .history
        .push(json!({"op":b["op"],"plan":plan,"group":group,"reason":reason,"time":now()}));
    tx.put(
        "office",
        "plan_links",
        serde_json::to_vec(&links).map_err(|_| Error::InvalidData)?,
    )?;
    Ok(Ok(json!({"plan":plan,"group":group})))
}

pub(super) fn view(tx: &dyn Tx, s: &Office, board: &Value) -> Result<Value, Error> {
    let links = load(tx)?;
    let mut rows = catalog(s);
    let goals = board["goals"].as_array().ok_or(Error::InvalidData)?;
    let mut linked = BTreeSet::new();
    for row in &mut rows {
        let id = row["id"].as_str().ok_or(Error::InvalidData)?;
        let groups = links.active.get(id).cloned().unwrap_or_default();
        linked.extend(groups.iter().copied());
        let flags: Vec<_> = groups
            .iter()
            .map(|group| {
                let Some(g) = goals.iter().find(|g| g["group"] == *group) else {
                    return Value::Null;
                };
                json!({"closed":g["closed"],"closable":g["closable"],"integrated":g["integrated"]})
            })
            .collect();
        let state = plan_progress(
            row["phase"].as_str().unwrap_or_default(),
            &flags.iter().collect::<Vec<_>>(),
        );
        let audit: Vec<_> = links.history.iter().filter(|r| r["plan"] == id).collect();
        row["audit"] = json!(audit);
        row["progress"] = json!(state);
        row["groups"] = json!(groups);
    }
    let unlinked: Vec<_> = goals
        .iter()
        .filter_map(|g| g["group"].as_u64())
        .filter(|g| !linked.contains(g))
        .collect();
    let built_in = snapshot()?;
    let existing = built_in
        .iter()
        .filter(|r| rows.iter().any(|row| row["id"] == r["id"]))
        .count();
    Ok(
        json!({"rows":rows,"unlinked":unlinked,"unfinished":s.items.iter().filter(|j|j.state!="done").count(),
        "snapshot":{"source":"docs/design/bootstrap.json","version":BUILD,
            "total":built_in.len(),"existing":existing,"added":if s.backlog.is_empty() {built_in.len()-existing} else {0},
            "incremental":rows.len()-s.backlog.len()}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_snapshot_has_distinct_ids_and_no_incremental_overlap() {
        let snapshot = snapshot().unwrap();
        let ids: BTreeSet<_> = snapshot.iter().map(|r| r["id"].as_str().unwrap()).collect();
        assert_eq!(ids.len(), snapshot.len());
        assert_eq!(snapshot.len(), 40);
        assert!(
            catalog(&Office::default())
                .iter()
                .all(|r| !ids.contains(r["id"].as_str().unwrap()))
        );
    }

    #[test]
    fn status_needs_consistent_goal_evidence() {
        let signed = json!({"closed":true,"closable":true,"integrated":true});
        let open = json!({"closed":false,"closable":true,"integrated":true});
        let queued = json!({"closed":false,"closable":false,"integrated":false});
        let mut bad = signed.clone();
        bad["extra"] = json!(0);
        for (phase, out) in [
            ("待议", "decision"),
            ("历史", "history"),
            ("延期", "deferred"),
            ("S7a", "planned"),
        ] {
            assert_eq!(plan_progress(phase, &[]), out);
            assert_eq!(plan_progress(phase, &[&signed, &open]), "closable");
            assert_eq!(plan_progress(phase, &[&signed, &queued]), "active");
            assert_eq!(plan_progress(phase, &[&signed]), "done");
            assert_eq!(plan_progress(phase, &[&queued, &bad]), "conflict");
            assert_eq!(plan_progress(phase, &[&Value::Null]), "conflict");
        }
    }
}
