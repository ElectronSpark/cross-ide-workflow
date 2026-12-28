//! Integration imports do not approve publication, budgets or delivery.
use super::*;
use crate::batch::Report;
use crate::batch::remote::{Binding, Event};
pub(super) mod pr_inbox;
mod repair;
pub(super) use repair::plan::query as repair_plan;
pub(super) use repair::replay::{KEY as REPLAY_KEY, before_accept, verify as verify_replays};
use repair::replay::{Observation, Replay};

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Record {
        id: String,
        report: Report,
        reason: String,
    },
    LinkRepair {
        old: String,
        next: String,
        issue: u64,
        reason: String,
    },
    BindPr {
        id: String,
        report_sha256: String,
        binding: Binding,
        reason: String,
    },
    ReportReplay {
        id: String,
        report_sha256: String,
        issue: u64,
        next: String,
        next_sha256: String,
        observation: Observation,
    },
    ObservePr {
        binding: String,
        event: Event,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    report: Report,
    reason: String,
    issue: Option<u64>,
    at: u64,
}

const KEY: &str = "batches_v1";
pub(super) const REPAIR_KEY: &str = "batch_repairs_v1";

pub(super) fn check_call(bytes: &[u8], body: &Value, pilot: bool) -> R<()> {
    #[derive(Deserialize)]
    struct Request {
        body: Command,
    }
    let request: Request =
        serde_json::from_slice(bytes).map_err(|_| "集成操作格式或字段无效".to_string())?;
    let object = match request.body {
        Command::BindPr { .. } => Some("binding"),
        Command::ReportReplay { .. } => Some("observation"),
        Command::ObservePr { .. } => Some("event"),
        _ => None,
    };
    if let Some(field) = object {
        if !pilot {
            return Err(if field == "observation" {
                "复验回报仅可在 Pilot 使用".into()
            } else {
                "合成 PR 观察仅可在 Pilot 使用".into()
            });
        }
        team::filter::strict(bytes)?;
        if !serde_json::from_slice::<Value>(bytes).is_ok_and(|value| value.is_object())
            || !body.is_object()
            || !body[field].is_object()
        {
            return Err(if field == "observation" {
                "复验回报请求及观察字段必须为对象".into()
            } else {
                "合成 PR 观察请求及收件字段必须为对象".into()
            });
        }
    }
    Ok(())
}
fn load(tx: &dyn Tx) -> Result<Vec<Entry>, Error> {
    match tx.get("office", KEY)? {
        None => Ok(vec![]),
        Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData),
    }
}

fn card(entry: &Entry) -> Result<Value, Error> {
    let r = &entry.report;
    let mut row = json!({"id":r.id(),"batch":r.batch,"suite":r.suite,"passed":r.passed,
 "excluded":r.excluded,"diagnosis":r.diagnosis,"affected":r.affected(),"tip":r.tip,
 "issue":entry.issue,"reason":entry.reason,"at":entry.at,"probes":r.attempts.len(),
 "failures":r.attempts.iter().filter(|a|a.outcome!="passed").collect::<Vec<_>>()});
    row["report_sha256"] = json!(repair::fingerprint(r)?);
    Ok(row)
}
pub(super) fn view(tx: &dyn Tx, s: &Office) -> Result<Value, Error> {
    let entries = load(tx)?;
    let repairs = repair::projections(tx, s, &entries)?;
    let replays = repair::replay::projections(tx, s, &entries)?;
    let mut observations = pr_inbox::projections(tx, s, &entries)?;
    let mut seen = std::collections::BTreeSet::new();
    let mut out = vec![];
    for entry in entries.iter().rev() {
        let r = &entry.report;
        if !seen.insert(r.id())
            || r.validate().is_err()
            || r.diagnosis.is_empty() != entry.issue.is_none()
            || entry.issue.is_some_and(|id| {
                !s.items
                    .iter()
                    .any(|j| j.id == id && j.origin == format!("批量集成 · {}", r.id()))
            })
            || r.batch
                .changes
                .iter()
                .flat_map(|c| &c.jobs)
                .any(|id| !s.items.iter().any(|j| j.id == *id))
        {
            return Err(Error::InvalidData);
        }
        let mut projected = card(entry)?;
        if let Some(link) = repairs.get(&r.id()) {
            projected["repair"] = link.clone();
        }
        if let Some(replay) = replays.get(&r.id()) {
            projected["replay"] = replay.clone();
        }
        if let Some(rows) = observations.remove(&r.id()) {
            projected["pr_observations"] = Value::Array(rows);
        }
        out.push(projected);
    }
    Ok(Value::Array(out))
}

pub(super) fn apply(tx: &mut dyn Tx, s: &mut Office, b: &Value) -> Result<R<Value>, Error> {
    let command: Command = serde_json::from_value(b.clone()).map_err(|_| Error::InvalidData)?;
    match command {
        Command::Record { id, report, reason } => record(tx, s, id, report, &reason),
        Command::LinkRepair {
            old,
            next,
            issue,
            reason,
        } => repair::apply(tx, s, &old, &next, issue, &reason),
        Command::BindPr {
            id,
            report_sha256,
            binding,
            reason,
        } => pr_inbox::bind(tx, s, id, report_sha256, binding, &reason),
        Command::ReportReplay {
            id,
            report_sha256,
            issue,
            next,
            next_sha256,
            observation,
        } => repair::replay::apply(
            tx,
            s,
            Replay {
                id,
                report_sha256,
                issue,
                next,
                next_sha256,
                observation,
            },
        ),
        Command::ObservePr { binding, event } => pr_inbox::observe(tx, s, &binding, event),
    }
}

fn record(
    tx: &mut dyn Tx,
    s: &mut Office,
    id: String,
    r: Report,
    reason: &str,
) -> Result<R<Value>, Error> {
    let reason = reason.trim();
    if r.validate().is_err()
        || id != r.id()
        || reason.is_empty()
        || reason.chars().count() > 300
        || reason.contains('\0')
    {
        return Ok(Err("批次、依据或可重放测试证据不完整".into()));
    }
    let mut entries = load(tx)?;
    if let Some(old) = entries.iter().find(|e| e.report.id() == id) {
        return Ok(if old.report == r {
            Ok(json!({"unchanged":true,"issue":old.issue}))
        } else {
            Err("同一批次已有不同证据，请核对原记录".into())
        });
    }
    if r.batch
        .changes
        .iter()
        .flat_map(|c| &c.jobs)
        .any(|id| !s.items.iter().any(|j| j.id == *id))
    {
        return Ok(Err("关联工单不存在".into()));
    }
    let issue = if r.diagnosis.is_empty() {
        None
    } else {
        let title = format!("集成故障 · {} · 复核与重试", &id[..12]);
        let failed = r
            .attempts
            .iter()
            .filter(|a| a.outcome != "passed")
            .map(|a| a.outcome.as_str())
            .collect::<std::collections::BTreeSet<_>>();
        let mut detail = format!(
            "批次 {}，失败类型 {:?}，最小复现 PR 组 {:?}。\n原基线 {}，通过重试的候选 {}，套件 {}。\n",
            id,
            failed,
            r.diagnosis,
            r.batch.base,
            r.tip.as_deref().unwrap_or_default(),
            r.suite
        );
        for change in &r.batch.changes {
            if r.excluded.contains(&change.pr) {
                let kind = if r.diagnosis.iter().flatten().any(|p| *p == change.pr) {
                    "复现并修订"
                } else {
                    "等待前置，未归责"
                };
                detail.push_str(&format!(
                    "PR {} @ {} 对应工单 {:?}，{}。\n",
                    change.pr, change.head, change.jobs, kind
                ));
            }
        }
        detail.push_str("按原工单分别核查导致失败的差异和组合，补回归。仅在验证过的新基线上调回被剔除的改动，重测完整批次并交独验。没有源文件或运行证据时报告缺项，不得推测根因、代签或发布。");
        let issue = match engine::design_order(s, title, &detail) {
            Ok(issue) => issue,
            Err(e) => return Ok(Err(e)),
        };
        s.items.last_mut().ok_or(Error::InvalidData)?.origin = format!("批量集成 · {id}");
        Some(issue)
    };
    entries.push(Entry {
        report: r,
        reason: reason.into(),
        issue,
        at: now(),
    });
    tx.put(
        "office",
        KEY,
        serde_json::to_vec(&entries).map_err(|_| Error::InvalidData)?,
    )?;
    Ok(Ok(json!({"id":id,"issue":issue})))
}
