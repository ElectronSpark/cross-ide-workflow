//! A missing pool is a valid dependency. Resolve names again from the authoritative catalog.
use super::*;

type Tickets<'a> = BTreeMap<&'a str, &'a admission::Lease>;

enum Basis<'a> {
    Forecast(&'a str, u64),
    Held(Tickets<'a>),
    Conflict,
}

fn in_flight(j: &Job) -> bool {
    matches!(j.state.as_str(), "running" | "reviewing" | "uncertain")
}

// Only dispatching work starts a new attempt. Its check and review inherit it.
fn attempt(j: &Job) -> u64 {
    if j.phase == "work" && !in_flight(j) {
        j.attempt.saturating_add(1)
    } else {
        j.attempt
    }
}

fn quorum(kind: &str, total: usize, count: usize) -> Option<usize> {
    if !(1..=32).contains(&total) {
        return None;
    }

    match (kind, count) {
        ("all", 0) => Some(total),
        ("any", 0) => Some(1),
        ("optional", 0) => Some(0),
        ("n", n) if (1..=total).contains(&n) => Some(n),
        _ => None,
    }
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Need {
    kind: String,
    pools: Vec<String>,
    #[serde(default)]
    count: usize,
    unit: String,
    units: u64,
    action: String,
    exclusive: bool,
    #[serde(default)]
    when: Option<String>,
}

impl Need {
    fn skipped(&self, attempt: u64) -> bool {
        matches!(
            (self.when.as_deref(), attempt > 1),
            (Some("retry"), false) | (Some("first"), true)
        )
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct Contract {
    job: u64,
    phase: String,
    version: u64,
    needs: Vec<Need>,
    time: u64,
}

impl Center {
    fn contract(&self, job: u64, phase: &str) -> Option<&Contract> {
        self.contracts
            .iter()
            .rev()
            .find(|r| r.job == job && r.phase == phase)
    }
    pub(super) fn require(
        &mut self,
        s: &Office,
        job: u64,
        phase: String,
        version: u64,
        needs: Vec<Need>,
    ) -> R<Value> {
        let j = s
            .items
            .iter()
            .find(|j| j.id == job && j.state == "queued" && !j.plan.cancelled)
            .ok_or("仅能修改尚未实领的阶段")?;
        let steps = ["work", "check", "review"];
        if steps
            .iter()
            .skip_while(|p| **p != j.phase)
            .all(|p| *p != phase)
            || needs.len() > 16
        {
            return Err("阶段已交回或需求过多".into());
        }
        let prev = self.contract(job, &phase);
        if prev.map_or(0, |v| v.version) != version {
            return Err("原需求版本已变".into());
        }
        if needs.is_empty() && prev.is_none_or(|p| p.needs.is_empty()) {
            return Err("没有可移除的需求".into());
        }
        let mut used = BTreeSet::new();
        for n in &needs {
            if quorum(&n.kind, n.pools.len(), n.count).is_none()
                || !valid_pool(&n.unit)
                || n.units == 0
                || n.units > 1_000_000
                || !matches!(n.action.as_str(), "use" | "read" | "write")
                || n.action == "write" && !n.exclusive
                || n.when
                    .as_deref()
                    .is_some_and(|v| !matches!(v, "retry" | "first"))
            {
                return Err("请核对数量、条件、动作与独占范围".into());
            }
            for name in &n.pools {
                let p = self.pool(name);
                if !valid_pool(name)
                    || name == SEAT
                    || !used.insert(p.map_or(name, |p| &p.name))
                    || p.is_some_and(|p| n.unit != p.unit || n.units > p.capacity)
                {
                    return Err("池名、单位、别名或容量冲突".into());
                }
            }
        }
        if prev.is_some_and(|p| json!(p.needs) == json!(needs)) {
            return Err("已有相同需求".into());
        }
        let version = version + 1;
        self.contracts.push(Contract {
            job,
            phase: phase.clone(),
            version,
            needs,
            time: now(),
        });
        Ok(json!({"job":job,"phase":phase,"version":version}))
    }
    pub(super) fn match_leases(&self, j: &Job) -> Result<bool, Error> {
        Ok(!self.tickets(j)?.is_empty())
    }
    fn tickets(&self, j: &Job) -> Result<Tickets<'_>, Error> {
        let held = self.original_leases(j)?;
        let Some(spec) = self.contract(j.id, &j.phase) else {
            return if held.is_empty() {
                Ok(held)
            } else {
                Err(Error::InvalidData)
            };
        };
        if j.attempt == 0 || spec.version == 0 {
            return Err(Error::InvalidData);
        }
        let mut consumed = BTreeSet::new();
        for n in &spec.needs {
            if n.skipped(j.attempt) {
                continue;
            }
            let count = quorum(&n.kind, n.pools.len(), n.count).ok_or(Error::InvalidData)?;
            let mut matches = 0;
            for p in n.pools.iter().filter_map(|name| self.pool(name)) {
                let Some(l) = held.get(p.name.as_str()) else {
                    continue;
                };
                if !consumed.insert(l.fence)
                    || l.version != spec.version
                    || l.units != n.units
                    || l.exclusive != n.exclusive
                    || p.unit != n.unit
                    || !self.granted_action(l.grant, &n.action)
                {
                    return Err(Error::InvalidData);
                }
                matches += 1;
            }
            if matches < count || matches > count.max(1) {
                return Err(Error::InvalidData);
            }
        }
        if consumed.len() != held.len() {
            return Err(Error::InvalidData);
        }
        Ok(held)
    }
    fn inspect_need(
        &self,
        n: &Need,
        name: &str,
        j: &Job,
        phase: &str,
        basis: &Basis<'_>,
        skip: bool,
    ) -> Value {
        let pool = self.pool(name);
        let key = pool.map_or(name, |p| p.name.as_str());
        let mut row = json!({"name":name,"pool":key,"units":n.units,"exclusive":n.exclusive,"unit":n.unit,"action":n.action});
        if let Some(p) = pool {
            row["generation"] = json!(p.generation);
        }
        let status = match (basis, pool) {
            (Basis::Conflict, _) => "conflict",
            _ if skip => "skipped",
            (Basis::Held(tickets), _) => match tickets.get(key) {
                Some(l) => {
                    row["grant"] = json!(l.grant);
                    row["fence"] = json!(l.fence);
                    "held"
                }
                None => "skipped",
            },
            (_, None) => "unregistered",
            (Basis::Forecast(epoch, at), Some(p)) => {
                if p.capacity < n.units || p.unit != n.unit {
                    "incompatible"
                } else if !p.ready(*at) {
                    "offline"
                } else if !self.admits(p, n.units, n.exclusive) {
                    "busy"
                } else if let Some(id) =
                    self.permit_for(j.id, phase, &p.name, &n.action, n.units, (epoch, *at))
                {
                    row["grant"] = json!(id);
                    "ready"
                } else {
                    "permission"
                }
            }
        };
        row["status"] = json!(status);
        row
    }
    pub(super) fn assess(&self, j: &Job, phase: &str, epoch: &str, at: u64) -> Value {
        self.assessment(j, phase, Basis::Forecast(epoch, at))
    }
    fn assessment(&self, j: &Job, phase: &str, basis: Basis<'_>) -> Value {
        let mut parts = Vec::new();
        let mut chosen = Vec::new();
        let mut used = BTreeSet::new();
        let (mode, run) = match basis {
            Basis::Forecast(..) => ("forecast", None),
            Basis::Held(_) => ("held", Some(j.run)),
            Basis::Conflict => ("conflict", Some(j.run)),
        };
        let mut ready = !matches!(basis, Basis::Conflict);
        let contract = self.contract(j.id, phase);
        let attempt = attempt(j);
        for n in contract.into_iter().flat_map(|r| &r.needs) {
            let skip = !matches!(basis, Basis::Conflict) && n.skipped(attempt);
            let required = quorum(&n.kind, n.pools.len(), n.count).unwrap_or(usize::MAX);
            let mut candidates = Vec::new();
            let mut picked = 0;
            for name in &n.pools {
                let mut row = self.inspect_need(n, name, j, phase, &basis, skip);
                if matches!(basis, Basis::Forecast(..))
                    && !used.insert(row["pool"].as_str().unwrap_or_default().to_owned())
                {
                    row["status"] = json!("alias_conflict");
                    ready = false;
                }
                if (row["status"] == "ready" || row["status"] == "held") && picked < required.max(1)
                {
                    picked += 1;
                    chosen.push(row.clone());
                }
                candidates.push(row);
            }
            ready &= skip || picked >= required;
            parts.push(json!({"kind":n.kind,"when":n.when,"required":required,"picked":picked,"skipped":skip,"candidates":candidates}));
        }
        json!({"job":j.id,"group":j.group,"phase":phase,"version":contract.map_or(0,|r|r.version),
            "mode":mode,"run":run,"attempt":attempt,
            "ready":ready,"parts":parts,"selected":if ready{chosen}else{vec![]}})
    }
    pub(super) fn dependencies(&self, s: &Office, epoch: &str, at: u64) -> Value {
        let mut reverse = BTreeMap::<String, Vec<Value>>::new();
        let mut current = Vec::new();
        for j in s
            .items
            .iter()
            .filter(|j| j.state != "done" && !j.plan.cancelled)
        {
            for phase in ["work", "check", "review"]
                .into_iter()
                .skip_while(|ph| *ph != j.phase)
            {
                let actual = j.phase == phase && in_flight(j);
                if self.contract(j.id, phase).is_none()
                    && !(actual
                        && self
                            .leases
                            .iter()
                            .any(|l| l.state == "held" && (l.run == j.run || l.job == j.id)))
                {
                    continue;
                }
                let basis = if !actual {
                    Basis::Forecast(epoch, at)
                } else if j.run == 0 || j.run > s.serial || s.native.pending() != Some(j.run) {
                    Basis::Conflict
                } else {
                    self.tickets(j).map_or(Basis::Conflict, Basis::Held)
                };
                let row = self.assessment(j, phase, basis);
                for part in row["parts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["skipped"] == false)
                {
                    for r in part["candidates"].as_array().into_iter().flatten() {
                        if r["status"] == "skipped" {
                            continue;
                        }
                        reverse.entry(r["pool"].as_str().unwrap_or_default().to_owned()).or_default().push(
                            json!({"job":j.id,"phase":phase,"current":j.phase==phase,"status":r["status"],"version":row["version"],
                                "mode":row["mode"],"run":row["run"],"attempt":row["attempt"]}));
                    }
                }
                current.push(row)
            }
        }
        json!({"current":current,"reverse":reverse,"history":self.contracts})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn threshold_validity() {
        assert_eq!(quorum("all", 2, 0), Some(2));
        assert_eq!(quorum("any", 2, 0), Some(1));
        assert_eq!(quorum("n", 2, 3), None);
        assert_eq!(quorum("optional", 1, 0), Some(0));
    }
}
