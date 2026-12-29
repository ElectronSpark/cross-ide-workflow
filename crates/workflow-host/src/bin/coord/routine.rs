//! Opt-in controller classification and pinned project policy.
//! The body of a ticket never grants authority. Old "new" commands are inert.
use super::*;
use std::collections::BTreeSet;

const GOAL: &str = "日常单按原件完成独验和签收";

// Only the controller's own single-original Sprint may move into a transient
// model wait. A matching name alone is insufficient to claim a batch.
fn local_scope(p: &Value, id: u64, sprint: Option<&Value>, mapping: &Value) -> bool {
    let unbound = mapping.get("sprint") == Some(&Value::Null)
        && mapping["renew"] == false
        && matches!(
            mapping["line"].as_str(),
            Some("unmapped" | "continuous" | "backlog")
        );
    let Some(row) = sprint else {
        return unbound;
    };
    let (Some(owner), Some(zone)) = (p["owner"].as_str(), p["zone"].as_str()) else {
        return false;
    };
    plan::goal_matches(row, owner, zone, GOAL)
        && row["references"].as_array().is_some_and(Vec::is_empty)
        && row["jobs"] == json!([id])
        && row["initial"] == row["jobs"]
        && row["id"].as_u64().is_some_and(|sid| sid > 0)
        && match row["state"].as_str() {
            Some("draft") => unbound && mapping["line"] != "continuous",
            Some("frozen" | "active") => {
                mapping["line"] == "member" && mapping["sprint"] == row["id"]
            }
            _ => false,
        }
}

fn ids(p: &Value, field: &str) -> BTreeSet<u64> {
    p[field]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| row.as_u64().or_else(|| row["id"].as_u64()))
        .collect()
}
fn fingerprint(j: &Value) -> Result<String, String> {
    Ok(sha(format!(
        "{}\n{}",
        j["title"].as_str().ok_or("title")?,
        j["detail"].as_str().ok_or("detail")?
    )))
}

fn room(s: &Value, id: u64) -> bool {
    let r = &s["team"]["resource_center"];
    r["queue"].as_array().is_some_and(|q| {
        q.iter().any(|j| {
            j["job"] == id
                && j["scope_conflict"].is_null()
                && j["after"].as_array().is_some_and(Vec::is_empty)
        })
    }) && r["dependencies"]["current"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["job"] == id && row["phase"] == "work")
        .all(|row| row["ready"] == true)
}

pub(super) fn permitted(s: &Value, p: &Value, dir: &Path, j: &Value) -> bool {
    supply::allows(s, p, j) && supply::key(j).is_none_or(|key| client::registered(s, dir, key, j))
}

// Recompute the view at every turn, even when no model can currently run.
// The pinned file is an authority envelope, never a mutable work queue.
pub fn derive(s: &Value, p: &mut Value, dir: &Path) -> Result<(), String> {
    let Some(r) = p.get("routine").cloned() else {
        return Ok(());
    };
    let after = r["after"].as_u64().ok_or("missing routine floor")?;
    if r["version"] != 1
        || r["enabled"] != true
        || !r["harness"].is_boolean()
        || r["until"].as_u64().is_none_or(|until| {
            until
                <= SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs()
        })
        || !p["batches"].is_array()
        || !p["observations"].is_array()
        || !p["deferred"].is_array()
        || !p["jobs"].is_array()
    {
        return Err("routine policy invalid, disabled or expired".into());
    }
    let mut excluded = ids(p, "deferred");
    excluded.extend(ids(p, "jobs"));
    let mut local = Vec::new();
    let mut evidence = Vec::new();
    let mut candidates = Vec::new();
    let mut claimed = Vec::new();
    let sp = &s["team"]["sprint"];
    let rows = sp["rows"].as_array().ok_or("sprints")?;
    let has_live = rows.iter().any(|row| row["state"] != "closed");
    for j in s["items"].as_array().ok_or("originals")? {
        let id = j["id"].as_u64().ok_or("id")?;
        if j["state"] == "acceptance" {
            let writable = p["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .any(|q| q["id"] == id && q["accept"] != "manual");
            if !writable {
                local.push(id)
            }
        }
        if excluded.contains(&id) || j["plan"]["held"] != false || j["plan"]["cancelled"] != false {
            continue;
        }
        let fp = fingerprint(j)?;
        let observation = ids(p, "observations").contains(&id);
        let label = format!("R1-{id}-{}", &fp[..10]);
        let mut named = rows.iter().filter(|row| row["name"] == label);
        let sprint = named.next();
        let supplied = supply::key(j);
        if j["state"] == "done" && sprint.is_none_or(|row| row["state"] == "closed") {
            continue;
        }
        // Execution evidence can expire after acceptance. Admit only the
        // original stopped singleton for closure, with no execution profile.
        if j["state"] == "done"
            && let Some(key) = supplied
        {
            if !observation
                && sprint.is_some_and(|row| {
                    row["state"] == "stopped"
                        && row["jobs"] == json!([id])
                        && row["initial"] == row["jobs"]
                })
                && named.next().is_none()
                && client::registered(s, dir, key, j)
            {
                p["jobs"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":id,"group":id,"fingerprint":fp,
                    "brief":"","accept":"manual","supply_close":true,"text_only":true,"required":[j["title"]]}));
                p["batches"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"name":label,"goal":GOAL,"jobs":[id]}));
            }
            continue;
        }
        if !permitted(s, p, dir, j) {
            if !observation && j["state"] != "done" {
                p["observations"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":id,"group":j["group"],
                    "fingerprint":fp,"auto":true,"needs":"核对补证原单、唯一性、授权范围和本机登记回执"}));
            }
            continue;
        }
        let predefined = r["verification"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|v| v["id"] == id);
        let level = if supplied.is_some() {
            Some("simple")
        } else {
            ["simple", "complex"]
                .into_iter()
                .find(|level| j["origin"] == format!("KM-R1/{level}/{id}"))
        };
        if supplied.is_some() && predefined.is_some() {
            continue;
        }
        let rule = if let Some(profile) = predefined {
            if profile["fingerprint"] != fp
                || profile["group"] != id
                || j["group"] != id
                || profile["accept"] != "evidence"
                || !observation
            {
                return Err("verification source drift".into());
            }
            // A missing, stale or tampered receipt holds only its own job.
            let mut single = json!({"jobs":[profile.clone()]});
            let ready = super::validate_jobs(s, &mut single, dir).is_ok();
            evidence.push(json!({"job":id,"ready":ready,"suite":profile["suite"]}));
            if !ready {
                continue;
            }
            claimed.push(id);
            profile.clone()
        } else if let Some(level) =
            level.filter(|_| id > after && !observation && j["group"] == id && j["split"] == false)
        {
            json!({"id":id,"group":id,"fingerprint":fp,"complexity":level,
                "paid":r["harness"]==true && level=="simple",
                "allow_failover":level=="simple","repair_return":true,
                "accept":"text","text_only":true,"required":[j["title"]],
                "brief":if supplied.is_some(){""}else{"本机日常开发候选。仅按原单输出可复核的文本或补丁，包含完整标题、修改和验证方法。"}})
        } else {
            if !observation && j["state"] != "done" {
                p["observations"].as_array_mut().unwrap().push(json!({"id":id,"group":j["group"],"fingerprint":fp,"auto":true,"needs":"未标记日常范围、专项或多条款，保留原单等待分类"}));
            }
            continue;
        };
        let mapping = sp["mapping"]
            .as_array()
            .and_then(|m| m.iter().find(|v| v["job"] == id))
            .ok_or("mapping")?;
        let fresh = j["state"] == "queued" && j["run"] == 0 && j["attempt"] == 0;
        // Recheck until the first decision, including the gap between drafting,
        // starting and voting. Never write the observation or alter the Sprint.
        if fresh
            && j["phase"] == "work"
            && j["task"] == 0
            && predefined.is_none()
            && named.next().is_none()
            && local_scope(p, id, sprint, mapping)
            && let Some(reason) = execution::new_model_wait(s, p, &rule)
        {
            p["observations"]
                .as_array_mut()
                .unwrap()
                .push(json!({"id":id,"group":id,"fingerprint":fp,"auto":true,"needs":reason}));
            continue;
        }
        local.retain(|x| *x != id);
        p["jobs"].as_array_mut().unwrap().push(rule);
        let batch = json!({"name":label,"goal":GOAL,"jobs":[id]});
        if sprint.is_some_and(|row| row["state"] != "closed") {
            p["batches"].as_array_mut().unwrap().push(batch);
        } else if !has_live
            && fresh
            && mapping["renew"] == false
            && matches!(mapping["line"].as_str(), Some("unmapped" | "backlog"))
            && room(s, id)
        {
            candidates.push((id, batch));
        }
    }
    if let Some(q) = s["team"]["resource_center"]["queue"].as_array() {
        candidates.sort_by_key(|(id, _)| q.iter().position(|row| row["job"] == *id));
    }
    if let Some((_, batch)) = candidates.into_iter().next() {
        p["batches"].as_array_mut().unwrap().push(batch)
    }
    p["observations"]
        .as_array_mut()
        .unwrap()
        .retain(|v| !v["id"].as_u64().is_some_and(|id| claimed.contains(&id)));
    p["local_wait"] = json!(local);
    p["proof_checks"] = json!(evidence);
    Ok(())
}
