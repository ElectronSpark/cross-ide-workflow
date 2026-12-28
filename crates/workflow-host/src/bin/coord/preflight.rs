//! A first selection failed before reservation. This proof only permits
//! consideration of an explicitly pinned new ballot, never reuse of a grant.
use super::*;

const FAILURE: &str = "模型预检未通过，未启动 · Codex 不可用，无法保证复核";

pub(super) fn verified(
    s: &Value,
    policy: &Value,
    j: &Job<'_>,
    request: &Value,
    answer: Option<&Value>,
) -> Option<bool> {
    let pin = &policy["routine"]["preflight_resume"];
    let item = j.card;
    let id = item["id"].as_u64()?;
    let gate = j.gate;
    let gateway = &j.team["gateway"];
    let center = j.center;
    let permits = center["permits"].as_array()?;
    let previous = permits.last()?;
    let version = previous["version"].as_u64()?;
    let start = previous["time"].as_u64()?;
    let until = pin["until"].as_u64()?;
    let failed = pin["failure_time"].as_u64()?;
    let old_id = previous["id"].as_u64()?;
    if id == 0
        || old_id == 0
        || pin["job"] != id
        || pin["permit"] != old_id
        || pin["request"] != request["id"].as_u64()?
        || pin["version"] != version.checked_add(1)?
        || gate["version"] != pin["version"]
        || until <= j.now
        || until - j.now > 3600
        || until > policy["routine"]["until"].as_u64()?
        || !digest(&pin["codex_sha256"])
        || pin["codex_sha256"] != gateway["codex_binding_sha256"]
        || policy["epoch"] != text(&gateway["epoch"])?
        || policy["build"] != text(&s["build"])?
        || previous["epoch"] == gateway["epoch"]
        || gate["same_epoch"] != false
        || item["origin"] != format!("KM-R1/simple/{id}")
        || item["split"] != false
        || j.complexity != Complexity::Simple
        || j.rule["accept"] != "text"
        || item["checks"] != 0
        || item["prior"] != json!([])
        || [
            "author",
            "reviewer",
            "review",
            "candidate",
            "reason",
            "error",
        ]
        .iter()
        .any(|k| item[*k] != "")
        || ["binding", "maker", "selection"]
            .iter()
            .any(|k| !item[*k].is_null())
        || j.items.iter().filter(|r| r["group"] == id).count() != 1
    {
        return None;
    }
    // finish_selection() burns the balance and advances the grant version
    // exactly once. An actual reservation always increases cumulative used.
    if previous["op"] != "activate"
        || previous["actor"] != 1
        || previous["groups"] != json!([id])
        || previous["limit"] != 3
        || previous["retry"] != 0
        || previous["overlap"] != false
        || previous.get("pending") != Some(&Value::Null)
        || !previous["route"].is_null()
        || previous["models"]["job"] != id
        || previous["models"]["allow_revision"] != false
        || permits.iter().filter(|p| j.permit_scope(p)).count() != 1
        || gate["enabled"] != false
        || gate["remaining"] != 0
        || gate["failures"] != 0
        || gate["retry_left"] != 0
        || gate.get("pending") != Some(&Value::Null)
        || gate["used"] != previous["used"].as_u64()?
        || gate["groups"] != previous["groups"]
        || gate["until"] != previous["until"]
        || gate["models"]["grant"] != previous["models"]
        || center["audit"]["operations"]
            .as_array()?
            .iter()
            .any(|op| op["job"] == id || op["group"] == id || op["permit"] == old_id)
        || failed < start
        || failed > j.now
        || failed > previous["until"].as_u64()?
    {
        return None;
    }
    let log = one(s["history"].as_array()?.iter().filter(|entry| {
        entry["message"] == FAILURE && entry["time"].as_u64().is_some_and(|t| t >= start)
    }))?;
    let approvals: Vec<_> = center["answers"]
        .as_array()?
        .iter()
        .filter(|a| a["group"] == id && a["choice"] != "explain")
        .collect();
    let original = *approvals.first()?;
    let old_request = one(center["requests"]
        .as_array()?
        .iter()
        .filter(|r| r["id"] == original["request"]))?;
    if log["time"] != failed
        || previous["answers"] != json!([original["id"].as_u64()?])
        || original["choice"] != "approve"
        || original["actor"] != 1
        || original["limit"] != 3
        || original["version"].as_u64()?.checked_add(1)? != version
        || original["until"] != previous["until"]
        || original["epoch"] != text(&previous["epoch"])?
        || original["models"] != previous["models"]
        || original["role_policy"] != ROLE_POLICY
        || original["model_binding"] != gate["models"]
        || original["key"] != text(&old_request["key"])?
        || old_request["job"] != id
        || old_request["kind"] != "dispatch"
        || old_request["active"] != false
        || old_request["phase"] != "work"
        || old_request["attempt"] != 0
        || old_request["run"] != 0
        || old_request["version"] != original["version"]
        || old_request["affected"] != json!([id])
        || original["references"] != request["references"]
        || old_request["references"] != request["references"]
    {
        return None;
    }
    Some(match answer {
        None => approvals.len() == 1,
        Some(fresh) => {
            approvals.len() == 2
                && approvals[1] == fresh
                && fresh["actor"] == 1
                && fresh["until"] == until
                && fresh["reason"] == j.evidence
                && fresh["model_binding"] == gate["models"]
                && fresh["time"].as_u64()? >= failed
        }
    })
}
