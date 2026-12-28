//! Replay synthetic PR observations against a separately frozen local report.
use super::{Change, Report, hash, is_digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

const TARGET_REF: &str = "refs/heads/main";
pub(crate) const MAX_DELIVERIES: usize = 128;

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Binding {
    pub(crate) repo_id: u64,
    pub(crate) target_ref: String,
    pub(crate) local_pr: u64,
    pub(crate) remote_pr: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    id: String,
    report: Report,
    binding: Binding,
    events: Vec<Event>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    pub(crate) delivery: u64,
    repo_id: u64,
    target_ref: String,
    remote_pr: u64,
    base: String,
    head: String,
    #[serde(deserialize_with = "explicit_merge")]
    merge: Option<String>,
    merge_parents: Vec<String>,
}

pub(crate) struct Facts {
    pub(crate) opened: bool,
    pub(crate) merged: Option<String>,
    pub(crate) unique: usize,
}

impl Facts {
    pub(crate) fn state(&self) -> &'static str {
        match (self.opened, self.merged.is_some()) {
            (true, true) => "merged",
            (true, false) => "opened",
            (false, _) => "awaiting_open",
        }
    }
}

impl Binding {
    pub(crate) fn passed_change<'a>(
        &self,
        id: &str,
        report: &'a Report,
    ) -> Result<&'a Change, &'static str> {
        report.validate()?;
        if id != report.id()
            || self.repo_id == 0
            || self.remote_pr == 0
            || self.local_pr == 0
            || self.target_ref != TARGET_REF
        {
            return Err("invalid frozen binding or event count");
        }
        report
            .batch
            .changes
            .iter()
            .find(|change| change.pr == self.local_pr && report.passed.contains(&change.pr))
            .ok_or("local PR did not pass the bound report")
    }

    pub(crate) fn digest(&self, id: &str, report_sha256: &str) -> String {
        hash(&("workflow-batch-observe-local-v1", id, report_sha256, self))
    }

    pub(crate) fn check_event(
        &self,
        base: &str,
        head: &str,
        event: &Event,
    ) -> Result<(), &'static str> {
        if event.repo_id != self.repo_id
            || event.target_ref != self.target_ref
            || event.remote_pr != self.remote_pr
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
        Ok(())
    }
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
    let frozen = &input.binding;
    if !(1..=MAX_DELIVERIES).contains(&input.events.len()) {
        input.report.validate()?;
        return Err("invalid frozen binding or event count");
    }
    let change = frozen.passed_change(&input.id, &input.report)?;
    for event in &input.events {
        frozen.check_event(&input.report.batch.base, &change.head, event)?;
    }
    let facts = fold(&input.events)?;
    let binding = frozen.digest(&input.id, &hash(&input.report));
    Ok(json!({
        "synthetic":true,"id":input.id,"binding":binding,"jobs":change.jobs,
        "opened":facts.opened,"merged":facts.merged,"unique":facts.unique,"state":facts.state()
    }))
}

pub(crate) fn check_merge_parents<'a>(
    events: impl IntoIterator<Item = &'a Event>,
) -> Result<(), &'static str> {
    use std::collections::BTreeMap;
    let mut claims = BTreeMap::new();
    for event in events {
        let parents = event.merge_parents.as_slice();
        if let Some(commit) = event.merge.as_deref()
            && claims
                .insert((event.repo_id, commit), parents)
                .is_some_and(|previous| previous != parents)
        {
            return Err("同一仓库的合入提交已有不同父序");
        }
    }
    Ok(())
}

pub(crate) fn fold(events: &[Event]) -> Result<Facts, &'static str> {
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
