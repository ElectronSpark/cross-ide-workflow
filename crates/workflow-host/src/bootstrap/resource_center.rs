//! Resource declarations. Real execution still requires the bound gateway and its seat.
use super::*;
mod actions;
mod admission;
pub(super) mod models;
pub(super) use admission::{ready, release, reserve};
mod discovery;
mod maintenance;
mod migration;
pub(super) use maintenance::{assigned, withdraw_reviewer};
pub(in crate::bootstrap) use maintenance::{repair_assignments, watch_projection, watch_scope};
pub(super) use migration::preflight;
mod fair;
mod grants;
mod graph;
pub(super) use graph::check_scope;
mod needs;
mod panel;
mod recovery;
pub(super) use recovery::can_replace;
mod wakeup;
use std::collections::{BTreeMap, BTreeSet};
pub(super) use wakeup::{delay, drain, position, select};

pub(super) fn order_ok(tx: &dyn Tx, s: &Office, groups: &[u64]) -> Result<bool, Error> {
    let c = Center::load(tx)?;
    if c.leases.iter().any(|l| l.state == "held") {
        return Ok(false);
    }
    let rank: BTreeMap<_, _> = groups.iter().enumerate().map(|(i, g)| (*g, i)).collect();
    Ok(s.items.iter().filter(|j| j.state != "done").all(|j| {
        c.predecessors(s, j.id).into_iter().all(|id| {
            s.items.iter().find(|p| p.id == id).is_some_and(|p| {
                if p.group == j.group {
                    p.id < j.id
                } else {
                    rank.contains_key(&p.group) && rank.get(&p.group) < rank.get(&j.group)
                }
            })
        })
    }))
}

fn valid_pool(name: &str) -> bool {
    let bytes = name.as_bytes();
    (1..=48).contains(&bytes.len())
        && bytes.first().is_some_and(u8::is_ascii_lowercase)
        && !bytes.ends_with(b"-")
        && bytes
            .iter()
            .all(|&b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !name.contains("--")
}

const KEY: &str = "resource_center";
pub(super) const REPAIR_DELEGATION_VERSION_KEY: &str = "repair_delegation_version";
const SEAT: &str = "office-codex";

#[derive(Serialize, Deserialize, Clone)]
struct Pool {
    name: String,
    aliases: Vec<String>,
    mode: String,
    capacity: u64,
    unit: String,
    online: bool,
    generation: u64,
    until: u64,
    evidence: String,
}
impl Pool {
    fn ready(&self, at: u64) -> bool {
        self.online && (self.mode == "logical" || self.until > at)
    }
}
#[derive(Serialize, Deserialize, Default)]
#[serde(default)]
struct Center {
    #[serde(skip)]
    workflow: workflow::Gates,
    #[serde(skip)]
    overlap: Option<(u64, u64, u64)>,
    #[serde(skip)]
    sprint: sprint::Gates,
    models: models::Settings,
    pools: BTreeMap<String, Pool>,
    events: Vec<Value>,
    cursor: Value,
    proposals: Vec<discovery::Proposal>,
    incidents: Vec<maintenance::Incident>,
    links: BTreeMap<u64, Vec<u64>>,
    priority: BTreeMap<u64, u8>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    priority_receipts: BTreeMap<u64, usize>,
    clocks: BTreeMap<u64, fair::Clock>,
    sequence: u64,
    resumes: BTreeMap<String, (u64, u64)>,
    leases: Vec<admission::Lease>,
    grants: Vec<grants::Grant>,
    contracts: Vec<needs::Contract>,
    #[serde(flatten)]
    extra: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    ModelLayer(models::Edit),
    Discover {
        name: String,
        capacity: u64,
        unit: String,
        revision: u64,
        evidence: String,
    },
    Adopt {
        id: u64,
        reason: String,
    },
    Fault {
        pool: String,
        generation: u64,
        cause: String,
        evidence: String,
    },
    Repair {
        id: u64,
        verifier: u64,
        evidence: String,
    },
    DelegateRepair {
        id: u64,
        worker: u64,
        verifier: u64,
        evidence: String,
    },
    WithdrawRepair {
        id: u64,
        grant: u64,
        evidence: String,
    },
    SubmitRepair {
        id: u64,
        grant: u64,
        evidence: String,
    },
    VerifyRepair {
        id: u64,
        ticket: u64,
        passed: bool,
        evidence: String,
    },
    Rank {
        job: u64,
        priority: u8,
        urgent: bool,
        until: Option<u64>,
        reason: String,
    },
    Depend {
        job: u64,
        after: Vec<u64>,
        reason: String,
    },
    Renew {
        run: u64,
        fences: Vec<u64>,
        until: u64,
    },
    ResumeAt {
        pool: String,
        generation: u64,
        at: u64,
        reason: String,
    },
    Require {
        job: u64,
        phase: String,
        version: u64,
        needs: Vec<needs::Need>,
    },
    Grant {
        scope: grants::Scope,
    },
    GrantNeed {
        job: u64,
        key: String,
        pool: String,
        until: u64,
        evidence: String,
    },
    Revoke {
        id: u64,
        reason: String,
    },
    Register {
        name: String,
        #[serde(default)]
        aliases: Vec<String>,
        mode: String,
        capacity: u64,
        unit: String,
        online: bool,
        #[serde(default)]
        until: u64,
        evidence: String,
    },
    Status {
        pool: String,
        generation: u64,
        online: bool,
        capacity: u64,
        #[serde(default)]
        until: u64,
        evidence: String,
    },
}

pub(super) fn check_call(raw: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Change,
    }
    serde_json::from_slice::<Envelope>(raw)
        .map(|_| ())
        .map_err(|_| "资源字段重复、缺失或无效".into())
}

fn evidence(value: &str) -> R<&str> {
    let v = value.trim();
    if v.is_empty() || v.chars().count() > 200 || v.contains('\0') {
        return Err("请给出不含凭据的简要依据，最多 200 字".into());
    }
    Ok(v)
}

fn validate(pool: &Pool, pilot: bool) -> R<()> {
    evidence(&pool.evidence)?;
    if !valid_pool(&pool.unit) || !(1..=1_000_000).contains(&pool.capacity) {
        return Err("池容量或单位无效".into());
    }
    match pool.mode.as_str() {
        "logical" if pool.until == 0 => Ok(()),
        "observed" | "controlled"
            if pilot && (!pool.online || (pool.until > now() && pool.until <= now() + 86400)) =>
        {
            Ok(())
        }
        _ => Err("正式工程仅启用逻辑池，观测及实控回执限有时效的隔离模拟".into()),
    }
}

impl Center {
    fn load(tx: &dyn Tx) -> Result<Self, Error> {
        let mut center: Self = tx
            .get("office", KEY)?
            .map(|data| serde_json::from_slice(&data).map_err(|_| Error::InvalidData))
            .transpose()
            .map(Option::unwrap_or_default)?;
        let version = tx.get("office", "priority_version")?;
        if !matches!(
            (version.as_deref(), center.priority_receipts.is_empty()),
            (None, true) | (Some(b"1"), false)
        ) || !center.ranks_consistent()
        {
            return Err(Error::InvalidData);
        }
        center.workflow = workflow::Gates::load(tx)?;
        center.sprint = sprint::gates(tx)?;
        center.overlap = validation::overlap_ticket(tx)?;
        Ok(center)
    }
    fn save(&self, tx: &mut dyn Tx) -> Result<(), Error> {
        tx.put(
            "office",
            KEY,
            serde_json::to_vec(self).map_err(|_| Error::InvalidData)?,
        )
    }
    fn pool(&self, name: &str) -> Option<&Pool> {
        self.pools.get(name).or_else(|| {
            self.pools
                .values()
                .find(|p| p.aliases.iter().any(|a| a == name))
        })
    }
    fn register(&mut self, p: Pool, pilot: bool) -> R<Value> {
        let mut unique = BTreeSet::new();
        if p.aliases.len() > 16
            || std::iter::once(&p.name)
                .chain(&p.aliases)
                .any(|v| !valid_pool(v) || v == SEAT || self.pool(v).is_some() || !unique.insert(v))
        {
            return Err("池名或别名不规范、重复或占用了保留名称".into());
        }
        validate(&p, pilot)?;
        let name = p.name.clone();
        self.pools.insert(name.clone(), p);
        Ok(json!({"pool":name,"generation":1}))
    }
    fn edit(&mut self, change: Change, s: &Office, pilot: bool, epoch: &str) -> R<Value> {
        match change {
            Change::Discover {
                name,
                capacity,
                unit,
                revision,
                evidence,
            } => self.discover(name, capacity, unit, revision, evidence),
            Change::Adopt { id, reason } => self.adopt(id, reason),
            Change::Fault {
                pool,
                generation,
                cause,
                evidence,
            } => self.fault(s, epoch, pool, generation, cause, evidence),
            Change::ModelLayer(_)
            | Change::Repair { .. }
            | Change::DelegateRepair { .. }
            | Change::WithdrawRepair { .. }
            | Change::SubmitRepair { .. }
            | Change::VerifyRepair { .. } => Err("限本轮指派的独立复验岗位".into()),
            Change::Rank {
                job,
                priority,
                urgent,
                until,
                reason,
            } => self.rank(s, job, priority, urgent, until, reason),
            Change::Depend { job, after, reason } => self.depend(s, job, after, reason, epoch),
            Change::Renew { run, fences, until } => self.renew(s, epoch, run, fences, until),
            Change::ResumeAt {
                pool,
                generation,
                at,
                reason,
            } => self.resume_at(pool, generation, at, reason),
            Change::Require {
                job,
                phase,
                version,
                needs,
            } => self.require(s, job, phase, version, needs),
            Change::Grant { scope } => self.grant(s, scope, epoch),
            Change::GrantNeed {
                job,
                key,
                pool,
                until,
                evidence,
            } => self.grant_need(s, epoch, job, (&key, &pool), until, evidence),
            Change::Revoke { id, reason } => self.revoke(id, reason),
            Change::Register {
                name,
                aliases,
                mode,
                capacity,
                unit,
                online,
                until,
                evidence,
            } => self.register(
                Pool {
                    name,
                    aliases,
                    mode,
                    capacity,
                    unit,
                    online,
                    until,
                    evidence,
                    generation: 1,
                },
                pilot,
            ),
            Change::Status {
                pool,
                generation,
                online,
                capacity,
                until,
                evidence,
            } => {
                if self.faulty(&pool) {
                    return Err("须完成全部独立复验".into());
                }
                self.resumes.remove(&pool);
                let held = self.held(&pool);
                let p = self.pools.get_mut(&pool).ok_or("请用规范池名")?;
                if generation != p.generation {
                    return Err("资源代次已变，请复核".into());
                }
                if capacity != p.capacity && held > 0 {
                    return Err("占用未结，禁止改量".into());
                }
                if capacity != p.capacity {
                    p.generation = p.generation.checked_add(1).ok_or("代次耗尽")?
                }
                p.online = online;
                p.capacity = capacity;
                p.until = until;
                p.evidence = evidence;
                validate(p, pilot)?;
                Ok(json!({"pool":pool,"generation":p.generation}))
            }
        }
    }
    fn event(&mut self, op: &str, detail: &Value) {
        let id = self.events.len() + 1;
        self.events
            .push(json!({"id":id,"time":now(),"op":op,"detail":detail}));
    }
    fn project(&self, s: &Office, epoch: &str, audit_ok: bool) -> Value {
        let at = now();
        let pools: Vec<_> = self.pools.values().map(|p| self.usage(p, at)).collect();
        let (mut queue, totals) = self.panel(s, epoch, at);
        let actions = self.actions(s, epoch, at, audit_ok);
        actions::align(&mut queue, &actions);
        let head = queue
            .iter()
            .find(|row| row["selected"] == true)
            .and_then(|row| row["group"].as_u64());
        let gate = s.native.view(epoch, s.paused, head);
        json!({"schema":1,"project":PROJECT,"seat":{"name":SEAT,"capacity":1,"pending":gate["pending"]},
          "actions":actions,
          "incidents":self.incidents,"proposals":self.proposals,"queue":queue,"totals":totals,"cycle":self.cycle(s),"consumed":self.cursor["event"],"resumes":self.resumes,"recovery":self.recovery(s,epoch,at),"leases":self.leases,"budget":{"remaining":gate["remaining"],"used":gate["used"],"until":gate["until"]},"pools":pools,"dependencies":self.dependencies(s,epoch,at),"grants":self.grant_rows(epoch,at),"events":self.events,"version":self.events.len()})
    }
}

pub(super) fn view(tx: &dyn Tx, s: &Office, epoch: &str) -> Result<Value, Error> {
    let c = Center::load(tx)?;
    let audit_ok = c.contracts.is_empty() || command_center::order_audit_ok(tx)?;
    let mut view = c.project(s, epoch, audit_ok);
    view["models"] = c.models.view(tx, s)?;
    Ok(view)
}

pub(super) fn apply(
    tx: &mut dyn Tx,
    s: &Office,
    b: &Value,
    pilot: bool,
    epoch: &str,
    actor: u64,
) -> Result<R<Value>, Error> {
    let mut c = Center::load(tx)?;
    let change = serde_json::from_value(b.clone()).map_err(|_| Error::InvalidData)?;
    let result = match change {
        Change::ModelLayer(e) if actor == 1 => c.models.update(tx, s, epoch, e),
        change @ (Change::DelegateRepair { .. }
        | Change::WithdrawRepair { .. }
        | Change::SubmitRepair { .. }) => {
            c.apply_repair_delegation(tx, s, change, pilot, actor, epoch)?
        }
        Change::Repair {
            id,
            verifier,
            evidence,
        } if actor == 1 => {
            let reviewer = team::reviewer(tx, verifier, epoch)?;
            let ticket = s.revision.checked_add(1).ok_or(Error::SequenceExhausted)?;
            c.repair(id, ticket, evidence, &reviewer, epoch)
        }
        Change::VerifyRepair {
            id,
            ticket,
            passed,
            evidence,
        } if actor != 1 => {
            if passed && (!pilot || !s.items.is_empty()) && c.has_repair_delegation(id) {
                Err("委派修复仅可在无工单的隔离演练中复验通过".into())
            } else {
                c.verify(
                    id,
                    ticket,
                    passed,
                    evidence,
                    &team::reviewer(tx, actor, epoch)?,
                    epoch,
                )
            }
        }
        Change::GrantNeed { .. } if !command_center::order_audit_ok(tx)? => {
            Err("审批审计不一致，请先核对原件".into())
        }
        change if actor == 1 => c.edit(change, s, pilot, epoch),
        _ => Err("仅限指定岗位".into()),
    };
    if let Ok(detail) = &result
        && detail["unchanged"] != true
    {
        if b["op"] == "model_layer" {
            tx.put("office", "model_schema", b"1".to_vec())?;
        }
        if b["op"] == "rank" {
            tx.put("office", "priority_version", b"1".to_vec())?;
        }
        if b["op"] == "delegate_repair"
            && tx.get("office", REPAIR_DELEGATION_VERSION_KEY)?.is_none()
        {
            tx.put("office", REPAIR_DELEGATION_VERSION_KEY, b"1".to_vec())?;
        }
        c.event(b["op"].as_str().ok_or(Error::InvalidData)?, detail);
        c.save(tx)?;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn canonical_identities() {
        for v in ["", "x-", "x--a", "a/b", "A", "x.a", "1", "あ"] {
            assert!(!valid_pool(v));
        }
        assert!(valid_pool("ci-slot-1"));
        assert!(valid_pool(&"x".repeat(48)));
        assert!(!valid_pool(&"x".repeat(49)));
        assert!(check_call(br#"{"body":{"op":"status","pool":"a","generation":1,"capacity":1,"capacity":2,"online":true,"evidence":"check"}}"#).is_err())
    }
}
