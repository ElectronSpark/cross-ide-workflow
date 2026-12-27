//! Validate the original operation at cold open. No fabrication of legacy tickets.
use super::*;

fn migration_ok(schema: u64, active: &[u64], leases: &[u64]) -> bool {
    if schema != 1 || active.len() != leases.len() {
        return false;
    }

    active
        .iter()
        .enumerate()
        .all(|(i, id)| *id != 0 && !active[..i].contains(id) && leases.contains(id))
}

fn verify(tx: &mut dyn Tx) -> Result<(), Error> {
    let s = Office::get(tx)?;
    let c = Center::load(tx)?;
    let schema = match tx.get("office", "resource_schema")? {
        None => 1,
        Some(bytes) if bytes == b"1" || bytes == ROSTER_FLOOR || bytes == ORDER_FLOOR => 1,
        _ => return Err(Error::InvalidData),
    };
    engine::verify_groups(tx, &s)?;
    c.check_migration(&s, schema)
}
impl Center {
    fn check_migration(&self, s: &Office, schema: u64) -> Result<(), Error> {
        let bad = Error::InvalidData;
        let mut active = Vec::new();
        let mut held = BTreeSet::new();
        let mut used = BTreeSet::new();
        for (idx, l) in self.leases.iter().enumerate() {
            if l.fence != idx as u64 + 1
                || l.run == 0
                || l.run > s.serial
                || l.units == 0
                || !used.insert((l.run, &l.pool))
                || !s.items.iter().any(|j| j.id == l.job && j.group == l.group)
            {
                return Err(bad);
            }
            if l.state == "released" {
                continue;
            }
            if l.state != "held"
                || !self.original_grant(l)
                || self
                    .pools
                    .get(&l.pool)
                    .is_none_or(|p| p.generation != l.generation || p.capacity < self.held(&l.pool))
            {
                return Err(bad);
            }
            held.insert(l.run);
        }
        for j in s
            .items
            .iter()
            .filter(|j| matches!(j.state.as_str(), "running" | "reviewing" | "uncertain"))
        {
            if s.native.pending() != Some(j.run) || j.run == 0 || j.run > s.serial {
                return Err(bad);
            }
            if self.match_leases(j)? {
                active.push(j.run)
            }
        }
        let runs: Vec<_> = s
            .items
            .iter()
            .filter(|j| matches!(j.state.as_str(), "running" | "reviewing" | "uncertain"))
            .map(|j| j.run)
            .collect();
        if runs.len() > 1
            || s.native.pending() != runs.first().copied()
            || !migration_ok(schema, &active, &held.into_iter().collect::<Vec<_>>())
        {
            return Err(bad);
        }
        Ok(())
    }
}
pub(in crate::bootstrap) fn preflight(db: &SqliteLedger) -> R<()> {
    db.transact(verify)
        .map_err(|e| format!("原组、资源租约或通道原号不相符，禁止接续，保全当前库核对。{e:?}"))?;
    if engine::executor_seat(db)?["state"] == "conflict" {
        return Err("执行席冲突，禁止接续".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matching_sets_only() {
        assert!(migration_ok(1, &[], &[]));
        assert!(migration_ok(1, &[1, 8], &[8, 1]));
        for other in [&[0, 8], &[8, 8], &[1, 2]] {
            assert!(!migration_ok(1, &[1, 8], other))
        }
        assert!(!migration_ok(2, &[], &[]));
        assert!(!migration_ok(1, &[1, 1], &[1, 1]));
    }
    #[test]
    fn legacy_lane_needs_no_synthetic_receipt() {
        let mut s = Office::default();
        let mut c = Center::default();
        assert!(c.check_migration(&s, 1).is_ok());
        s.items.push(Job {
            id: 1,
            group: 1,
            state: "running".into(),
            phase: "work".into(),
            run: 1,
            attempt: 1,
            ..Default::default()
        });
        s.serial = 1;
        assert!(c.check_migration(&s, 1).is_err());
        s.native.apply(&json!({"op":"codex_budget","version":0,"limit":1,"until":now()+60,"evidence":"test"}),"test",now(),&[1]).unwrap();
        s.native.reserve_for(1, "test", 1).unwrap();
        assert!(c.check_migration(&s, 1).is_ok());
        let changed:needs::Contract=serde_json::from_value(json!({"job":1,"phase":"work","version":1,"time":now(),"needs":[{"kind":"all","pools":["r"],"unit":"slot","units":1,"action":"use","exclusive":true}]})).unwrap();
        c.contracts.push(changed);
        assert!(c.check_migration(&s, 1).is_err());
        assert_eq!(s.native.pending(), Some(1));
    }
}
