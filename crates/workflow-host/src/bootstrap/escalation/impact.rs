//! 影响记录沿显式依赖传播，只有当前候选的已签收证据可用于集成复验。
use super::plan::{Design, Part, Plan};
use super::{Case, load, save};
use crate::bootstrap::{
    Error, Job, Office, R, Tx, engine, now, sprint, team, validation, workflow,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use workflow_application::resources::{Phase, logical_seat};

const MAX_PARTS: usize = 5;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Impact {
        id: u64,
        version: u64,
        changed: Vec<String>,
        reason: String,
    },
    CheckParts {
        id: u64,
        version: u64,
        digest: String,
        checks: Vec<Check>,
    },
    Verify {
        id: u64,
        version: u64,
        digest: String,
        checks: Vec<Check>,
        integration: String,
    },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Check {
    job: u64,
    sha256: String,
    evidence: String,
}

#[derive(Serialize)]
struct Child<'a> {
    job: u64,
    module: &'a str,
    run: u64,
    attempt: u64,
    sha256: Option<String>,
    state: &'a str,
    accepted: bool,
}

#[derive(Default)]
struct Coverage {
    affected: BTreeSet<u64>,
    checks: BTreeMap<u64, Check>,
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
        body: Command,
    }
    let invalid = "复验请求字段缺失、重复或无效";
    let request: Request = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    let shape: Value = serde_json::from_slice(bytes).map_err(|_| invalid)?;
    if request.area != "escalations" || !object_shape(&shape["body"]) {
        return Err(invalid.into());
    }
    validate(&request.body)
}

fn object_shape(body: &Value) -> bool {
    body.is_object()
        && body.get("checks").is_none_or(|checks| {
            checks
                .as_array()
                .is_some_and(|rows| rows.iter().all(Value::is_object))
        })
}

pub(super) fn text_valid(text: &str) -> bool {
    let folded = text.to_ascii_lowercase();
    !text.trim().is_empty()
        && text.chars().count() <= 400
        && !text.chars().any(|c| {
            c.is_control() || matches!(c, '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        && !team::filter::sensitive(text)
        && !text.as_bytes().windows(3).any(|window| {
            window[0].is_ascii_alphabetic()
                && window[1] == b':'
                && matches!(window[2], b'/' | b'\\')
        })
        && !["\\\\", "file://"].iter().any(|path| folded.contains(path))
        && !folded.match_indices('/').any(|(offset, _)| {
            folded[offset + 1..]
                .split_once('/')
                .is_some_and(|(part, _)| matches!(part, "home" | "users" | "root"))
        })
}

fn digest_valid(digest: &str) -> bool {
    digest.len() == 64
        && digest
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn digest(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn validate(command: &Command) -> R<()> {
    let (id, plan_digest, checks) = match command {
        Command::Impact {
            id,
            changed,
            reason,
            ..
        } => {
            return if *id > 0
                && text_valid(reason)
                && (1..=MAX_PARTS).contains(&changed.len())
                && changed.iter().collect::<BTreeSet<_>>().len() == changed.len()
                && (changed.as_slice() == ["*"]
                    || changed.iter().all(|name| {
                        (1..=40).contains(&name.len())
                            && name.bytes().all(|byte| {
                                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'-')
                            })
                    }))
            {
                Ok(())
            } else {
                Err("请填写变更模块及 400 字以内的单行脱敏依据".into())
            };
        }
        Command::CheckParts {
            id, digest, checks, ..
        } => {
            if checks.is_empty() {
                return Err("阶段复验须提交至少一项证据".into());
            }
            (*id, digest, checks)
        }
        Command::Verify {
            id,
            digest,
            checks,
            integration,
            ..
        } => {
            if !text_valid(integration) {
                return Err("请填写 400 字以内的单行脱敏集成实测证据".into());
            }
            (*id, digest, checks)
        }
    };
    let mut seen = BTreeSet::new();
    if id == 0
        || !digest_valid(plan_digest)
        || checks.len() > MAX_PARTS
        || checks.iter().any(|item| {
            item.job == 0
                || !seen.insert(item.job)
                || !digest_valid(&item.sha256)
                || !text_valid(&item.evidence)
        })
    {
        return Err("请核对设计与子项摘要、原号及单行脱敏证据".into());
    }
    Ok(())
}

fn graph(plan: &Plan, parts: &[Part]) -> Result<Vec<Vec<usize>>, Error> {
    if !(1..=MAX_PARTS).contains(&parts.len())
        || plan.children.len() != parts.len()
        || plan.children.iter().collect::<BTreeSet<_>>().len() != parts.len()
        || plan.children.contains(&plan.designer)
        || plan.children.contains(&0)
        || plan.designer == 0
    {
        return Err(Error::InvalidData);
    }
    let mut modules = BTreeMap::new();
    let mut dependencies = Vec::with_capacity(parts.len());
    for (index, part) in parts.iter().enumerate() {
        let parents = part
            .depends
            .iter()
            .map(|module| modules.get(module.as_str()).copied())
            .collect::<Option<BTreeSet<_>>>()
            .ok_or(Error::InvalidData)?;
        if parents.len() != part.depends.len()
            || modules.insert(part.module.as_str(), index).is_some()
        {
            return Err(Error::InvalidData);
        }
        dependencies.push(parents.into_iter().collect());
    }
    Ok(dependencies)
}

fn affected(
    plan: &Plan,
    parts: &[Part],
    dependencies: &[Vec<usize>],
    changed: &[String],
) -> R<Vec<u64>> {
    if changed == ["*"] {
        return Ok(plan.children.clone());
    }
    let mut hit = vec![false; parts.len()];
    for module in changed {
        let Some(index) = parts.iter().position(|part| part.module == *module) else {
            return Err("变更模块不属于当前设计".into());
        };
        hit[index] = true;
    }
    for (index, parents) in dependencies.iter().enumerate() {
        hit[index] |= parents.iter().any(|parent| hit[*parent]);
    }
    Ok(plan
        .children
        .iter()
        .zip(hit)
        .filter_map(|(id, hit)| hit.then_some(*id))
        .collect())
}

fn signed(tx: &dyn Tx, job: &Job) -> Result<bool, Error> {
    if job.plan.held || job.plan.cancelled || job.candidate.trim().is_empty() {
        return Ok(false);
    }
    engine::delivery_joint(tx, job)
}

fn input_indexes(dependencies: &[Vec<usize>], index: usize) -> BTreeSet<usize> {
    let mut required = BTreeSet::from([index]);
    for child in (0..=index).rev() {
        if required.contains(&child) {
            required.extend(dependencies[child].iter().copied());
        }
    }
    required
}

pub(in crate::bootstrap) fn dependencies_ready(
    tx: &dyn Tx,
    s: &Office,
    id: u64,
) -> Result<bool, Error> {
    for case in load(tx)?.cases {
        let Some(plan) = &case.plan else { continue };
        let Some(index) = plan.children.iter().position(|child| *child == id) else {
            continue;
        };
        if case.state != "planned" {
            return Ok(false);
        }
        let design = plan.design.as_ref().ok_or(Error::InvalidData)?;
        let dependencies = graph(plan, &design.parts)?;
        let mut required = input_indexes(&dependencies, index);
        required.remove(&index);
        for parent in required {
            let Some(job) = s.items.iter().find(|job| job.id == plan.children[parent]) else {
                return Ok(false);
            };
            if !signed(tx, job)? {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

fn same_delivery(child: &Child<'_>, prior: &Value) -> bool {
    child.accepted
        && prior["accepted"] == true
        && prior["job"].as_u64() == Some(child.job)
        && prior["run"].as_u64() == Some(child.run)
        && prior["attempt"].as_u64() == Some(child.attempt)
        && child.sha256.as_deref() == prior["sha256"].as_str()
}

fn coverage(
    case: &Case,
    plan: &Plan,
    children: &[Child<'_>],
    dependencies: &[Vec<usize>],
) -> Result<Coverage, Error> {
    let mut state = Coverage::default();
    for row in &case.history {
        if row["digest"] != plan.digest || row["designer"].as_u64() != Some(plan.designer) {
            continue;
        }
        match row["event"].as_str() {
            Some("impact") => {
                let affected: Vec<u64> = serde_json::from_value(row["changed_jobs"].clone())
                    .map_err(|_| Error::InvalidData)?;
                for id in affected {
                    state.invalidate(id);
                }
            }
            Some("check_parts" | "verify") => {
                let checks: Vec<Check> = serde_json::from_value(row["checks"].clone())
                    .map_err(|_| Error::InvalidData)?;
                let snapshot = row["children"].as_array().ok_or(Error::InvalidData)?;
                for item in checks {
                    let Some(index) = children.iter().position(|child| child.job == item.job)
                    else {
                        continue;
                    };
                    let same_inputs = input_indexes(dependencies, index).into_iter().all(|i| {
                        snapshot
                            .get(i)
                            .is_some_and(|prior| same_delivery(&children[i], prior))
                    });
                    if same_inputs && fits(&item, &children[index]) {
                        state.accept(item);
                    } else {
                        state.invalidate(item.job);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(state)
}

impl Coverage {
    fn invalidate(&mut self, id: u64) {
        self.affected.insert(id);
        self.checks.remove(&id);
    }

    fn accept(&mut self, check: Check) {
        self.affected.remove(&check.job);
        self.checks.insert(check.job, check);
    }
}

fn fits(check: &Check, child: &Child<'_>) -> bool {
    check.job == child.job
        && child.accepted
        && child.sha256.as_ref() == Some(&check.sha256)
        && digest_valid(&check.sha256)
        && text_valid(&check.evidence)
}

fn update_parent_assignment(parent: &mut Job, design: &Design) {
    let scope = design
        .parts
        .iter()
        .map(|part| format!("{} · {}", part.module, part.clause))
        .collect::<Vec<_>>()
        .join("、");
    if !parent.plan.brief.is_empty() {
        parent.plan.brief.push('\n');
    }
    parent.plan.brief.push_str(&format!(
        "本次已核接口及适用范围限本原工单。共同接口 {}。模块与条款 {}。项目设计基线按原签认版本另行管理。",
        design.design, scope
    ));
}

pub(super) fn blocked(tx: &dyn Tx, s: &Office, epoch: &str) -> Result<bool, Error> {
    Ok(s.paused
        || !s.issue.is_empty()
        || s.native.order_locked(epoch)
        || s.native.recorded_scope().is_some()
        || s.items
            .iter()
            .any(|job| matches!(job.state.as_str(), "running" | "reviewing" | "uncertain"))
        || logical_seat(tx, "office-codex")?
            .is_some_and(|(_, state)| !matches!(state, Phase::Done | Phase::Cancelled))
        || !validation::idle(tx)?)
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    s: &mut Office,
    epoch: &str,
    body: &Value,
) -> Result<R<Value>, Error> {
    apply_at(tx, s, epoch, body, now())
}

fn apply_at(
    tx: &mut dyn Tx,
    s: &mut Office,
    epoch: &str,
    body: &Value,
    at: u64,
) -> Result<R<Value>, Error> {
    if !object_shape(body) {
        return Ok(Err("复验请求及逐项证据须使用 JSON 对象".into()));
    }
    let Ok(command) = serde_json::from_value::<Command>(body.clone()) else {
        return Ok(Err("复验请求字段缺失或无效".into()));
    };
    if let Err(reason) = validate(&command) {
        return Ok(Err(reason));
    }
    let (id, version) = match &command {
        Command::Impact { id, version, .. }
        | Command::CheckParts { id, version, .. }
        | Command::Verify { id, version, .. } => (*id, *version),
    };
    let mut book = load(tx)?;
    if book.version != version {
        return Ok(Err(format!("上报簿版本已变化，当前版本 {}", book.version)));
    }
    let Some(index) = book
        .cases
        .iter()
        .position(|case| case.id == id && case.state == "planned")
    else {
        return Ok(Err("原上报案尚未完成拆分或已处理".into()));
    };
    let case = &book.cases[index];
    if at >= case.deadline {
        return Ok(Err("本案办理期限已到，请先沿原案显式续期".into()));
    }
    let Some(parent_index) = s.items.iter().position(|job| job.id == case.job) else {
        return Ok(Err("找不到上报原单".into()));
    };
    let parent = &s.items[parent_index];
    let review = match case.phase.as_str() {
        "work" => false,
        "review" => true,
        _ => return Err(Error::InvalidData),
    };
    if parent.state != if review { "returned" } else { "blocked" }
        || parent.phase != "work"
        || parent.id != parent.group
        || parent.task == 0
        || parent.run == 0
        || parent.run > s.serial
        || parent.run != case.run
        || parent.attempt == 0
        || parent.attempt != case.attempt
        || parent.plan.held
        || parent.plan.cancelled
        || parent.workflow.is_some()
        || book
            .cases
            .iter()
            .any(|other| other.id != id && other.job == parent.id && other.state != "closed")
    {
        return Ok(Err("原单检查点或待核条件已变化，请核对原号".into()));
    }
    if blocked(tx, s, epoch)? {
        return Ok(Err("请先解除停令、核清在途和未决并撤销剩余通道额度".into()));
    }
    let plan = case.plan.as_ref().ok_or(Error::InvalidData)?;
    let design = plan.design.as_ref().ok_or(Error::InvalidData)?;
    let dependencies = graph(plan, &design.parts)?;
    let Some(designer) = s.items.iter().find(|job| job.id == plan.designer) else {
        return Ok(Err("找不到本案设计单".into()));
    };
    if designer.id == parent.id
        || plan.children.contains(&parent.id)
        || digest(&designer.candidate) != plan.digest
        || !signed(tx, designer)?
        || serde_json::from_str::<Design>(&designer.candidate)
            .ok()
            .as_ref()
            != Some(design)
    {
        return Ok(Err("本案设计单的已签收候选或冻结设计已变化".into()));
    }
    let children = plan
        .children
        .iter()
        .zip(&design.parts)
        .map(|(id, part)| {
            let job = s
                .items
                .iter()
                .find(|job| job.id == *id)
                .ok_or(Error::InvalidData)?;
            Ok(Child {
                job: *id,
                module: &part.module,
                run: job.run,
                attempt: job.attempt,
                state: &job.state,
                sha256: (!job.candidate.is_empty()).then(|| digest(&job.candidate)),
                accepted: signed(tx, job)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut coverage = coverage(case, plan, &children, &dependencies)?;
    let (record, mut response, updated) = match command {
        Command::Impact {
            changed, reason, ..
        } => {
            let changed_jobs = match affected(plan, &design.parts, &dependencies, &changed) {
                Ok(ids) => ids,
                Err(reason) => return Ok(Err(reason)),
            };
            for child in &changed_jobs {
                coverage.invalidate(*child);
            }
            let (affected, retained): (Vec<u64>, Vec<u64>) = plan
                .children
                .iter()
                .copied()
                .partition(|id| coverage.affected.contains(id));
            let reusable: Vec<_> = coverage.checks.keys().copied().collect();
            (
                json!({ "event":"impact", "reason":reason.trim(), "changed":changed, "changed_jobs":changed_jobs,
                "affected":affected, "retained":retained, "children":children }),
                json!({ "affected":affected, "retained":retained, "reusable":reusable, "children":children }),
                None,
            )
        }
        command => {
            let (expected, checks, integration) = match command {
                Command::CheckParts { digest, checks, .. } => (digest, checks, None),
                Command::Verify {
                    digest,
                    checks,
                    integration,
                    ..
                } => (digest, checks, Some(integration)),
                Command::Impact { .. } => unreachable!(),
            };
            if plan.digest != expected
                || checks.iter().any(|check| {
                    !children
                        .iter()
                        .position(|child| fits(check, child))
                        .is_some_and(|index| {
                            input_indexes(&dependencies, index)
                                .into_iter()
                                .all(|i| children[i].accepted)
                        })
                })
            {
                return Ok(Err("请核对设计摘要及子单当前签收和候选摘要".into()));
            }
            let fresh: BTreeSet<_> = checks.iter().map(|check| check.job).collect();
            for check in &checks {
                coverage.accept(check.clone());
            }
            let (checked, pending): (Vec<u64>, Vec<u64>) = plan
                .children
                .iter()
                .copied()
                .partition(|id| coverage.checks.contains_key(id));
            let reused: Vec<_> = checked
                .iter()
                .copied()
                .filter(|id| !fresh.contains(id))
                .collect();
            let response =
                json!({"checked":checked,"pending":pending,"reused":reused,"children":children});
            if let Some(integration) = integration {
                if !pending.is_empty() {
                    return Ok(Err(format!(
                        "子单仍缺当前候选的签收复验证据 {pending:?}，可先提交阶段复验"
                    )));
                }
                if !review
                    && (workflow::admit(tx, s, parent).is_err()
                        || sprint::admit(tx, parent).is_err())
                {
                    return Ok(Err("请先核对原单流程与 Sprint 的续办条件".into()));
                }
                let mut updated = parent.clone();
                updated.plan.version = updated
                    .plan
                    .version
                    .checked_add(1)
                    .ok_or(Error::SequenceExhausted)?;
                updated.updated = at;
                updated.error.clear();
                update_parent_assignment(&mut updated, design);
                if !updated.reason.is_empty() {
                    updated.reason.push('\n');
                }
                let child_notes = children
                    .iter()
                    .map(|child| {
                        let proof = &coverage.checks[&child.job];
                        let brief: String = proof.evidence.trim().chars().take(120).collect();
                        format!("#{} {} · {brief}", child.job, child.module)
                    })
                    .collect::<Vec<_>>()
                    .join("；");
                updated.reason.push_str(&format!(
                    "升级案 #{id} 已核定设计与子项。方案 {}。取舍 {}。子项 {}。集成结果 {}。",
                    design.design,
                    design.reason,
                    child_notes,
                    integration.trim()
                ));
                if review {
                    updated.owner = "指挥者 · 待核查重试".into();
                } else {
                    updated.state = "queued".into();
                    updated.owner = "等待调度".into();
                }
                (
                    json!({"event":"verify","checks":coverage.checks.values().collect::<Vec<_>>(),
                    "integration":integration.trim(),"reused":reused,"children":children}),
                    response,
                    Some(updated),
                )
            } else {
                (
                    json!({"event":"check_parts","checks":checks,"children":children}),
                    response,
                    None,
                )
            }
        }
    };
    let mut record = record;
    record["digest"] = json!(plan.digest);
    record["designer"] = json!(plan.designer);
    record["at"] = json!(at);
    record["parent_run"] = json!(parent.run);
    record["parent_attempt"] = json!(parent.attempt);
    response["digest"] = json!(plan.digest);
    if updated.is_some() {
        response["verify_sha256"] = json!(super::parent::verify_sha256(&record)?);
        super::parent::mark(tx)?;
    }
    let case = &mut book.cases[index];
    case.history.push(record);
    if updated.is_some() {
        case.state = "closed".into();
    }
    save(tx, &mut book)?;
    if let Some(updated) = updated {
        s.items[parent_index] = updated;
    }
    response["id"] = json!(id);
    response["version"] = json!(book.version);
    response["state"] = json!(book.cases[index].state);
    response["job"] = json!(s.items[parent_index].id);
    response["job_state"] = json!(s.items[parent_index].state);
    Ok(Ok(response))
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_application::{
        Ledger,
        escalation::{Kind, Report},
    };
    use workflow_store::MemoryLedger;

    #[test]
    fn all_impact_operations_require_renewal_at_the_deadline() {
        let db = MemoryLedger::default();
        let mut office = Office::default();
        db.transact(|tx| {
            let mut book = load(tx)?;
            let report = Report { kind: Kind::Scope, severity: 2, complexity: "complex".into(),
                modules: vec!["reader".into()], evidence: "有新依赖".into(), proposal: "复验读取范围".into() };
            book.cases.push(Case { id:1, job:3, run:7, attempt:1, phase:"work".into(),
                key:report.key(), report, level:2, deadline:10, state:"planned".into(), history:vec![], plan:None });
            save(tx, &mut book)?;
            let sha = digest("candidate");
            let bodies = [
                json!({"op":"impact","id":1,"version":1,"changed":["reader"],"reason":"复核新增范围"}),
                json!({"op":"check_parts","id":1,"version":1,"digest":sha,"checks":[{"job":4,"sha256":sha,"evidence":"核对结果"}]}),
                json!({"op":"verify","id":1,"version":1,"digest":sha,"checks":[],"integration":"组合复验符合预期"}),
            ];
            for body in bodies {
                assert_eq!(apply_at(tx, &mut office, "test", &body, 9)?, Err("找不到上报原单".into()));
                assert_eq!(apply_at(tx, &mut office, "test", &body, 10)?, Err("本案办理期限已到，请先沿原案显式续期".into()));
                assert_eq!(apply_at(tx, &mut office, "test", &body, 11)?, Err("本案办理期限已到，请先沿原案显式续期".into()));
            }
            let after = load(tx)?;
            assert_eq!(after.version, 1);
            assert!(after.cases[0].history.is_empty());
            Ok(())
        }).unwrap();
    }

    #[test]
    fn impact_follows_downstream_and_preserves_unrelated_modules() {
        let parts: Vec<Part> = serde_json::from_value(json!([
            {"module":"a","clause":"C1","task":"甲","depends":[]},
            {"module":"b","clause":"C2","task":"乙","depends":["a"]},
            {"module":"c","clause":"C3","task":"丙","depends":["b"]},
            {"module":"d","clause":"C4","task":"丁","depends":[]}
        ]))
        .unwrap();
        let plan = Plan {
            designer: 1,
            children: vec![2, 3, 4, 5],
            digest: "".into(),
            design: None,
        };
        let deps = graph(&plan, &parts).unwrap();
        assert_eq!(
            affected(&plan, &parts, &deps, &["a".into()]).unwrap(),
            vec![2, 3, 4]
        );
        assert_eq!(
            affected(&plan, &parts, &deps, &["b".into()]).unwrap(),
            vec![3, 4]
        );
        assert_eq!(
            affected(&plan, &parts, &deps, &["*".into()]).unwrap(),
            plan.children
        );
        assert!(affected(&plan, &parts, &deps, &["external".into()]).is_err());
        let mut cycle = parts;
        cycle[0].depends.push("c".into());
        assert!(graph(&plan, &cycle).is_err());
    }

    #[test]
    fn independent_checked_children_can_be_reused_after_new_impact() {
        let mut state = Coverage::default();
        for job in [2, 3, 4] {
            state.accept(Check {
                job,
                sha256: digest("candidate"),
                evidence: "核验原用例".into(),
            });
        }
        state.invalidate(2);
        state.invalidate(3);
        assert_eq!(state.affected, BTreeSet::from([2, 3]));
        let child = Child {
            job: 4,
            module: "d",
            run: 9,
            attempt: 1,
            sha256: Some(digest("candidate")),
            state: "done",
            accepted: true,
        };
        assert!(fits(&state.checks[&4], &child));
        let changed = Child {
            sha256: Some(digest("different")),
            ..child
        };
        assert!(!fits(&state.checks[&4], &changed));
        state.accept(Check {
            job: 2,
            sha256: digest("candidate"),
            evidence: "再核变更".into(),
        });
        assert_eq!(state.affected, BTreeSet::from([3]));
    }

    #[test]
    fn rejects_duplicate_nested_fields_and_non_evidence() {
        let sha = digest("candidate");
        let request = |checks: Value| {
            json!({"area":"escalations","body":{
                "op":"check_parts","id":1,"version":2,"digest":sha,"checks":checks
            }})
            .to_string()
        };
        assert!(
            check_call(request(json!([{"job":2,"sha256":sha,"evidence":"测试退出 0"}])).as_bytes())
                .is_ok()
        );
        assert!(check_call(request(json!([[2, sha, "通过"]])).as_bytes()).is_err());
        assert!(
            check_call(
                request(json!([{"job":2,"sha256":sha,"evidence":"token=fixture"}])).as_bytes()
            )
            .is_err()
        );
        let duplicate = request(json!([{"job":2,"sha256":sha,"evidence":"通过"}]))
            .replace("\"job\":2", "\"job\":1,\"job\":2");
        assert!(check_call(duplicate.as_bytes()).is_err());
    }

    #[test]
    fn parent_assignment_retains_original_and_public_scope_only() {
        let design: Design = serde_json::from_value(json!({
            "design":"批次号省略时采用空值", "alternative":"未采用的候选", "reason":"内部取舍说明",
            "parts":[{"module":"reader","clause":"C1","task":"未转交的子单要求","depends":[]}],
            "integration":"复验材料"
        }))
        .unwrap();
        let mut parent = Job {
            reason: "上次复核意见".into(),
            ..Job::default()
        };
        parent.plan.brief = "原模块与交付条件".into();
        update_parent_assignment(&mut parent, &design);
        assert!(parent.plan.brief.starts_with("原模块与交付条件\n"));
        assert!(parent.plan.brief.contains("批次号省略时采用空值"));
        assert!(parent.plan.brief.contains("reader · C1"));
        for excluded in [
            &design.alternative,
            &design.reason,
            &design.integration,
            &design.parts[0].task,
            &parent.reason,
        ] {
            assert!(!parent.plan.brief.contains(excluded));
        }
        assert_eq!(parent.reason, "上次复核意见");
    }
}
