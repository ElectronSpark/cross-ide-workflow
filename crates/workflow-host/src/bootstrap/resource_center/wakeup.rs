//! The single Web writer wakes on committed commands or the next explicit deadline.
use super::*;
fn wake_at(now: u64, deadlines: &[u64]) -> Option<u64> {
    deadlines.iter().copied().filter(|&d| d > now).min()
}

impl Center {
    // A missing pool or an unmet dependency can leave another approved group
    // eligible. A held card, a non-queued stage or missing approval cannot.
    pub(super) fn queue_open(s: &Office, j: &Job, epoch: &str) -> bool {
        j.state == "queued"
            && !j.plan.held
            && !j.plan.cancelled
            && s.native.ready_for(epoch, j.group)
    }
    pub(super) fn choose(&self, s: &Office, epoch: &str) -> Option<usize> {
        // Always collect the actual outstanding operation, even if a pool just changed.
        if let Some(i) = s
            .items
            .iter()
            .position(|j| matches!(j.state.as_str(), "running" | "reviewing" | "uncertain"))
        {
            return Some(i);
        }
        let order = s.ordered_indices();
        let first = order
            .iter()
            .copied()
            .find(|&i| s.items[i].state != "done")?;
        if s.paused || s.native.pending().is_some() {
            return Some(first);
        }
        let mut seen = BTreeSet::new();
        let mut candidates = Vec::new();
        let at = now();
        for i in order {
            let j = &s.items[i];
            if j.state == "done" || !seen.insert(j.group) {
                continue;
            }
            if j.state == "acceptance" {
                return Some(i);
            }
            if !Self::queue_open(s, j, epoch) {
                break;
            }
            if self.eligible(s, j, epoch, at) {
                if self.priority.is_empty() && self.links.is_empty() {
                    return Some(i);
                }
                candidates.push(i);
            }
        }
        self.preferred(s, &candidates, at).or(Some(first))
    }
    pub(super) fn resume_at(
        &mut self,
        pool: String,
        generation: u64,
        at: u64,
        reason: String,
    ) -> R<Value> {
        evidence(&reason)?;
        let p = self.pools.get(&pool).ok_or("请用规范池名")?;
        let time = now();
        if self.faulty(&pool)
            || p.mode != "logical"
            || p.online
            || p.generation != generation
            || at <= time
            || at - time > 86400
        {
            return Err("只可预约本代离线逻辑池在一天内恢复".into());
        }
        self.resumes.insert(pool.clone(), (generation, at));
        Ok(json!({"pool":pool,"generation":generation,"at":at,"reason":reason}))
    }
}
pub(in crate::bootstrap) fn select(
    tx: &dyn Tx,
    s: &Office,
    epoch: &str,
) -> Result<Option<usize>, Error> {
    Ok(Center::load(tx)?.choose(s, epoch))
}
pub(in crate::bootstrap) fn position(
    db: &SqliteLedger,
    s: &Office,
    epoch: &str,
) -> R<Option<usize>> {
    db.transact(|tx| select(tx, s, epoch)).map_err(err)
}
pub(in crate::bootstrap) fn drain(db: &SqliteLedger, epoch: &str) -> R<()> {
    db.transact(|tx| {
        let mut c = Center::load(tx)?;
        let at = now();
        let due = c
            .resumes
            .iter()
            .filter(|(_, (_, t))| *t <= at)
            .map(|(k, v)| (k.clone(), v.0))
            .collect::<Vec<_>>();
        for (name, generation) in due {
            c.resumes.remove(&name);
            if let Some(p) = c.pools.get_mut(&name)
                && p.generation == generation
                && p.mode == "logical"
                && !p.online
            {
                p.online = true;
                c.event("resumed", &json!({"pool":name,"generation":generation}));
            } else {
                c.event("superseded", &json!({"pool":name,"generation":generation}));
            }
        }
        let mut s = Office::get(tx)?;
        if sprint::refresh(tx, &s, at)? {
            s.put(tx)?;
        }
        c.tick(&s, epoch, at);
        let cursor = json!({"event":c.events.len(),"revision":s.revision,"serial":s.serial,
            "job":c.choose(&s,epoch).map(|i|s.items[i].id)});
        if c.cursor != cursor && !c.events.is_empty() {
            c.cursor = cursor;
            c.save(tx)?;
        }
        Ok(())
    })
    .map_err(err)
}
pub(in crate::bootstrap) fn delay(db: &SqliteLedger, fallback: Option<u64>) -> R<Option<u64>> {
    db.transact(|tx| {
        let c = Center::load(tx)?;
        let at = now();
        let mut times = c.resumes.values().map(|(_, t)| *t).collect::<Vec<_>>();
        times.extend(c.sprint.deadlines());
        if times.iter().any(|t| *t <= at) {
            return Ok(Some(0));
        }
        times.extend(
            c.priority_receipts
                .keys()
                .filter_map(|&id| c.urgent_until(id)),
        );
        Ok(wake_at(at, &times)
            .map(|t| (t - at).saturating_mul(1000))
            .into_iter()
            .chain(fallback)
            .min())
    })
    .map_err(err)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn earliest_future_only() {
        assert_eq!(wake_at(42, &[2, 42, 49, 43, 43]), Some(43));
        assert_eq!(wake_at(42, &[42]), None);
    }
}
