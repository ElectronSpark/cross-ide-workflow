//! Only the Web writer commits tickets or settles validation. A runner receives
//! no ledger, user-supplied commands, original text, service credentials or URLs.
use super::*;
use decisions::material;
use std::{thread::JoinHandle, time::Duration};

pub(super) fn checks_passed(
    required: &[String],
    observations: &[(String, String, bool)],
    digest: &str,
) -> bool {
    if required.is_empty()
        || required.len() != observations.len()
        || digest.len() != 64
        || !digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    {
        return false;
    }
    let mut pending = std::collections::HashSet::with_capacity(required.len());
    for name in required {
        if name.is_empty() || name.trim() != name.as_str() || !pending.insert(name.as_str()) {
            return false;
        }
    }
    for (name, observed_digest, passed) in observations {
        if !*passed || observed_digest != digest || !pending.remove(name.as_str()) {
            return false;
        }
    }
    pending.is_empty()
}

fn complete(a: &Approval, r: &Run) -> bool {
    let observations = r
        .steps
        .iter()
        .map(|s| (s.kind.clone(), s.plan.clone(), s.passed))
        .collect::<Vec<_>>();
    r.anchored(a)
        && r.verified()
        && r.status == "passed"
        && checks_passed(&a.steps, &observations, &a.plan)
}

fn original_inputs(a: &Approval, r: &Run, m: &Manifest) -> bool {
    let ticket = Ticket {
        id: r.id,
        job: r.job,
        attempt: r.attempt,
        run: r.run,
        candidate: r.candidate.clone(),
        plan: r.plan.clone(),
        timeout_secs: a.timeout_secs.min(a.until.saturating_sub(r.started)),
    };
    r.steps
        .iter()
        .all(|row| runner::matches_step(m, &ticket, row))
}

pub(in crate::bootstrap) fn idle(tx: &dyn Tx) -> Result<bool, Error> {
    Ok(!Store::load(tx)?.runs.iter().any(|r| r.status == "running"))
}

// The controller's status is a ledger projection. Files and tools are
// independently rechecked only by the final signature transaction.
pub(in crate::bootstrap) fn gates(tx: &dyn Tx, s: &Office) -> Result<Value, Error> {
    let store = Store::load(tx)?;
    let at = now();
    let mut rows = Vec::new();
    for j in &s.items {
        let a = store.latest(j.id);
        if j.validation.is_none() && a.is_none() && j.proposal.is_none() {
            continue;
        }
        let run = a
            .and_then(|a| a.ticket)
            .map(|id| store.run(id))
            .transpose()?;
        let pending = run.is_some_and(Run::pending);
        let mut ready = false;
        let reason = match (a, run) {
            (None, _) => LOST,
            (Some(a), _) if j.validation != Some(a.approval) => LOST,
            (_, Some(r)) if r.status == "uncertain" => "验证原操作未决，禁止重启或退回",
            (_, Some(r)) if r.status == "running" => "验证在途，请等候原操作结算",
            (_, _) if j.state == "done" => "原单已签收",
            (Some(a), _) if proposal::check(tx, s, j, None, a.ticket).is_err() => {
                "动态计划或引用待核对"
            }
            (Some(a), _) if a.revoked => "验证核准已撤回",
            (Some(a), _) if !a.live(at) => "验证核准已失效",
            (_, _) if s.paused || !s.issue.is_empty() => "停令或宿主异常尚未解除",
            (_, _) if j.state != "acceptance" => "等待原单独验通过",
            (Some(a), _) if !a.matches(j) => "原单或尝试已变，须重新核准",
            (_, None) => "尚无验证回件，请核对原核准和本机受信清单",
            (Some(a), Some(r))
                if complete(a, r)
                    && material(tx, j).is_ok_and(|(c, v)| c == r.candidate && v == r.review) =>
            {
                ready = true;
                "验证通过，签收时复核提交和工具"
            }
            (_, Some(r)) if r.status == "failed" => r.error.as_deref().unwrap_or("保护测试未通过"),
            _ => LOST,
        };
        let step = run
            .filter(|r| r.status == "running")
            .and_then(|r| runner::current(r.id, &r.plan));
        rows.push(json!({"job":j.id,"step":step,"approval":j.validation,"ready":ready,"pending":pending,"reason":reason}));
    }
    Ok(json!(rows))
}

pub(in crate::bootstrap) fn accept(
    tx: &dyn Tx,
    j: &Job,
    site: Site<'_>,
    accepting: bool,
) -> Result<(), Error> {
    let store = Store::load(tx)?;
    let Some(a) = store.latest(j.id) else {
        return if j.validation.is_none() {
            Ok(())
        } else {
            Err(Error::MissingEvidence)
        };
    };
    if a.ticket
        .is_some_and(|id| store.run(id).is_ok_and(Run::pending))
    {
        return Err(Error::Pending);
    }
    if !accepting {
        return Ok(());
    }
    let office = Office::get(tx)?;
    if office.paused || !office.issue.is_empty() {
        return Err(Error::Stopped);
    }
    let r = store.run(a.ticket.ok_or(Error::MissingEvidence)?)?;
    let (candidate, review) = material(tx, j)?;
    if !a.matches(j)
        || !a.live(now())
        || !complete(a, r)
        || r.candidate != candidate
        || r.review != review
        || r.run != j.run
    {
        return Err(Error::MissingEvidence);
    }
    let trust = site.trust().map_err(|_| Error::MissingEvidence)?;
    if !trust.permits(a)
        || !original_inputs(a, r, &trust.manifest)
        || trust.verify().is_err()
        || proposal::check(tx, &office, j, Some(&trust), Some(r.id)).is_err()
        || !a.live(now())
    {
        return Err(Error::MissingEvidence);
    }
    Ok(())
}

struct Launch {
    manifest: Manifest,
    ticket: Ticket,
}

fn reserve(tx: &mut dyn Tx, site: Site<'_>) -> Result<Option<Launch>, Error> {
    let mut store = Store::load(tx)?;
    if store.approvals.is_empty() || store.runs.iter().any(Run::pending) {
        return Ok(None);
    }
    let mut s = Office::get(tx)?;
    if s.paused || !s.issue.is_empty() {
        return Ok(None);
    }
    for a in &mut store.approvals {
        if a.ticket.is_some() || !a.live(now()) {
            continue;
        }
        let Some(j) = s.items.iter().find(|j| j.id == a.job) else {
            continue;
        };
        if j.state != "acceptance"
            || j.plan.held
            || j.plan.cancelled
            || !a.matches(j)
            || workflow::admit(tx, &s, j).is_err()
        {
            continue;
        }
        let Ok((candidate, review)) = material(tx, j) else {
            continue;
        };
        if a.candidate.as_ref().is_some_and(|c| c != &candidate) {
            continue;
        }
        let Ok(trust) = site.trust() else {
            continue;
        };
        if !trust.permits(a) {
            continue;
        }
        let time = now();
        if !a.live(time) {
            continue;
        }
        let id = store.runs.len() as u64 + 1;
        if !proposal::observe(tx, &s, j, &trust, id)? {
            continue;
        }
        let ticket = Ticket {
            id,
            job: j.id,
            attempt: j.attempt,
            run: j.run,
            candidate: candidate.clone(),
            plan: a.plan.clone(),
            timeout_secs: a.timeout_secs.min(a.until - time),
        };
        a.ticket = Some(id);
        a.run = Some(j.run);
        a.candidate = Some(candidate.clone());
        store.runs.push(Run {
            id,
            job: j.id,
            group: j.group,
            attempt: j.attempt,
            run: j.run,
            approval: a.approval,
            candidate,
            review,
            plan: a.plan.clone(),
            commit: a.commit.clone(),
            tree: a.tree.clone(),
            runner: a.runner.clone(),
            host: a.host.clone(),
            status: "running".into(),
            trusted: false,
            started: time,
            ended: None,
            interrupted: None,
            steps: vec![],
            reclaimed: false,
            unchanged: false,
            error: None,
        });
        s.log(format!(
            "#{} · 验证 {id} · 原操作 {} · 核准 {}",
            ticket.job, ticket.run, a.approval
        ));
        store.save(tx)?;
        s.put(tx)?;
        return Ok(Some(Launch {
            ticket,
            manifest: trust.manifest,
        }));
    }
    Ok(None)
}

fn diagnostic(raw: &str) -> (Option<String>, String) {
    let (kind, reason) = raw.split_once(" · ").unwrap_or(("", ""));
    let step = match kind {
        "scope" => "提交与工作区核对",
        "format" => "格式检查",
        "test" => "Rust 测试",
        "clippy" => "Clippy 检查",
        "build" => "程序构建",
        "gui" => "浏览器检查",
        "diff" => "差异检查",
        "boundary" => "工作区边界核对",
        "cleanup" => "临时目录回收",
        _ => return (None, "验证异常，未能定位失败步骤".into()),
    };
    let message = match reason {
        _ if kind == "cleanup" && reason.starts_with("未能回收本次临时目录 · ") => {
            "受保护的临时目录未回收，保留原验证号并核对占用与归属"
        }
        "临时资产归属已变化，保留现场" => "临时资产归属已变化，保留现场",
        "受信工具或隔离路径不匹配"
        | "核对已批准的提交、仓库边界与原始文件"
        | "固定验证工具未返回有效记录"
        | "达到隔离验证的总时限"
        | "未找到实际执行的 Rust 测试"
        | "缺少 S7.9 的实际测试结果"
        | "隔离目录出现未预计的文件差异"
        | "原始工作树或提交发生变化"
        | "浏览器验证缺少证据"
        | "格式检查未通过"
        | "Rust 编译或测试环境故障"
        | "Clippy 未通过"
        | "受测程序构建失败"
        | "未能回收本次临时目录"
        | "临时目录仍然存在" => reason,
        _ => "未取得有效的步骤结果",
    };
    (Some(kind.into()), format!("{step} · {message}"))
}

fn settle(tx: &mut dyn Tx, site: Site<'_>, result: Option<Outcome>) -> Result<(), Error> {
    let mut store = Store::load(tx)?;
    let Some(idx) = store.runs.iter().position(|r| r.status == "running") else {
        return Ok(());
    };
    let mut s = Office::get(tx)?;
    let a = store.approval(store.runs[idx].approval)?.clone();
    let r = &mut store.runs[idx];
    let time = now();
    let trust = site.trust();
    let active = a.live(time)
        && trust.as_ref().is_ok_and(|t| t.permits(&a))
        && s.items.iter().find(|j| j.id == r.job).is_some_and(|j| {
            a.matches(j)
                && proposal::check(tx, &s, j, trust.as_ref().ok(), Some(r.id)).is_ok()
                && material(tx, j)
                    .is_ok_and(|(candidate, review)| candidate == r.candidate && review == r.review)
        });
    let label = if let Some(outcome) = result.filter(|v| v.ticket == r.id) {
        r.steps = outcome.steps;
        r.unchanged = outcome.unchanged;
        r.reclaimed = outcome.reclaimed;
        r.ended = Some(time);
        r.status = "failed".into();
        if let Some(error) = outcome.error.as_deref() {
            let (step, reason) = diagnostic(error);
            r.interrupted = step;
            r.error = Some(reason);
        } else if !active {
            r.error = Some("验证期间核准到期、撤回或原件已变化".into());
        } else if r.unchanged
            && r.reclaimed
            && r.valid_steps()
            && trust
                .as_ref()
                .is_ok_and(|t| original_inputs(&a, r, &t.manifest))
            && time >= r.started
            && outcome.passed == r.steps.iter().all(|s| s.passed)
        {
            r.trusted = true;
            if outcome.passed {
                r.status = "passed".into();
            }
        } else {
            r.error = Some("步骤不全、边界异常或回收未确认".into());
        }
        if r.status == "passed" && !complete(&a, r) {
            return Err(Error::MissingEvidence);
        }
        if r.status == "passed" {
            "通过"
        } else {
            "未通过"
        }
    } else {
        r.status = "uncertain".into();
        r.error = Some("原运行未结，保留票据并停止新验证".into());
        "未决"
    };
    s.log(format!("#{} · 验证 {} · {label}", r.job, r.id));
    store.save(tx)?;
    s.put(tx)
}

#[cfg(test)]
#[test]
fn diagnostics_never_publish_untrusted_text() {
    assert_eq!(
        diagnostic("gui · private material"),
        (
            Some("gui".into()),
            "浏览器检查 · 未取得有效的步骤结果".into()
        )
    );
    assert!(
        diagnostic("build · 达到隔离验证的总时限")
            .1
            .contains("时限")
    );
    assert!(diagnostic("bad/path · tool").0.is_none());
    assert_eq!(
        diagnostic("cleanup · 未能回收本次临时目录 · private · 系统错误 5").1,
        "临时目录回收 · 受保护的临时目录未回收，保留原验证号并核对占用与归属"
    );
}

#[derive(Default)]
pub(in crate::bootstrap) struct Queue {
    active: Option<JoinHandle<Outcome>>,
}
impl Queue {
    pub(in crate::bootstrap) fn advance(
        &mut self,
        site: Site<'_>,
        db: &SqliteLedger,
        delay: Option<Duration>,
    ) -> R<Option<Duration>> {
        if self.active.as_ref().is_none_or(JoinHandle::is_finished) {
            let result = self.active.take().and_then(|t| t.join().ok());
            db.transact(|tx| settle(tx, site, result)).map_err(err)?;
            let launch = db.transact(|tx| reserve(tx, site)).map_err(err)?;
            if let Some(Launch { manifest, ticket }) = launch {
                self.active = Some(
                    std::thread::Builder::new()
                        .name("fixed-validation".into())
                        .spawn(move || runner::run(&manifest.root, &manifest, &ticket))
                        .map_err(err)?,
                );
            }
        }
        let tick = Duration::from_millis(500);
        Ok(if self.active.is_some() {
            Some(delay.map_or(tick, |d| d.min(tick)))
        } else {
            delay
        })
    }
}
