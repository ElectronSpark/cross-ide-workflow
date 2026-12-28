//! A bounded model resource is evaluated inside the existing single-seat reservation.
//! Configuration has no spending power. Only an exact, current approval can select a paid maker.
use super::*;
use workflow_application::model_policy::{
    self as policy, Complexity, Conditions, Effective, Layer, Pick, Preference, Role,
};

pub(in crate::bootstrap) const ROLE_POLICY_KEY: &str = "role_policy";
pub(in crate::bootstrap) const ROLE_POLICY_VERSION: u8 = 2;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Settings {
    pub version: u64,
    layers: BTreeMap<String, Layer>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::bootstrap) struct Grant {
    pub job: u64,
    pub version: u64,
    pub complexity: Complexity,
    pub paid_calls: u64,
    pub allow_failover: bool,
    pub allow_revision: bool,
    pub runtime_sha256: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::bootstrap) struct Approved {
    pub grant: Grant,
    pub effective: Effective,
    scope: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::bootstrap) role_bindings: Option<RoleBindings>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::bootstrap) struct RoleBindings {
    work_role: Role,
    make: Pick,
    check: Pick,
    review: Pick,
    revise: Option<Pick>,
    unavailable_maker: Option<Pick>,
}
fn scope(j: &Job, sprint: Option<u64>) -> Vec<String> {
    let mut keys = vec!["global:0".to_string(), "project:0".into()];
    if let Some(w) = &j.workflow {
        keys.push(format!("workflow:{}", w.id));
    }
    if let Some(id) = sprint {
        keys.push(format!("sprint:{id}"));
    }
    keys.push(format!("job:{}", j.id));
    keys
}
fn member(m: Option<&(&'static str, Option<u64>)>) -> Option<u64> {
    m.and_then(|(kind, id)| if *kind == "member" { *id } else { None })
}
impl Settings {
    fn resolve(&self, keys: &[String]) -> R<Effective> {
        let layers: Vec<_> = keys
            .iter()
            .filter_map(|k| self.layers.get(k).cloned())
            .collect();
        policy::resolve(&layers).map_err(str::to_owned)
    }
    pub(super) fn view(&self, tx: &dyn Tx, s: &Office) -> Result<Value, Error> {
        let members = sprint::membership(tx)?;
        let mut rows = Vec::new();
        for j in s.items.iter().filter(|j| j.state != "done") {
            let keys = scope(j, member(members.get(&j.id)));
            let eff = self.resolve(&keys);
            rows.push(json!({"job":j.id,"scope":keys,"effective":eff.as_ref().ok(),"error":eff.as_ref().err()}));
        }
        Ok(
            json!({"catalog":policy::catalog(),"version":self.version,"layers":self.layers,
            "jobs":rows,"grant":s.native.models,"seat":SEAT,"pending":s.native.pending(),
            "paid_budget":"account","paid_starts":s.native.deepseek_used,"account_balance":null,
            "account_status":if s.native.deepseek_exhaustion.is_some(){"exhausted"}else{"unknown"},
            "account_exhaustion":s.native.deepseek_exhaustion}),
        )
    }
    pub(super) fn update(&mut self, tx: &dyn Tx, s: &Office, epoch: &str, edit: Edit) -> R<Value> {
        let Edit {
            version,
            level,
            id,
            layer,
            reason,
        } = edit;
        evidence(&reason)?;
        if version != self.version || s.native.order_locked(epoch) || !s.issue.is_empty() {
            return Err("模型策略已变化或仍有授权、在途或故障".into());
        }
        layer.validate()?;
        let members = sprint::membership(tx).map_err(err)?;
        let relevant = |j: &Job| j.state != "done";
        let known = match level.as_str() {
            "global" | "project" => id == 0,
            "workflow" => {
                id > 0
                    && s.items
                        .iter()
                        .any(|j| relevant(j) && j.workflow.as_ref().is_some_and(|w| w.id == id))
            }
            "sprint" => {
                id > 0
                    && s.items
                        .iter()
                        .any(|j| relevant(j) && member(members.get(&j.id)) == Some(id))
            }
            "job" => s.items.iter().any(|j| relevant(j) && j.id == id),
            _ => false,
        };
        if !known {
            return Err("请选择本工程内存在且有未结工单的层级".into());
        }
        let key = format!("{level}:{id}");
        if layer == Layer::default() {
            self.layers.remove(&key);
        } else {
            self.layers.insert(key.clone(), layer.clone());
        }
        self.resolve(&["global:0".into(), "project:0".into()])?;
        for j in s.items.iter().filter(|j| relevant(j)) {
            self.resolve(&scope(j, member(members.get(&j.id))))?;
        }
        self.version = self.version.checked_add(1).ok_or("策略版本已用尽")?;
        Ok(json!({"version":self.version,"scope":key,"layer":layer,"reason":reason}))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Edit {
    version: u64,
    level: String,
    id: u64,
    layer: Layer,
    reason: String,
}
pub(in crate::bootstrap) fn applies(tx: &dyn Tx, s: &Office, groups: &[u64]) -> R<bool> {
    let settings = Center::load(tx).map_err(err)?.models;
    if settings.layers.is_empty() {
        return Ok(false);
    }
    let members = sprint::membership(tx).map_err(err)?;
    Ok(s.items
        .iter()
        .filter(|j| j.state != "done" && groups.contains(&j.group))
        .any(|j| {
            scope(j, member(members.get(&j.id)))
                .iter()
                .any(|k| settings.layers.contains_key(k))
        }))
}
// Existing multi-clause groups and interrupted reviews must be able to resume on
// an explicitly authorized Codex-only channel, without reviving a paid route.
pub(in crate::bootstrap) fn continuing(s: &Office, groups: &[u64]) -> bool {
    groups.iter().all(|g| {
        let mut jobs = s.items.iter().filter(|j| j.group == *g);
        jobs.next()
            .is_some_and(|j| j.attempt > 0 || j.run > 0 || j.task > 0 || jobs.next().is_some())
    })
}
fn role_context(tx: &dyn Tx, j: &Job) -> R<(Role, Complexity)> {
    let (design, complex) = crate::bootstrap::escalation::model_context(tx, j.id).map_err(err)?;
    let role = match (j.phase.as_str(), j.attempt) {
        ("work", _) if design => Role::Design,
        ("work", 0) => Role::Make,
        ("work", _) => Role::Revise,
        ("check", _) => Role::Check,
        ("review", _) => Role::Review,
        _ => return Err("未知派发阶段".into()),
    };
    let complexity = if complex
        || command_center::activated_complexity(tx, j.id).map_err(err)? == Some(Complexity::Complex)
    {
        Complexity::Complex
    } else {
        Complexity::Simple
    };
    Ok((role, complexity))
}

#[cfg(test)]
thread_local! {
    pub(in crate::bootstrap) static LEGACY_DECISIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    pub(in crate::bootstrap) static SPECIALIZED_DECISIONS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

pub(in crate::bootstrap) fn legacy(tx: &dyn Tx, s: &Office, j: &Job) -> R<Pick> {
    #[cfg(test)]
    LEGACY_DECISIONS.with(|count| count.set(count.get() + 1));
    if applies(tx, s, &[j.group])? && (s.native.dual.is_some() || !continuing(s, &[j.group])) {
        return Err("任务已进入受模型策略约束的范围，请重新核准".into());
    }
    let keys = scope(j, member(sprint::membership(tx).map_err(err)?.get(&j.id)));
    let mut profile = Center::load(tx).map_err(err)?.models.resolve(&keys)?;
    // A legacy channel never grants a higher tier or a new provider.
    profile.tier = "standard".into();
    let (role, complexity) = role_context(tx, j)?;
    let paid = s
        .native
        .dual
        .as_ref()
        .is_some_and(|route| route.job == j.id && j.phase == "work");
    if paid {
        if s.native.deepseek_exhaustion.is_some() {
            return Err(deepseek::ACCOUNT_EXHAUSTED.into());
        }
        if role != Role::Make || complexity != Complexity::Simple {
            return Err("原制作许可不覆盖当前设计或复杂任务".into());
        }
        profile.prefer = Preference::Deepseek;
    }
    policy::select(
        &profile,
        Conditions {
            role,
            complexity,
            paid_left: u64::from(paid),
            deepseek_ready: paid,
            codex_ready: true,
            allow_failover: false,
            uncertain: false,
        },
    )
    .map_err(str::to_owned)
}

pub(in crate::bootstrap) fn dual_roles(
    tx: &dyn Tx,
    s: &Office,
    route: &deepseek::Route,
) -> R<Value> {
    let j = s
        .items
        .iter()
        .find(|job| job.id == route.job)
        .ok_or("没有该目标")?;
    if !route.eligible(s) || role_context(tx, j)? != (Role::Make, Complexity::Simple) {
        return Err("原制作许可只覆盖普通新单，不覆盖设计或复杂任务".into());
    }
    let mut proposed = s.clone();
    proposed.native.dual = Some(route.clone());
    let work = legacy(tx, &proposed, j)?;
    // The same stored scope will be used for both explicit Astra stages.
    let mut case = j.clone();
    case.phase = "check".into();
    let check = legacy(tx, &proposed, &case)?;
    case.phase = "review".into();
    let review = legacy(tx, &proposed, &case)?;
    Ok(json!({"make":work,"check":check,"review":review}))
}
pub(in crate::bootstrap) fn freeze(
    tx: &dyn Tx,
    s: &Office,
    v: &Value,
    limit: &Value,
) -> R<Approved> {
    let grant: Grant = serde_json::from_value(v.clone()).map_err(|_| "模型许可字段无效")?;
    let c = Center::load(tx).map_err(err)?;
    let hash = &grant.runtime_sha256;
    let mut jobs = s.items.iter().filter(|j| j.group == grant.job);
    let j = jobs.next().ok_or("没有该目标")?;
    if grant.version != c.models.version
        || grant.paid_calls > 1
        || jobs.next().is_some()
        || j.id != grant.job
        || j.attempt != 0
        || j.run != 0
        || j.task != 0
        || j.state != "queued"
        || j.phase != "work"
        || j.plan.cancelled
        || j.plan.held
        || !j.reason.is_empty()
        || !j.candidate.is_empty()
        || limit.as_u64() != Some(if grant.allow_revision { 6 } else { 3 })
        || (grant.paid_calls == 1
            && (hash.len() != 64
                || !hash
                    .bytes()
                    .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))))
        || (grant.paid_calls == 0 && !hash.is_empty())
    {
        return Err("请核对新单、模型策略版本、额度及执行端指纹".into());
    }
    let scope = scope(j, member(sprint::membership(tx).map_err(err)?.get(&j.id)));
    let effective = c.models.resolve(&scope)?;
    if grant.paid_calls > effective.max_paid_calls
        || (grant.paid_calls > 0 && !effective.allow_deepseek)
    {
        return Err("上层策略未许可本次付费制作".into());
    }
    let (role, accepted_complexity) = role_context(tx, j)?;
    if (role == Role::Design || grant.complexity == Complexity::Complex) && grant.paid_calls != 0
        || (accepted_complexity == Complexity::Complex && grant.complexity != Complexity::Complex)
    {
        return Err("设计或复杂工单须核准 Astra，不可预留 DeepSeek 次数".into());
    }
    let mut a = Approved {
        grant,
        effective,
        scope,
        role_bindings: None,
    };
    a.role_bindings = Some(a.bind_roles(role)?);
    Ok(a)
}
impl Approved {
    fn pick(&self, role: Role, codex_ready: bool, deepseek_ready: bool) -> R<Pick> {
        policy::select(
            &self.effective,
            Conditions {
                role,
                complexity: self.grant.complexity,
                paid_left: if role == Role::Make {
                    self.grant.paid_calls
                } else {
                    0
                },
                deepseek_ready,
                codex_ready,
                allow_failover: self.grant.allow_failover,
                uncertain: false,
            },
        )
        .map_err(str::to_owned)
    }

    fn bind_roles(&self, work_role: Role) -> R<RoleBindings> {
        let make = self.pick(work_role, true, true)?;
        let can_fallback = make.executor == "deepseek-harness" && self.grant.allow_failover;
        let revise_role = if work_role == Role::Design {
            Role::Design
        } else {
            Role::Revise
        };
        Ok(RoleBindings {
            work_role,
            make,
            check: self.pick(Role::Check, true, true)?,
            review: self.pick(Role::Review, true, true)?,
            revise: self
                .grant
                .allow_revision
                .then(|| self.pick(revise_role, true, true))
                .transpose()?,
            unavailable_maker: can_fallback
                .then(|| self.pick(work_role, true, false))
                .transpose()?,
        })
    }
    pub(in crate::bootstrap) fn choose(
        &self,
        tx: &dyn Tx,
        s: &Office,
        j: &Job,
        cfg: &Config,
    ) -> R<Pick> {
        #[cfg(test)]
        SPECIALIZED_DECISIONS.with(|count| count.set(count.get() + 1));
        let c = Center::load(tx).map_err(err)?;
        let keys = scope(j, member(sprint::membership(tx).map_err(err)?.get(&j.id)));
        let bindings = self
            .role_bindings
            .as_ref()
            .ok_or("旧模型许可须重新审批后再派发")?;
        let (current_role, current_complexity) = role_context(tx, j)?;
        if self.grant.job != j.id
            || j.group != j.id
            || self.scope != keys
            || c.models.version != self.grant.version
            || c.models.resolve(&keys)? != self.effective
            || s.native.pending().is_some()
            || (current_complexity == Complexity::Complex
                && self.grant.complexity != Complexity::Complex)
            || (j.phase == "work"
                && (current_role == Role::Design) != (bindings.work_role == Role::Design))
            || self.bind_roles(bindings.work_role)? != *bindings
        {
            return Err("原模型策略或工单范围已变化，须重新授权".into());
        }
        let role = match (j.phase.as_str(), j.attempt) {
            ("work", 0) => Role::Make,
            ("work", 1) if self.grant.allow_revision && j.checks == 1 => Role::Revise,
            ("check", 1 | 2) => Role::Check,
            ("review", 1 | 2) => Role::Review,
            _ => return Err("模型许可不含该阶段".into()),
        };
        let offset = match role {
            Role::Make => 0,
            Role::Revise => 3,
            Role::Check => 3 * (j.attempt - 1) + 1,
            Role::Review => 3 * (j.attempt - 1) + 2,
            _ => return Err("模型许可不含该阶段".into()),
        };
        let total = if self.grant.allow_revision { 6 } else { 3 };
        if offset >= total || s.native.view("", false, None)["remaining"] != total - offset {
            return Err("模型预扣进度不匹配".into());
        }
        let codex = cfg.mode == "pilot"
            || (!cfg.codex_digest.is_empty()
                && fs::read(&cfg.codex)
                    .is_ok_and(|b| format!("{:x}", Sha256::digest(b)) == cfg.codex_digest));
        let role =
            if matches!(role, Role::Make | Role::Revise) && bindings.work_role == Role::Design {
                Role::Design
            } else {
                role
            };
        let first = self.pick(role, codex, true)?;
        if first.executor != "deepseek-harness" {
            return Ok(first);
        }
        if s.native.deepseek_exhaustion.is_some() {
            let mut pick = self
                .pick(role, codex, false)
                .map_err(|_| deepseek::ACCOUNT_EXHAUSTED.to_string())?;
            pick.reason = "DeepSeek 账户额度已用尽，按原授权使用 Codex，未发出付费请求".into();
            return Ok(pick);
        }
        let available = if cfg.mode == "pilot" {
            self.grant.runtime_sha256 == "a".repeat(64)
        } else {
            deepseek::runtime().is_ok_and(|(_, hash)| hash == self.grant.runtime_sha256)
        };
        let mut pick = self.pick(role, codex, available)?;
        if pick.fallback {
            pick.reason =
                "制作前 Harness 不可用或指纹不符，改用已授权 Codex，未发出付费请求".into();
        }
        Ok(pick)
    }
}
