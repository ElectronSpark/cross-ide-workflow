//! The Web writer owns the only wake-up. GET never pumps or acknowledges work.
use super::*;
use std::time::Duration;

fn next_wake(status: &str, elapsed: u64) -> (Option<u64>, bool) {
    match status {
        "ready" => (Some(0), false),
        "running" | "reviewing" => (Some(500), elapsed >= 90),
        "uncertain" | "conflict" => (None, true),
        "fault" => (Some(15_000), true),
        "idle" | "approval" | "paused" | "held" | "cancelled" | "acceptance" | "returned"
        | "blocked" | "resource" => (None, false),
        _ => (None, true),
    }
}

fn classify(j: Option<&Job>, paused: bool, allowed: bool, conflict: bool, fault: bool) -> &str {
    if conflict {
        return "conflict";
    }
    if fault {
        return "fault";
    }
    let Some(job) = j else { return "idle" };
    match job.state.as_str() {
        "queued" if job.plan.cancelled => "cancelled",
        "queued" if job.plan.held => "held",
        "queued" if paused => "paused",
        "queued" if !allowed => "approval",
        "queued" => "ready",
        state => state,
    }
}

fn resource_state<'a>(
    db: &SqliteLedger,
    j: Option<&Job>,
    epoch: &str,
    code: &'a str,
) -> R<&'a str> {
    if code == "ready"
        && let Some(j) = j
        && !resource_center::ready(db, j, epoch)?
    {
        return Ok("resource");
    }
    Ok(code)
}
fn advice(code: &str, alarm: bool) -> (&'static str, &'static str, &'static str) {
    match code {
        "idle" => ("已清空", "指挥者", "等待新工单"),
        "approval" => ("等待通道核准", "指挥者", "核对订阅、目标与派发期限"),
        "paused" => ("已暂停", "指挥者", "恢复后重新检查授权"),
        "held" => ("前置暂挂", "看板负责人", "恢复原卡片后继续"),
        "cancelled" => (
            "前置已取消，目标仍有缺口",
            "看板负责人",
            "恢复并核对原条款，不跳过缺口",
        ),
        "acceptance" => ("等待签收", "验收者", "核对候选后签收或退回"),
        "returned" => ("复核退回", "指挥者", "核对反例并办理原单"),
        "blocked" => ("执行受阻", "指挥者", "核查原单错误与权限"),
        "uncertain" => ("原操作待核", "指挥者", "只查原号，禁止补发"),
        "conflict" => ("席位与原单冲突", "维护者", "保留原件，核对票号和预扣"),
        "fault" => ("推进异常", "维护者", "15 秒后原单复查"),
        "resource" => ("等待资源", "资源管理", "核对所需资源、容量与使用许可"),
        "ready" => ("准备领取", "调度器", "单写事务核权和占席"),
        "running" | "reviewing" if alarm => {
            ("超过 90 秒未交回", "执行者", "核对原进程，禁止重复启动")
        }
        "running" | "reviewing" => ("正在执行", "执行者", "等待原号回件"),
        _ => ("未知状态", "维护者", "暂停并检查原件"),
    }
}

fn uses_projected_advice(code: &str, selected: bool, hint: &Value) -> bool {
    selected
        && (matches!(code, "resource" | "approval")
            || (code == "acceptance" && hint["kind"] == "blocked"))
}

pub(super) fn progress(tx: &mut dyn Tx, j: &Job) -> Result<(), Error> {
    let record =
        json!({"run":j.run,"attempt":j.attempt,"phase":j.phase,"state":j.state,"time":j.updated});
    tx.put(
        "schedule",
        &format!("progress-{}", j.id),
        serde_json::to_vec(&record).map_err(|_| Error::InvalidData)?,
    )
}

pub(super) fn view(
    db: &SqliteLedger,
    s: &Office,
    epoch: &str,
    team: &Value,
    seat: &Value,
    fault: bool,
) -> R<Value> {
    // Use the selection already projected for this response. The writer still
    // rechecks admission and resources in the claim transaction.
    let selected = team["resource_center"]["queue"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|r| r["selected"] == true)
        .unwrap_or(&Value::Null);
    let j = s.items.iter().find(|j| selected["job"] == j.id);
    let todo = s
        .items
        .iter()
        .filter(|p| p.state != "done" && j.is_none_or(|j| p.id != j.id));
    let code = classify(
        j,
        s.paused,
        team["gateway"]["codex"]["enabled"] == true,
        seat["state"] == "conflict",
        fault,
    );
    let code = if code == "ready" && selected["eligible"] != true {
        "resource"
    } else {
        code
    };
    let age = j.map_or(0, |j| now().saturating_sub(j.updated));
    let (mut delay, alarm) = next_wake(code, age);
    let until = if code == "uncertain" {
        engine::watch_until(db, epoch)?
    } else {
        None
    };
    let hint = j
        .map(|job| &team["command_center"]["next"][job.id.to_string()])
        .unwrap_or(&Value::Null);
    let (label, role, action) = if until.is_some() {
        delay = Some(2000);
        (
            "限时核对迟到回件",
            "调度器",
            "每 2 秒只查原操作，120 秒内核对一次有效回件，禁止补发",
        )
    } else if uses_projected_advice(code, j.is_some(), hint) {
        let fallback = advice(code, alarm);
        (
            hint["reason"].as_str().unwrap_or(fallback.0),
            hint["owner"].as_str().unwrap_or(fallback.1),
            hint["action"].as_str().unwrap_or(fallback.2),
        )
    } else {
        advice(code, alarm)
    };
    delay = resource_center::delay(db, delay)?;
    let progress = if let Some(j) = j {
        db.transact(|tx| tx.get("schedule", &format!("progress-{}", j.id)))
            .map_err(err)?
            .map(|raw| serde_json::from_slice::<Value>(&raw).map_err(err))
            .transpose()?
    } else {
        None
    };
    Ok(
        json!({"state":code,"label":label,"role":role,"action":action,"alarm":alarm,"delay_ms":delay,"watch_until":until,
        "item":j.map(|j|j.id),"run":j.map(|j|j.run),"owner":j.map(|j|&j.owner),"progress":progress,
        "waiting":todo.count(),"key":j.map(|j|format!("{}-{}-{}-{}-{code}",j.id,j.attempt,j.run,j.phase))}),
    )
}

// Deduplicate across process restarts. Only a real, still outstanding operation can raise this event.
pub(super) fn record_stall(db: &SqliteLedger, at: u64) -> R<()> {
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        let Some(j) = s
            .items
            .iter()
            .find(|j| matches!(j.state.as_str(), "running" | "reviewing"))
        else {
            return Ok(());
        };
        if !matches!(j.state.as_str(), "running" | "reviewing")
            || !next_wake(&j.state, at.saturating_sub(j.updated)).1
            || s.native.pending() != Some(j.run)
        {
            return Ok(());
        }
        let key = format!("stall-{}", j.run);
        if tx.get("schedule", &key)?.is_none() {
            tx.put("schedule", &key, at.to_be_bytes().to_vec())?;
            s.log(format!(
                "#{} · 原操作 {} 超过 90 秒未交回，继续查原件",
                j.id, j.run
            ));
            s.put(tx)?;
        }
        Ok(())
    })
    .map_err(err)
}

pub(super) fn drive(
    home: &Path,
    cfg: &Config,
    db: &SqliteLedger,
    epoch: &str,
) -> R<Option<Duration>> {
    let seat = engine::executor_seat(db)?;
    if seat["state"] == "conflict" {
        return Ok(None);
    }
    resource_center::drain(db, epoch)?;
    engine::pump_epoch(home, cfg, db, epoch)?;
    command_center::observe(db, epoch)?;
    resource_center::drain(db, epoch)?;
    let s = Office::snapshot(db)?;
    let j = resource_center::position(db, &s, epoch)?.map(|i| &s.items[i]);
    let ready = j.is_some_and(|job| s.native.ready_for(epoch, job.group));
    let code = classify(j, s.paused, ready, false, false);
    let code = resource_state(db, j, epoch, code)?;
    if code == "uncertain" && engine::watch_until(db, epoch)?.is_some() {
        return Ok(Some(Duration::from_secs(2)));
    }
    let (delay, alarm) = next_wake(code, j.map_or(0, |j| now().saturating_sub(j.updated)));
    if alarm && matches!(code, "running" | "reviewing") {
        record_stall(db, now())?
    }
    Ok(resource_center::delay(db, delay)?.map(Duration::from_millis))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn acceptance_reuses_workflow_block_without_replay_state() {
        let workflow = json!({"kind":"blocked","reason":"工作流待核"});
        let acceptance = json!({"kind":"acceptance"});
        assert!(uses_projected_advice("acceptance", true, &workflow));
        assert!(!uses_projected_advice("acceptance", true, &acceptance));
        assert!(!uses_projected_advice("acceptance", false, &workflow));
        assert!(!uses_projected_advice("running", true, &workflow));
    }

    #[test]
    fn no_spin_or_skipped_preconditions() {
        let mut j = Job {
            state: "queued".into(),
            ..Job::default()
        };
        assert_eq!(classify(None, false, true, false, false), "idle");
        assert_eq!(classify(Some(&j), false, true, false, false), "ready");
        assert_eq!(classify(Some(&j), true, true, false, false), "paused");
        assert_eq!(classify(Some(&j), false, false, false, false), "approval");
        j.plan.held = true;
        assert_eq!(classify(Some(&j), false, true, false, false), "held");
        j.plan.cancelled = true;
        assert_eq!(classify(Some(&j), false, true, false, false), "cancelled");
        assert_eq!(classify(None, false, true, true, false), "conflict");
        for status in [
            "approval",
            "paused",
            "blocked",
            "idle",
            "returned",
            "cancelled",
            "held",
            "acceptance",
        ] {
            assert_eq!(next_wake(status, u64::MAX), (None, false));
        }
        assert_eq!(next_wake("bad", 0), (None, true));
        assert_eq!(next_wake("running", 89), (Some(500), false));
        assert_eq!(next_wake("reviewing", 90), (Some(500), true));
        assert_eq!(next_wake("fault", 0), (Some(15000), true));
    }
}
