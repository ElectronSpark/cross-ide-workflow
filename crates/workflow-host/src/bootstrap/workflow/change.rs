use super::*;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Publish {
        id: u64,
        base: u64,
        definition: WorkflowDefinition,
        preview: String,
        reason: String,
        facts: Option<Facts>,
    },
    Approve {
        job: u64,
        id: u64,
        version: u64,
        digest: String,
        binding: String,
        until: u64,
        reason: String,
    },
    Bind {
        job: u64,
        id: u64,
        version: u64,
        digest: String,
        approval: u64,
    },
    Revoke {
        approval: u64,
        reason: String,
    },
    Withdraw {
        id: u64,
        version: u64,
        digest: String,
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
        .map_err(|_| "工作流请求字段无效".into())
}

fn note(reason: &str) -> R<()> {
    if reason.trim().is_empty() || reason.chars().count() > 300 {
        Err("请输入 1 至 300 字的办理依据".into())
    } else {
        Ok(())
    }
}

impl Store {
    fn change(&mut self, s: &mut Office, epoch: &str, change: Change, time: u64) -> R<Value> {
        if (s.paused || !s.issue.is_empty())
            && !matches!(change, Change::Revoke { .. } | Change::Withdraw { .. })
        {
            return Err("请先核对停令及宿主故障".into());
        }
        match change {
            Change::Publish {
                id,
                base,
                definition,
                preview,
                reason,
                facts,
            } => {
                note(&reason)?;
                let check = view::preview(self, s, id, base, &definition, facts.as_ref())?;
                if check["ok"] != true || check["preview"] != preview {
                    return Err("预演过期、依据发生变化或仍有校验问题".into());
                }
                let version = base.checked_add(1).ok_or(MISSING)?;
                let id = if id == 0 {
                    self.templates.len() as u64 + 1
                } else {
                    id
                };
                let digest = hash((id, version, &definition))?;
                let name = definition.name.clone();
                let revision = Revision {
                    version,
                    digest: digest.clone(),
                    definition,
                    at: time,
                    reason,
                    preview,
                    diff: check["diff"].clone(),
                    affected: check["affected"].clone(),
                    withdrawn: false,
                    withdrawal: None,
                };
                if base == 0 {
                    self.templates.push(Template {
                        id,
                        name,
                        latest: version,
                        versions: vec![revision],
                    });
                } else {
                    let t = &mut self.templates[id as usize - 1];
                    if t.versions.len() as u64 != base {
                        return Err(MISSING.into());
                    }
                    t.name = name;
                    t.latest = version;
                    t.versions.push(revision);
                }
                Ok(json!({"id":id,"version":version,"digest":digest,"dispatched":false}))
            }
            Change::Approve {
                job,
                id,
                version,
                digest,
                binding,
                until,
                reason,
            } => {
                note(&reason)?;
                let check = view::binding(self, s, epoch, job, id, version)?;
                if check["ok"] != true
                    || check["digest"] != digest
                    || check["binding"] != binding
                    || until <= time
                {
                    return Err("原单、版本、期限或预演不符，请重新核对".into());
                }
                let j = s.items.iter().find(|j| j.id == job).ok_or(MISSING)?;
                if self
                    .approvals
                    .iter()
                    .any(|a| a.live(time) && a.binding == binding && a.instance.is_none())
                {
                    return Err("已有相同核准，按原号绑定或撤销".into());
                }
                if let Some(w) = &j.workflow
                    && w.id == id
                    && w.version == version
                    && self.instance(w.instance)?.input == check["input"]
                    && self.approval(w.approval)?.live(time)
                {
                    return Err("原版本核准仍有效".into());
                }
                let approval = self.approvals.len() as u64 + 1;
                self.approvals.push(Approval {
                    approval,
                    job,
                    id,
                    version,
                    digest,
                    binding,
                    prior: j.workflow.clone(),
                    at: time,
                    until,
                    reason,
                    revoked: false,
                    revocation: None,
                    instance: None,
                });
                Ok(
                    json!({"approval":approval,"job":job,"id":id,"version":version,"dispatched":false}),
                )
            }
            Change::Bind {
                job,
                id,
                version,
                digest,
                approval,
            } => {
                let check = view::binding(self, s, epoch, job, id, version)?;
                let a = self.approval(approval)?;
                let j = s.items.iter_mut().find(|j| j.id == job).ok_or(MISSING)?;
                if check["ok"] != true
                    || check["digest"] != digest
                    || check["binding"] != a.binding
                    || (a.job, a.id, a.version) != (job, id, version)
                    || a.digest != digest
                    || a.prior != j.workflow
                    || !a.live(time)
                    || a.instance.is_some()
                {
                    return Err("核准已失效、已使用或与当前原单不匹配".into());
                }
                let input = input(j)?;
                let plan =
                    serde_json::from_value::<ResolvedPlan>(check["plan"].clone()).map_err(err)?;
                let existing = j
                    .workflow
                    .as_ref()
                    .and_then(|w| self.instance(w.instance).ok())
                    .filter(|i| {
                        i.id == id && i.version == version && i.input == input && i.plan == plan
                    })
                    .map(|i| i.instance);
                let instance = if let Some(n) = existing {
                    self.instances[n as usize - 1].approvals.push(approval);
                    n
                } else {
                    let instance = self.instances.len() as u64 + 1;
                    self.instances.push(Instance {
                        instance,
                        job,
                        id,
                        version,
                        digest: digest.clone(),
                        input,
                        plan,
                        facts: facts(j),
                        approvals: vec![approval],
                        at: time,
                    });
                    instance
                };
                self.approvals[approval as usize - 1].instance = Some(instance);
                j.workflow = Some(Binding {
                    instance,
                    id,
                    version,
                    digest: digest.clone(),
                    approval,
                });
                Ok(
                    json!({"instance":instance,"job":job,"id":id,"version":version,"digest":digest,
                          "approval":approval,"dispatched":false}),
                )
            }
            Change::Revoke { approval, reason } => {
                note(&reason)?;
                let a = self.approval(approval)?;
                if a.revoked || a.revocation.is_some() || a.at > time {
                    return Err("核准已撤回或时间不一致".into());
                }
                let a = &mut self.approvals[approval as usize - 1];
                a.revoked = true;
                a.revocation = Some(json!({"at":time,"reason":reason}));
                Ok(json!({"approval":approval,"revoked":true,"dispatched":false}))
            }
            Change::Withdraw {
                id,
                version,
                digest,
                reason,
            } => {
                note(&reason)?;
                let v = self.revision(id, version)?;
                if v.digest != digest || v.withdrawn || v.withdrawal.is_some() || v.at > time {
                    return Err("版本不符、已撤回或时间不一致".into());
                }
                let v = &mut self.templates[id as usize - 1].versions[version as usize - 1];
                v.withdrawn = true;
                v.withdrawal = Some(json!({"at":time,"reason":reason}));
                Ok(json!({"id":id,"version":version,"withdrawn":true,"dispatched":false}))
            }
        }
    }
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    s: &mut Office,
    epoch: &str,
    body: &Value,
) -> Result<R<Value>, Error> {
    let Ok(change) = serde_json::from_value::<Change>(body.clone()) else {
        return Ok(Err("工作流请求无效".into()));
    };
    if !command_center::order_audit_ok(tx)? {
        return Ok(Err(MISSING.into()));
    }
    let mut store = Store::load(tx)?;
    let result = store.change(s, epoch, change, now());
    if result.is_ok() {
        store.save(tx)?;
    }
    Ok(result)
}
