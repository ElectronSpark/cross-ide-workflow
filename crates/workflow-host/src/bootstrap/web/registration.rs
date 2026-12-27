//! Read-only registration and dispatch receipts. Nothing here grants or starts work.
use super::super::Job;
use super::*;
use std::collections::BTreeMap;

fn receipt_label(recorded: bool, approved: bool, enabled: bool, started: bool) -> &'static str {
    match (recorded, approved, enabled, started) {
        (_, _, _, true) => "已启动",
        (true, true, true, false) => "已启用",
        (true, true, false, false) => "已核准",
        (true, false, false, false) => "已登记",
        (false, false, false, false) => "未登记",
        _ => "待核对",
    }
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn started<'a>(ops: &'a [Value], j: &Job) -> Option<&'a Value> {
    // A reservation (or a state called "running") is not a launch. Look for the
    // wrapper receipt and its own earlier reservation, even after a later withdrawal.
    ops.iter().enumerate().rev().find_map(|(i, event)| {
        let matched = event["event"] == "launched"
            && event["facts"]["wrapper"] == true
            && event["job"] == j.id
            && event["group"] == j.group
            && event["run"].as_u64().is_some_and(|v| v > 0)
            && ops[..i].iter().any(|prior| {
                prior["event"] == "reserved"
                    && ["job", "group", "run", "attempt", "phase", "permit"]
                        .iter()
                        .all(|key| prior[*key] == event[*key])
            });
        matched.then_some(event)
    })
}

fn receipt(s: &Office, j: &Job, team: &Value, at: u64) -> Value {
    let center = &team["command_center"];
    let audit = &center["audit"];
    if audit["ok"] != true {
        return json!({"label":"待核对"});
    }
    let mut transfers = rows(&center["turns"])
        .iter()
        .filter(|t| t["linked"] == j.id && matches!(t["kind"].as_str(), Some("task" | "analysis")));
    let turn = transfers.next().unwrap_or(&Value::Null);
    let mut relevant = rows(&center["requests"]).iter().filter(|r| {
        r["active"] == true
            && r["kind"] == "dispatch"
            && r["group"] == j.group
            && rows(&r["affected"]).contains(&json!(j.id))
    });
    let request = relevant.next().unwrap_or(&Value::Null);
    let answer = rows(&center["answers"])
        .iter()
        .rev()
        .find(|a| a["key"] == request["key"] && a["choice"] != "explain")
        .filter(|a| {
            request["approval"] == "activate"
                && a["request"] == request["id"]
                && a["group"] == j.group
                && a["choice"] == "approve"
        });
    let epoch = team["gateway"]["epoch"].as_str().unwrap_or_default();
    let permit = rows(&center["permits"]).last().filter(|p| {
        matches!(
            p["op"].as_str(),
            Some("codex_budget" | "activate" | "narrow")
        ) && !epoch.is_empty()
            && p["epoch"] == epoch
            && rows(&p["groups"]).contains(&json!(j.group))
            && !s.paused
            && s.native.grant_reason(epoch, at, Some(j.group)).is_empty()
    });
    let launch = started(rows(&audit["operations"]), j);
    let unknown = transfers.next().is_some()
        || relevant.next().is_some()
        || (request["approval"] == "activate" && answer.is_none())
        || rows(&audit["legacy"]).iter().any(|r| r["job"] == j.id);
    let label = if unknown && launch.is_none() {
        "待核对"
    } else {
        receipt_label(
            true,
            answer.is_some() || permit.is_some(),
            permit.is_some(),
            launch.is_some(),
        )
    };
    json!({"label":label,"turn":turn["id"],"origin":turn["job"],"request":request["id"],
        "answer":answer.map(|a|&a["id"]),"permit":permit.map(|p|&p["id"]),
        "run":launch.map(|e|&e["run"])})
}

pub(super) fn view(s: &Office, team: &Value) -> Value {
    let at = now();
    let mut jobs = json!({});
    let mut counts = BTreeMap::new();
    for j in &s.items {
        jobs[j.id.to_string()] = receipt(s, j, team, at);
        *counts.entry(j.group).or_insert(0usize) += 1;
    }
    // Match only the exact old enqueue format, retaining the original log.
    let mut legacy = json!({});
    for (group, n) in counts {
        let old = format!("目标 {group} · 已批准 {n} 项");
        if s.history.iter().any(|entry| entry.message == old) {
            legacy[old] = json!(format!("目标 {group} · 已登记 {n} 项（旧版建单记录）"));
        }
    }
    json!({"jobs":jobs,"legacy":legacy})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_supported_stages_advance() {
        for recorded in [false, true] {
            for approved in [false, true] {
                for enabled in [false, true] {
                    let expected = match (recorded, approved, enabled) {
                        (false, false, false) => "未登记",
                        (true, false, false) => "已登记",
                        (true, true, false) => "已核准",
                        (true, true, true) => "已启用",
                        _ => "待核对",
                    };
                    assert_eq!(receipt_label(recorded, approved, enabled, false), expected);
                    assert_eq!(receipt_label(recorded, approved, enabled, true), "已启动");
                }
            }
        }
    }

    #[test]
    fn require_the_same_operation_and_preserve_legacy_history() {
        let mut s = Office::default();
        s.items.push(Job {
            id: 1,
            group: 1,
            run: 9,
            state: "running".into(),
            ..Job::default()
        });
        let original = "目标 1 · 已批准 1 项";
        s.log(original);
        s.log("目标 1 · 已批准 2 项");
        let saved = s.history.clone();
        let reserved = json!({"job":1,"group":1,"event":"reserved","run":9,"attempt":1,"phase":"work","permit":1});
        let mut launch = reserved.clone();
        launch["event"] = json!("launched");
        launch["facts"] = json!({"wrapper":true});
        let mut team = json!({"gateway":{"epoch":"pilot"},"command_center":{
            "audit":{"ok":true,"operations":[reserved]},"permits":[],"requests":[],"turns":[],"answers":[]
        }});
        let result = view(&s, &team);
        assert_eq!(
            result["legacy"][original],
            "目标 1 · 已登记 1 项（旧版建单记录）"
        );
        assert!(result["legacy"]["目标 1 · 已批准 2 项"].is_null());
        assert_eq!(s.history, saved);
        for key in ["job", "group", "run", "attempt", "phase", "permit", "facts"] {
            let mut wrong = launch.clone();
            wrong[key] = Value::Null;
            team["command_center"]["audit"]["operations"] = json!([reserved, wrong]);
            let status = view(&s, &team);
            assert_ne!(status["jobs"]["1"]["label"], "已启动");
            assert!(status["jobs"]["1"]["run"].is_null());
        }
        team["command_center"]["audit"]["operations"] = json!([reserved, launch]);
        let result = view(&s, &team);
        assert_eq!(result["jobs"]["1"]["label"], "已启动");
        assert_eq!(result["jobs"]["1"]["run"], 9);
        team["command_center"]["audit"]["ok"] = json!(false);
        assert_eq!(view(&s, &team)["jobs"]["1"]["label"], "待核对");
    }

    #[test]
    fn permit_is_scoped_and_cannot_be_reused_after_restart() {
        let mut s = Office::default();
        for id in [1, 2] {
            s.items.push(Job {
                id,
                group: id,
                state: "queued".into(),
                ..Job::default()
            });
        }
        let at = now();
        s.native
            .apply(
                &json!({"op":"codex_budget","version":0,"groups":[1],
            "evidence":"pilot","limit":3,"until":at+300}),
                "old",
                at,
                &[1, 2],
            )
            .unwrap();
        let mut team = json!({"gateway":{"epoch":"old"},"command_center":{
           "audit":{"ok":true},"permits":[{"id":4,"op":"codex_budget","epoch":"old","groups":[1]}]
        }});
        let jobs = &view(&s, &team)["jobs"];
        assert_eq!(jobs["1"]["label"], "已启用");
        assert_eq!(jobs["1"]["permit"], 4);
        assert_eq!(jobs["2"]["label"], "已登记");
        assert!(jobs["2"]["permit"].is_null());
        team["gateway"]["epoch"] = json!("new");
        assert_eq!(view(&s, &team)["jobs"]["1"]["label"], "已登记");
    }
}
