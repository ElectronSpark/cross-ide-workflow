//! Replay synthetic PR observations against a separately frozen local report.
use super::{Report, hash, is_digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const TARGET_REF: &str = "refs/heads/main";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    repo_id: u64,
    target_ref: String,
    local_pr: u64,
    remote_pr: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    id: String,
    report: Report,
    binding: Binding,
    events: Vec<Event>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Event {
    delivery: u64,
    repo_id: u64,
    target_ref: String,
    remote_pr: u64,
    base: String,
    head: String,
    #[serde(deserialize_with = "explicit_merge")]
    merge: Option<String>,
    merge_parents: Vec<String>,
}

struct Facts {
    opened: bool,
    merged: Option<String>,
    unique: usize,
}

fn explicit_merge<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Option::<String>::deserialize(deserializer)
}

fn records(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|rows| rows.iter().all(Value::is_object))
}

pub fn observe_local(line: &str) -> Result<Value, &'static str> {
    // Decode the typed original separately so duplicate fields are rejected.
    let raw: Value = serde_json::from_str(line).map_err(|_| "invalid observe-local input")?;
    if !raw.is_object()
        || !raw["binding"].is_object()
        || !raw["report"].is_object()
        || !raw["report"]["batch"].is_object()
        || !records(&raw["report"]["batch"]["changes"])
        || !records(&raw["report"]["attempts"])
        || !records(&raw["events"])
    {
        return Err("invalid observe-local input");
    }
    let input: Input = serde_json::from_str(line).map_err(|_| "invalid observe-local input")?;
    input.report.validate()?;
    let frozen = &input.binding;
    if input.id != input.report.id()
        || frozen.repo_id == 0
        || frozen.remote_pr == 0
        || frozen.local_pr == 0
        || frozen.target_ref != TARGET_REF
        || !(1..=128).contains(&input.events.len())
    {
        return Err("invalid frozen binding or event count");
    }
    let change = input
        .report
        .batch
        .changes
        .iter()
        .find(|change| change.pr == frozen.local_pr && input.report.passed.contains(&change.pr))
        .ok_or("local PR did not pass the bound report")?;
    let base = input.report.batch.base.as_str();
    let head = change.head.as_str();
    for event in &input.events {
        if event.repo_id != frozen.repo_id
            || event.target_ref != frozen.target_ref
            || event.remote_pr != frozen.remote_pr
            || event.base != base
            || event.head != head
        {
            return Err("event does not match frozen PR binding");
        }
        match event.merge.as_deref() {
            Some(commit) => {
                let [first, second] = event.merge_parents.as_slice() else {
                    return Err("merge requires ordered base and head parents");
                };
                if !is_digest(commit, base.len())
                    || commit == base
                    || commit == head
                    || first != base
                    || second != head
                {
                    return Err("merge requires a new commit with ordered base and head parents");
                }
            }
            None if !event.merge_parents.is_empty() => {
                return Err("opened event has merge parents");
            }
            None => {}
        }
    }
    let facts = fold(&input.events)?;
    let state = match (facts.opened, facts.merged.is_some()) {
        (true, true) => "merged",
        (true, false) => "opened",
        (false, _) => "awaiting_open",
    };
    let binding = hash(&(
        "workflow-batch-observe-local-v1",
        &input.id,
        hash(&input.report),
        frozen,
    ));
    Ok(json!({
        "synthetic":true,"id":input.id,"binding":binding,"jobs":change.jobs,
        "opened":facts.opened,"merged":facts.merged,"unique":facts.unique,"state":state
    }))
}

fn fold(events: &[Event]) -> Result<Facts, &'static str> {
    use std::collections::HashMap;

    let mut deliveries = HashMap::new();
    let mut opened = false;
    let mut merged = None;

    for event in events {
        if event.delivery == 0 {
            return Err("zero delivery id");
        }

        let fact = event.merge.as_deref();
        if let Some(previous) = deliveries.insert(event.delivery, fact) {
            if previous != fact {
                return Err("conflicting delivery contents");
            }
            continue;
        }

        match fact {
            None => opened = true,
            Some(commit) => match merged {
                None => merged = Some(commit),
                Some(previous) if previous != commit => {
                    return Err("conflicting merge commits");
                }
                Some(_) => {}
            },
        }
    }

    let unique = usize::from(opened) + usize::from(merged.is_some());
    Ok(Facts {
        opened,
        merged: merged.map(str::to_owned),
        unique,
    })
}
