//! A bounded model resource is evaluated inside the existing single-seat reservation.
//! Configuration has no spending power. Only an exact, current approval can select a paid maker.
use super::*;
use workflow_application::model_policy::{
    self as policy, Complexity, Conditions, Effective, Layer, Pick, Role,
};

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
            "paid_starts":s.native.deepseek_used,"account_balance":null}),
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
pub(in crate::bootstrap) fn legacy(tx: &dyn Tx, s: &Office, j: &Job) -> R<Option<Pick>> {
    if !applies(tx, s, &[j.group])? {
        return Ok(None);
    }
    if s.native.dual.is_some() || !continuing(s, &[j.group]) {
        return Err("任务已进入受模型策略约束的范围，请重新核准".into());
    }
    let keys = scope(j, member(sprint::membership(tx).map_err(err)?.get(&j.id)));
    let mut profile = Center::load(tx).map_err(err)?.models.resolve(&keys)?;
    // A legacy channel never grants a higher tier or a new provider.
    profile.tier = "standard".into();
    let mut pick = policy::select(
        &profile,
        Conditions {
            role: Role::Revise,
            complexity: Complexity::Complex,
            paid_left: 0,
            deepseek_ready: false,
            codex_ready: true,
            allow_failover: false,
            uncertain: false,
        },
    )?;
    pick.reason = "已有任务或多条款组按 Codex 标准档授权接续".into();
    Ok(Some(pick))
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
    let a = Approved {
        grant,
        effective,
        scope,
    };
    a.pick(Role::Make, true, true)?;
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
    pub(in crate::bootstrap) fn choose(
        &self,
        tx: &dyn Tx,
        s: &Office,
        j: &Job,
        cfg: &Config,
    ) -> R<Pick> {
        let c = Center::load(tx).map_err(err)?;
        let keys = scope(j, member(sprint::membership(tx).map_err(err)?.get(&j.id)));
        if self.grant.job != j.id
            || j.group != j.id
            || self.scope != keys
            || c.models.version != self.grant.version
            || c.models.resolve(&keys)? != self.effective
            || s.native.pending().is_some()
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
        };
        let total = if self.grant.allow_revision { 6 } else { 3 };
        if offset >= total || s.native.view("", false, None)["remaining"] != total - offset {
            return Err("模型预扣进度不匹配".into());
        }
        let codex = cfg.mode == "pilot"
            || (!cfg.codex_digest.is_empty()
                && fs::read(&cfg.codex)
                    .is_ok_and(|b| format!("{:x}", Sha256::digest(b)) == cfg.codex_digest));
        let first = self.pick(role, codex, true)?;
        if first.executor != "deepseek-harness" {
            return Ok(first);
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
