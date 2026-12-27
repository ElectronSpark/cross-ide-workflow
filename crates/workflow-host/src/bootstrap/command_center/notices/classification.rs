//! Controller-only projection over the original notices and the current queue.
//! Reading a notice and resolving its cause are independent events.
use super::*;
use std::collections::BTreeMap;

#[cfg(test)]
mod tests;

fn rows(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn number(value: &Value) -> u64 {
    value.as_u64().unwrap_or_default()
}

struct Source {
    job: u64,
    cause: String,
    active: bool,
    historical: bool,
}

fn source(
    n: &Value,
    requests: &BTreeMap<u64, &Value>,
    answers: &BTreeMap<u64, &Value>,
    s: &Office,
) -> Source {
    let mut owner = Source {
        job: number(&n["job"]),
        cause: String::new(),
        active: false,
        historical: false,
    };
    let id = number(&n["source"]);
    if id == 0 || n["conflict"] == true {
        owner.historical = true;
        return owner;
    }
    match n["kind"].as_str() {
        Some("request" | "answer") => {
            let answer = if n["kind"] == "answer" {
                answers.get(&id).copied()
            } else {
                None
            };
            let found = if n["kind"] == "request" {
                requests.get(&id).filter(|r| r["job"] == n["job"])
            } else {
                answer.and_then(|a| {
                    requests
                        .get(&number(&a["request"]))
                        .filter(|r| a["key"] == r["key"] && a["group"] == r["group"])
                })
            };
            if let Some(r) = found {
                owner.job = number(&r["job"]);
                owner.historical = r["active"] != true;
                // An expired approval cannot stand in for the request now awaiting
                // a fresh decision. The queue has already checked time and evidence.
                if answer.is_some_and(|a| match a["choice"].as_str() {
                    Some("approve") => r["approval"] != "activate",
                    Some("reject" | "defer") => r["approval"] != a["choice"],
                    Some("explain") => false,
                    _ => true,
                }) {
                    owner.historical = true;
                    return owner;
                }
                // Explanations neither replace a decision nor close an open request.
                if answer.is_none_or(|a| a["choice"] != "explain") {
                    owner.cause = r["key"].as_str().unwrap_or_default().into();
                    owner.active = !owner.historical;
                }
            } else {
                owner.historical = true;
            }
        }
        Some("progress") => {
            owner.cause = n["event"].as_str().unwrap_or_default().into();
            owner.active = s.items.iter().any(|j| {
                j.id == owner.job
                    && j.id == id
                    && n["group"] == j.group
                    && n["event"] == format!("progress:{}:{}:{}:{}", j.id, j.run, j.phase, j.state)
            });
            owner.historical = !owner.active;
        }
        Some("permit") => {}
        _ => owner.historical = true,
    }
    owner
}

fn recoveries(center: &Value) -> Vec<Value> {
    let mut pending = BTreeSet::new();
    let mut recovered = Vec::new();
    // Only a confirmed late return of this exact, outstanding operation is
    // automatic recovery. A manual decision or a replacement is a separate fact.
    for op in rows(&center["audit"]["operations"]) {
        let key = (
            number(&op["job"]),
            number(&op["group"]),
            number(&op["run"]),
            number(&op["attempt"]),
            op["phase"].as_str().unwrap_or_default(),
        );
        if key.0 == 0 || key.1 == 0 || key.2 == 0 || key.3 == 0 || key.4.is_empty() {
            continue;
        }
        match op["event"].as_str() {
            Some("uncertain") => {
                pending.insert(key);
            }
            Some("quarantined" | "sealed" | "replacement") => {
                pending.remove(&key);
            }
            Some("receipt")
                if pending.remove(&key)
                    && op["facts"]["source"] == "late"
                    && op["facts"]["valid"] == true
                    && number(&op["id"]) > 0 =>
            {
                recovered.push(json!({"job":key.0,"group":key.1,"run":key.2,"operation":op["id"]}));
            }
            _ => {}
        }
    }
    recovered
}

fn work(status: &Value, s: &Office) -> Vec<Value> {
    let team = &status["team"];
    let center = &team["command_center"];
    let schedule = &status["scheduler"];
    let mut open = Vec::new();
    if center["audit"]["ok"] != true {
        return vec![
            json!({"lane":"blocked","level":"escalated","reason":"审批审计不一致",
            "owner":"维护者","action":"保留原件并核查历史"}),
        ];
    }
    let fault = matches!(schedule["state"].as_str(), Some("fault" | "conflict"));
    if fault {
        open.push(
            json!({"lane":"blocked","level":"escalated","reason":schedule["label"],
            "owner":schedule["role"],"action":schedule["action"],"job":schedule["item"]}),
        );
    }
    let mut waiting: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    for j in &s.items {
        let hint = &center["next"][j.id.to_string()];
        let selected = schedule["item"] == j.id;
        if selected && fault {
            continue;
        }
        let rank = rows(&team["resource_center"]["queue"]).iter().find(|r| {
            j.state == "queued"
                && !s.paused
                && !j.plan.held
                && !j.plan.cancelled
                && r["job"] == j.id
                && r["priority_blocked"] == true
        });
        let kind = hint["kind"].as_str().unwrap_or_default();
        let mut row = json!({"job":j.id,"group":j.group,"run":j.run,"request":hint["request"],
            "kind":kind,"reason":hint["reason"],"owner":hint["owner"],"action":hint["action"]});
        let permissions: Vec<_> = rows(&hint["resource_actions"])
            .iter()
            .filter(|a| a["job"] == j.id && a["kind"] == "permission" && a["key"].is_string())
            .map(|a| &a["key"])
            .collect();
        if !permissions.is_empty() {
            row["permissions"] = json!(permissions);
        }
        let same =
            selected && j.run != 0 && schedule["run"] == j.run && schedule["state"] == j.state;
        let stall = same
            && schedule["alarm"] == true
            && matches!(j.state.as_str(), "running" | "reviewing");
        let watching = same && j.state == "uncertain" && schedule["watch_until"].is_u64();
        let (lane, level) = if stall || watching {
            row["reason"] = schedule["label"].clone();
            row["owner"] = schedule["role"].clone();
            row["action"] = schedule["action"].clone();
            ("blocked", if watching { "watch" } else { "escalated" })
        } else if matches!(kind, "uncertain" | "blocked" | "conflict") {
            ("blocked", "escalated")
        } else if let Some(rank) = rank {
            row["reason"] = rank["rank_reason"].clone();
            row["owner"] = json!("指挥者");
            row["action"] = json!("核对原目标和调级依据");
            ("blocked", "normal")
        } else if hint["scope_conflict"].is_object() {
            row["scope_conflict"] = hint["scope_conflict"].clone();
            ("blocked", "normal")
        } else if !permissions.is_empty()
            || matches!(
                kind,
                "approval" | "activate" | "acceptance" | "close" | "coverage"
            )
        {
            ("todo", "normal")
        } else if kind == "waiting"
            && number(&hint["queue_barrier"]) != 0
            && hint["queue_barrier"] != j.id
        {
            waiting
                .entry(number(&hint["queue_barrier"]))
                .or_default()
                .push(j.id);
            continue;
        } else if matches!(
            kind,
            "resource" | "waiting" | "reject" | "evidence" | "defer" | "paused"
        ) {
            ("blocked", "normal")
        } else {
            continue;
        };
        row["lane"] = json!(lane);
        row["level"] = json!(level);
        open.push(row);
    }
    for (job, affected) in waiting {
        if let Some(row) = open.iter_mut().find(|row| row["job"] == job) {
            row["waiting"] = json!(affected);
        } else {
            let hint = &center["next"][job.to_string()];
            open.push(
                json!({"lane":"blocked","level":"normal","job":job,"waiting":affected,
                "reason":hint["reason"],"owner":hint["owner"],"action":hint["action"]}),
            );
        }
    }
    open
}

pub(in crate::bootstrap) fn project_notices(s: &Office, status: &mut Value) {
    let mut open = work(status, s);
    let center = &mut status["team"]["command_center"];
    let requests = rows(&center["requests"])
        .iter()
        .map(|r| (number(&r["id"]), r))
        .collect();
    let answers = rows(&center["answers"])
        .iter()
        .map(|r| (number(&r["id"]), r))
        .collect();
    let sources: Vec<_> = rows(&center["notices"])
        .iter()
        .map(|n| source(n, &requests, &answers, s))
        .collect();
    let records: Vec<_> = rows(&center["notices"])
        .iter()
        .zip(&sources)
        .map(|(n, origin)| (number(&n["id"]), origin.job, origin.cause.clone()))
        .collect();
    let latest = super::latest_notices(&records);
    let recovered = if center["audit"]["ok"] == true {
        recoveries(center)
    } else {
        Vec::new()
    };
    let Some(notices) = center["notices"].as_array_mut() else {
        return;
    };
    for (n, origin) in notices.iter_mut().zip(&sources) {
        n["lane"] = json!("history");
        if origin.job != 0 {
            n["job"] = json!(origin.job);
        }
    }
    let mut by_job: BTreeMap<_, _> = open
        .iter_mut()
        .filter_map(|r| {
            let id = number(&r["job"]);
            (id > 0).then_some((id, r))
        })
        .collect();
    for i in latest {
        let notice = &mut notices[i];
        let original = &sources[i];
        if original.historical {
            continue;
        }
        if original.active
            && let Some(row) = by_job.get_mut(&original.job)
        {
            if row["notice"].is_null() {
                row["notice"] = notice["id"].clone();
                notice["lane"] = row["lane"].clone();
            }
        } else if notice["read"] != true {
            notice["lane"] = json!("info");
        }
    }
    let count = |lane: &str| notices.iter().filter(|n| n["lane"] == lane).count();
    center["notice_summary"] = json!({"counts":{
        "todo":open.iter().filter(|r| r["lane"]=="todo").count(),
        "blocked":open.iter().filter(|r| r["lane"]=="blocked").count(),
        "escalated":open.iter().filter(|r|r["level"]=="escalated").count(),
        "info":count("info"),"history":count("history"),"recovered":recovered.len()
    },"open":open,"recoveries":recovered});
}
