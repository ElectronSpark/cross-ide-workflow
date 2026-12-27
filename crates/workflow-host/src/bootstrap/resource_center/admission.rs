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
    let at = now();
    let a = c.assess(original, &j.phase, epoch, at);
    if a["ready"] != true || c.leases.iter().any(|l| l.run == j.run) {
        return Err(Error::Pending);
    }
    let mut rows = a["selected"].as_array().ok_or(Error::InvalidData)?.clone();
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
    let mut changed = false;
    for l in c.leases.iter_mut().filter(|l| l.run == j.run) {
        if l.job != j.id
            || l.group != j.group
            || l.phase != j.phase
            || l.attempt != j.attempt
            || l.state != "held"
        {
            return Err(Error::StaleVersion);
        }
        l.end = source.into();
        l.state = "released".into();
        changed = true;
    }
    if !changed {
        return Ok(());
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
}
