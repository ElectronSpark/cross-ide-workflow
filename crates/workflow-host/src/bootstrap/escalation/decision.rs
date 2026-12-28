//! 原单上的主控决定和续办门槛。当前回合只记录决定，不调用执行端。
use super::*;
use crate::bootstrap::{Office, R, command_center, sprint, validation, workflow};
use workflow_application::resources::{Phase, logical_seat};

const DECISION_WINDOW: u64 = 3600;
const REASON_LIMIT: usize = 400;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Decide {
        id: u64,
        version: u64,
        level: u8,
        decision: Decision,
        reason: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Decision {
    Raise,
    Supplement,
    Reject,
    Resume,
    Renew,
}

pub(in crate::bootstrap) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Request {
        #[serde(rename = "body")]
        _body: Command,
    }
    serde_json::from_slice::<Request>(bytes)
        .map(|_| ())
        .map_err(|_| "上报决定字段缺失、重复或无效".into())
}

// The caller is the existing controller-only team route. Its request receipt
// and Office::put share the same outer transaction as the case book update.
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
    let Ok(Command::Decide {
        id,
        version,
        level,
        decision,
        reason,
    }) = serde_json::from_value(body.clone())
    else {
        return Ok(Err("上报决定字段缺失或无效".into()));
    };
    if id == 0
        || reason.trim().is_empty()
        || reason.chars().count() > REASON_LIMIT
        || reason.chars().any(|c| {
            c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
        || sensitive(&reason)
    {
        return Ok(Err("请填写 400 字以内的脱敏依据，须为单行文本".into()));
    }
    let reason = reason.trim();
    let mut book = load(tx)?;
    if book.version != version {
        return Ok(Err(format!("上报簿版本已变化，当前版本 {}", book.version)));
    }
    if s.paused || !s.issue.is_empty() {
        return Ok(Err("停令或运行故障尚未解除".into()));
    }
    let Some(index) = book.cases.iter().position(|case| case.id == id) else {
        return Ok(Err("找不到原上报案".into()));
    };
    let case = &book.cases[index];
    if !case.pending() || case.level != level || level > 3 {
        return Ok(Err("原案已处理或当前办理层级已变化".into()));
    }
    let planning = matches!(case.state.as_str(), "planning" | "planned");
    if planning && (decision != Decision::Renew || case.plan.is_none()) {
        return Ok(Err(
            "设计办理期间只可在到期后续期，请沿原设计单或拆分子单办理".into(),
        ));
    }
    let review = match case.phase.as_str() {
        "work" => false,
        "review" => true,
        _ => return Err(Error::InvalidData),
    };
    let Some(job_index) = s.items.iter().position(|job| job.id == case.job) else {
        return Ok(Err("找不到上报原单".into()));
    };
    let job = &s.items[job_index];
    let expected_state = if review { "returned" } else { "blocked" };
    if case.run == 0
        || case.run > s.serial
        || case.attempt == 0
        || job.task == 0
        || job.run != case.run
        || job.attempt != case.attempt
        || job.phase != "work"
        || job.state != expected_state
        || job.plan.held
        || job.plan.cancelled
    {
        return Ok(Err("原单检查点已变化、挂起或取消，请核对原操作".into()));
    }
    if s.native.order_locked(epoch)
        || (planning && s.native.recorded_scope().is_some())
        || s.items
            .iter()
            .any(|job| matches!(job.state.as_str(), "running" | "reviewing" | "uncertain"))
        || logical_seat(tx, "office-codex")?
            .is_some_and(|(_, state)| !matches!(state, Phase::Done | Phase::Cancelled))
        || !validation::idle(tx)?
    {
        return Ok(Err("请先核清在途、未决和逻辑席，并撤销当前通道额度".into()));
    }
    if !command_center::order_audit_ok(tx)? {
        return Ok(Err("审批历史异常，请保留原件核查".into()));
    }
    let expired = at >= case.deadline;
    if expired && !matches!(decision, Decision::Raise | Decision::Renew) {
        return Ok(Err("决定期限已到，请显式转交或续期".into()));
    }
    if decision == Decision::Raise && level == 0 {
        return Ok(Err("已到 L0，请由用户决定".into()));
    }
    if decision == Decision::Renew
        && (!expired
            || case.history.iter().any(|event| {
                event["decision"] == "renew"
                    && event["level"] == level
                    && event["case_state"].as_str().unwrap_or("open") == case.state
            }))
    {
        return Ok(Err("到期后当前办理环节和层级只能显式续期一次".into()));
    }

    if decision == Decision::Supplement {
        let text = normalized(reason);
        if text == normalized(&case.report.evidence)
            || text == normalized(&case.report.proposal)
            || case.history.iter().any(|event| {
                event["decision"] == "supplement"
                    && event["reason"]
                        .as_str()
                        .is_some_and(|prior| normalized(prior) == text)
            })
        {
            return Ok(Ok(json!({
                "id":id,"version":version,"level":level,"state":case.state,
                "deadline":case.deadline,"unchanged":true
            })));
        }
    }

    let closes = matches!(decision, Decision::Reject | Decision::Resume);
    let updated_job = if closes {
        if book
            .cases
            .iter()
            .any(|other| other.id != id && other.job == job.id && other.pending())
        {
            return Ok(Err("原单还有未决上报，请先核对同源记录".into()));
        }
        // Reopening the same cause preserves its prior decision. Only fresh
        // evidence added on this case can make that cause eligible again.
        if case
            .history
            .iter()
            .rev()
            .find(|event| {
                matches!(
                    event["decision"].as_str(),
                    Some("reject" | "resume" | "supplement")
                )
            })
            .is_some_and(|event| event["decision"] != "supplement")
        {
            return Ok(Err("同因再次上报仍待核，请沿原案补充新的实质证据".into()));
        }
        if !review && (workflow::admit(tx, s, job).is_err() || sprint::admit(tx, job).is_err()) {
            return Ok(Err("请先核对原单流程与 Sprint 的续办条件".into()));
        }
        let mut updated = job.clone();
        updated.plan.version = updated
            .plan
            .version
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        updated.updated = at;
        updated.error.clear();
        if !updated.reason.is_empty() {
            updated.reason.push('\n');
        }
        updated.reason.push_str(reason);
        if review {
            // Retry performs the S3 correction/stop checks on this original
            // review. An escalation decision supplies no substitute proof.
            updated.owner = "指挥者 · 待核查重试".into();
        } else {
            updated.state = "queued".into();
            updated.owner = "等待调度".into();
        }
        Some(updated)
    } else {
        None
    };

    let case = &mut book.cases[index];
    let previous_state = case.state.clone();
    if matches!(decision, Decision::Raise | Decision::Renew) {
        case.deadline = at
            .checked_add(DECISION_WINDOW)
            .ok_or(Error::SequenceExhausted)?;
    }
    if decision == Decision::Raise {
        case.level -= 1;
    }
    if closes {
        case.state = "closed".into();
    }
    case.history.push(json!({
        "event":"decision","decision":decision,"time":at,"level":level,
        "case_state":previous_state,"next_level":case.level,"deadline":case.deadline,"reason":reason
    }));
    save(tx, &mut book)?;
    if let Some(updated) = updated_job {
        s.items[job_index] = updated;
    }
    let case = &book.cases[index];
    Ok(Ok(json!({
        "id":id,"version":book.version,"level":case.level,"state":case.state,
        "deadline":case.deadline,"job":case.job,"job_state":s.items[job_index].state
    })))
}

fn normalized(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sensitive(text: &str) -> bool {
    let folded = text.to_ascii_lowercase();
    team::filter::sensitive(text)
        || text
            .as_bytes()
            .windows(3)
            .enumerate()
            .any(|(index, window)| {
                window[0].is_ascii_alphabetic()
                    && window[1] == b':'
                    && matches!(window[2], b'/' | b'\\')
                    && (index == 0 || !text.as_bytes()[index - 1].is_ascii_alphanumeric())
            })
        || [
            "\\\\",
            "file://",
            concat!("/", "home", "/"),
            concat!("/", "users", "/"),
            concat!("/", "root", "/"),
        ]
        .iter()
        .any(|path| folded.contains(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_application::Ledger;
    use workflow_application::escalation::{Kind, Report};
    use workflow_store::MemoryLedger;

    const AT: u64 = 5000;

    fn fixture(phase: &str) -> (MemoryLedger, Office) {
        let ledger = MemoryLedger::default();
        let office = Office {
            serial: 11,
            items: vec![Job {
                id: 1,
                group: 1,
                task: 41,
                run: 11,
                attempt: 2,
                phase: "work".into(),
                state: if phase == "work" {
                    "blocked"
                } else {
                    "returned"
                }
                .into(),
                error: "原回件待决定".into(),
                reason: "第一次停点".into(),
                ..Job::default()
            }],
            ..Office::default()
        };
        let report = Report {
            kind: Kind::Blocked,
            severity: 2,
            complexity: "simple".into(),
            modules: vec!["reader".into()],
            evidence: "缺少批次样例".into(),
            proposal: "核对原版输入".into(),
        };
        ledger
            .transact(|tx| {
                let mut book = load(tx)?;
                book.cases.push(Case {
                    id: 1,
                    job: 1,
                    run: 11,
                    attempt: 2,
                    phase: phase.into(),
                    key: report.key(),
                    report,
                    level: 3,
                    deadline: AT,
                    state: "open".into(),
                    history: vec![],
                    plan: None,
                });
                save(tx, &mut book)
            })
            .unwrap();
        (ledger, office)
    }

    fn command(ledger: &MemoryLedger, decision: &str, reason: &str) -> Value {
        ledger
            .transact(|tx| {
                let book = load(tx)?;
                Ok(json!({"op":"decide","id":1,"version":book.version,
                    "level":book.cases[0].level,"decision":decision,"reason":reason}))
            })
            .unwrap()
    }

    fn decide(ledger: &MemoryLedger, office: &mut Office, body: &Value, at: u64) -> R<Value> {
        ledger
            .transact(|tx| apply_at(tx, office, "test", body, at))
            .unwrap()
    }

    #[test]
    fn role_selection_uses_the_current_committed_decision_for_complex_work() {
        let (ledger, mut office) = fixture("work");
        let report = ledger
            .transact(|tx| {
                let mut book = load(tx)?;
                let case = &mut book.cases[0];
                case.report.complexity = "complex".into();
                case.key = case.report.key();
                case.deadline = now() + 60;
                let report = case.report.clone();
                save(tx, &mut book)?;
                Ok(report)
            })
            .unwrap();
        let body = command(&ledger, "resume", "按核定复杂范围续办原单");
        ledger
            .transact(|tx| {
                apply(tx, &mut office, "test", &body)?.unwrap();
                let pick = crate::bootstrap::resource_center::models::legacy(
                    tx,
                    &office,
                    &office.items[0],
                )
                .unwrap();
                assert_eq!(pick.model, "gpt-6.3-astra");
                Ok(())
            })
            .unwrap();

        office.serial += 1;
        let job = &mut office.items[0];
        job.run = office.serial;
        job.attempt += 1;
        job.state = "blocked".into();
        ledger
            .transact(|tx| super::super::record(tx, job, report))
            .unwrap();
        assert_eq!(
            ledger
                .transact(|tx| super::super::model_context(tx, 1))
                .unwrap(),
            (false, false)
        );
        let body = command(&ledger, "supplement", "同因新增的脱敏样例");
        ledger
            .transact(|tx| apply(tx, &mut office, "test", &body))
            .unwrap()
            .unwrap();
        let body = command(&ledger, "reject", "否决复杂化，沿普通修订继续");
        ledger
            .transact(|tx| {
                apply(tx, &mut office, "test", &body)?.unwrap();
                let pick = crate::bootstrap::resource_center::models::legacy(
                    tx,
                    &office,
                    &office.items[0],
                )
                .unwrap();
                assert_eq!(pick.model, "gpt-6.2-sol");
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn strict_wire_and_sensitive_text() {
        let (ledger, mut office) = fixture("work");
        let valid = command(&ledger, "resume", "补齐原输入");
        assert!(check_call(&serde_json::to_vec(&json!({"body": valid})).unwrap()).is_ok());
        let duplicate = format!(r#"{{"body":{{"id":2,{}}}"#, &valid.to_string()[1..]);
        assert!(serde_json::from_str::<Value>(&duplicate).is_ok());
        assert!(check_call(duplicate.as_bytes()).is_err());
        let mut extra = valid.clone();
        extra["authority"] = json!("user");
        assert!(check_call(&serde_json::to_vec(&json!({"body": extra})).unwrap()).is_err());
        assert!(decide(&ledger, &mut office, &extra, AT - 1).is_err());
        for reason in [
            "核对\n",
            "Bearer synthetic",
            concat!("C", ":\\private\\fixture"),
            " \t",
        ] {
            let invalid = command(&ledger, "resume", reason);
            assert!(decide(&ledger, &mut office, &invalid, AT - 1).is_err());
        }
        assert_eq!(command(&ledger, "resume", "补齐原输入"), valid);
    }

    #[test]
    fn stale_and_unsafe_context_keeps_original_case_and_card() {
        let (ledger, office) = fixture("work");
        let current = command(&ledger, "resume", "沿原范围继续");
        for (field, value) in [("version", json!(99)), ("level", json!(2))] {
            let mut bad = current.clone();
            bad[field] = value;
            assert!(decide(&ledger, &mut office.clone(), &bad, AT - 1).is_err());
        }
        let mut paused = office.clone();
        paused.paused = true;
        let mut stale = office.clone();
        stale.items[0].run -= 1;
        let mut active = office.clone();
        active.items.push(Job {
            state: "uncertain".into(),
            ..Job::default()
        });
        let mut budgeted = office.clone();
        let real = now();
        budgeted
            .native
            .apply(
                &json!({"op":"codex_budget","version":0,
            "limit":2,"until":real+600,"evidence":"合成核准"}),
                "test",
                real,
                &[1],
            )
            .unwrap();
        for mut unsafe_state in [paused, stale, active, budgeted] {
            let before = unsafe_state.clone();
            assert!(decide(&ledger, &mut unsafe_state, &current, AT - 1).is_err());
            assert_eq!(unsafe_state, before);
        }
        assert_eq!(command(&ledger, "resume", "沿原范围继续"), current);
    }

    #[test]
    fn elapsed_deadlines_only_renew_explicitly_or_transfer_one_level() {
        let (ledger, mut office) = fixture("work");
        let version = command(&ledger, "resume", "沿原范围继续")["version"].clone();
        for action in ["supplement", "resume", "reject"] {
            let body = command(&ledger, action, "期限内未收到样例");
            assert!(decide(&ledger, &mut office, &body, AT).is_err());
        }
        let renew = command(&ledger, "renew", "继续等待核验原样例");
        assert!(decide(&ledger, &mut office, &renew, AT - 1).is_err());
        let renewed = decide(&ledger, &mut office, &renew, AT).unwrap();
        assert_eq!(renewed["version"], version.as_u64().unwrap() + 1);
        assert_eq!(renewed["deadline"], AT + DECISION_WINDOW);
        let at = AT + DECISION_WINDOW;
        let repeated = command(&ledger, "renew", "仍在等待样例");
        assert!(decide(&ledger, &mut office, &repeated, at).is_err());
        for level in (0_u8..=2).rev() {
            let raise = command(&ledger, "raise", "请确认职责范围");
            let result = decide(&ledger, &mut office, &raise, at).unwrap();
            assert_eq!(result["level"], level);
            assert_eq!(result["deadline"], at + DECISION_WINDOW);
            assert_eq!(result["job_state"], "blocked");
        }
        let highest = command(&ledger, "raise", "请确认职责范围");
        assert!(decide(&ledger, &mut office, &highest, at).is_err());
    }

    #[test]
    fn rejects_repeat_without_fresh_evidence_and_queues_only_the_original_work() {
        let (ledger, mut office) = fixture("work");
        let original_budget = office.native.clone();
        let original = office.items[0].clone();
        let first = command(&ledger, "reject", "现有证据不支持改设计，沿原接口工作");
        assert_eq!(
            decide(&ledger, &mut office, &first, AT - 1).unwrap()["state"],
            "closed"
        );
        assert_eq!(office.items[0].state, "queued");
        assert_eq!(office.items[0].run, original.run);
        assert_eq!(office.items[0].attempt, original.attempt);
        assert_eq!(office.items[0].task, original.task);
        assert_eq!(office.items[0].plan.version, original.plan.version + 1);
        assert!(office.items[0].error.is_empty());
        assert!(office.items[0].reason.starts_with(&original.reason));
        assert_eq!(office.native, original_budget);
        assert!(decide(&ledger, &mut office, &first, AT - 1).is_err());

        ledger
            .transact(|tx| {
                let mut book = load(tx)?;
                book.cases[0].state = "open".into();
                book.cases[0].run = 12;
                book.cases[0].attempt = 3;
                save(tx, &mut book)
            })
            .unwrap();
        office.serial = 12;
        office.items[0].state = "blocked".into();
        office.items[0].run = 12;
        office.items[0].attempt = 3;
        let again = command(&ledger, "resume", "重试原接口");
        assert!(decide(&ledger, &mut office, &again, AT - 1).is_err());
        let supplement = command(&ledger, "supplement", "新增 样例确认输入行为");
        let added = decide(&ledger, &mut office, &supplement, AT - 1).unwrap();
        let replay = command(&ledger, "supplement", "新增　 样例确认输入行为");
        let duplicate = decide(&ledger, &mut office, &replay, AT - 1).unwrap();
        assert_eq!(duplicate["unchanged"], true);
        assert_eq!(duplicate["version"], added["version"]);
        let resume = command(&ledger, "resume", "按已核样例续办原接口");
        assert_eq!(
            decide(&ledger, &mut office, &resume, AT - 1).unwrap()["job_state"],
            "queued"
        );
        ledger
            .transact(|tx| {
                let book = load(tx)?;
                let history = &book.cases[0].history;
                assert_eq!(history.len(), 3);
                for (event, name) in history.iter().zip(["reject", "supplement", "resume"]) {
                    assert_eq!(event["decision"], name);
                    assert_eq!(event["time"], AT - 1);
                }
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn review_decision_retains_return_for_original_retry() {
        let (ledger, mut office) = fixture("review");
        office.items[0].checks = 2;
        office.items[0].prior.push(json!({"reason":"原复核反例"}));
        let before = office.clone();
        let body = command(&ledger, "resume", "复核后仍由原纠偏入口续办");
        let result = decide(&ledger, &mut office, &body, AT - 1).unwrap();
        assert_eq!(result["state"], "closed");
        assert_eq!(result["job_state"], "returned");
        assert_eq!(office.items[0].checks, before.items[0].checks);
        assert_eq!(office.items[0].prior, before.items[0].prior);
        assert_eq!(office.items[0].run, before.items[0].run);
        assert_eq!(office.native, before.native);
    }

    #[test]
    fn design_stages_renew_once_each_without_changing_scope() {
        let (ledger, mut office) = fixture("work");
        let plan = super::super::plan::Plan {
            designer: 2,
            digest: String::new(),
            children: Vec::new(),
            design: None,
        };
        let job_before = office.items[0].clone();
        for (state, at) in [("planning", AT), ("planned", AT + DECISION_WINDOW)] {
            ledger
                .transact(|tx| {
                    let mut book = load(tx)?;
                    book.cases[0].state = state.into();
                    book.cases[0].plan = Some(plan.clone());
                    save(tx, &mut book)
                })
                .unwrap();
            let resume = command(&ledger, "resume", "原设计仍在办理");
            assert!(decide(&ledger, &mut office, &resume, at).is_err());
            let renew = command(&ledger, "renew", "等待原设计证据");
            let renewed = decide(&ledger, &mut office, &renew, at).unwrap();
            assert_eq!(renewed["state"], state);
            assert_eq!(renewed["deadline"], at + DECISION_WINDOW);
            let repeated = command(&ledger, "renew", "仍在等待原设计证据");
            assert!(decide(&ledger, &mut office, &repeated, at + DECISION_WINDOW).is_err());
        }
        ledger
            .transact(|tx| {
                let book = load(tx)?;
                assert_eq!(book.cases[0].plan.as_ref(), Some(&plan));
                Ok(())
            })
            .unwrap();
        assert_eq!(office.items[0], job_before);
    }
}
