//! A read projection of ledger evidence, never part of the resource document.
//! In-flight returns use the reservation's original identity even after revocation.
use super::*;

pub(super) fn stage(j: &Job) -> &str {
    if matches!(j.state.as_str(), "acceptance" | "done") {
        "accept"
    } else {
        &j.phase
    }
}

pub(super) fn linked(store: &Store, j: &Job, w: &Binding) -> bool {
    let (Ok(i), Ok(a), Ok(v)) = (
        store.instance(w.instance),
        store.approval(w.approval),
        store.revision(w.id, w.version),
    ) else {
        return false;
    };
    i.job == j.id
        && i.id == w.id
        && i.version == w.version
        && i.digest == w.digest
        && i.approvals.last() == Some(&w.approval)
        && a.job == j.id
        && a.id == w.id
        && a.version == w.version
        && a.digest == w.digest
        && a.instance == Some(i.instance)
        && v.digest == w.digest
        && store
            .instances
            .iter()
            .rev()
            .find(|r| r.job == j.id)
            .is_some_and(|r| r.instance == w.instance)
}

fn evidence(i: &Instance, j: &Job, ops: &[Value]) -> bool {
    let required = match stage(j) {
        "work" => 0,
        "check" => 1,
        "review" => 2,
        "accept" => 3,
        _ => return false,
    };
    let mut prior = 0;
    for phase in ["work", "check", "review"].into_iter().take(required) {
        let mut reserved = None;
        let mut receipt = None;
        for op in ops.iter().filter(|op| {
            op["job"] == j.id
                && op["group"] == j.group
                && op["attempt"] == j.attempt
                && op["phase"] == phase
        }) {
            let proof = &op["facts"]["workflow"];
            if proof["instance"] != i.instance
                || proof["id"] != i.id
                || proof["version"] != i.version
                || proof["digest"] != i.digest
                || proof["input"] != i.input
                || proof["node"] != i.plan.stages[phase]
                || !proof["approval"]
                    .as_u64()
                    .is_some_and(|a| i.approvals.contains(&a))
            {
                return false;
            }
            let Some(run) = op["run"].as_u64().filter(|&r| r > prior) else {
                return false;
            };
            match op["event"].as_str() {
                Some("reserved") => {
                    reserved = Some((run, &proof["approval"]));
                    receipt = None;
                }
                Some("receipt") if reserved == Some((run, &proof["approval"])) => {
                    receipt = (op["facts"]["valid"] == true).then_some(run);
                    reserved = None;
                }
                Some("receipt") => return false,
                _ => {}
            }
        }
        let Some(run) = receipt else {
            return false;
        };
        prior = run;
    }
    stage(j) != "accept" || prior == j.run
}

pub(super) fn blocked(store: &Store, j: &Job, ops: &[Value], time: u64) -> Option<&'static str> {
    let Some(w) = &j.workflow else {
        return store
            .instances
            .iter()
            .any(|i| i.job == j.id)
            .then_some(MISSING);
    };
    if !linked(store, j, w) {
        return Some(MISSING);
    }
    let (Ok(i), Ok(a), Ok(v)) = (
        store.instance(w.instance),
        store.approval(w.approval),
        store.revision(w.id, w.version),
    ) else {
        return Some(MISSING);
    };
    if !a.live(time) {
        return Some("工作流核准已失效，请核对原版本后重新核准");
    }
    if input(j).as_ref() != Ok(&i.input)
        || i.facts != facts(j)
        || domain::resolve(&v.definition, &i.facts).as_ref() != Ok(&i.plan)
    {
        return Some("工作流原单输入或冻结节点已变化");
    }
    if stage(j) == "work"
        && !matches!(j.state.as_str(), "running" | "uncertain")
        && j.attempt > u64::from(i.plan.retry_limit)
    {
        return Some("工作流退修已达上限，须核查原件");
    }
    if !evidence(i, j, ops) {
        return Some("工作流缺少原操作或节点回件依据");
    }
    None
}

#[derive(Default)]
pub(in crate::bootstrap) struct Gates {
    proposals: std::collections::BTreeSet<u64>,
    store: Store,
    operations: Vec<Value>,
    damaged: bool,
}

impl Gates {
    pub(in crate::bootstrap) fn load(tx: &dyn Tx) -> Result<Self, Error> {
        let store = match Store::load(tx) {
            Ok(store) => store,
            Err(Error::InvalidData) => {
                return Ok(Self {
                    damaged: true,
                    ..Self::default()
                });
            }
            Err(e) => return Err(e),
        };
        if store.instances.is_empty() {
            return Ok(Self::default());
        }
        let damaged = !command_center::order_audit_ok(tx)?;
        let operations = command_center::recovery_operations(tx)?;
        let mut proposals = std::collections::BTreeSet::new();
        if store.templates.iter().any(|t| {
            t.versions
                .iter()
                .any(|v| v.definition.nodes.iter().any(|n| n.kind == "dynamic"))
        }) {
            let office = Office::get(tx)?;
            for j in &office.items {
                if matches!(j.state.as_str(), "queued" | "acceptance")
                    && !validation::proposal::admission(tx, &office, j)
                {
                    proposals.insert(j.id);
                }
            }
        }
        Ok(Self {
            proposals,
            store,
            operations,
            damaged,
        })
    }
    pub(in crate::bootstrap) fn reason(&self, j: &Job, time: u64) -> Option<&'static str> {
        if self.proposals.contains(&j.id) {
            return Some("核对动态计划、有效引用和本次验证批准");
        }
        if self.damaged && j.workflow.is_some() {
            return Some(MISSING);
        }
        blocked(&self.store, j, &self.operations, time)
    }
}

pub(in crate::bootstrap) fn admit(tx: &dyn Tx, s: &Office, j: &Job) -> Result<(), Error> {
    if Gates::load(tx)?.reason(j, now()).is_some() || (j.workflow.is_some() && s.paused) {
        return Err(Error::MissingEvidence);
    }
    Ok(())
}

pub(in crate::bootstrap) fn annotate(
    tx: &dyn Tx,
    j: &Job,
    event: &str,
    facts: &mut Value,
) -> Result<(), Error> {
    let Some(w) = &j.workflow else { return Ok(()) };
    let mut proof = json!(w);
    let stage = if event == "accepted" {
        "accept"
    } else {
        j.phase.as_str()
    };
    // Settlement is still allowed after a withdrawal or while evidence is
    // unavailable. In that case the missing proof cannot unlock another stage.
    if let Ok(store) = Store::load(tx)
        && linked(&store, j, w)
    {
        let instance = store.instance(w.instance).map_err(|_| Error::InvalidData)?;
        proof["input"] = json!(instance.input);
        proof["node"] = json!(instance.plan.stages.get(stage));
    }
    if proof["node"].is_null() && matches!(event, "reserved" | "accepted") {
        return Err(Error::MissingEvidence);
    }
    facts["workflow"] = proof;
    Ok(())
}
