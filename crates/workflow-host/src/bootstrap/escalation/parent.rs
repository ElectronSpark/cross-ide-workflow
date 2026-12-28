//! 主控录入父单候选的外部复验。宿主只核对范围与证据绑定。
use super::{Case, impact, load, save};
use crate::bootstrap::{Error, Job, Office, R, Tx, engine, now};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

pub(in crate::bootstrap) const KEY: &str = "parent_checks_v1";
const EVENT: &str = "check_parent";
const SOURCE: &str = "controller_external";

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Operation {
    CheckParent,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Command {
    #[serde(rename = "op")]
    _op: Operation,
    id: u64,
    version: u64,
    verify_sha256: String,
    job: u64,
    run: u64,
    attempt: u64,
    candidate_sha256: String,
    suite_sha256: String,
    checks: Vec<Check>,
    integration: Outcome,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Check {
    job: u64,
    passed: bool,
    evidence: String,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Outcome {
    passed: bool,
    evidence: String,
}

#[derive(Deserialize)]
struct Child {
    job: u64,
    module: String,
    run: u64,
    attempt: u64,
    sha256: String,
    accepted: bool,
}

#[derive(Deserialize)]
struct Verified {
    digest: String,
    designer: u64,
    parent_run: u64,
    parent_attempt: u64,
    checks: Vec<OriginalCheck>,
    children: Vec<Child>,
    integration: String,
}

#[derive(Deserialize)]
struct OriginalCheck {
    job: u64,
    sha256: String,
    evidence: String,
}

#[derive(Deserialize)]
struct Proof {
    source: String,
    verify_sha256: String,
    job: u64,
    run: u64,
    attempt: u64,
    candidate_sha256: String,
    suite_sha256: String,
    passed: bool,
    checks: Vec<Check>,
    integration: Outcome,
}

pub(super) fn mark(tx: &mut dyn Tx) -> Result<(), Error> {
    match tx.get("office", KEY)?.as_deref() {
        None => tx.put("office", KEY, b"1".to_vec()),
        Some(b"1") => Ok(()),
        Some(_) => Err(Error::InvalidData),
    }
}

fn sha256(raw: &[u8]) -> String {
    format!("{:x}", Sha256::digest(raw))
}

pub(super) fn verify_sha256(event: &Value) -> Result<String, Error> {
    let bytes = serde_json::to_vec(event).map_err(|_| Error::InvalidData)?;
    Ok(sha256(&bytes))
}

fn valid_sha256(value: &str) -> bool {
    crate::batch::is_digest(value, 64)
}

// Recompute from the immutable record, never copy arbitrary digest-looking user text into history.
pub(super) fn binding(event: &Value) -> Result<String, Error> {
    verify_sha256(&json!([
        event["verify_sha256"],
        event["job"],
        event["run"],
        event["attempt"],
        event["candidate_sha256"],
        event["suite_sha256"]
    ]))
}

fn object_shape(body: &Value) -> bool {
    body.is_object()
        && body["integration"].is_object()
        && body["checks"]
            .as_array()
            .is_some_and(|checks| checks.iter().all(Value::is_object))
}

pub(in crate::bootstrap) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Request {
        area: String,
        #[serde(rename = "request")]
        _request: Option<String>,
        #[serde(rename = "expected")]
        _expected: Option<u64>,
        #[serde(rename = "body")]
        _body: Command,
    }
    let invalid = "父单外部复验字段缺失、重复或无效";
    let envelope: Request = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    let raw: Value = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    if envelope.area != "escalations" || !object_shape(&raw["body"]) {
        return Err(invalid.into());
    }
    Ok(())
}

// A case can be reopened and planned again. Read the original complete verify
// event independently of the current planning fields, and never drop it.
fn latest(case: &Case) -> Result<Option<(Verified, String)>, Error> {
    let Some(event) = case
        .history
        .iter()
        .rev()
        .find(|event| event["event"] == "verify")
    else {
        return Ok(None);
    };
    let verified: Verified =
        serde_json::from_value(event.clone()).map_err(|_| Error::InvalidData)?;
    let children = &verified.children;
    let unique: BTreeSet<_> = children.iter().map(|child| child.job).collect();
    let checked: BTreeSet<_> = verified.checks.iter().map(|check| check.job).collect();
    if !(1..=5).contains(&children.len())
        || children.len() != unique.len()
        || unique != checked
        || checked.len() != verified.checks.len()
        || !valid_sha256(&verified.digest)
        || verified.designer == 0
        || verified.designer == case.job
        || unique.contains(&case.job)
        || unique.contains(&verified.designer)
        || verified.parent_run == 0
        || verified.parent_attempt == 0
        || verified.integration.trim().is_empty()
        || children.iter().any(|child| {
            child.job == 0
                || child.run == 0
                || child.attempt == 0
                || !child.accepted
                || child.module.trim().is_empty()
                || !valid_sha256(&child.sha256)
                || !verified.checks.iter().any(|check| {
                    check.job == child.job
                        && check.sha256 == child.sha256
                        && !check.evidence.trim().is_empty()
                })
        })
    {
        return Err(Error::InvalidData);
    }
    Ok(Some((verified, verify_sha256(event)?)))
}

pub(super) fn projection(case: &Case) -> Result<Option<Value>, Error> {
    Ok(latest(case)?.map(|(verified, hash)| {
        let children: Vec<_> = verified.children.iter().map(|child| json!({
            "job":child.job,"module":child.module,"run":child.run,"attempt":child.attempt,"sha256":child.sha256
        })).collect();
        json!({"verify_sha256":hash,"design_sha256":verified.digest,"designer":verified.designer,
            "parent_run":verified.parent_run,"parent_attempt":verified.parent_attempt,"children":children})
    }))
}

fn signed(tx: &dyn Tx, job: &Job, expected: &str) -> Result<bool, Error> {
    if job.plan.held || job.plan.cancelled || sha256(job.candidate.as_bytes()) != expected {
        return Ok(false);
    }
    engine::delivery_joint(tx, job)
}

fn original_intact(tx: &dyn Tx, s: &Office, verified: &Verified) -> Result<bool, Error> {
    let Some(designer) = s.items.iter().find(|job| job.id == verified.designer) else {
        return Ok(false);
    };
    if !signed(tx, designer, &verified.digest)? {
        return Ok(false);
    }
    for child in &verified.children {
        let Some(job) = s.items.iter().find(|job| job.id == child.job) else {
            return Ok(false);
        };
        if job.run != child.run || job.attempt != child.attempt || !signed(tx, job, &child.sha256)?
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn matches_checks(verified: &Verified, checks: &[Check], integration: &Outcome) -> bool {
    checks.len() == verified.children.len()
        && checks
            .iter()
            .map(|check| check.job)
            .collect::<BTreeSet<_>>()
            == verified
                .children
                .iter()
                .map(|child| child.job)
                .collect::<BTreeSet<_>>()
        && checks
            .iter()
            .all(|check| impact::text_valid(&check.evidence))
        && impact::text_valid(&integration.evidence)
}

fn results_pass(checks: &[Check], integration: &Outcome) -> bool {
    integration.passed && checks.iter().all(|check| check.passed)
}

fn failed(cases: &[Case], job: &Job, candidate: &str) -> bool {
    cases.iter().filter(|case| case.job == job.id).any(|case| {
        case.history.iter().any(|event| {
            event["event"] == EVENT
                && event["passed"] == false
                && (event["run"] == job.run || event["candidate_sha256"] == candidate)
        })
    })
}

fn current_parent(job: &Job, verified: &Verified) -> bool {
    job.state == "acceptance"
        && job.phase == "review"
        && !job.plan.held
        && !job.plan.cancelled
        && !job.candidate.trim().is_empty()
        && job.binding.is_some()
        && job.run > verified.parent_run
        && job.attempt > verified.parent_attempt
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    s: &Office,
    epoch: &str,
    body: &Value,
) -> Result<R<Value>, Error> {
    let Ok(mut cmd) = serde_json::from_value::<Command>(body.clone()) else {
        return Ok(Err("父单外部复验字段缺失或无效".into()));
    };
    if !object_shape(body)
        || ![&cmd.verify_sha256, &cmd.candidate_sha256, &cmd.suite_sha256]
            .into_iter()
            .all(|digest| valid_sha256(digest))
    {
        return Ok(Err("请核对组合复验、候选和测试套件摘要".into()));
    }
    let mut book = load(tx)?;
    if book.version != cmd.version {
        return Ok(Err(format!("上报簿版本已变化，当前版本 {}", book.version)));
    }
    let Some(index) = book
        .cases
        .iter()
        .position(|case| case.id == cmd.id && case.job == cmd.job && case.state == "closed")
    else {
        return Ok(Err("请指定原父单已关闭的组合复验案".into()));
    };
    let case = &book.cases[index];
    let Some((verified, verify_hash)) = latest(case)? else {
        return Ok(Err("原案缺少已关闭的组合复验记录".into()));
    };
    let Some(job) = s.items.iter().find(|job| job.id == cmd.job) else {
        return Ok(Err("找不到原父单".into()));
    };
    if verify_hash != cmd.verify_sha256
        || !current_parent(job, &verified)
        || job.run != cmd.run
        || job.attempt != cmd.attempt
        || sha256(job.candidate.as_bytes()) != cmd.candidate_sha256
        || !original_intact(tx, s, &verified)?
    {
        return Ok(Err(
            "原组合复验、父单候选或签收子项已变化，请核对原件".into()
        ));
    }
    if !matches_checks(&verified, &cmd.checks, &cmd.integration) {
        return Ok(Err(
            "须覆盖原组合复验的全部子项并逐项填写脱敏实测依据".into()
        ));
    }
    let passed = results_pass(&cmd.checks, &cmd.integration);
    // A failing observation may still invalidate a pass during a pause.
    if passed && impact::blocked(tx, s, epoch)? {
        return Ok(Err("请先解除停令、核清在途和未决并撤销剩余通道额度".into()));
    }
    if passed && failed(&book.cases, job, &cmd.candidate_sha256) {
        return Ok(Err(
            "父单候选曾复验失败，请退回修订，待更新候选独验后重新实测".into(),
        ));
    }
    cmd.checks.sort_by_key(|check| check.job);
    let mut record = json!({"event":EVENT,"source":SOURCE,"verify_sha256":verify_hash,
        "job":job.id,"run":job.run,"attempt":job.attempt,"candidate_sha256":cmd.candidate_sha256,
        "suite_sha256":cmd.suite_sha256,"passed":passed,"checks":cmd.checks,"integration":cmd.integration});
    let mut response = json!({"id":cmd.id,"version":book.version,"job":job.id,"run":job.run,
        "attempt":job.attempt,"passed":passed,"source":SOURCE});
    if let Some(prior) = case
        .history
        .iter()
        .rev()
        .find(|event| event["event"] == EVENT && event["run"] == job.run)
    {
        let mut prior = prior.clone();
        prior
            .as_object_mut()
            .ok_or(Error::InvalidData)?
            .remove("time");
        if prior == record {
            response["unchanged"] = json!(true);
            return Ok(Ok(response));
        }
        // A later reported failure may invalidate a pass, never the converse.
        if passed || prior["passed"] != true {
            return Ok(Err("本轮已有外部复验记录，请核对原回执或退回修订".into()));
        }
    }
    record["time"] = json!(now());
    book.cases[index].history.push(record);
    save(tx, &mut book)?;
    mark(tx)?;
    response["version"] = json!(book.version);
    Ok(Ok(response))
}

pub(in crate::bootstrap) fn before_accept(
    tx: &dyn Tx,
    s: &Office,
    job: &Job,
) -> Result<R<()>, Error> {
    Ok(check_acceptance(tx, &load(tx)?.cases, s, job)?.map_err(AcceptanceBlock::reason))
}

pub(super) enum AcceptanceBlock {
    Failed,
    Changed(u64),
    Missing(u64),
    Invalid(u64),
}

impl AcceptanceBlock {
    pub(super) fn reason(self) -> String {
        match self {
            Self::Failed => "父单候选有外部实测失败，请退回修订后重新独验及复验".into(),
            Self::Changed(id) => format!("上报案 #{id} 的原组合复验或父单候选已变化"),
            Self::Missing(id) => format!("上报案 #{id} 缺当前父单候选的主控外部复验"),
            Self::Invalid(id) => format!("上报案 #{id} 的外部复验未通过或未绑定当前父单候选"),
        }
    }

    pub(super) fn action(&self) -> &'static str {
        match self {
            Self::Failed => "沿原父单退回修订，并重新独验及复验",
            Self::Missing(_) => "核对当前父单候选并补充主控外部复验",
            Self::Changed(_) | Self::Invalid(_) => "保全原件，核对原组合复验与当前父单候选",
        }
    }
}

pub(super) fn check_acceptance(
    tx: &dyn Tx,
    cases: &[Case],
    s: &Office,
    job: &Job,
) -> Result<Result<(), AcceptanceBlock>, Error> {
    let candidate = sha256(job.candidate.as_bytes());
    if failed(cases, job, &candidate) {
        return Ok(Err(AcceptanceBlock::Failed));
    }
    for case in cases.iter().filter(|case| case.job == job.id) {
        let Some((verified, hash)) = latest(case)? else {
            continue;
        };
        if case.state != "closed"
            || !current_parent(job, &verified)
            || !original_intact(tx, s, &verified)?
        {
            return Ok(Err(AcceptanceBlock::Changed(case.id)));
        }
        let Some(event) = case
            .history
            .iter()
            .rev()
            .find(|event| event["event"] == EVENT && event["run"] == job.run)
        else {
            return Ok(Err(AcceptanceBlock::Missing(case.id)));
        };
        let proof: Proof = serde_json::from_value(event.clone()).map_err(|_| Error::InvalidData)?;
        if proof.source != SOURCE
            || proof.verify_sha256 != hash
            || proof.job != job.id
            || proof.run != job.run
            || proof.attempt != job.attempt
            || proof.candidate_sha256 != candidate
            || !valid_sha256(&proof.suite_sha256)
            || !proof.passed
            || !matches_checks(&verified, &proof.checks, &proof.integration)
            || !results_pass(&proof.checks, &proof.integration)
        {
            return Ok(Err(AcceptanceBlock::Invalid(case.id)));
        }
    }
    Ok(Ok(()))
}
