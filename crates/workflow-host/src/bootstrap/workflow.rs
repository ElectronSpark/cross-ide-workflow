//! Published definitions and task bindings. This layer never issues a seat,
//! edits a channel grant or replaces the identity checks on the original job.
use super::*;
use std::collections::BTreeMap;
use workflow_application::workflow::{
    self as domain, Facts, Issue, ResolvedPlan, WorkflowDefinition,
};

mod change;
mod gates;
#[cfg(test)]
mod tests;
mod view;
pub(super) use change::{apply, check_call};
pub(super) use gates::{Gates, admit, annotate};
pub(super) use view::query;

// Resolve the actual frozen path. Layout position and the current template
// default do not determine whether an instance has an extra validation gate.
pub(super) fn dynamic(tx: &dyn Tx, j: &Job) -> R<Option<Value>> {
    let Some(w) = &j.workflow else {
        return Ok(None);
    };
    let store = Store::load(tx).map_err(err)?;
    if !gates::linked(&store, j, w) {
        return Err(MISSING.into());
    }
    let i = store.instance(w.instance)?;
    let v = store.revision(w.id, w.version)?;
    let Some(node) = v
        .definition
        .nodes
        .iter()
        .find(|n| n.kind == "dynamic" && i.plan.nodes.contains(&n.id))
    else {
        return Ok(None);
    };
    let ops = command_center::recovery_operations(tx).map_err(err)?;
    if let Some(reason) = gates::blocked(&store, j, &ops, now()) {
        return Err(reason.into());
    }
    let a = store.approval(w.approval)?;
    Ok(Some(
        json!({"instance":w.instance,"id":w.id,"version":w.version,"workflow":w.digest,
         "approval":w.approval,"input":i.input,"node":node.id,"review":i.plan.stages["review"],"until":a.until}),
    ))
}

const KEY: &str = "workflows";
const TIP: &str = "workflows_tip";
const MISSING: &str = "工作流版本或原件不一致，请保留记录并核对";

fn instance_version(frozen: Option<u64>, default: u64, available: &[u64]) -> Option<u64> {
    let version = frozen.unwrap_or(default);
    if version == 0 {
        return None;
    }
    (available.iter().filter(|&&v| v == version).count() == 1).then_some(version)
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Binding {
    pub(super) instance: u64,
    pub(super) id: u64,
    version: u64,
    digest: String,
    approval: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Revision {
    version: u64,
    digest: String,
    definition: WorkflowDefinition,
    at: u64,
    reason: String,
    preview: String,
    diff: Value,
    affected: Value,
    withdrawn: bool,
    withdrawal: Option<Value>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Template {
    id: u64,
    name: String,
    latest: u64,
    versions: Vec<Revision>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval {
    approval: u64,
    job: u64,
    id: u64,
    version: u64,
    digest: String,
    binding: String,
    prior: Option<Binding>,
    at: u64,
    until: u64,
    reason: String,
    revoked: bool,
    revocation: Option<Value>,
    instance: Option<u64>,
}

impl Approval {
    fn live(&self, at: u64) -> bool {
        !self.revoked && self.revocation.is_none() && self.at <= at && at < self.until
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Instance {
    instance: u64,
    job: u64,
    id: u64,
    version: u64,
    digest: String,
    input: String,
    plan: ResolvedPlan,
    facts: Facts,
    approvals: Vec<u64>,
    at: u64,
}

#[derive(Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Store {
    templates: Vec<Template>,
    approvals: Vec<Approval>,
    instances: Vec<Instance>,
}

fn hash<T: Serialize>(data: T) -> R<String> {
    let bytes = serde_json::to_vec(&(PROJECT, "workflow-v1", data)).map_err(err)?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

fn input(j: &Job) -> R<String> {
    hash((
        j.id,
        j.group,
        &j.origin,
        &j.title,
        &j.detail,
        &j.plan.brief,
        j.split,
    ))
}

fn facts(j: &Job) -> Facts {
    BTreeMap::from([
        ("requires_review".into(), true),
        ("split".into(), j.split),
        ("has_brief".into(), !j.plan.brief.trim().is_empty()),
        ("has_scope".into(), !j.origin.trim().is_empty()),
    ])
}

fn issue(code: &str, message: &str) -> Issue {
    Issue {
        code: code.into(),
        node: None,
        message: message.into(),
    }
}

fn at<T>(rows: &[T], id: u64) -> Option<&T> {
    rows.get(usize::try_from(id.checked_sub(1)?).ok()?)
}

impl Store {
    fn template(&self, id: u64) -> R<&Template> {
        at(&self.templates, id)
            .filter(|t| t.id == id)
            .ok_or_else(|| MISSING.into())
    }
    fn revision(&self, id: u64, version: u64) -> R<&Revision> {
        let t = self.template(id)?;
        let available = t.versions.iter().map(|v| v.version).collect::<Vec<_>>();
        let version = instance_version(Some(version), t.latest, &available).ok_or(MISSING)?;
        let v = at(&t.versions, version)
            .filter(|v| v.version == version)
            .ok_or(MISSING)?;
        if hash((id, version, &v.definition))? != v.digest {
            return Err(MISSING.into());
        }
        Ok(v)
    }
    fn instance(&self, n: u64) -> R<&Instance> {
        at(&self.instances, n)
            .filter(|r| r.instance == n)
            .ok_or_else(|| MISSING.into())
    }
    fn approval(&self, n: u64) -> R<&Approval> {
        at(&self.approvals, n)
            .filter(|a| a.approval == n)
            .ok_or_else(|| MISSING.into())
    }
    fn load(tx: &dyn Tx) -> Result<Self, Error> {
        let tip = tx.get("office", TIP)?;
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
        serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)
    }
    fn save(&self, tx: &mut dyn Tx) -> Result<(), Error> {
        let raw = serde_json::to_vec(self).map_err(|_| Error::InvalidData)?;
        tx.put("office", TIP, Sha256::digest(&raw).to_vec())?;
        tx.put("office", KEY, raw)
    }
}
