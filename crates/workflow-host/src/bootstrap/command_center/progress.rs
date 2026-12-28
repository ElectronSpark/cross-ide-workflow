//! Read-only advice shared by the dashboard, ticket and local conversation.
use super::*;
use crate::bootstrap::{REPLAY_DISPUTE_ACTION, REPLAY_DISPUTE_REASON};

const WORKFLOW_BLOCK: &str = "工作流待核";

fn approval(c: &Center, r: &Value, at: u64, epoch: &str) -> &'static str {
    let last = permits::latest(c, &r["key"]).unwrap_or(&Value::Null);
    match last["choice"].as_str() {
        Some("reject") => "reject",
        Some("defer") => "defer",
        _ if r["references"]
            .as_array()
            .is_none_or(|refs| refs.iter().any(|x| x["valid"] != true)) =>
        {
            "evidence"
        }
        Some("approve")
            if permits::live(last, r, at, epoch)
                && last["group"] == r["group"]
                && last["version"] == r["version"]
                && last["limit"].as_u64().is_some_and(|n| n > 0) =>
        {
            "activate"
        }
        _ => "approval",
    }
}

pub(super) fn project(
    tx: &dyn Tx,
    c: &Center,
    s: &Office,
    epoch: &str,
    requests: &mut [Value],
    audit_ok: bool,
    (resources, board, integration): (&Value, &Value, &Value),
) -> Result<Value, Error> {
    let at = now();
    let gate = s.native.view(epoch, s.paused, None);
    for r in requests.iter_mut() {
        r["approval"] = if audit_ok
            && r["active"] == true
            && r["kind"] == "dispatch"
            && r["version"] == gate["version"]
        {
            json!(approval(c, r, at, epoch))
        } else {
            Value::Null
        };
    }
    let row_for = |job: u64| {
        resources["queue"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["job"] == job)
            .unwrap_or(&Value::Null)
    };
    let guards = escalation::acceptance_guards(
        tx,
        s,
        s.items
            .iter()
            .filter(|job| job.state == "acceptance" && row_for(job.id)["reason"] != WORKFLOW_BLOCK),
    )?;
    let mut next = json!({});
    for j in &s.items {
        let request = requests
            .iter()
            .find(|r| r["active"] == true && r["job"] == j.id)
            .unwrap_or(&Value::Null);
        let row = row_for(j.id);
        let mut advice = hint(
            (s, board, integration, guards.get(&j.id)),
            j,
            request,
            row,
            &gate,
            at,
            audit_ok,
        );
        for field in [
            "selected",
            "eligible",
            "queue_barrier",
            "barrier_state",
            "after",
            "scope_conflict",
        ] {
            advice[field] = row[field].clone();
        }
        advice["resource_actions"] = Value::Array(
            resources["actions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|action| action["job"] == j.id)
                .cloned()
                .collect(),
        );
        next[j.id.to_string()] = advice;
    }
    Ok(next)
}

fn replay_block(
    integration: &Value,
    issue: u64,
) -> Option<(&'static str, &'static str, &'static str)> {
    let original = integration
        .as_array()?
        .iter()
        .find(|row| row["issue"] == issue)?;
    let replay = &original["replay"];
    if replay["issue"] != issue || replay["id"] != original["id"] {
        return None;
    }
    match replay["state"].as_str()? {
        "unresolved" => Some((
            "unresolved",
            "重测回报未决，暂不可签收",
            "只查原请求回执，禁止重发",
        )),
        "different" => Some((
            "different",
            "重测摘要不一致，暂不可签收",
            "保留两份原件，沿原工单退回核对",
        )),
        _ => None,
    }
}

fn hint(
    (s, board, integration, escalation_guard): (
        &Office,
        &Value,
        &Value,
        Option<&escalation::AcceptanceGuard>,
    ),
    j: &Job,
    r: &Value,
    row: &Value,
    gate: &Value,
    at: u64,
    audit_ok: bool,
) -> Value {
    let phase = match j.phase.as_str() {
        "check" => "自检",
        "review" => "独验",
        _ => "制作",
    };
    // A queued stage can retain the number of a previous operation.
    let stage = match j.state.as_str() {
        "queued" => format!("{phase} · 未领取"),
        "done" => "已签收".to_owned(),
        "acceptance" => "待验收".to_owned(),
        _ if j.run > 0 && j.attempt > 0 => {
            format!("{phase} · 第 {} 次 · 操作 {}", j.attempt, j.run)
        }
        _ => phase.to_owned(),
    };
    let show = |kind: &str, reason: &str, owner: &str, action: &str| {
        let text = format!(
            "{stage} · {reason}。下一步由{owner}{}。",
            action.trim_end_matches('。')
        );
        json!({"kind":kind,"stage":stage,"reason":reason,"owner":owner,"action":action,
            "text":text,"request":r["id"],"key":r["key"]})
    };
    if row["reason"] == WORKFLOW_BLOCK {
        return show(
            "blocked",
            WORKFLOW_BLOCK,
            "指挥者",
            row["next"].as_str().unwrap_or("核对流程版本及核准"),
        );
    }
    match j.state.as_str() {
        "done" => {
            let goal = board["goals"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|g| g["group"] == j.group)
                .unwrap_or(&Value::Null);
            return if goal["conflict"] == true {
                show(
                    "conflict",
                    "交付证据冲突",
                    "指挥者",
                    "到协作看板核对原关单、设计版本与失效证据",
                )
            } else if goal["closed"] == true {
                show("done", "目标已关闭", "指挥者", "在看板查看签收记录")
            } else if goal["closable"] == true {
                show(
                    "close",
                    "待关目标",
                    "指挥者",
                    &format!("到协作看板关闭目标 {}", j.group),
                )
            } else if goal["delivery"].is_object() {
                show(
                    "coverage",
                    "基线交付仍有缺口",
                    "指挥者",
                    "到协作看板核对本版全部条款和实测凭据",
                )
            } else {
                show(
                    "done",
                    "目标仍有缺口",
                    "指挥者",
                    "到协作看板核对同组尚未覆盖的条款",
                )
            };
        }
        "acceptance" => {
            if let Some(guard) = escalation_guard {
                let mut advice = show("blocked", &guard.reason, "指挥者", guard.action);
                advice["escalation_guard"] = json!(guard.kind);
                return advice;
            }
            if let Some((state, reason, action)) = replay_block(integration, j.id) {
                let mut advice = show("blocked", reason, "指挥者", action);
                advice["replay_state"] = json!(state);
                return advice;
            }
            return show(
                "acceptance",
                "独验已交回",
                "指挥者",
                "核对候选与独验意见后签收或退回",
            );
        }
        "running" | "reviewing" => {
            return show("running", "在途", &j.owner, "等待原操作回件，禁止重发");
        }
        "uncertain" => {
            return show(
                "uncertain",
                "原操作待核",
                "指挥者",
                "核对原票、回件及占用，禁止补派",
            );
        }
        "returned" => return show("blocked", "独验退回", "指挥者", "核对反例并沿原单补证"),
        "blocked" => return show("blocked", "执行受阻", "指挥者", "核对原单错误和平台权限"),
        "queued" => {}
        _ => return show("blocked", "状态待核", "维护者", "保留原件，核对工单记录"),
    }
    if !audit_ok {
        return show("blocked", "审批审计不一致", "维护者", "停止核准并核查原件");
    }
    if j.plan.cancelled {
        return show(
            "paused",
            "已取消，目标仍有缺口",
            "看板负责人",
            "到协作看板核对原条款",
        );
    }
    if j.plan.held || s.paused {
        return if s.paused {
            show(
                "paused",
                "已暂停派发",
                "指挥者",
                "核对停令，恢复后重新检查授权",
            )
        } else {
            show("paused", "已暂挂", "看板负责人", "到协作看板核对原卡片")
        };
    }
    if let Some(first) = s
        .items
        .iter()
        .find(|t| t.group == j.group && t.state != "done")
        && first.id != j.id
    {
        return show(
            "waiting",
            &format!("同组前置 #{} 未签收", first.id),
            "前置工单负责人",
            "先完成前置工单并签收",
        );
    }
    if gate["cooldown"].as_u64().is_some_and(|t| t > at) {
        return show(
            "paused",
            "通道冷却中",
            "指挥者",
            "核对故障，冷却结束后再查原单",
        );
    }
    if s.replay_disputes.contains(&j.id) {
        let mut advice = show(
            "blocked",
            REPLAY_DISPUTE_REASON,
            "指挥者",
            REPLAY_DISPUTE_ACTION,
        );
        advice["replay_state"] = json!("different");
        return advice;
    }
    // Answering a channel question cannot settle a dependency or grant pool usage.
    let reason = row["reason"].as_str().unwrap_or("条件待核");
    if row["scope_conflict"].is_object()
        || row["queue_barrier"].is_u64()
        || row["sprint_blocked"] == true
    {
        return show(
            "waiting",
            reason,
            row["owner"].as_str().unwrap_or("指挥者"),
            row["next"].as_str().unwrap_or("核对原单与核准范围"),
        );
    }
    if reason == "前置未签收"
        && let Some(first) = row["after"][0].as_u64()
    {
        return show(
            "waiting",
            &format!("前置工单 #{first} 未签收"),
            "前置工单负责人",
            "先核对该单并签收",
        );
    }
    if matches!(
        reason,
        "缺使用许可"
            | "待登记"
            | "资源离线"
            | "容量不足"
            | "需求冲突"
            | "等待成环"
            | "优先级待核定"
    ) {
        return show(
            "resource",
            reason,
            row["owner"].as_str().unwrap_or("指挥者"),
            row["next"].as_str().unwrap_or("核对阶段需求"),
        );
    }
    if let Some(kind) = r["approval"].as_str() {
        let (reason, action) = match kind {
            "activate"
                if gate["same_epoch"] == true
                    && gate["remaining"].as_u64().is_some_and(|n| n > 0)
                    && gate["until"].as_u64().is_some_and(|t| t > at) =>
            {
                ("已批准待启用", "先核对现有通道授权及余额，不可重复启用")
            }
            "activate" => ("已批准待启用", "在指挥与审批核对队首范围、余额和期限后启用"),
            "reject" => ("已拒绝，待补证", "核对拒绝理由并补充依据"),
            "defer" => ("已暂缓", "按暂缓条件重新核对原申请"),
            "evidence" => ("签认依据失效，待补证", "核对所关联的决定原件"),
            _ => ("待我批准", "到指挥与审批核对问卷并答复，批准后仍需启用"),
        };
        return show(
            kind,
            reason,
            "指挥者",
            &format!("{action}（申请 {}）", r["id"]),
        );
    }
    let kind = match reason {
        "已具备条件" | "执行席占用中" | "通道待核准" => "queued",
        "前置未签收" | "前序目标待处理" => "waiting",
        _ => "resource",
    };
    show(
        kind,
        reason,
        row["owner"].as_str().unwrap_or("指挥者"),
        row["next"].as_str().unwrap_or("核对资源和调度队列"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acceptance_advice_orders_workflow_escalation_and_replay() {
        let office = Office::default();
        let job = Job {
            id: 1,
            state: "acceptance".into(),
            ..Job::default()
        };
        let guard = escalation::AcceptanceGuard {
            kind: "parent",
            reason: "上报案 #2 缺当前父单候选的主控外部复验".into(),
            action: "核对外部复验和原件",
        };
        let replay =
            json!([{"id":"a","issue":1,"replay":{"id":"a","issue":1,"state":"unresolved"}}]);
        let advice = |row, integration, guard| {
            hint(
                (&office, &Value::Null, integration, guard),
                &job,
                &Value::Null,
                row,
                &Value::Null,
                0,
                true,
            )
        };
        let workflow = json!({"reason":WORKFLOW_BLOCK,"next":"核对流程版本"});
        assert_eq!(
            advice(&workflow, &replay, Some(&guard))["reason"],
            WORKFLOW_BLOCK
        );
        let blocked = advice(&Value::Null, &replay, Some(&guard));
        assert_eq!(blocked["kind"], "blocked");
        assert_eq!(blocked["reason"], guard.reason.as_str());
        assert_eq!(blocked["escalation_guard"], "parent");
        assert!(blocked["replay_state"].is_null());
        assert_eq!(
            advice(&Value::Null, &replay, None)["replay_state"],
            "unresolved"
        );
        assert_eq!(
            advice(&Value::Null, &Value::Null, None)["kind"],
            "acceptance"
        );
    }

    #[test]
    fn activation_requires_the_current_decision_and_evidence() {
        let mut c = Center::default();
        let mut row = json!({"key":"k","group":1,"version":3,"references":[]});
        c.answers
            .push(json!({"key":"k","group":1,"version":3,"choice":"approve",
            "epoch":"a","limit":2,"until":90,"references":[]}));
        c.answers.push(json!({"key":"k","choice":"explain"}));
        assert_eq!(approval(&c, &row, 89, "a"), "activate");
        assert_eq!(approval(&c, &row, 90, "a"), "approval");
        assert_eq!(approval(&c, &row, 89, "b"), "approval");
        row["references"] = json!([{"valid":true}]);
        assert_eq!(approval(&c, &row, 89, "a"), "approval");
        row["references"][0]["valid"] = json!(false);
        assert_eq!(approval(&c, &row, 89, "a"), "evidence");
    }
}
