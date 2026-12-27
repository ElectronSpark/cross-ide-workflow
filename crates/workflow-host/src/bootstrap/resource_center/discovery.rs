//! Discovery records evidence only. Adoption uses the catalog's normal identity
//! checks and creates a logical pool without granting use or reserving capacity.
use super::*;

const SOURCE: &str = "controller";

#[derive(Serialize, Deserialize)]
pub(super) struct Proposal {
    id: u64,
    name: String,
    capacity: u64,
    unit: String,
    source: String,
    revision: u64,
    evidence: String,
    state: String,
}

impl Proposal {
    fn logical_pool(&self) -> Pool {
        Pool {
            name: self.name.clone(),
            aliases: Vec::new(),
            mode: "logical".into(),
            capacity: self.capacity,
            unit: self.unit.clone(),
            online: true,
            generation: 1,
            until: 0,
            evidence: self.evidence.clone(),
        }
    }
}

impl Center {
    pub(super) fn discover(
        &mut self,
        name: String,
        capacity: u64,
        unit: String,
        revision: u64,
        evidence: String,
    ) -> R<Value> {
        if !valid_pool(&name) || name == SEAT || revision == 0 {
            return Err("请使用规范的逻辑池名称和正版本号，不能占用执行席".into());
        }
        let conflict = self.pool(&name).map(|pool| pool.name.clone());
        let proposal = Proposal {
            id: self.proposals.len() as u64 + 1,
            name,
            capacity,
            unit,
            source: SOURCE.into(),
            revision,
            evidence,
            state: if conflict.is_some() {
                "conflict"
            } else {
                "pending"
            }
            .into(),
        };
        validate(&proposal.logical_pool(), false)?;
        if let Some(old) = self
            .proposals
            .iter_mut()
            .rev()
            .find(|p| p.source == SOURCE && p.name == proposal.name)
        {
            if old.revision > revision {
                return Err(format!("发现版本已过期，请核对候选 #{}", old.id));
            }
            if old.revision == revision {
                if old.capacity != capacity
                    || old.unit != proposal.unit
                    || old.evidence != proposal.evidence
                {
                    return Err(format!("与候选 #{} 同版内容冲突，请另提新版", old.id));
                }
                let mut detail = json!(old);
                detail["unchanged"] = json!(true);
                return Ok(detail);
            }
            if old.state == "pending" {
                old.state = "superseded".into();
            }
        }
        let mut detail = json!(proposal);
        detail["conflict"] = json!(conflict);
        self.proposals.push(proposal);
        Ok(detail)
    }

    pub(super) fn adopt(&mut self, id: u64, reason: String) -> R<Value> {
        let reason = evidence(&reason)?;
        let index = self
            .proposals
            .iter()
            .position(|p| p.id == id)
            .ok_or("找不到发现候选")?;
        let p = &self.proposals[index];
        if p.source != SOURCE
            || p.state != "pending"
            || self.proposals[index + 1..]
                .iter()
                .any(|later| later.source == SOURCE && later.name == p.name)
        {
            return Err("只能收编本地主控的最新待确认候选".into());
        }
        if let Some(pool) = self.pool(&p.name) {
            return Err(format!("名称与已登记池 {} 或其别名冲突", pool.name));
        }
        let mut result = self.register(p.logical_pool(), false)?;
        let p = &mut self.proposals[index];
        p.state = "adopted".into();
        result["id"] = json!(id);
        result["revision"] = json!(p.revision);
        result["state"] = json!(p.state);
        result["reason"] = json!(reason);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn propose(c: &mut Center, name: &str, rev: u64, units: u64) -> R<Value> {
        c.discover(name.into(), units, "slot".into(), rev, "fixture".into())
    }

    #[test]
    fn only_the_latest_proposal_can_create_one_pool_without_grants() {
        let mut c = Center::default();
        for (name, rev, units) in [(SEAT, 1, 1), ("Bad", 1, 1), ("x", 0, 1), ("x", 1, 0)] {
            assert!(propose(&mut c, name, rev, units).is_err());
        }
        let first = propose(&mut c, "builder", 1, 2).unwrap();
        assert_eq!(first["source"], SOURCE);
        assert_eq!(first["state"], "pending");
        let repeated = propose(&mut c, "builder", 1, 2).unwrap();
        assert_eq!(repeated["id"], first["id"]);
        assert_eq!(repeated["unchanged"], true);
        assert!(propose(&mut c, "builder", 1, 3).is_err());
        assert_eq!(c.proposals.len(), 1);
        assert!(c.pools.is_empty());
        propose(&mut c, "builder", 2, 3).unwrap();
        assert_eq!(c.proposals[0].state, "superseded");
        assert!(propose(&mut c, "builder", 1, 2).is_err());
        assert!(c.adopt(1, "old".into()).is_err());
        assert!(c.adopt(2, " ".into()).is_err());
        c.adopt(2, "verified".into()).unwrap();
        assert!(c.adopt(2, "again".into()).is_err());
        assert_eq!(c.pools.len(), 1);
        assert_eq!(c.pools["builder"].capacity, 3);
        assert_eq!(c.pools["builder"].mode, "logical");
        assert!(c.grants.is_empty() && c.leases.is_empty());
        assert_eq!(
            propose(&mut c, "builder", 3, 4).unwrap()["state"],
            "conflict"
        );
        assert!(c.adopt(3, "conflict".into()).is_err());
        assert_eq!(c.pools["builder"].capacity, 3);
    }

    #[test]
    fn intervening_alias_registration_blocks_adoption_after_reopen() {
        let mut c = Center::default();
        propose(&mut c, "alias", 1, 1).unwrap();
        let mut pool = c.proposals[0].logical_pool();
        pool.name = "original".into();
        pool.aliases = vec!["alias".into()];
        c.register(pool, false).unwrap();
        let mut c: Center = serde_json::from_slice(&serde_json::to_vec(&c).unwrap()).unwrap();
        assert!(c.adopt(1, "late".into()).is_err());
        let conflict = propose(&mut c, "alias", 2, 1).unwrap();
        assert_eq!(conflict["state"], "conflict");
        assert_eq!(conflict["conflict"], "original");
        assert_eq!(c.pools.len(), 1);
    }
}
