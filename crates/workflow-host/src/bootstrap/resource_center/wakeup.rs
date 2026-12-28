//! The single Web writer wakes on committed commands or the next explicit deadline.
use super::*;
fn concurrent_target(
    approved: &[u64],
    pending: Option<(u64, u64, u64)>,
    head: (u64, u64, u64),
    next: Option<(usize, u64, bool)>,
) -> Option<usize> {
    let &[first, second] = approved else {
        return None;
    };

    if first == 0 || second == 0 || first == second {
        return None;
    }

    let (order, group, operation) = head;
    if order == 0 || group != first || operation == 0 || pending != Some(head) {
        return None;
    }

    let (index, candidate, admitted) = next?;
    (candidate == second && admitted).then_some(index)
}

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
                // An explicit audited promotion before a settled review has its
                // own single-group permit. Never let a wider grant skip review.
                if i != first
                    && !candidates.is_empty()
                    && s.native.recorded_scope().is_some_and(|scope| {
                        scope.len() == 1 && scope.contains(&s.items[first].group)
                    })
                {
                    return self.preferred(s, &candidates, at).or(Some(first));
                }
                if i == first
                    && !j.plan.cancelled
                    && !j.plan.held
                    && self.overlap.is_some()
                    && s.native.ready_for(epoch, j.group)
                    && let Some(approved) = s.native.overlap_groups()
                {
                    let next = s.ordered_indices().into_iter().find_map(|idx| {
                        let target = &s.items[idx];
                        if target.state == "done" || target.group == j.group {
                            return None;
                        }
                        Some((
                            idx,
                            target.group,
                            Self::queue_open(s, target, epoch)
                                && self.eligible(s, target, epoch, at),
                        ))
                    });
                    if let Some(candidate) =
                        concurrent_target(approved, self.overlap, (j.id, j.group, j.run), next)
                    {
                        return Some(candidate);
                    }
                }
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

#[cfg(test)]
mod overlap_tests {
    use super::concurrent_target;

    const APPROVED: &[u64] = &[11, 22];
    const HEAD: (u64, u64, u64) = (101, 11, 301);
    const PENDING: Option<(u64, u64, u64)> = Some(HEAD);
    const NEXT: Option<(usize, u64, bool)> = Some((7, 22, true));

    #[test]
    fn allows_approved_overlap() {
        assert_eq!(concurrent_target(APPROVED, PENDING, HEAD, NEXT), Some(7));
        assert_eq!(
            concurrent_target(APPROVED, PENDING, HEAD, Some((0, 22, true))),
            Some(0)
        );
    }

    #[test]
    fn rejects_missing_or_invalid_approval() {
        for approved in [
            &[][..],
            &[11][..],
            &[11, 22, 33][..],
            &[22, 11][..],
            &[33, 22][..],
            &[11, 33][..],
        ] {
            assert_eq!(concurrent_target(approved, PENDING, HEAD, NEXT), None);
        }
    }

    #[test]
    fn rejects_same_group() {
        let same = Some((7, 11, true));
        assert_eq!(concurrent_target(APPROVED, PENDING, HEAD, same), None);
        assert_eq!(concurrent_target(&[11, 11], PENDING, HEAD, same), None);
    }

    #[test]
    fn rejects_changed_order() {
        assert_eq!(
            concurrent_target(APPROVED, PENDING, (102, 11, 301), NEXT),
            None
        );
    }

    #[test]
    fn rejects_stale_or_missing_ticket() {
        for pending in [None, Some((101, 33, 301)), Some((101, 11, 300))] {
            assert_eq!(concurrent_target(APPROVED, pending, HEAD, NEXT), None);
        }
    }

    #[test]
    fn rejects_zero_identifiers() {
        for head in [(0, 11, 301), (101, 11, 0)] {
            assert_eq!(concurrent_target(APPROVED, Some(head), head, NEXT), None);
        }

        let zero_group = (101, 0, 301);
        assert_eq!(
            concurrent_target(&[0, 22], Some(zero_group), zero_group, NEXT),
            None
        );
        assert_eq!(
            concurrent_target(&[11, 0], PENDING, HEAD, Some((7, 0, true))),
            None
        );
    }

    #[test]
    fn rejects_skipped_or_missing_candidate() {
        assert_eq!(
            concurrent_target(APPROVED, PENDING, HEAD, Some((7, 33, true))),
            None
        );
        assert_eq!(concurrent_target(APPROVED, PENDING, HEAD, None), None);
    }

    #[test]
    fn rejects_insufficient_resources() {
        assert_eq!(
            concurrent_target(APPROVED, PENDING, HEAD, Some((7, 22, false))),
            None
        );
    }
}
