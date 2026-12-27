//! Versioned filter definitions. The durable object contains no result rows,
//! credentials or cursors. Every access rechecks the current principal.
use super::*;

mod policy;
mod read;
mod report;
#[cfg(test)]
mod tests;
mod write;

const KEY: &str = "saved_views";
pub(super) const TIP: &str = "saved_views_tip";
const UNAVAILABLE: &str = "视图不可用或版本已变，请刷新列表并重新查询";

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Principal {
    actor: u64,
    identity: u64,
    credential: u64,
}
impl Principal {
    fn current(tx: &dyn Tx, actor: u64, epoch: &str) -> Result<Option<Self>, Error> {
        if actor == 1 {
            return Ok(Some(Self {
                actor,
                identity: 1,
                credential: 1,
            }));
        }
        Ok(reviewer(tx, actor, epoch)?
            .binding()
            .map(|(actor, identity, credential)| Self {
                actor,
                identity,
                credential,
            }))
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    id: u64,
    version: u64,
    owner: u64,
    identity: u64,
    name: String,
    spec: Value,
    recipients: Vec<Principal>,
}

impl Saved {
    fn owns(&self, user: Principal) -> bool {
        self.owner == user.actor && self.identity == user.identity
    }

    fn visible(&self, user: Principal) -> bool {
        self.owns(user)
            || (self.owner == 1 && self.recipients.contains(&user) && policy::shareable(&self.spec))
    }
}

fn valid_name(name: &str) -> bool {
    name.trim() == name
        && (1..=60).contains(&name.chars().count())
        && !name.chars().any(char::is_control)
        && !report::private_marker(&json!(name))
}

fn validate_spec(spec: &Value) -> R<()> {
    if !spec.is_object()
        || spec.get("cursor").is_some()
        || spec.get("watermark").is_some()
        || report::private_marker(spec)
    {
        return Err("请使用不含游标、旧水位或敏感信息的筛选条件".into());
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Catalog {
    schema: u64,
    items: Vec<Saved>,
}

fn load_catalog(tx: &dyn Tx) -> Result<Vec<Saved>, Error> {
    let tip = tx.get("office", TIP)?;
    let Some(data) = tx.get("office", KEY)? else {
        if tip.is_some() {
            return Err(Error::InvalidData);
        }
        return Ok(Vec::new());
    };
    if tip.as_deref() != Some(&Sha256::digest(&data)[..]) {
        return Err(Error::InvalidData);
    }
    let catalog: Catalog = serde_json::from_slice(&data).map_err(|_| Error::InvalidData)?;
    if catalog.schema != 1 || catalog.items.is_empty() {
        return Err(Error::InvalidData);
    }
    let mut names = BTreeSet::new();
    for (index, row) in catalog.items.iter().enumerate() {
        let mut recipients = BTreeSet::new();
        if row.id != index as u64 + 1
            || row.version == 0
            || row.owner == 0
            || row.identity == 0
            || !valid_name(&row.name)
            || validate_spec(&row.spec).is_err()
            || !names.insert((row.owner, row.identity, row.name.to_lowercase()))
            || (!row.recipients.is_empty() && (row.owner != 1 || !policy::shareable(&row.spec)))
            || row.recipients.iter().any(|p| {
                p.actor <= 1 || p.identity == 0 || p.credential == 0 || !recipients.insert(p.actor)
            })
        {
            return Err(Error::InvalidData);
        }
    }
    Ok(catalog.items)
}

pub(super) use read::query;
pub(super) use write::{apply, check_call};
