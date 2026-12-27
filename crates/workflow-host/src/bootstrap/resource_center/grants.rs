//! The controller is the only signer. Descendants spend slices of the same mandate.
use super::*;

fn subset(parent: &[String], child: &[String]) -> bool {
    let valid = |items: &[String]| {
        !items.is_empty()
            && items.iter().enumerate().all(|(i, item)| {
                !item.trim().is_empty() && !items.iter().take(i).any(|other| other == item)
            })
    };

    valid(parent) && valid(child) && child.iter().all(|item| parent.contains(item))
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Scope {
    pool: String,
    generation: u64,
    jobs: Vec<u64>,
    phases: Vec<String>,
    actions: Vec<String>,
    units: u64,
    until: u64,
    delegate: bool,
    parent: Option<u64>,
    evidence: String,
}
#[derive(Serialize, Deserialize)]
pub(super) struct Grant {
    id: u64,
    scope: Scope,
    epoch: String,
    revoked: bool,
    issued: u64,
}

impl Center {
    pub(super) fn original_grant(&self, l: &admission::Lease) -> bool {
        self.grants.iter().any(|g| {
            g.id == l.grant
                && g.epoch == l.epoch
                && g.scope.pool == l.pool
                && g.scope.generation == l.generation
                && g.scope.units >= l.units
                && g.scope.jobs.contains(&l.job)
                && g.scope.phases.contains(&l.phase)
                && g.scope.until >= l.until
        })
    }
    pub(super) fn granted_action(&self, id: u64, action: &str) -> bool {
        self.grants
            .iter()
            .any(|g| g.id == id && g.scope.actions.iter().any(|a| a == action))
    }
    pub(super) fn permit_for(
        &self,
        id: u64,
        phase: &str,
        pool: &str,
        action: &str,
        units: u64,
        clock: (&str, u64),
    ) -> Option<u64> {
        self.grants
            .iter()
            .rev()
            .find(|g| {
                g.scope.pool == pool
                    && g.scope.jobs.contains(&id)
                    && g.scope.phases.iter().any(|a| a == phase)
                    && g.scope.actions.iter().any(|a| a == action)
                    && self.equity(g, clock.0, clock.1) >= units
            })
            .map(|g| g.id)
    }
    pub(super) fn live(&self, id: u64, epoch: &str, at: u64) -> bool {
        let mut next = Some(id);
        while let Some(n) = next {
            let Some(g) = self.grants.iter().find(|g| g.id == n) else {
                return false;
            };
            let a = &g.scope;
            if g.revoked
                || g.epoch != epoch
                || a.until <= at
                || a.parent.is_some_and(|v| v >= n)
                || self
                    .pools
                    .get(&a.pool)
                    .is_none_or(|p| p.generation != a.generation)
            {
                return false;
            }
            next = a.parent
        }
        true
    }
    pub(super) fn valid_until(&self, id: u64) -> Option<u64> {
        self.grants
            .iter()
            .find(|g| g.id == id)
            .map(|g| g.scope.until)
    }
    fn equity(&self, g: &Grant, epoch: &str, at: u64) -> u64 {
        if !self.live(g.id, epoch, at) {
            return 0;
        }
        self.grants
            .iter()
            .filter(|x| x.scope.parent == Some(g.id) && self.live(x.id, epoch, at))
            .fold(
                self.leases
                    .iter()
                    .filter(|l| l.state == "held" && l.grant == g.id)
                    .fold(g.scope.units, |a, l| a.saturating_sub(l.units)),
                |balance, x| balance.saturating_sub(x.scope.units),
            )
    }
    pub(super) fn grant(&mut self, s: &Office, mut a: Scope, epoch: &str) -> R<Value> {
        let at = now();
        evidence(&a.evidence)?;
        let pool = self.pool(&a.pool).ok_or("请先登记资源")?;
        a.pool = pool.name.clone();
        if a.generation != pool.generation
            || a.units == 0
            || a.units > pool.capacity
            || a.until <= at
            || a.until - at > 86400
            || a.jobs.is_empty()
            || a.jobs.len() > 64
            || a.jobs.iter().collect::<BTreeSet<_>>().len() != a.jobs.len()
            || a.jobs
                .iter()
                .any(|id| !s.items.iter().any(|j| j.id == *id && j.state != "done"))
            || !subset(&["work".into(), "check".into(), "review".into()], &a.phases)
            || !subset(&["use".into(), "read".into(), "write".into()], &a.actions)
        {
            return Err("请核对目标、阶段、资源代次、动作、数量和有效期".into());
        }
        if let Some(parent) = a.parent {
            let p = self
                .grants
                .iter()
                .find(|g| g.id == parent)
                .ok_or("没有父授权")?;
            let limit = &p.scope;
            if !limit.delegate
                || a.pool != limit.pool
                || a.until > limit.until
                || a.units > self.equity(p, epoch, at)
                || !a.jobs.iter().all(|j| limit.jobs.contains(j))
                || !subset(&limit.phases, &a.phases)
                || !subset(&limit.actions, &a.actions)
            {
                return Err("委托超出父级范围或可用量".into());
            }
        }
        let id = self.grants.len() as u64 + 1;
        let result = json!({"id":id,"pool":a.pool,"jobs":a.jobs,"parent":a.parent});
        self.grants.push(Grant {
            id,
            scope: a,
            epoch: epoch.into(),
            issued: at,
            revoked: false,
        });
        Ok(result)
    }
    pub(super) fn revoke(&mut self, id: u64, note: String) -> R<Value> {
        evidence(&note)?;
        let grant = self
            .grants
            .iter_mut()
            .find(|g| g.id == id && !g.revoked)
            .ok_or("找不到有效的授权号")?;
        grant.revoked = true;
        Ok(json!({"id":id,"pool":grant.scope.pool,"reason":note}))
    }
    pub(super) fn grant_rows(&self, epoch: &str, at: u64) -> Value {
        let rows:Vec<_>=self.grants.iter().map(|g|json!({"id":g.id,"scope":g.scope,"issued":g.issued,
            "revoked":g.revoked,"valid":self.live(g.id,epoch,at),"remaining":self.equity(g,epoch,at)})).collect();
        json!(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn delegation_is_strict() {
        let p = vec!["read".to_string(), "write".to_string()];
        assert!(subset(&p, &p[..1]));
        assert!(!subset(&p[..1], &p));
        assert!(!subset(&p, &["read".into(), "read".into()]));
        assert!(!subset(&p, &[]));
    }
}
