//! One transaction reserves the complete set, executor and original gateway charge.
use super::*;

fn fits(capacity: u64, held: u64, requested: u64, exclusive: bool) -> bool {
    capacity > 0
        && requested > 0
        && (!exclusive || held == 0)
        && held <= capacity
        && requested <= capacity - held
}

#[derive(Serialize, Deserialize, Clone)]
pub(super) struct Lease {
    pub(super) run: u64,
    pub(super) job: u64,
    pub(super) group: u64,
    pub(super) phase: String,
    pub(super) attempt: u64,
    pub(super) version: u64,
    pub(super) pool: String,
    pub(super) generation: u64,
    pub(super) grant: u64,
    pub(super) units: u64,
    pub(super) exclusive: bool,
    pub(super) fence: u64,
    #[serde(default)]
    pub(super) end: String,
    pub(super) epoch: String,
    pub(super) until: u64,
    pub(super) state: String,
}
impl Center {
    fn active(&self) -> impl Iterator<Item = &Lease> {
        self.leases.iter().filter(|l| l.state == "held")
    }
    // A later revocation or expiry stops new reservations, but never erases
    // the grant that backed this operation. Check its original scope.
    pub(super) fn original_leases(&self, j: &Job) -> Result<BTreeMap<&str, &Lease>, Error> {
        let mut rows = BTreeMap::new();
        for (idx, l) in self
            .leases
            .iter()
            .enumerate()
            .filter(|(_, l)| l.run == j.run || (l.job == j.id && l.state == "held"))
        {
            if l.state != "held"
                || l.run != j.run
                || l.job != j.id
                || l.group != j.group
                || l.phase != j.phase
                || l.attempt != j.attempt
                || l.fence != idx as u64 + 1
                || !self.original_grant(l)
                || self
                    .pools
                    .get(&l.pool)
                    .is_none_or(|p| p.generation != l.generation || p.capacity < self.held(&l.pool))
                || rows.insert(l.pool.as_str(), l).is_some()
            {
                return Err(Error::InvalidData);
            }
        }
        Ok(rows)
    }
    pub(super) fn held(&self, name: &str) -> u64 {
        self.active()
            .filter(|l| l.pool == name)
            .fold(0u64, |n, l| n.saturating_add(l.units))
    }
    pub(super) fn admits(&self, p: &Pool, n: u64, exclusive: bool) -> bool {
        !self.active().any(|l| l.pool == p.name && l.exclusive)
            && fits(p.capacity, self.held(&p.name), n, exclusive)
    }
}
pub(in crate::bootstrap) fn ready(db: &SqliteLedger, j: &Job, epoch: &str) -> R<bool> {
    db.transact(|tx| Ok(Center::load(tx)?.eligible(&Office::get(tx)?, j, epoch, now())))
        .map_err(err)
}
pub(in crate::bootstrap) fn reserve(
    tx: &mut dyn Tx,
    original: &Job,
    j: &Job,
    epoch: &str,
) -> Result<(), Error> {
    let mut c = Center::load(tx)?;
    let office = Office::get(tx)?;
    let at = now();
    let a = c.assess(original, &j.phase, epoch, at);
    if original.state != "queued"
        || original.id != j.id
        || original.group != j.group
        || original.phase != j.phase
        || a["attempt"] != j.attempt
        || a["ready"] != true
        // choose() also returns the queue head for guidance when nobody can run.
        || !c.eligible(&office, original, epoch, at)
        || c.leases.iter().any(|l| l.run == j.run || l.state == "held")
    {
        return Err(Error::Pending);
    }
    let mut rows = a["selected"].as_array().ok_or(Error::InvalidData)?.clone();
    if !c.priority.is_empty() || !c.links.is_empty() {
        c.ranked_claim(&office, j, epoch, at);
    }
    c.charged(j.id);
    if rows.is_empty() {
        if !c.priority.is_empty() || !c.links.is_empty() {
            return c.save(tx);
        }
        return Ok(());
    }
    rows.sort_by(|a, b| a["pool"].as_str().cmp(&b["pool"].as_str()));
    for r in rows {
        let pool = r["pool"].as_str().ok_or(Error::InvalidData)?.to_owned();
        let p = &c.pools[&pool];
        let grant = r["grant"].as_u64().ok_or(Error::InvalidData)?;
        let expiry = c.valid_until(grant).ok_or(Error::Pending)?;
        let until = if p.mode == "logical" {
            expiry
        } else {
            expiry.min(p.until)
        };
        c.leases.push(Lease {
            run: j.run,
            job: j.id,
            group: j.group,
            phase: j.phase.clone(),
            attempt: j.attempt,
            version: a["version"].as_u64().ok_or(Error::InvalidData)?,
            pool,
            generation: p.generation,
            grant,
            units: r["units"].as_u64().ok_or(Error::InvalidData)?,
            exclusive: r["exclusive"] == true,
            fence: c.leases.len() as u64 + 1,
            epoch: epoch.into(),
            until: until.min(at.saturating_add(300)),
            end: String::new(),
            state: "held".into(),
        });
    }
    c.event(
        "reserve",
        &json!({"job":j.id,"phase":j.phase,"run":j.run,"version":a["version"]}),
    );
    c.save(tx)
}
pub(in crate::bootstrap) fn release(tx: &mut dyn Tx, j: &Job, source: &str) -> Result<(), Error> {
    let mut c = Center::load(tx)?;
    if !c.match_leases(j)? {
        return Ok(());
    }
    for l in c.leases.iter_mut().filter(|l| l.run == j.run) {
        l.end = source.into();
        l.state = "released".into();
    }
    c.event(
        "release",
        &json!({"job":j.id,"phase":j.phase,"run":j.run,"source":source}),
    );
    c.save(tx)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remaining_share_is_spent_once() {
        let mut held = 4 + 2;
        for _ in 0..2 {
            if fits(8, held, 2, false) {
                held += 2
            }
        }
        assert_eq!(held, 8);
        assert!(!fits(8, 1, 1, true));
        assert!(!fits(u64::MAX, u64::MAX, 1, false));
        assert!(!fits(1, 0, 0, false));
    }

    #[test]
    fn only_the_bound_ticket_can_satisfy_a_live_contract() {
        let mut s = Office {
            serial: 7,
            items: vec![Job {
                id: 1,
                group: 1,
                state: "reviewing".into(),
                phase: "check".into(),
                run: 7,
                attempt: 1,
                ..Job::default()
            }],
            ..Office::default()
        };
        let at = now();
        s.native
            .apply(
                &json!({"op":"codex_budget","version":0,"limit":1,
            "until":at+300,"evidence":"test"}),
                "test",
                at,
                &[1],
            )
            .unwrap();
        s.native.reserve_for(7, "test", 1).unwrap();
        let mut c: Center = serde_json::from_value(json!({
            "pools":{"a":{"name":"a","aliases":["alias"],"mode":"logical","capacity":1,
                "unit":"slot","online":true,"generation":1,"until":0,"evidence":"test"}},
            "contracts":[{"job":1,"phase":"check","version":2,"time":at,"needs":[
                {"kind":"any","pools":["b","alias"],"unit":"slot","units":1,
                 "action":"use","exclusive":false,"when":"first"},
                {"kind":"optional","pools":["c"],"unit":"slot","units":1,
                 "action":"use","exclusive":false}]}],
            "grants":[{"id":1,"epoch":"test","revoked":true,"issued":at,"scope":{
                "pool":"a","generation":1,"jobs":[1],"phases":["check"],"actions":["use"],
                "units":1,"until":at+300,"delegate":false,"evidence":"test"}}],
            "leases":[{"run":7,"job":1,"group":1,"phase":"check","attempt":1,"version":2,
                "pool":"a","generation":1,"grant":1,"units":1,"exclusive":false,
                "fence":1,"epoch":"test","until":at+120,"state":"held"}]
        }))
        .unwrap();
        let deps = c.dependencies(&s, "new-epoch", at + 600);
        let row = &deps["current"][0];
        assert_eq!(row["mode"], "held");
        assert_eq!(row["selected"][0]["fence"], 1);
        assert_eq!(row["parts"][0]["candidates"][0]["status"], "skipped");
        assert_eq!(row["parts"][1]["candidates"][0]["status"], "skipped");
        assert_eq!(deps["reverse"].as_object().unwrap().len(), 1);
        let original = c.leases[0].clone();
        for (field, value) in [
            ("attempt", json!(2)),
            ("phase", json!("review")),
            ("version", json!(1)),
            ("run", json!(6)),
            ("group", json!(2)),
            ("fence", json!(9)),
            ("grant", json!(2)),
        ] {
            let mut changed = json!(original);
            changed[field] = value;
            c.leases[0] = serde_json::from_value(changed).unwrap();
            assert!(c.match_leases(&s.items[0]).is_err());
            let row = &c.dependencies(&s, "test", at)["current"][0];
            assert_eq!(row["mode"], "conflict", "{field}");
            assert_eq!(row["ready"], false);
            assert_eq!(row["selected"], json!([]));
            assert_eq!(c.held("a"), 1);
        }
        c.leases[0] = original;
        s.native = gateway::Budget::default();
        assert_eq!(
            c.dependencies(&s, "test", at)["current"][0]["mode"],
            "conflict"
        );
        assert_eq!(c.held("a"), 1);
    }
}
