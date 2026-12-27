//! A frozen supplement to a trusted, fixed suite. All checks consult local
//! evidence. No text or operation from a retrieved Note enters the runner.
use super::*;
use team::retrieval;
use trust::Trust;

mod evidence;
pub(in crate::bootstrap) use evidence::admission;
pub(super) use evidence::{check, observe};
#[cfg(test)]
mod tests;

const KEY: &str = "proposals";
const HEAD: &str = "proposal_tip";
const INVALID: &str = "追加核对计划、引用或授权已失效，请按原号核查";
const CHECKS: [&str; 3] = ["identity", "approval", "receipt"];

fn freeze_cost(
    steps: &[(String, u64)],
    allowed: &[String],
    required: &[String],
    budget: u64,
) -> Option<u64> {
    if steps.is_empty() || required.is_empty() {
        return None;
    }

    let mut total = 0u64;
    for (name, cost) in steps {
        if name.is_empty() || name.trim() != name || !allowed.contains(name) {
            return None;
        }
        total = total.checked_add(*cost)?;
        if total > budget {
            return None;
        }
    }

    if !required
        .iter()
        .all(|check| steps.iter().any(|(name, _)| name == check))
    {
        return None;
    }

    Some(total)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Plan {
    proposal: u64,
    job: u64,
    group: u64,
    base: Value,
    suite: Value,
    trust: String,
    refs: Vec<Value>,
    budget: u64,
    checks: Vec<String>,
    at: u64,
    until: u64,
    reason: String,
    digest: String,
    observations: Vec<Value>,
}
impl Plan {
    fn stamp(&self) -> R<String> {
        hash((
            "proposal-v1",
            self.proposal,
            self.job,
            self.group,
            &self.base,
            &self.suite,
            &self.trust,
            &self.refs,
            self.budget,
            &self.checks,
            self.at,
            self.until,
            &self.reason,
        ))
    }
    fn matching(&self, j: &Job) -> bool {
        j.id == self.job
            && j.group == self.group
            && j.proposal
                .as_ref()
                .is_some_and(|(id, stamp)| *id == self.proposal && *stamp == self.digest)
    }
    fn verify(&self, tx: &dyn Tx, s: &Office, j: &Job, t: Option<&Trust>) -> R<()> {
        let at = now();
        if !self.matching(j)
            || at < self.at
            || at >= self.until
            || self.stamp()? != self.digest
            || workflow::dynamic(tx, j)?.as_ref() != Some(&self.base)
            || t.is_some_and(|t| hash(t).as_ref() != Ok(&self.trust) || t.public() != self.suite)
            || cost(&self.checks, &available(&self.refs), self.budget).is_none()
        {
            return Err(INVALID.into());
        }
        for r in &self.refs {
            let key = (
                r["id"].as_u64().ok_or(INVALID)?,
                r["revision"].as_u64().ok_or(INVALID)?,
                r["digest"].as_str().ok_or(INVALID)?,
            );
            let current = retrieval::resolve(tx, s, j.id, 1, "validation", key).map_err(err)??;
            if current != *r {
                return Err(INVALID.into());
            }
        }
        Ok(())
    }
}
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Book {
    plans: Vec<Plan>,
}

impl Book {
    fn load(tx: &dyn Tx) -> Result<Self, Error> {
        let tip = tx.get("office", HEAD)?;
        let Some(raw) = tx.get("office", KEY)? else {
            return if tip.is_none() {
                Ok(Self::default())
            } else {
                Err(Error::InvalidData)
            };
        };
        if tip.as_deref() != Some(&Sha256::digest(&raw)[..]) {
            return Err(Error::InvalidData);
        }
        let book: Self = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
        if book.plans.iter().enumerate().any(|(i, p)| {
            p.proposal != i as u64 + 1
                || p.stamp().as_ref() != Ok(&p.digest)
                || p.job == 0
                || p.until <= p.at
        }) {
            return Err(Error::InvalidData);
        }
        Ok(book)
    }
    fn save(&self, tx: &mut dyn Tx) -> Result<(), Error> {
        let raw = serde_json::to_vec(self).map_err(|_| Error::InvalidData)?;
        tx.put("office", HEAD, Sha256::digest(&raw).to_vec())?;
        tx.put("office", KEY, raw)
    }
    fn latest(&self, job: u64) -> Option<&Plan> {
        self.plans.iter().rev().find(|p| p.job == job)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Query {
    Catalog {},
    Preview {
        job: u64,
        checks: Option<Vec<String>>,
        budget: u64,
    },
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    Freeze {
        job: u64,
        checks: Vec<String>,
        budget: u64,
        preview: String,
        until: u64,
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
        .map_err(|_| "追加核对只接受原单、检查项、预算及批准依据".into())
}

fn allows(r: &Value, check: &str) -> bool {
    r["allowed"]
        .as_array()
        .is_some_and(|a| a.iter().any(|k| k == check))
}
fn available(refs: &[Value]) -> Vec<String> {
    CHECKS
        .into_iter()
        .filter(|&k| refs.iter().any(|r| allows(r, k)))
        .map(String::from)
        .collect()
}
fn cost(checks: &[String], available: &[String], budget: u64) -> Option<u64> {
    if budget > 3
        || checks.len() > 3
        || (checks.is_empty() && !available.is_empty())
        || checks.iter().enumerate().any(|(i, c)| {
            checks[..i].contains(c) || !CHECKS.contains(&c.as_str()) || !available.contains(c)
        })
    {
        return None;
    }
    // The required nine steps carry zero extra cost and can never be
    // supplied, renamed or deleted by the caller.
    let required = STEPS.map(String::from);
    let mut allowed = required.to_vec();
    allowed.extend(available.iter().cloned());
    let steps = required
        .iter()
        .cloned()
        .map(|s| (s, 0))
        .chain(checks.iter().cloned().map(|s| (s, 1)))
        .collect::<Vec<_>>();
    freeze_cost(&steps, &allowed, &required, budget)
}
fn describe(p: &Plan) -> Value {
    let nodes = p
        .checks
        .iter()
        .map(|k| {
            json!({"id":format!("extra/{k}"),"kind":k,"cost":1,
        "after":[p.base["review"]],"before":["scope"],"scope":"original_receipts_only"})
        })
        .collect::<Vec<_>>();
    json!({"proposal":p.proposal,"job":p.job,"group":p.group,"instance":p.base["instance"],"id":p.base["id"],
        "version":p.base["version"],"workflow":p.base["workflow"],"node":p.base["node"],"approval":p.base["approval"],
        "commit":p.suite["commit"],"tree":p.suite["tree"],"runner":p.suite["runner"],"host":p.suite["host"],
        "checks":p.checks,"mode":if p.checks.is_empty(){"fixed"}else{"extra"},"fixed":STEPS,
        "nodes":nodes,"budget":p.budget,"cost":p.checks.len(),"diff":{"added":nodes,"removed":[],"replaced":[]},
        "at":p.at,"until":p.until,"digest":p.digest,"observations":p.observations})
}

struct Selection {
    job: u64,
    budget: u64,
    checks: Option<Vec<String>>,
}
impl Book {
    fn preview(&self, tx: &dyn Tx, s: &Office, t: &Trust, request: Selection) -> R<(Plan, Value)> {
        let Selection {
            job,
            budget,
            checks,
        } = request;
        let j = s.items.iter().find(|j| j.id == job).ok_or("原单不存在")?;
        let base = workflow::dynamic(tx, j)?.ok_or("请先核准并绑定有动态建议节点的工作流")?;
        let mut issues = vec![];
        if s.paused
            || !s.issue.is_empty()
            || j.plan.cancelled
            || j.plan.held
            || !((j.state == "queued" && j.attempt == 0 && j.run == 0) || j.state == "acceptance")
            || !command_center::order_audit_ok(tx).map_err(err)?
        {
            issues.push("停令、审计、在途或原单状态不允许冻结");
        }
        let previous = self.latest(job);
        if previous.is_some_and(|p| !p.matching(j)) || (previous.is_none() && j.proposal.is_some())
        {
            issues.push(INVALID);
        }
        let store = Store::load(tx).map_err(err)?;
        if let Some(a) = store.latest(job)
            && (a.live(now())
                || a.ticket
                    .is_some_and(|id| store.run(id).is_ok_and(Run::pending)))
        {
            issues.push("原验证批准有效或在途，不能替换计划");
        }
        let mut refs = match retrieval::suggest(tx, s, job, 1, "validation").map_err(err)? {
            Ok(rows) => rows,
            Err(_) => {
                issues.push("原单需要的引用已失效，请核对授权或污染记录");
                vec![]
            }
        };
        for r in &mut refs {
            if let Some(o) = r.as_object_mut() {
                o.remove("score");
            }
        }
        let offered = available(&refs);
        let selected = checks.unwrap_or_else(|| offered.clone());
        if cost(&selected, &offered, budget).is_none() {
            issues.push("检查项未获准、重复、缺失或超出预算");
        }
        if selected.is_empty() && previous.is_some_and(|p| !p.checks.is_empty()) {
            issues.push("已有冻结的追加核对，不能降为固定套件");
        }
        refs.retain(|r| selected.iter().any(|k| allows(r, k)));
        let plan = Plan {
            proposal: self.plans.len() as u64 + 1,
            job,
            group: j.group,
            base,
            suite: t.public(),
            trust: hash(t)?,
            refs,
            budget,
            checks: selected,
            at: 0,
            until: 0,
            reason: String::new(),
            digest: String::new(),
            observations: vec![],
        };
        if previous.is_some_and(|p| {
            p.base == plan.base
                && p.trust == plan.trust
                && p.refs == plan.refs
                && p.checks == plan.checks
                && p.budget == plan.budget
                && now() < p.until
        }) {
            issues.push("相同计划已冻结，请沿原号核对");
        }
        let mut data = describe(&plan);
        data["available"] = json!(offered);
        data["refs"] = json!(plan.refs);
        data["issues"] = json!(issues);
        data["ok"] = json!(issues.is_empty());
        data["preview"] = json!(hash(("preview", s.revision, plan.stamp()?))?);
        Ok((plan, data))
    }
    fn catalog(&self, tx: &dyn Tx, s: &Office, t: Option<&Trust>) -> Value {
        let rows = self
            .plans
            .iter()
            .map(|p| {
                let mut data = describe(p);
                let j = s.items.iter().find(|j| j.id == p.job);
                let current = j.is_some_and(|j| p.matching(j))
                    && self.latest(p.job).is_some_and(|r| r.proposal == p.proposal);
                let valid =
                    current && t.is_some() && j.is_some_and(|j| p.verify(tx, s, j, t).is_ok());
                let done = j.is_some_and(|j| j.state == "done");
                let status = if !current {
                    "superseded"
                } else if done {
                    "done"
                } else if valid {
                    "active"
                } else {
                    "blocked"
                };
                data["active"] = json!(valid && !done);
                data["status"] = json!(status);
                data["refs"] = if valid { json!(p.refs) } else { json!([]) };
                data["issues"] = if current && !valid {
                    json!([INVALID])
                } else {
                    json!([])
                };
                data["reason"] = if valid {
                    json!(p.reason)
                } else {
                    json!("原版本保留，失效材料已隐藏")
                };
                data
            })
            .collect::<Vec<_>>();
        json!({"revision":s.revision,"plans":rows})
    }
}

pub(in crate::bootstrap) fn query(
    tx: &dyn Tx,
    site: Site<'_>,
    bytes: &[u8],
) -> Result<R<Value>, Error> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Call {
        area: String,
        body: Query,
    }
    if let Err(e) = team::filter::strict(bytes) {
        return Ok(Err(e));
    }
    let Ok(call) = serde_json::from_slice::<Call>(bytes) else {
        return Ok(Err("提案查询字段无效".into()));
    };
    if call.area != "proposal_query" {
        return Ok(Err("查询区域不符".into()));
    }
    let book = Book::load(tx)?;
    let s = Office::get(tx)?;
    let trust = site.trust();
    Ok(match call.body {
        Query::Catalog {} => Ok(book.catalog(tx, &s, trust.as_ref().ok())),
        Query::Preview {
            job,
            budget,
            checks,
        } => trust.and_then(|t| {
            book.preview(
                tx,
                &s,
                &t,
                Selection {
                    job,
                    budget,
                    checks,
                },
            )
            .map(|(_, v)| v)
        }),
    })
}

pub(in crate::bootstrap) fn apply(
    tx: &mut dyn Tx,
    s: &mut Office,
    site: Site<'_>,
    body: &Value,
) -> Result<R<Value>, Error> {
    let Ok(Change::Freeze {
        job,
        checks,
        budget,
        preview,
        until,
        reason,
    }) = serde_json::from_value(body.clone())
    else {
        return Ok(Err("提案格式无效".into()));
    };
    let mut book = Book::load(tx)?;
    let trust = match site.trust() {
        Ok(t) => t,
        Err(e) => return Ok(Err(e)),
    };
    let request = Selection {
        job,
        budget,
        checks: Some(checks),
    };
    let (mut p, data) = match book.preview(tx, s, &trust, request) {
        Ok(v) => v,
        Err(e) => return Ok(Err(e)),
    };
    if data["ok"] != true
        || data["preview"] != preview
        || until <= now()
        || reason.trim().is_empty()
        || reason.chars().count() > 300
    {
        return Ok(Err("预演不符或核准依据已失效，请重新核对".into()));
    }
    p.at = now();
    p.until = until;
    p.reason = reason;
    p.digest = p.stamp().map_err(|_| Error::InvalidData)?;
    let j = s
        .items
        .iter_mut()
        .find(|j| j.id == job)
        .ok_or(Error::UnknownTask)?;
    j.proposal = Some((p.proposal, p.digest.clone()));
    let result = json!({"job":job,"proposal":p.proposal,"digest":p.digest,"mode":data["mode"]});
    book.plans.push(p);
    book.save(tx)?;
    Ok(Ok(result))
}
