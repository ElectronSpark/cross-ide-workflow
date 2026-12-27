use super::*;
use trust::Trust;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Read {
    Catalog {},
    Preview {
        job: u64,
        profile: String,
        timeout_secs: u64,
        until: u64,
    },
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Authorize {
        job: u64,
        profile: String,
        timeout_secs: u64,
        until: u64,
        preview: String,
        reason: String,
    },
    Revoke {
        approval: u64,
        reason: String,
    },
}

pub(in crate::bootstrap) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Change,
    }
    team::filter::strict(bytes)?;
    serde_json::from_slice::<Envelope>(bytes)
        .map(|_| ())
        .map_err(|_| "验证请求含未知字段或类型无效".into())
}

// Verify the sealed blobs and the matching independent operation. Neither
// candidate text nor a client-supplied digest substitutes for this check.
pub(super) fn material(tx: &dyn Tx, j: &Job) -> Result<(String, String), Error> {
    let binding = j.binding.ok_or(Error::MissingEvidence)?;
    if j.state != "acceptance"
        || j.phase != "review"
        || j.author.is_empty()
        || j.reviewer.is_empty()
        || j.author.eq_ignore_ascii_case(&j.reviewer)
        || j.run == 0
        || j.attempt == 0
        || !j
            .review
            .split_once('\n')
            .is_some_and(|(pass, note)| pass.trim() == "PASS" && !note.trim().is_empty())
        || !command_center::order_audit_ok(tx)?
    {
        return Err(Error::MissingEvidence);
    }
    let candidate = binding
        .digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let raw = tx
        .get("objects", &candidate)?
        .ok_or(Error::MissingEvidence)?;
    let (header, text) = std::str::from_utf8(&raw)
        .ok()
        .and_then(|t| t.split_once('\n'))
        .ok_or(Error::MissingEvidence)?;
    let work = header
        .strip_prefix(&format!("office/{}/", j.id))
        .and_then(|s| s.strip_suffix("/candidate"))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0 && n < j.run)
        .ok_or(Error::MissingEvidence)?;
    let note = format!("office/{}/{}/review\n{}", j.id, j.run, j.review);
    let review = digest(note.as_bytes());
    if text != j.candidate
        || text.trim().is_empty()
        || digest(&raw) != candidate
        || tx.get("objects", &review)?.as_deref() != Some(note.as_bytes())
    {
        return Err(Error::MissingEvidence);
    }
    let records = command_center::recovery_operations(tx)?;
    for (run, phase, body) in [(work, "work", &j.candidate), (j.run, "review", &j.review)] {
        let mut evidence = records.iter().filter(|r| {
            r["job"] == j.id
                && r["group"] == j.group
                && r["attempt"] == j.attempt
                && r["run"] == run
                && r["phase"] == phase
                && matches!(r["event"].as_str(), Some("reserved" | "receipt"))
        });
        if !evidence.next().is_some_and(|r| r["event"] == "reserved")
            || !evidence.next().is_some_and(|r| {
                r["event"] == "receipt"
                    && r["facts"]["valid"] == true
                    && r["facts"]["digest"] == digest(body.as_bytes())
                    && (phase != "review" || r["facts"]["binding"] == json!(binding))
            })
            || evidence.next().is_some()
        {
            return Err(Error::MissingEvidence);
        }
    }
    Ok((candidate, review))
}

struct Check<'a> {
    job: u64,
    profile: &'a str,
    timeout_secs: u64,
    until: u64,
}
impl Store {
    fn preview(&self, tx: &dyn Tx, s: &Office, trust: &Trust, c: Check<'_>, time: u64) -> R<Value> {
        let Check {
            job,
            profile,
            timeout_secs,
            until,
        } = c;
        if profile != PROFILE || !(1..=7200).contains(&timeout_secs) {
            return Err("仅允许固定验证套件和 1 到 7200 秒预算".into());
        }
        let j = s.items.iter().find(|j| j.id == job).ok_or("原单不存在")?;
        let mut issues = Vec::new();
        if proposal::check(tx, s, j, Some(trust), None).is_err() {
            issues.push("动态计划尚未冻结或引用、模板核准、受信来源已失效");
        }
        if s.paused || !s.issue.is_empty() || j.plan.cancelled || j.plan.held {
            issues.push("停令、故障、挂起或取消尚未解除");
        }
        if until <= time {
            issues.push("请核对授权期限");
        }
        let waiting = j.state == "queued" && j.phase == "work" && j.run == 0 && j.attempt == 0;
        let attempt = if waiting { 1 } else { j.attempt };
        let (run, candidate) = if j.state == "acceptance" {
            if let Ok((candidate, _)) = material(tx, j) {
                (Some(j.run), Some(candidate))
            } else {
                issues.push(LOST);
                (None, None)
            }
        } else {
            if !waiting {
                issues.push("只可核准未启动的制作或已独验的待签收单");
            }
            (None, None)
        };
        if j.validation != self.latest(job).map(|a| a.approval) {
            issues.push(LOST);
        }
        let scope = scope(j)?;
        let plan = trust.plan(&scope, attempt, timeout_secs)?;
        if let Some(a) = self.latest(job) {
            if let Some(id) = a.ticket {
                let r = self.run(id).map_err(err)?;
                if r.pending() {
                    issues.push("已有在途或未决验证，不能重复启动");
                }
                if r.trusted
                    && r.run == j.run
                    && r.commit == trust.manifest.commit
                    && r.tree == trust.manifest.tree
                    && r.runner == trust.manifest.runner
                    && r.host == trust.host
                    && a.live(time)
                {
                    issues.push("同一候选和提交已有验证原件，请核对原号");
                }
            } else if a.live(time) {
                issues.push("已有未使用核准，须沿原号办理或先撤销");
            }
        }
        let preview = hash((
            s.revision,
            &scope,
            &plan,
            run,
            &candidate,
            until,
            j.validation,
        ))?;
        let mut data = trust.public();
        data["job"] = json!(job);
        data["group"] = json!(j.group);
        data["attempt"] = json!(attempt);
        data["run"] = json!(run);
        data["candidate"] = json!(candidate);
        data["scope"] = json!(scope);
        data["plan"] = json!(plan);
        data["timeout_secs"] = json!(timeout_secs);
        data["parallel"] = json!(1);
        data["until"] = json!(until);
        data["preview"] = json!(preview);
        data["ok"] = json!(issues.is_empty());
        data["issues"] = json!(issues);
        Ok(data)
    }
    fn change(&mut self, tx: &dyn Tx, s: &mut Office, site: Site<'_>, cmd: Change) -> R<Value> {
        let time = now();
        let reason = match &cmd {
            Change::Authorize { reason, .. } | Change::Revoke { reason, .. } => reason,
        };
        if reason.trim().is_empty() || reason.chars().count() > 300 {
            return Err("请输入 1 至 300 字的依据".into());
        }
        match cmd {
            Change::Authorize {
                job,
                profile,
                timeout_secs,
                until,
                preview,
                reason,
            } => {
                let trust = site.trust()?;
                let data = self.preview(
                    tx,
                    s,
                    &trust,
                    Check {
                        job,
                        profile: &profile,
                        timeout_secs,
                        until,
                    },
                    time,
                )?;
                if data["ok"] != true
                    || data["preview"] != preview
                    || !command_center::order_audit_ok(tx).map_err(err)?
                {
                    return Err("预演已过期、审批审计不一致或仍有待核事项".into());
                }
                trust.verify()?;
                let at = now();
                if until <= at {
                    return Err("授权已过期".into());
                }
                let j = s.items.iter_mut().find(|j| j.id == job).ok_or(LOST)?;
                let approval = self.approvals.len() as u64 + 1;
                let m = trust.manifest;
                self.approvals.push(Approval {
                    approval,
                    job,
                    group: j.group,
                    attempt: data["attempt"].as_u64().ok_or(LOST)?,
                    run: data["run"].as_u64(),
                    candidate: data["candidate"].as_str().map(String::from),
                    profile,
                    scope: scope(j)?,
                    plan: data["plan"].as_str().ok_or(LOST)?.into(),
                    commit: m.commit,
                    tree: m.tree,
                    runner: m.runner,
                    host: trust.host,
                    steps: m.steps,
                    timeout_secs,
                    parallel: 1,
                    at,
                    until,
                    reason,
                    revoked: false,
                    revocation: None,
                    ticket: None,
                });
                j.validation = Some(approval);
                Ok(json!({"approval":approval,"job":job,"plan":data["plan"]}))
            }
            Change::Revoke { approval, reason } => {
                let a = self.approval(approval).map_err(err)?;
                if a.revoked
                    || a.at > time
                    || !s.items.iter().any(|j| {
                        j.id == a.job && j.validation == Some(approval) && j.state != "done"
                    })
                {
                    return Err("核准已撤回、非当前原号或已签收".into());
                }
                let a = &mut self.approvals[approval as usize - 1];
                a.revoked = true;
                a.revocation = Some(json!({"at":time,"reason":reason}));
                Ok(json!({"approval":approval,"revoked":true}))
            }
        }
    }
}

pub(in crate::bootstrap) fn query(
    tx: &dyn Tx,
    site: Site<'_>,
    bytes: &[u8],
) -> Result<R<Value>, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Envelope {
        area: String,
        body: Read,
    }
    if let Err(reason) = team::filter::strict(bytes) {
        return Ok(Err(reason));
    }
    let Ok(e) = serde_json::from_slice::<Envelope>(bytes) else {
        return Ok(Err("验证查询格式无效".into()));
    };
    if e.area != "validation_query" {
        return Ok(Err("请求类型无效".into()));
    }
    let s = Office::get(tx)?;
    let store = Store::load(tx)?;
    let trust = site.trust();
    Ok(match e.body {
        Read::Preview {
            job,
            profile,
            timeout_secs,
            until,
        } => trust.and_then(|t| {
            store.preview(
                tx,
                &s,
                &t,
                Check {
                    job,
                    profile: &profile,
                    timeout_secs,
                    until,
                },
                now(),
            )
        }),
        Read::Catalog {} => {
            let time = now();
            let approvals = store
                .approvals
                .iter()
                .map(|a| {
                    let mut data = json!(a);
                    data["active"] = json!(
                        a.live(time)
                            && trust.as_ref().is_ok_and(|t| t.permits(a))
                            && s.items.iter().any(|j| j.id == a.job
                                && j.validation == Some(a.approval)
                                && j.state != "done"
                                && scope(j).as_ref() == Ok(&a.scope))
                    );
                    data
                })
                .collect::<Vec<_>>();
            let runs = verification_records(tx, 0)?;
            let public = trust
                .map(|t| t.public())
                .unwrap_or_else(|_| json!({"ready":false,"profile":PROFILE,"steps":STEPS}));
            Ok(json!({"revision":s.revision,"trust":public,"approvals":approvals,"runs":runs}))
        }
    })
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    s: &mut Office,
    site: Site<'_>,
    body: &Value,
) -> Result<R<Value>, Error> {
    let Ok(cmd) = serde_json::from_value::<Change>(body.clone()) else {
        return Ok(Err("验证申请格式无效".into()));
    };
    let mut store = Store::load(tx)?;
    let reply = store.change(tx, s, site, cmd);
    if reply.is_ok() {
        store.save(tx)?;
    }
    Ok(reply)
}
