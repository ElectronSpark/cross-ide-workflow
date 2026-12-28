//! Multi-question responses. A recorded answer is never an executor grant.
use super::*;

fn ballot_ok(kind: &str, choice: &str, reason: &str) -> bool {
    matches!(
        (kind, choice),
        ("dispatch", "approve")
            | (
                "dispatch" | "external" | "reconcile" | "revise",
                "defer" | "reject"
            )
    ) && !reason.contains('\0')
        && (1..=500).contains(&reason.trim().chars().take(501).count())
}

pub(super) fn record(c: &mut Center, d: &Value, b: &Value, epoch: &str) -> R<Value> {
    let at = now();
    let items = b["answers"]
        .as_array()
        .filter(|a| !a.is_empty())
        .ok_or("请选择要答复的项目")?;
    let (rows, _) = routing::project(c, d);
    let mut found = std::collections::BTreeSet::new();
    let mut changes = Vec::new();
    for item in items {
        let key = item["key"].as_str().ok_or("请选择原申请")?;
        if !found.insert(key) {
            return Err("同批不能重复回答".into());
        }
        let r = rows
            .iter()
            .find(|r| r["active"] == true && r["key"] == key)
            .ok_or("原申请已失效，请重新核对")?;
        let choice = item["choice"].as_str().ok_or("未选择答复")?;
        let kind = r["kind"].as_str().unwrap_or_default();
        let reason = field(item, "reason", 500)?;
        if !item["models"].is_null()
            && (items.len() != 1
                || !item["route"].is_null()
                || choice != "approve"
                || kind != "dispatch"
                || r["job"] != item["models"]["job"]
                || r["affected"] != json!([r["job"]])
                || item["until"].as_u64().is_none_or(|t| t > at + 3600))
        {
            return Err("模型许可只能批准一张新单，最长一小时".into());
        }
        if let Some(route) = item.get("route") {
            let plan = deepseek::parse(route)?;
            if items.len() != 1
                || choice != "approve"
                || r["phase"] != "work"
                || r["attempt"] != 0
                || r["run"] != 0
                || r["job"] != plan.job
                || r["group"] != plan.job
                || r["affected"] != json!([plan.job])
                || item["limit"] != 3
                || item["until"].as_u64().is_none_or(|t| t > at + 3600)
            {
                return Err("双端授权仅限一张新单，一次制作和两次 Codex 复核".into());
            }
        }
        if choice != "explain" && !ballot_ok(kind, choice, &reason) {
            return Err("无法替原平台、复核岗或未决操作批准".into());
        }
        if choice == "approve" {
            if !item["limit"]
                .as_u64()
                .is_some_and(|n| (1..=30).contains(&n))
                || !item["until"]
                    .as_u64()
                    .is_some_and(|n| n > at && n - at <= 86400)
                || r["references"]
                    .as_array()
                    .is_none_or(|v| v.iter().any(|x| x["valid"] != true))
            {
                return Err("请核对次数、期限与所关联的有效决定".into());
            }
        } else if item.get("limit").is_some() || item.get("until").is_some() {
            return Err("仅批准项可填写范围".into());
        }
        let id = c.answers.len() + changes.len() + 1;
        changes.push(json!({"id":id,"key":key,"request":r["id"],"group":r["group"],"actor":1,
        "epoch":epoch,"choice":choice,"reason":reason,"time":at,"version":r["version"],"references":r["references"],
        "limit":item["limit"],"until":item["until"],"route":item["route"],"models":item["models"]}));
    }
    let ids: Vec<_> = changes.iter().map(|a| a["id"].clone()).collect();
    c.answers.extend(changes);
    Ok(json!({"answers":ids,"activated":false}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn questionnaire_is_atomic_and_not_a_budget() {
        for kind in ["external", "revise", "reconcile"] {
            assert!(!ballot_ok(kind, "approve", "e"));
            assert!(ballot_ok(kind, "defer", "e"));
        }
        assert!(!ballot_ok("dispatch", "approve", "\0"));
        assert!(!ballot_ok("dispatch", "approve", &"日".repeat(501)));
        assert!(ballot_ok("dispatch", "approve", &"日".repeat(500)));
        let mut c = Center::default();
        c.requests
            .push(json!({"key":"a","active":true,"kind":"dispatch"}));
        c.links.push(json!({"key":"a","decision":3,"revision":1}));
        let cmd = json!({"answers":[{"key":"a","choice":"approve","limit":1,"until":now()+60,"reason":"ok"}]});
        assert!(record(&mut c, &Value::Null, &cmd, "x").is_err());
        assert!(c.answers.is_empty());
        assert!(check_call(br#"{"body":{"op":"ballot","answers":[{"key":"x","choice":"approve","reason":"ok","limit":1,"limit":2}]}}"#).is_err());
    }
}
