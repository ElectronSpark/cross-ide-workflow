//! Edges point from the waiting job to the original job that can unblock it.
use super::*;

type Edges = BTreeMap<u64, Vec<u64>>;

// Iterate explicitly so a long chain of independent orders cannot exhaust the stack.
fn closed_path(edges: &Edges) -> Vec<u64> {
    let mut done = BTreeSet::new();
    let mut active = BTreeMap::<u64, usize>::new();
    let mut path = Vec::new();
    for &start in edges.keys() {
        let mut stack = vec![(start, false)];
        while let Some((id, leaving)) = stack.pop() {
            if leaving {
                active.remove(&id);
                path.pop();
                done.insert(id);
            } else if let Some(&pos) = active.get(&id) {
                let mut cycle = path[pos..].to_vec();
                cycle.push(id);
                return cycle;
            } else if !done.contains(&id) {
                active.insert(id, path.len());
                path.push(id);
                stack.push((id, true));
                if let Some(next) = edges.get(&id) {
                    stack.extend(next.iter().rev().map(|&target| (target, false)));
                }
            }
        }
    }
    Vec::new()
}

fn find_job(s: &Office, id: u64) -> Option<&Job> {
    s.items
        .binary_search_by_key(&id, |j| j.id)
        .ok()
        .map(|i| &s.items[i])
}

impl Center {
    pub(super) fn depend(
        &mut self,
        s: &Office,
        job: u64,
        mut after: Vec<u64>,
        reason: String,
    ) -> R<Value> {
        let reason = evidence(&reason)?;
        let j = find_job(s, job).ok_or("找不到原工单")?;
        if j.state != "queued"
            || j.phase != "work"
            || j.plan.cancelled
            || j.task != 0
            || j.run != 0
            || j.attempt != 0
        {
            return Err("仅能变更尚未启动的排队工单".into());
        }
        after.sort_unstable();
        if after.windows(2).any(|pair| pair[0] == pair[1])
            || after.iter().any(|&id| id == 0 || find_job(s, id).is_none())
        {
            return Err("前置工单重复或不存在".into());
        }
        if self.links.get(&job).map(Vec::as_slice).unwrap_or_default() == after.as_slice() {
            return Err("前置关系未变化".into());
        }
        let old = self.links.insert(job, after.clone());
        let cycle = self.cycle(s);
        if !cycle.is_empty() {
            if let Some(prior) = old {
                self.links.insert(job, prior);
            } else {
                self.links.remove(&job);
            }
            let path = cycle
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(" → ");
            return Err(format!("等待关系成环 {path}"));
        }
        if after.is_empty() {
            self.links.remove(&job);
        }
        Ok(json!({"job":job,"after":after,"reason":reason}))
    }

    pub(super) fn predecessors(&self, s: &Office, job: u64) -> Vec<u64> {
        let Some(j) = find_job(s, job).filter(|j| j.state != "done") else {
            return Vec::new();
        };
        let mut pending = self.links.get(&job).cloned().unwrap_or_default();
        // The host appends each group's children consecutively. An explicit
        // replacement or removal never drops this native sequence constraint.
        if j.id > j.group {
            pending.push(j.id - 1);
        }
        pending.retain(|&id| find_job(s, id).is_none_or(|p| p.state != "done"));
        pending.sort_unstable();
        pending.dedup();
        pending
    }

    fn wait_graph(&self, s: &Office) -> Edges {
        let at = now();
        let mut holders = BTreeMap::<&str, Vec<u64>>::new();
        let mut epoch = None;
        for lease in self.leases.iter().filter(|l| l.state == "held") {
            holders.entry(&lease.pool).or_default().push(lease.job);
            epoch = Some(lease.epoch.as_str());
        }
        let mut edges = Edges::new();
        for j in s.items.iter().filter(|j| j.state != "done") {
            let mut next = self.predecessors(s, j.id);
            // Until dependencies are met, a job is not competing for pools.
            if next.is_empty()
                && j.state == "queued"
                && !j.plan.held
                && !j.plan.cancelled
                && let Some(epoch) = epoch
            {
                let demand = self.assess(j, &j.phase, epoch, at);
                for part in demand["parts"].as_array().into_iter().flatten() {
                    if part["skipped"] == true
                        || part["picked"].as_u64() >= part["required"].as_u64()
                    {
                        continue;
                    }
                    for row in part["candidates"].as_array().into_iter().flatten() {
                        if row["status"] == "busy"
                            && let Some(pool) = row["pool"].as_str()
                            && let Some(ids) = holders.get(pool)
                        {
                            next.extend(ids.iter().copied().filter(|&id| id != j.id));
                        }
                    }
                }
                next.sort_unstable();
                next.dedup();
            }
            if !next.is_empty() {
                edges.insert(j.id, next);
            }
        }
        edges
    }

    pub(super) fn inherited(&self, s: &Office, ranks: &mut BTreeMap<u64, u8>) {
        let edges = self.wait_graph(s);
        let mut pending = edges.keys().copied().collect::<Vec<_>>();
        while let Some(from) = pending.pop() {
            if let Some(&rank) = ranks.get(&from)
                && let Some(next) = edges.get(&from)
            {
                for &id in next {
                    if ranks.get(&id).is_none_or(|&prior| rank < prior) {
                        ranks.insert(id, rank);
                        pending.push(id);
                    }
                }
            }
        }
    }

    pub(super) fn cycle(&self, s: &Office) -> Vec<u64> {
        closed_path(&self.wait_graph(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn office() -> Office {
        Office {
            items: (1..=4)
                .map(|id| Job {
                    id,
                    group: if id == 2 { 1 } else { id },
                    state: "queued".into(),
                    phase: "work".into(),
                    ..Job::default()
                })
                .collect(),
            ..Office::default()
        }
    }

    #[test]
    fn explicit_edges_cannot_replace_the_group_chain_or_close_a_cycle() {
        let mut s = office();
        let mut c = Center::default();
        c.depend(&s, 3, vec![2], "upstream".into()).unwrap();
        c.depend(&s, 1, vec![4], "earlier".into()).unwrap();
        let before = c.links.clone();
        let error = c.depend(&s, 1, vec![3], "cycle".into()).unwrap_err();
        assert!(error.contains("1 → 3 → 2 → 1"));
        for targets in [vec![1], vec![0], vec![8], vec![4, 4]] {
            assert!(c.depend(&s, 1, targets, "invalid".into()).is_err());
        }
        assert_eq!(c.links, before);
        assert!(c.cycle(&s).is_empty());
        c.depend(&s, 2, vec![4], "extra".into()).unwrap();
        assert_eq!(c.predecessors(&s, 2), [1, 4]);
        c.depend(&s, 2, vec![], "remove".into()).unwrap();
        assert_eq!(c.predecessors(&s, 2), [1]);
        s.items[0].state = "acceptance".into();
        assert_eq!(c.predecessors(&s, 2), [1]);
        s.items[0].state = "done".into();
        assert!(c.predecessors(&s, 2).is_empty());
        s.items[2].run = 42;
        assert!(c.depend(&s, 3, vec![], "started".into()).is_err());
    }

    #[test]
    fn inheritance_reaches_the_holder_and_stops_at_release() {
        let mut s = office();
        let mut c = Center::default();
        c.depend(&s, 3, vec![2], "upstream".into()).unwrap();
        c.register(
            Pool {
                name: "device".into(),
                aliases: vec!["alias".into()],
                mode: "logical".into(),
                capacity: 1,
                unit: "slot".into(),
                online: true,
                generation: 1,
                until: 0,
                evidence: "fixture".into(),
            },
            true,
        )
        .unwrap();
        let needs = serde_json::from_value(json!([{
            "kind":"all","pools":["alias"],"units":1,"unit":"slot",
            "action":"use","exclusive":false
        }]))
        .unwrap();
        c.require(&s, 1, "work".into(), 0, needs).unwrap();
        s.items[3].state = "running".into();
        c.leases.push(
            serde_json::from_value(json!({
                "job":4,"run":42,"group":4,"phase":"work","attempt":1,"version":1,
                "pool":"device","generation":1,"grant":1,"units":1,"exclusive":true,
                "fence":1,"epoch":"fixture","until":now()+300,"state":"held"
            }))
            .unwrap(),
        );
        let base = BTreeMap::from([(1, 3), (2, 4), (3, 1), (4, 4)]);
        let mut ranks = base.clone();
        c.inherited(&s, &mut ranks);
        assert_eq!(ranks.values().copied().collect::<Vec<_>>(), [1, 1, 1, 1]);
        // A conflicting restored edge closes a run-time cycle through the holder.
        c.links.insert(4, vec![3]);
        assert_eq!(c.cycle(&s), [1, 4, 3, 2, 1]);
        c.links.remove(&4);
        c.leases[0].state = "released".into();
        assert!(c.cycle(&s).is_empty());
        let mut ranks = base;
        c.inherited(&s, &mut ranks);
        assert_eq!(ranks[&1], 1);
        assert_eq!(ranks[&4], 4);
    }
}
