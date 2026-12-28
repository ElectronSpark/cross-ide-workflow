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

#[derive(Serialize)]
pub(super) struct ScopeConflict {
    pub(super) path: Vec<u64>,
    pub(super) barrier: u64,
    groups: Vec<u64>,
}

impl ScopeConflict {
    pub(super) fn explanation(&self) -> String {
        let path = self
            .path
            .iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join(" → ");
        let groups = self
            .groups
            .iter()
            .map(u64::to_string)
            .collect::<Vec<_>>()
            .join("、");
        format!(
            "工单 #{} 等 #{}，目标 {} 未批。前置路径 {path}，通道核准范围为目标 {groups}。请核对原前置或另行核准所需范围。",
            self.path[0],
            self.path[self.path.len() - 1],
            self.barrier
        )
    }
}

pub(in crate::bootstrap) fn check_scope(
    tx: &dyn Tx,
    s: &Office,
    proposed: &gateway::Budget,
) -> R<()> {
    let center = Center::load(tx).map_err(err)?;
    if let Some(conflict) = center.scope_conflict(s, proposed, None) {
        return Err(conflict.explanation());
    }
    Ok(())
}

impl Center {
    // Follow explicit and group dependencies only. A temporary pool holder is
    // not a prerequisite for sign-off. Restored cycles must terminate as well.
    fn path_to(
        &self,
        s: &Office,
        starts: impl IntoIterator<Item = u64>,
        target: impl Fn(u64) -> bool,
    ) -> Option<Vec<u64>> {
        let mut parent = BTreeMap::new();
        for start in starts {
            let mut stack = vec![(start, None)];
            while let Some((id, from)) = stack.pop() {
                let std::collections::btree_map::Entry::Vacant(entry) = parent.entry(id) else {
                    continue;
                };
                entry.insert(from);
                if target(id) {
                    let mut path = vec![id];
                    let mut cursor = id;
                    while let Some(prev) = parent[&cursor] {
                        path.push(prev);
                        cursor = prev;
                    }
                    path.reverse();
                    return Some(path);
                }
                stack.extend(
                    self.predecessors(s, id)
                        .into_iter()
                        .rev()
                        .map(|p| (p, Some(id))),
                );
            }
        }
        None
    }

    pub(super) fn scope_conflict(
        &self,
        s: &Office,
        budget: &gateway::Budget,
        edit: Option<(u64, &[u64])>,
    ) -> Option<ScopeConflict> {
        let groups = budget.recorded_scope()?;
        let order = s.ordered_indices();
        let gap = order
            .iter()
            .map(|&i| &s.items[i])
            .position(|j| j.state != "done" && !groups.contains(&j.group))?;
        // Waiting for an unapproved prerequisite is normal. The contradiction
        // is an approved prerequisite stranded *behind* the unapproved group.
        let prefix = order[..gap]
            .iter()
            .map(|&i| &s.items[i])
            .filter(|j| j.state != "done")
            .map(|j| j.id);
        // Job numbers are durable identities, not positions in the plan.
        let stranded: BTreeSet<_> = order[gap + 1..]
            .iter()
            .map(|&i| &s.items[i])
            .filter(|j| {
                !matches!(j.state.as_str(), "done" | "acceptance") && groups.contains(&j.group)
            })
            .map(|j| j.id)
            .collect();
        if stranded.is_empty() {
            return None;
        }
        let beyond = |id| stranded.contains(&id);
        let path = if let Some((job, prior)) = edit {
            // Only a path through an added edge can be new. A legacy conflict
            // must not prevent removing a link or repairing it in stages.
            let added = self
                .predecessors(s, job)
                .into_iter()
                .filter(|p| prior.binary_search(p).is_err());
            let mut path = self.path_to(s, prefix, |id| id == job)?;
            path.extend(self.path_to(s, added, beyond)?);
            path
        } else {
            self.path_to(s, prefix, beyond)?
        };
        Some(ScopeConflict {
            path,
            barrier: s.items[order[gap]].group,
            groups: budget.scope_groups(),
        })
    }

    pub(super) fn depend(
        &mut self,
        s: &Office,
        job: u64,
        mut after: Vec<u64>,
        reason: String,
        epoch: &str,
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
        let prior = self.predecessors(s, job);
        let old = self.links.insert(job, after.clone());
        let cycle = self.cycle(s);
        let error = if !cycle.is_empty() {
            let path = cycle
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(" → ");
            Some(format!("等待关系成环 {path}"))
        } else if let Some(&head) = s.unfinished_groups().first()
            && s.native.grant_reason(epoch, now(), Some(head)).is_empty()
        {
            self.scope_conflict(s, &s.native, Some((job, &prior)))
                .map(|c| c.explanation())
        } else {
            None
        };
        // A dependency added after a plan change must respect the same
        // sequence as a dependency present when the plan was approved.
        // Keep removals possible even if a restored link is inconsistent.
        let error = error.or_else(|| {
            if !s.has_order() {
                return None;
            }
            s.ordered_indices()
                .into_iter()
                .rev()
                .map(|i| &s.items[i])
                .take_while(|p| p.id != job)
                .find(|p| {
                    p.state != "done"
                        && after.binary_search(&p.id).is_ok()
                        && prior.binary_search(&p.id).is_err()
                })
                .map(|p| format!("前置 #{} 排在工单 #{job} 之后，请先核对目标顺序", p.id))
        });
        if let Some(error) = error {
            if let Some(prior) = old {
                self.links.insert(job, prior);
            } else {
                self.links.remove(&job);
            }
            return Err(error);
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

    fn wait_graph(&self, s: &Office, at: u64) -> Edges {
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

    pub(super) fn inherited(&self, s: &Office, ranks: &mut BTreeMap<u64, u8>, at: u64) {
        let mut edges = self.wait_graph(s, at);
        edges.retain(|from, _| {
            find_job(s, *from).is_some_and(|j| !j.plan.held && !j.plan.cancelled)
        });
        let mut pending = edges.keys().copied().collect::<Vec<_>>();
        while let Some(from) = pending.pop() {
            if let Some(&rank) = ranks.get(&from)
                && let Some(next) = edges.get(&from)
            {
                for &id in next {
                    // Never bring a blocked or expired P0 back through inheritance.
                    if ranks.get(&id).is_some_and(|&prior| rank < prior) {
                        ranks.insert(id, rank);
                        pending.push(id);
                    }
                }
            }
        }
    }

    pub(super) fn cycle(&self, s: &Office) -> Vec<u64> {
        closed_path(&self.wait_graph(s, now()))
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
    fn gap_and_edit_checks_use_plan_positions_even_when_job_numbers_decrease() {
        let mut s = office();
        s.test_order(vec![4, 3, 1]);
        let mut c = Center::default();
        // A restored non-prefix grant still needs an explanation. The
        // unapproved barrier is #3, even though #1 has the lowest job id.
        let grant = json!({"op":"codex_budget","version":0,"groups":[1,4],
            "limit":9,"until":now()+300,"evidence":"isolated"});
        s.native.apply(&grant, "e", now(), &[1, 3, 4]).unwrap();
        let denied = c
            .depend(&s, 4, vec![1], "new edge".into(), "e")
            .unwrap_err();
        assert!(denied.contains("#4 等 #1，目标 3 未批"));
        assert!(c.links.is_empty());
        c.links.insert(4, vec![1]);
        let (rows, _) = c.panel(&s, "e", now());
        assert_eq!(rows[0]["job"], 4);
        assert_eq!(rows[0]["scope_conflict"]["path"], json!([4, 1]));
        assert_eq!(rows[1]["job"], 3);
        assert_eq!(rows[2]["job"], 1);
        assert_eq!(rows[2]["scope_conflict"]["barrier"], 3);
        assert_eq!(rows[3]["after"], json!([1]));
        assert_eq!(c.choose(&s, "e"), Some(3));
        assert!(!c.eligible(&s, &s.items[3], "e", now()));
        c.depend(&s, 4, vec![], "remove".into(), "e").unwrap();
        assert!(c.scope_conflict(&s, &s.native, None).is_none());
    }

    #[test]
    fn new_prerequisites_must_follow_the_plan_but_removals_can_repair_it() {
        let mut s = office();
        let mut c = Center::default();
        c.depend(&s, 1, vec![4], "legacy".into(), "e").unwrap();
        s.test_order(vec![4, 1, 3]);
        let prior = c.links.clone();
        let denied = c
            .depend(&s, 1, vec![4, 3], "later".into(), "e")
            .unwrap_err();
        assert!(denied.contains("前置 #3 排在工单 #1 之后"));
        assert_eq!(c.links, prior);
        c.links.insert(1, vec![3, 4]);
        c.depend(&s, 1, vec![4], "repair".into(), "e").unwrap();
        assert_eq!(c.links, prior);
        c.depend(&s, 3, vec![2], "earlier".into(), "e").unwrap();
        assert_eq!(c.predecessors(&s, 3), [2]);
    }

    #[test]
    fn planned_selection_preserves_group_chain_stops_and_fairness() {
        let mut s = office();
        let mut c = Center::default();
        let grant = json!({"op":"codex_budget","version":0,"groups":[4,1],
            "limit":9,"until":now()+300,"evidence":"isolated"});
        s.test_order(vec![4, 1, 3]);
        let order = s.unfinished_groups();
        s.native
            .apply_in_order(&grant, "e", now(), &order, true)
            .unwrap();
        assert_eq!(c.choose(&s, "e"), Some(3));
        c.priority.insert(3, 0);
        assert_eq!(c.choose(&s, "e"), Some(3)); // no clock, same rank, no #3 approval
        c.tick(&s, "e", now());
        assert_eq!(c.choose(&s, "e"), Some(3));
        c.priority.insert(1, 1);
        assert_eq!(c.choose(&s, "e"), Some(0));
        s.items[3].plan.held = true;
        assert_eq!(c.choose(&s, "e"), Some(3));
        let (rows, _) = c.panel(&s, "e", now());
        assert_eq!(rows[0]["reason"], "已停派");
        assert_eq!(rows[1]["queue_barrier"], 4);
        s.items[3].plan.held = false;
        s.paused = true;
        assert_eq!(c.choose(&s, "e"), Some(3));
        for state in ["running", "reviewing", "uncertain"] {
            s.items[2].state = state.into();
            assert_eq!(c.choose(&s, "e"), Some(2));
        }
        s.items[2].state = "queued".into();
        s.paused = false;
        s.items[3].state = "acceptance".into();
        assert_eq!(c.choose(&s, "e"), Some(3));
        s.items[3].state = "done".into();
        assert_eq!(c.choose(&s, "e"), Some(0));
        s.items[0].state = "done".into();
        assert_eq!(c.choose(&s, "e"), Some(1));
        s.items[1].state = "done".into();
        assert_eq!(c.choose(&s, "e"), Some(2));
        assert!(!s.native.ready_for("e", 3));
    }

    #[test]
    fn replay_dispute_blocks_new_work_without_stranding_approved_targets_or_receipts() {
        let mut s = office();
        let c = Center::default();
        let at = now();
        s.test_order(vec![1, 3, 4]);
        let grant = json!({"op":"codex_budget","version":0,"groups":[1,3],
            "limit":9,"until":at+300,"evidence":"isolated"});
        let order = s.unfinished_groups();
        s.native
            .apply_in_order(&grant, "e", at, &order, true)
            .unwrap();

        assert_eq!(c.choose(&s, "e"), Some(0));
        s.replay_disputes.insert(1);
        assert!(!c.eligible(&s, &s.items[0], "e", at));
        assert_eq!(c.predecessors(&s, 2), [1]);
        assert!(!c.eligible(&s, &s.items[1], "e", at));
        assert!(c.eligible(&s, &s.items[2], "e", at));
        assert_eq!(c.choose(&s, "e"), Some(2));

        for state in ["running", "reviewing", "uncertain"] {
            s.items[0].state = state.into();
            assert_eq!(c.choose(&s, "e"), Some(0));
        }
        s.items[0].state = "queued".into();
        s.items[2].state = "done".into();
        assert!(!Center::queue_open(&s, &s.items[3], "e"));
        // The fallback position identifies the blocked head for reporting.
        assert_eq!(c.choose(&s, "e"), Some(0));
        assert!(!c.eligible(&s, &s.items[0], "e", at));
    }

    #[test]
    fn explicit_edges_cannot_replace_the_group_chain_or_close_a_cycle() {
        let mut s = office();
        let mut c = Center::default();
        c.depend(&s, 3, vec![2], "upstream".into(), "e").unwrap();
        c.depend(&s, 1, vec![4], "earlier".into(), "e").unwrap();
        let before = c.links.clone();
        let error = c.depend(&s, 1, vec![3], "cycle".into(), "e").unwrap_err();
        assert!(error.contains("1 → 3 → 2 → 1"));
        for targets in [vec![1], vec![0], vec![8], vec![4, 4]] {
            assert!(c.depend(&s, 1, targets, "invalid".into(), "e").is_err());
        }
        assert_eq!(c.links, before);
        assert!(c.cycle(&s).is_empty());
        c.depend(&s, 2, vec![4], "extra".into(), "e").unwrap();
        assert_eq!(c.predecessors(&s, 2), [1, 4]);
        c.depend(&s, 2, vec![], "remove".into(), "e").unwrap();
        assert_eq!(c.predecessors(&s, 2), [1]);
        s.items[0].state = "acceptance".into();
        assert_eq!(c.predecessors(&s, 2), [1]);
        s.items[0].state = "done".into();
        assert!(c.predecessors(&s, 2).is_empty());
        s.items[2].run = 42;
        assert!(c.depend(&s, 3, vec![], "started".into(), "e").is_err());
    }

    #[test]
    fn cold_open_explains_legacy_scope_without_reviving_it() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("queue");
        let db = SqliteLedger::init(&path, PROJECT).unwrap();
        let mut s = office();
        let mut c = Center::default();
        // Two jobs in target 1, then targets 3 and 4. The first outstanding
        // child is #2. Simulate a record persisted before scope validation.
        s.items[0].state = "done".into();
        c.links.insert(2, vec![4]);
        let grant = json!({"op":"codex_budget","version":0,"groups":[1,4],
            "limit":9,"until":now()+300,"evidence":"isolated"});
        s.native.apply(&grant, "old", now(), &[1, 3, 4]).unwrap();
        db.transact(|tx| {
            c.save(tx)?;
            s.put(tx)
        })
        .unwrap();
        drop(db);
        let db = SqliteLedger::open(&path, PROJECT).unwrap();
        preflight(&db).unwrap();
        db.transact(|tx| {
            let mut restored = Office::get(tx)?;
            let mut center = Center::load(tx)?;
            assert_eq!(restored, s);
            assert!(center.cycle(&restored).is_empty());
            for epoch in ["old", "new"] {
                let (rows, _) = center.panel(&restored, epoch, now());
                assert_eq!(rows[0]["scope_conflict"], json!({"path":[2,4],"barrier":3,"groups":[1,4]}));
                assert!(rows[0]["next"].as_str().unwrap().contains("#2 等 #4，目标 3 未批"));
                assert_ne!(rows[2]["reason"], "已具备条件");
                assert_eq!(center.choose(&restored, epoch), Some(1));
                assert!(!center.eligible(&restored, &restored.items[1], epoch, now()));
            }
            let mut cmd = grant.clone();
            cmd["version"] = json!(1);
            let denied = command_center::apply(tx, &mut restored, &cmd, "new")?.unwrap_err();
            assert!(denied.contains("目标 3 未批"));
            assert_eq!(restored, s);
            assert_eq!(Office::get(tx)?, s);
            assert!(tx.get("office", "command_center")?.is_none());
            restored.paused = true;
            let narrow = json!({"op":"narrow","groups":[1,4],"limit":1,"until":now()+60,"evidence":"reduce"});
            command_center::apply(tx, &mut restored, &narrow, "old")?.unwrap();
            assert_eq!(restored.native.view("old", true, Some(1))["remaining"], 1);
            let revoke = json!({"op":"withdraw","evidence":"stop"});
            command_center::apply(tx, &mut restored, &revoke, "old")?.unwrap();
            assert!(restored.native.recorded_scope().is_none());
            assert_eq!(restored.native.view("old", true, Some(1))["used"], 0);
            assert_eq!(center.links, c.links);
            center.depend(&restored, 2, vec![], "repair".into(), "new").unwrap();
            assert!(center.links.is_empty());
            Ok(())
        }).unwrap();
    }

    #[test]
    fn inherited_group_dependencies_and_indirect_edits_respect_the_prefix() {
        let mut s = office();
        let mut c = Center::default();
        let grant = json!({"op":"codex_budget","version":0,"groups":[1,4],
            "limit":9,"until":now()+300,"evidence":"isolated"});
        s.native.apply(&grant, "e", now(), &[1, 3, 4]).unwrap();
        c.depend(&s, 1, vec![3], "unapproved".into(), "e").unwrap();
        let before = c.links.clone();
        let denied = c
            .depend(&s, 3, vec![4], "indirect".into(), "e")
            .unwrap_err();
        assert!(denied.contains("#1 → #3 → #4"));
        assert_eq!(c.links, before);
        let denied = c
            .depend(&s, 2, vec![4], "second child".into(), "e")
            .unwrap_err();
        assert!(denied.contains("#2 等 #4"));
        assert_eq!(c.links, before);
        // A signed-off prerequisite no longer depends on dispatch past the gap.
        s.items[3].state = "done".into();
        c.depend(&s, 2, vec![4], "signed".into(), "e").unwrap();
        assert_eq!(c.predecessors(&s, 2), [1]);
    }

    #[test]
    fn inheritance_reaches_the_holder_and_stops_at_release() {
        let mut s = office();
        let mut c = Center::default();
        c.depend(&s, 3, vec![2], "upstream".into(), "e").unwrap();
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
        c.inherited(&s, &mut ranks, now());
        assert_eq!(ranks.values().copied().collect::<Vec<_>>(), [1, 1, 1, 1]);
        // A conflicting restored edge closes a run-time cycle through the holder.
        c.links.insert(4, vec![3]);
        assert_eq!(c.cycle(&s), [1, 4, 3, 2, 1]);
        c.links.remove(&4);
        c.leases[0].state = "released".into();
        assert!(c.cycle(&s).is_empty());
        let mut ranks = base;
        c.inherited(&s, &mut ranks, now());
        assert_eq!(ranks[&1], 1);
        assert_eq!(ranks[&4], 4);
    }
}
