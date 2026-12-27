use super::*;

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Floor {
    permits: u64,
    answers: u64,
    grants: u64,
}

// Native budget versions also advance on settlement. Only a fresh parent
// decision (and fresh answers when activated) can authorize a carried job.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Decisions {
    permits: Vec<Value>,
    answers: Vec<Value>,
}
#[derive(Default, Deserialize)]
#[serde(default)]
struct Resources {
    grants: Vec<Value>,
}

fn read<T: serde::de::DeserializeOwned + Default>(tx: &dyn Tx, key: &str) -> Result<T, Error> {
    tx.get("office", key)?
        .map(|raw| serde_json::from_slice(&raw).map_err(|_| Error::InvalidData))
        .transpose()
        .map(Option::unwrap_or_default)
}

impl Floor {
    pub fn capture(tx: &dyn Tx) -> Result<Self, Error> {
        let c = read::<Decisions>(tx, "command_center")?;
        let r = read::<Resources>(tx, "resource_center")?;
        Ok(Self {
            permits: c.permits.len() as u64,
            answers: c.answers.len() as u64,
            grants: r.grants.len() as u64,
        })
    }
    fn channel(&self, c: &Decisions, group: u64) -> bool {
        let Some(root) = c.permits.iter().rev().find(|p| p["op"] != "narrow") else {
            return false;
        };
        if root["id"].as_u64().is_none_or(|n| n <= self.permits)
            || !root["groups"]
                .as_array()
                .is_some_and(|v| v.contains(&json!(group)))
        {
            return false;
        }
        root["op"] == "codex_budget"
            || (root["op"] == "activate"
                && c.answers.iter().any(|a| {
                    a["group"] == group
                        && a["id"].as_u64().is_some_and(|n| n > self.answers)
                        && root["answers"]
                            .as_array()
                            .is_some_and(|v| v.contains(&a["id"]))
                }))
    }
    fn fresh_grants(&self, r: &Resources) -> BTreeSet<u64> {
        let mut fresh = BTreeSet::new();
        for g in &r.grants {
            let parent = &g["scope"]["parent"];
            if let Some(id) = g["id"].as_u64().filter(|n| *n > self.grants)
                && (parent.is_null() || parent.as_u64().is_some_and(|p| fresh.contains(&p)))
            {
                fresh.insert(id);
            }
        }
        fresh
    }
}

#[derive(Default)]
pub(in crate::bootstrap) struct Gates {
    stopped: BTreeMap<u64, &'static str>,
    deadlines: BTreeMap<u64, u64>,
    renew: BTreeMap<u64, (Floor, BTreeSet<u64>)>,
    decisions: Decisions,
}

pub(in crate::bootstrap) fn gates(tx: &dyn Tx) -> Result<Gates, Error> {
    let book = Book::load(tx)?;
    let mut gates = Gates::default();
    if book.mapping.values().any(|m| m.renew.is_some()) {
        gates.decisions = read(tx, "command_center")?;
        let resources = read::<Resources>(tx, "resource_center")?;
        for (&job, m) in &book.mapping {
            if let Some(floor) = &m.renew {
                gates
                    .renew
                    .insert(job, (floor.clone(), floor.fresh_grants(&resources)));
            }
        }
    }
    for (&job, m) in &book.mapping {
        let reason = match m.line {
            Line::Continuous | Line::Delivered => continue,
            Line::Backlog => "积压池待安排",
            Line::Carry => "结转提议待核准",
            Line::Member => {
                let row = book
                    .rows
                    .iter()
                    .find(|r| Some(r.id) == m.sprint)
                    .ok_or(Error::InvalidData)?;
                if row.live()
                    && let Some(deadline) = row.deadline
                {
                    gates.deadlines.insert(job, deadline);
                }
                match row.state {
                    State::Frozen => "Sprint 已冻结，待启用",
                    State::Paused => "Sprint 已暂停",
                    State::Stopped => "Sprint 已停止新领",
                    State::Active => continue,
                    _ => return Err(Error::InvalidData),
                }
            }
        };
        gates.stopped.insert(job, reason);
    }
    Ok(gates)
}

impl Gates {
    pub fn deadlines(&self) -> impl Iterator<Item = u64> + '_ {
        self.deadlines.values().copied()
    }
    pub fn reason(&self, j: &Job, at: u64, assess: impl FnOnce() -> Value) -> Option<&'static str> {
        if self.deadlines.get(&j.id).is_some_and(|d| at >= *d) {
            return Some("Sprint 已到期");
        }
        if let Some(&reason) = self.stopped.get(&j.id) {
            return Some(reason);
        }
        if let Some((floor, fresh)) = self.renew.get(&j.id) {
            if !floor.channel(&self.decisions, j.group) {
                return Some("跨期原单待重新核准通道");
            }
            if assess()["selected"].as_array().is_some_and(|v| {
                v.iter()
                    .any(|r| r["grant"].as_u64().is_none_or(|id| !fresh.contains(&id)))
            }) {
                return Some("跨期原单待重新核准资源许可");
            }
        }
        None
    }
}

pub(in crate::bootstrap) fn admit(tx: &dyn Tx, j: &Job) -> Result<(), Error> {
    // Resource selection checks the exact grants again inside reserve().
    if gates(tx)?.reason(j, now(), || Value::Null).is_some() {
        return Err(Error::Pending);
    }
    let book = Book::load(tx)?;
    if book.version != 0 && !book.reconciled(tx)? {
        return Err(Error::InvalidData);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn renewal_cannot_reuse_answers_narrowed_scope_or_delegated_resources() {
        let floor = Floor {
            permits: 1,
            answers: 1,
            grants: 1,
        };
        let mut c = Decisions {
            permits: vec![
                json!({"id":1,"op":"codex_budget","groups":[3]}),
                json!({"id":2,"op":"narrow","groups":[3]}),
            ],
            answers: vec![json!({"id":1,"group":3})],
        };
        assert!(!floor.channel(&c, 3));
        c.permits
            .push(json!({"id":3,"op":"activate","groups":[3],"answers":[1]}));
        assert!(!floor.channel(&c, 3));
        c.answers.push(json!({"id":2,"group":3}));
        c.permits
            .push(json!({"id":4,"op":"activate","groups":[3],"answers":[2]}));
        assert!(floor.channel(&c, 3));
        let r = Resources {
            grants: vec![
                json!({"id":1}),
                json!({"id":2,"scope":{"parent":1}}),
                json!({"id":3}),
                json!({"id":4,"scope":{"parent":3}}),
            ],
        };
        assert_eq!(floor.fresh_grants(&r), BTreeSet::from([3, 4]));
    }
}
