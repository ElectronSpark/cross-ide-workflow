//! 原上报案的设计单与有限拆分。设计和拆单仍分别由主控显式核准。
use super::{Case, load, save};
use crate::bootstrap::{Error, Job, Office, R, Tx, codex, engine, now, sprint, team, validation};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Plan {
    pub(super) designer: u64,
    pub(super) digest: String,
    pub(super) children: Vec<u64>,
    pub(super) design: Option<Design>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Design {
    pub(super) design: String,
    pub(super) alternative: String,
    pub(super) reason: String,
    pub(super) parts: Vec<Part>,
    pub(super) integration: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Part {
    pub(super) module: String,
    pub(super) clause: String,
    pub(super) task: String,
    pub(super) depends: Vec<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Plan {
        id: u64,
        version: u64,
        reason: String,
        #[serde(default, deserialize_with = "replacement")]
        replace_digest: Option<String>,
    },
    Decompose {
        id: u64,
        version: u64,
        reason: String,
        digest: String,
    },
}

fn replacement<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

pub(in crate::bootstrap) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Request {
        #[serde(rename = "body")]
        _body: Command,
    }
    let request: Request =
        serde_json::from_slice(bytes).map_err(|_| "拆分请求字段缺失、重复或无效")?;
    if let Command::Decompose { digest, .. }
    | Command::Plan {
        replace_digest: Some(digest),
        ..
    } = request._body
        && !digest_valid(&digest)
    {
        return Err("候选摘要须为 64 位小写 SHA-256".into());
    }
    Ok(())
}

fn text_valid(value: &str, max: usize) -> bool {
    !value.trim().is_empty()
        && value.chars().count() <= max
        && !value.chars().any(char::is_control)
        && !team::filter::sensitive(value)
}

fn normalized(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn digest_valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

fn parse_design(raw: &str, modules: &[String]) -> R<Design> {
    let shape: Value = serde_json::from_str(raw).map_err(|_| "设计候选须为单个 JSON 对象")?;
    if !shape.is_object()
        || !shape["parts"]
            .as_array()
            .is_some_and(|parts| parts.iter().all(Value::is_object))
    {
        return Err("设计候选与子项须使用 JSON 对象".into());
    }
    let design: Design = serde_json::from_str(raw).map_err(|_| "设计候选字段缺失、重复或无效")?;
    if ![
        &design.design,
        &design.alternative,
        &design.reason,
        &design.integration,
    ]
    .into_iter()
    .all(|text| text_valid(text, 400))
        || !(1..=5).contains(&modules.len())
        || design.parts.len() != modules.len()
    {
        return Err("设计正文或模块数不符合已核准范围".into());
    }
    let mut seen_modules = BTreeSet::new();
    let mut seen_clauses = BTreeSet::new();
    let mut seen_tasks = BTreeSet::new();
    for part in &design.parts {
        let prereqs: BTreeSet<_> = part.depends.iter().map(String::as_str).collect();
        if prereqs.len() != part.depends.len()
            || !prereqs.is_subset(&seen_modules)
            || !modules.contains(&part.module)
            || !seen_modules.insert(part.module.as_str())
            || !matches!(part.clause.as_str(), "C1" | "C2" | "C3" | "C4" | "C5")
            || !seen_clauses.insert(part.clause.as_str())
            || !text_valid(&part.task, 900)
            || !seen_tasks.insert(normalized(&part.task))
        {
            return Err("请核对模块、条款、交付范围与前向依赖".into());
        }
    }
    Ok(design)
}

fn check_design(s: &Office, case: &Case, designer: &Job) -> R<Design> {
    let design = parse_design(&designer.candidate, &case.report.modules)?;
    let existing: BTreeMap<_, _> = s
        .items
        .iter()
        .map(|job| (normalized(&job.detail), job.id))
        .collect();
    for part in &design.parts {
        if let Some(id) = existing.get(&normalized(&part.task)) {
            return Err(format!(
                "{} 已有相同工作内容，请核对工单 #{id}",
                part.clause
            ));
        }
    }
    Ok(design)
}

pub(in crate::bootstrap) fn before_accept(
    tx: &dyn Tx,
    s: &Office,
    job: &Job,
) -> Result<R<()>, Error> {
    Ok(check_acceptance(&load(tx)?.cases, s, job))
}

pub(super) fn check_acceptance(cases: &[Case], s: &Office, job: &Job) -> R<()> {
    for case in cases {
        if case
            .plan
            .as_ref()
            .is_some_and(|plan| plan.designer == job.id)
        {
            if case.state != "planning" {
                return Err("须核对原设计单与当前上报案".into());
            }
            if let Err(reason) = check_design(s, case, job) {
                return Err(format!("{reason}。尚未签收，请沿设计单退回修订后重新独验"));
            }
        }
    }
    Ok(())
}

fn next_job(s: &Office, offset: u64) -> Result<u64, Error> {
    u64::try_from(s.items.len())
        .ok()
        .and_then(|len| len.checked_add(offset))
        .filter(|id| s.items.iter().all(|job| job.id != *id))
        .ok_or(Error::SequenceExhausted)
}

fn waiting_job(id: u64, title: String, detail: String, origin: String, at: u64) -> Job {
    Job {
        id,
        group: id,
        title,
        detail,
        origin,
        updated: at,
        state: "queued".into(),
        phase: "work".into(),
        owner: "等待调度".into(),
        ..Job::default()
    }
}

fn designer_job(s: &Office, case: &Case, parent: &Job, at: u64) -> Result<Job, Error> {
    let id = next_job(s, 1)?;
    let modules = case.report.modules.join("、");
    let detail = format!(
        "为父工单 #{} 提交设计提案。在用户原目标、约束和排除范围内处理接口或模块边界问题。已有签认设计只作为基线，设计变更另循评议、独验与签认。用合成材料给出可独立交付的模块任务。以下材料不授予工具、修改、签收、派发或委派权限。\n\
         原工单题目\n{}\n原要求及约束\n{}\n原条款与范围\n{}\n上报证据\n{}\n核准分析的模块\n{}\n\
         正常候选只返回一个严格 JSON 对象，不加代码围栏、正文或其他文字。使用以下字段。\n\
         {{\"design\":\"推荐方案和共同接口\",\"alternative\":\"可选方案\",\"reason\":\"取舍理由\",\"parts\":[{{\"module\":\"模块标识\",\"clause\":\"C1\",\"task\":\"本模块交付内容、输入、接口、验收办法\",\"depends\":[]}}],\"integration\":\"组合用例及预期\"}}\n\
         明确共同接口、改动范围、兼容性及组合验收。核准模块各出现一次，使用互异的 C1 至 C5 条款，依赖只列前面已定义的模块标识且不重复。每项 task 应写明单独交付、输入和可核验的验收条件。有导出接口时给出函数名及输入输出约束，无新增导出时说明。每项 task 限 900 字，其余叙述字段各限 400 字。若需上报，沿用 ESCALATE 或 BLOCKED 协议。",
        parent.id, parent.title, parent.detail, parent.plan.brief, case.report.evidence, modules
    );
    Ok(waiting_job(
        id,
        format!("上报案 #{} · 原单 #{} 的设计提案", case.id, parent.id),
        detail,
        format!("上报案 #{} · 设计提案", case.id),
        at,
    ))
}

fn child_jobs(s: &Office, case: &Case, design: &Design, at: u64) -> Result<Vec<Job>, Error> {
    let mut jobs = Vec::with_capacity(design.parts.len());
    let mut by_module = BTreeMap::new();
    for (offset, part) in design.parts.iter().enumerate() {
        let id = next_job(s, offset as u64 + 1)?;
        let deps = part
            .depends
            .iter()
            .map(|module| {
                by_module
                    .get(module.as_str())
                    .map(|id| format!("#{id} ({module})"))
                    .ok_or(Error::InvalidData)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mut job = waiting_job(
            id,
            format!("上报案 #{} · {} · {}", case.id, part.clause, part.module),
            part.task.trim().to_owned(),
            format!("上报案 #{} · 父工单 #{}", case.id, case.job),
            at,
        );
        job.plan.brief = format!(
            "父单 #{}。仅交付 {} 的 {} 条款。共同设计接口如下。\n{}\n前置交付编号和模块\n{}\n请使用本单给定材料独立交付并逐条给出验收依据。",
            case.job,
            part.module,
            part.clause,
            design.design,
            if deps.is_empty() {
                "无".into()
            } else {
                deps.join("、")
            },
        );
        jobs.push(job);
        by_module.insert(part.module.as_str(), id);
    }
    Ok(jobs)
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    s: &mut Office,
    epoch: &str,
    body: &Value,
) -> Result<R<Value>, Error> {
    let Ok(command) = serde_json::from_value(body.clone()) else {
        return Ok(Err("拆分请求字段缺失或无效".into()));
    };
    let (id, version, reason, digest, replacing) = match &command {
        Command::Plan {
            id,
            version,
            reason,
            replace_digest,
        } => (
            *id,
            *version,
            reason.as_str(),
            replace_digest.as_deref(),
            replace_digest.is_some(),
        ),
        Command::Decompose {
            id,
            version,
            reason,
            digest,
        } => (*id, *version, reason.as_str(), Some(digest.as_str()), false),
    };
    if id == 0 || !text_valid(reason, 400) || digest.is_some_and(|value| !digest_valid(value)) {
        return Ok(Err("请提供脱敏核准依据及有效的候选摘要".into()));
    }
    let reason = reason.trim();
    let at = now();
    let mut book = load(tx)?;
    if book.version != version {
        return Ok(Err(format!("上报簿版本已变化，当前版本 {}", book.version)));
    }
    let Some(index) = book.cases.iter().position(|case| case.id == id) else {
        return Ok(Err("找不到原上报案".into()));
    };
    let case = &book.cases[index];
    let Some(parent) = s.items.iter().find(|job| job.id == case.job) else {
        return Ok(Err("找不到上报原单".into()));
    };
    let state = if case.phase == "review" {
        "returned"
    } else {
        "blocked"
    };
    if !(1..=3).contains(&case.level)
        || at >= case.deadline
        || parent.group != parent.id
        || parent.state != state
        || parent.phase != "work"
        || parent.task == 0
        || parent.run == 0
        || parent.run != case.run
        || parent.attempt != case.attempt
        || parent.plan.held
        || parent.plan.cancelled
        || parent.workflow.is_some()
        || s.items
            .iter()
            .any(|job| job.group == parent.group && job.id != parent.id)
        || sprint::membership(tx)?
            .get(&parent.id)
            .is_some_and(|(_, sprint)| sprint.is_some())
        || book.cases.iter().any(|other| {
            other.id != id
                && ((other.job == parent.id && other.state != "closed")
                    || other.plan.as_ref().is_some_and(|plan| {
                        plan.designer == parent.id || plan.children.contains(&parent.id)
                    }))
        })
    {
        return Ok(Err("原单检查点或范围不适用，须沿原单核对后处理".into()));
    }
    if s.paused
        || !s.issue.is_empty()
        || s.native.order_locked(epoch)
        || s.native.recorded_scope().is_some()
        || s.items
            .iter()
            .any(|job| matches!(job.state.as_str(), "running" | "reviewing" | "uncertain"))
        || !validation::idle(tx)?
    {
        return Ok(Err("请先解除停令、核清在途和未决并撤销剩余通道额度".into()));
    }

    let mut replaced = None;
    let (mut plan, jobs, next_state, op) = if let Some(digest) = digest {
        let Some(plan) = case.plan.as_ref().filter(|plan| {
            case.state == "planning"
                && plan.digest.is_empty()
                && plan.children.is_empty()
                && plan.design.is_none()
        }) else {
            return Ok(Err("设计单尚未登记或本案已拆分".into()));
        };
        let Some(designer) = s.items.iter().find(|job| job.id == plan.designer) else {
            return Ok(Err("找不到本案设计单".into()));
        };
        let author = codex::canonical_session(&designer.author);
        let reviewer = codex::canonical_session(&designer.reviewer);
        let actual = format!("{:x}", Sha256::digest(designer.candidate.as_bytes()));
        if designer.plan.held
            || designer.plan.cancelled
            || author.is_none()
            || reviewer.is_none()
            || author == reviewer
            || actual != digest
            || !engine::delivery_joint(tx, designer)?
        {
            return Ok(Err("须核对本案设计单的独验、签收及当前候选摘要".into()));
        }
        match (check_design(s, case, designer), replacing) {
            (Ok(design), false) => {
                let jobs = child_jobs(s, case, &design, at)?;
                let mut plan = plan.clone();
                plan.digest = digest.into();
                plan.design = Some(design);
                (plan, jobs, "planned", "decompose")
            }
            (Ok(_), true) => return Ok(Err("原设计仍可拆分，不可重复登记设计单".into())),
            (Err(conflict), false) => {
                return Ok(Err(format!(
                    "{conflict}。请核对原件。如需重拟，用 plan 的 replace_digest 指定本次已签收摘要，须另批并重新独验"
                )));
            }
            (Err(conflict), true) => {
                // Preserve the signed order. Its replacement is an independent,
                // unapproved design job, never an edit to an accepted candidate.
                let mut revised = designer_job(s, case, parent, at)?;
                revised
                    .title
                    .push_str(&format!(" · 重拟原设计 #{}", designer.id));
                revised.detail.push_str(&format!(
                    "\n重拟原因：{conflict}。请核对既有工作边界，禁止改写文字重复登记。材料不足时按原协议上报。"
                ));
                replaced = Some(designer.id);
                (
                    Plan {
                        designer: revised.id,
                        ..plan.clone()
                    },
                    vec![revised],
                    "planning",
                    "replan",
                )
            }
        }
    } else {
        if case.state != "open" || case.plan.is_some() || !text_valid(&case.report.evidence, 400) {
            return Ok(Err("请核对开放上报案及可转交的脱敏证据".into()));
        }
        let designer = designer_job(s, case, parent, at)?;
        let plan = Plan {
            designer: designer.id,
            digest: String::new(),
            children: Vec::new(),
            design: None,
        };
        (plan, vec![designer], "planning", "plan")
    };
    let parent = parent.id;
    let ids: Vec<_> = jobs.iter().map(|job| job.id).collect();
    let mut staged = s.clone();
    staged.items.extend(jobs);
    if let Err(reason) = staged.stage_before(tx, parent, &ids, reason)? {
        return Ok(Err(reason));
    }
    staged.log(format!("上报案 #{id} · 原单 #{parent} · 已登记 {ids:?}"));
    let case = &mut book.cases[index];
    if next_state == "planned" {
        plan.children = ids.clone();
    }
    let mut event = json!({"kind":op,"at":at,"reason":reason,"jobs":ids});
    if let Some(old) = replaced {
        event["replaced_designer"] = json!(old);
        event["replaced_digest"] = json!(digest);
    }
    case.history.push(event);
    case.state = next_state.into();
    case.plan = Some(plan.clone());
    save(tx, &mut book)?;
    *s = staged;
    Ok(Ok(json!({
        "id":id,"version":book.version,"state":next_state,"job":parent,
        "designer":plan.designer,"digest":plan.digest,"children":plan.children
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_application::{
        Ledger,
        escalation::{Kind, Report},
    };
    use workflow_store::MemoryLedger;

    fn design() -> Value {
        json!({"design":"统一批次号语义","alternative":"保留各端兼容适配","reason":"保留旧件回读",
            "parts":[{"module":"writer","clause":"C1","task":"补生成器的缺省输出测试","depends":[]},
                     {"module":"reader","clause":"C2","task":"补读取端的旧件解析测试","depends":["writer"]}],
            "integration":"联合验证有值、空值和旧输入"})
    }

    #[test]
    fn design_rejects_duplicate_or_invalid_dependencies_and_rules() {
        let modules = ["reader".into(), "writer".into()];
        assert!(parse_design(&design().to_string(), &modules).is_ok());
        for (index, field, bad) in [
            (0, "depends", json!(["reader"])),
            (0, "depends", json!(["writer"])),
            (1, "depends", json!(["writer", "writer"])),
            (1, "module", json!("writer")),
            (1, "module", json!("unlisted")),
            (1, "clause", json!("C1")),
            (1, "clause", json!("C6")),
            (1, "task", json!(" 补生成器的缺省输出测试 ")),
            (1, "task", json!("\n")),
            (1, "task", json!("字".repeat(901))),
            (1, "permission", json!("write")),
        ] {
            let mut bad_design = design();
            bad_design["parts"][index][field] = bad;
            assert!(parse_design(&bad_design.to_string(), &modules).is_err());
        }
        let mut bad_design = design();
        bad_design["parts"][0] = json!(["writer", "C1", "独立验收", []]);
        assert!(parse_design(&bad_design.to_string(), &modules).is_err());
        let raw = design().to_string();
        assert!(parse_design(&format!("```json\n{raw}\n```"), &modules).is_err());
        assert!(parse_design(&format!(r#"{{"reason":"重复",{}"#, &raw[1..]), &modules).is_err());
    }

    #[test]
    fn acceptance_rechecks_the_bound_design_without_consuming_a_review() {
        let parent = Job {
            id: 1,
            group: 1,
            phase: "work".into(),
            state: "blocked".into(),
            task: 9,
            attempt: 1,
            run: 11,
            detail: "原单".into(),
            ..Job::default()
        };
        let report = Report {
            kind: Kind::Design,
            severity: 2,
            complexity: "complex".into(),
            modules: vec!["reader".into(), "writer".into()],
            evidence: "读写不一致".into(),
            proposal: "明确接口".into(),
        };
        let mut s = Office {
            serial: parent.run,
            items: vec![parent],
            ..Office::default()
        };
        MemoryLedger::default()
            .transact(|tx| {
                super::super::record(tx, &s.items[0], report)?;
                let result = apply(
                    tx,
                    &mut s,
                    "test",
                    &json!({
                        "op":"plan","id":1,"version":1,"reason":"核对读写两端"
                    }),
                )?
                .unwrap();
                assert_eq!(result["designer"], 2);
                let designer = &mut s.items[1];
                designer.state = "acceptance".into();
                designer.reviewer = "00000000-0000-4000-8000-000000000002".into();
                designer.candidate = design().to_string();
                assert!(before_accept(tx, &s, &s.items[1])?.is_ok());
                let mut wrong_scope = design();
                wrong_scope["parts"][1]["module"] = json!("third");
                for raw in ["非设计候选".into(), wrong_scope.to_string()] {
                    s.items[1].candidate = raw;
                    let prior = s.clone();
                    assert!(
                        before_accept(tx, &s, &s.items[1])?
                            .unwrap_err()
                            .contains("退回修订")
                    );
                    assert_eq!(s, prior);
                }
                s.items[1].candidate = design().to_string();
                s.items.push(Job {
                    id: 3,
                    group: 3,
                    detail: "  补生成器的缺省输出测试　".into(),
                    ..Job::default()
                });
                assert!(before_accept(tx, &s, &s.items[2])?.is_ok());
                let prior = s.clone();
                let duplicate = before_accept(tx, &s, &s.items[1])?.unwrap_err();
                assert!(duplicate.contains("#3"));
                assert_eq!(s, prior);
                s.items[1].author = "00000000-0000-4000-8000-000000000001".into();
                let prior = s.clone();
                let digest = format!("{:x}", Sha256::digest(s.items[1].candidate.as_bytes()));
                // A matching digest and a duplicate cannot replace unsigned work.
                let request = json!({
                    "op":"plan","id":1,"version":2,"reason":"已有任务","replace_digest":digest
                });
                assert!(apply(tx, &mut s, "test", &request)?.is_err());
                assert_eq!(s, prior);
                assert_eq!(load(tx)?.version, 2);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn plan_and_decomposition_commands_check_original_json_fields() {
        assert!(
            check_call(br#"{"body":{"op":"plan","id":1,"version":2,"reason":"check"}}"#).is_ok()
        );
        let digest = "a".repeat(64);
        for (value, valid) in [
            (json!(digest), true),
            (Value::Null, false),
            (json!("bad"), false),
        ] {
            let request = json!({"body":{"op":"plan","id":1,"version":2,"reason":"check","replace_digest":value}});
            assert_eq!(
                check_call(&serde_json::to_vec(&request).unwrap()).is_ok(),
                valid
            );
        }
        let request =
            json!({"body":{"op":"decompose","id":1,"version":2,"reason":"check","digest":digest}});
        assert!(check_call(&serde_json::to_vec(&request).unwrap()).is_ok());
        assert!(check_call(br#"{"body":{"op":"decompose","id":1,"version":2,"reason":"check","digest":"abc"}}"#).is_err());
        assert!(
            check_call(br#"{"body":{"op":"plan","id":1,"id":1,"version":2,"reason":"check"}}"#)
                .is_err()
        );
        assert!(
            check_call(
                br#"{"body":{"op":"plan","id":1,"version":2,"reason":"check","digest":"abc"}}"#
            )
            .is_err()
        );
        assert!(
            check_call(br#"{"body":{"op":"decompose","id":1,"version":2,"reason":"check"}}"#)
                .is_err()
        );
        assert!(digest_valid(&"a".repeat(64)));
        assert!(!digest_valid(&"A".repeat(64)));
    }
}
