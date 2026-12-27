use super::*;
use workflow_domain::scheduling::{
    Capacity, Claim, Lease, LeaseState, ReadyKey, YieldTarget, can_request_yield, check_capacity,
};

impl Demand {
    fn claim(&self) -> Claim {
        Claim {
            units: self.units,
            exclusive: self.exclusive,
        }
    }
}

fn scope_conflict(a: &Request, b: &Request) -> bool {
    let below = |x: &str, y: &str| {
        x.strip_prefix(y)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    };
    matches!((&a.scope,&b.scope),(Some(x),Some(y)) if below(x,y)||below(y,x))
}

impl Arbiter {
    pub fn submit(&mut self, mut req: Request, approval: Option<Emergency>) -> Result<()> {
        if [req.id, req.project, req.line, req.revision].contains(&0)
            || req.demands.is_empty()
            || req.after.iter().any(|d| !self.jobs.contains_key(d))
            || self.jobs.contains_key(&req.id)
        {
            return Err("重复或无效的申请号、前置项或需求".into());
        }
        if req.priority == Priority::P0 {
            if approval.is_none_or(|a| {
                a.approver == 0
                    || a.job != req.id
                    || a.project != req.project
                    || a.until <= self.now
            }) {
                return Err("缺少本单有效的紧急批准".into());
            }
        } else if approval.is_some() {
            return Err("非紧急申请无需紧急批准".into());
        }
        // 仅接受规范逻辑路径，禁用文件系统解析和跨卷别名猜测。
        if let Some(scope) = &mut req.scope {
            *scope = scope.replace('\\', "/").to_lowercase();
            if scope.split('/').any(|s| {
                s.is_empty()
                    || s.trim() != s
                    || s.ends_with('.')
                    || s.contains(':')
                    || s.chars().any(char::is_control)
            }) {
                return Err("写范围须为无空段、无回退的逻辑路径".into());
            }
        }
        let mut canonical = BTreeMap::new();
        for mut d in req.demands {
            d.pool = self.aliases.get(&d.pool).ok_or("未知资源")?.clone();
            if check_capacity(self.pools[&d.pool].capacity, &[], d.claim()) != Capacity::Fits
                || canonical
                    .insert(d.pool.clone(), d.clone())
                    .is_some_and(|old| old != d)
            {
                return Err("池需求无效或别名之间的需求矛盾".into());
            }
        }
        req.demands = canonical.into_values().collect();
        self.jobs.insert(
            req.id,
            Job {
                req,
                approval,
                phase: Phase::Waiting,
                ready_seq: 0,
                waited: 0,
                bypass: BTreeMap::new(),
                attempt: 0,
                ticket: None,
                frozen: Priority::default(),
                gate: Gate::Unverified,
                acquired: 0,
                uncertain: false,
                after_release: Phase::Cancelled,
                checkpoint: None,
                recovery: None,
                requested_by: None,
                revoked: false,
            },
        );
        self.refresh_ready();
        Ok(())
    }

    pub fn dependencies(&mut self, id: u64, after: BTreeSet<u64>) -> Result<()> {
        if self.phase(id) != Some(Phase::Waiting) {
            return Err("仅可修改排队申请".into());
        }
        let mut visit = after.iter().copied().collect::<Vec<_>>();
        let mut seen = BTreeSet::new();
        while let Some(next) = visit.pop() {
            if id == next {
                return Err("等待图成环".into());
            }
            if seen.insert(next) {
                visit.extend(&self.jobs.get(&next).ok_or("未知前置项")?.req.after);
            }
        }
        let job = self.jobs.get_mut(&id).unwrap();
        if job.req.after != after {
            if job.recovery.is_some() {
                return Err("恢复中的原单不能改动检查点绑定的前置项".into());
            }
            job.req.after = after;
            job.ready_seq = 0;
            job.waited = 0;
            job.bypass.clear();
            self.refresh_ready();
        }
        Ok(())
    }

    pub(super) fn refresh_ready(&mut self) {
        let ready = self
            .jobs
            .values()
            .filter(|j| {
                j.phase == Phase::Waiting
                    && j.ready_seq == 0
                    && j.req
                        .after
                        .iter()
                        .all(|d| self.phase(*d) == Some(Phase::Done))
            })
            .map(|j| j.req.id)
            .collect::<Vec<_>>();
        for id in ready {
            self.sequence = self.sequence.saturating_add(1);
            self.jobs.get_mut(&id).unwrap().ready_seq = self.sequence;
        }
    }

    fn eligible(&self, job: &Job) -> bool {
        job.phase == Phase::Waiting && job.ready_seq != 0 && self.admissible(job)
    }

    /// 试算全套需求。path 表示写范围冲突，pools 只包含真正不足或待核的池。
    fn conflicts(&self, job: &Job, skip: &BTreeSet<u64>) -> (bool, BTreeSet<String>) {
        let holders = self
            .jobs
            .values()
            .filter(|j| j.holds() && !skip.contains(&j.req.id))
            .collect::<Vec<_>>();
        let path = holders.iter().any(|h| scope_conflict(&job.req, &h.req));
        let mut pools = BTreeSet::new();
        for d in &job.req.demands {
            let mut leases = Vec::new();
            let mut unknown = false;
            for holder in &holders {
                if let Some(claim) = holder.demand(&d.pool) {
                    unknown |= holder.uncertain;
                    let state = match holder.phase {
                        _ if holder.uncertain => LeaseState::Unknown,
                        Phase::Reserved => LeaseState::Reserved,
                        Phase::Releasing => LeaseState::Releasing,
                        _ => LeaseState::Occupied,
                    };
                    leases.push((holder.req.id.to_string(), claim.claim(), state));
                }
            }
            let snapshot = leases
                .iter()
                .map(|(id, claim, state)| Lease {
                    lease_id: id,
                    claim: *claim,
                    state: *state,
                })
                .collect::<Vec<_>>();
            if unknown
                || check_capacity(self.pools[&d.pool].capacity, &snapshot, d.claim())
                    != Capacity::Fits
            {
                pools.insert(d.pool.clone());
            }
        }
        (path, pools)
    }

    // 从每个等待方沿前置项和冲突持有人传播。排除本次请求时保留其他请求的贡献。
    fn ranks(&self, exclude: Option<u64>) -> BTreeMap<u64, Priority> {
        let mut ranks = BTreeMap::new();
        let mut edges = BTreeMap::<u64, BTreeSet<u64>>::new();
        for (&id, j) in &self.jobs {
            let rank = if j.holds() {
                j.frozen
            } else {
                j.req.priority.aged(j.waited)
            };
            ranks.insert(id, rank);
            if j.phase != Phase::Waiting || !self.admissible(j) || Some(id) == exclude {
                continue;
            }
            let targets = edges.entry(id).or_default();
            if j.ready_seq == 0 {
                targets.extend(
                    j.req
                        .after
                        .iter()
                        .filter(|d| self.phase(**d) != Some(Phase::Done)),
                );
            } else {
                let (_, pools) = self.conflicts(j, &BTreeSet::new());
                targets.extend(
                    self.jobs
                        .values()
                        .filter(|h| {
                            h.holds()
                                && (scope_conflict(&j.req, &h.req)
                                    || pools.iter().any(|p| h.demand(p).is_some()))
                        })
                        .map(|h| h.req.id),
                );
            }
        }
        let mut pending = edges.keys().copied().collect::<Vec<_>>();
        while let Some(from) = pending.pop() {
            if let Some(targets) = edges.get(&from) {
                for &to in targets {
                    if ranks[&to] > ranks[&from] {
                        ranks.insert(to, ranks[&from]);
                        pending.push(to);
                    }
                }
            }
        }
        ranks
    }

    pub fn effective(&self, id: u64) -> Option<Priority> {
        self.ranks(None).get(&id).copied()
    }

    fn order(&self) -> Vec<u64> {
        let ranks = self.ranks(None);
        let mut ids = self
            .jobs
            .values()
            .filter(|j| self.eligible(j))
            .map(|j| j.req.id)
            .collect::<Vec<_>>();
        let names = ids
            .iter()
            .map(|id| (*id, id.to_string()))
            .collect::<BTreeMap<_, _>>();
        ids.sort_by_key(|id| ReadyKey {
            effective: ranks[id],
            ready_seq: self.jobs[id].ready_seq,
            task_id: &names[id],
        });
        ids
    }

    /// 每次最多授予一组。只有成功的低顺位同池预留才计作一次越过。
    pub fn reserve(&mut self) -> Result<Option<Ticket>> {
        let mut blocked = Vec::new();
        let mut protected = BTreeSet::new();
        for id in self.order() {
            let j = &self.jobs[&id];
            if j.req.demands.iter().any(|d| protected.contains(&d.pool)) {
                continue;
            }
            let (path, pools) = self.conflicts(j, &BTreeSet::new());
            if path || !pools.is_empty() {
                for p in pools {
                    if j.bypass.get(&p).copied().unwrap_or(0) >= 3 {
                        protected.insert(p.clone());
                    }
                    blocked.push((id, p));
                }
                continue;
            }
            let t = Ticket {
                issuer: self.issuer,
                job: id,
                project: j.req.project,
                revision: j.req.revision,
                attempt: j.attempt.checked_add(1).ok_or("尝试编号耗尽")?,
                fence: self.fence.checked_add(1).ok_or("栅栏编号耗尽")?,
            };
            for (head, pool) in blocked {
                if self.jobs[&id].demand(&pool).is_some() {
                    *self
                        .jobs
                        .get_mut(&head)
                        .unwrap()
                        .bypass
                        .entry(pool)
                        .or_default() += 1;
                }
            }
            self.fence = t.fence;
            let j = self.jobs.get_mut(&id).unwrap();
            j.ticket = Some(t);
            j.attempt = t.attempt;
            j.phase = Phase::Reserved;
            j.gate = Gate::Unverified;
            j.frozen = j.req.priority.aged(j.waited);
            j.bypass.clear();
            return Ok(Some(t));
        }
        Ok(None)
    }

    fn yield_plan(&self, head: u64) -> Result<Vec<Ticket>> {
        let j = self.jobs.get(&head).ok_or("未知请求")?;
        if !self.eligible(j)
            || self
                .order()
                .into_iter()
                .take_while(|id| *id != head)
                .any(|id| {
                    let other = &self.jobs[&id];
                    scope_conflict(&j.req, &other.req)
                        || j.req
                            .demands
                            .iter()
                            .any(|d| other.demand(&d.pool).is_some())
                })
        {
            return Err("不在可竞争队首".into());
        }
        let ranks = self.ranks(Some(head));
        let mut possible = self
            .jobs
            .values()
            .filter(|h| {
                h.phase == Phase::Running
                    && !h.uncertain
                    && h.gate == Gate::Safe
                    && h.can_checkpoint()
                    && h.requested_by.is_none_or(|id| id == head)
                    && self.admissible(h)
                    && ranks[&h.req.id] > j.req.priority
                    && !self.budget.pending(h.ticket.unwrap())
            })
            .collect::<Vec<_>>();
        possible.sort_by_key(|h| (std::cmp::Reverse(ranks[&h.req.id]), h.ticket.unwrap().fence));
        let mut skip = BTreeSet::new();
        let mut plan = Vec::new();
        for h in possible {
            let (_, pools) = self.conflicts(j, &skip);
            if scope_conflict(&h.req, &j.req) || pools.iter().any(|p| h.demand(p).is_some()) {
                skip.insert(h.req.id);
                plan.push(h.ticket.unwrap());
            }
        }
        let (path, pools) = self.conflicts(j, &skip);
        let targets = plan
            .iter()
            .map(|t| YieldTarget {
                effective_without_request: ranks[&t.job],
                safe_to_yield: true,
            })
            .collect::<Vec<_>>();
        if !can_request_yield(j.req.priority, true, !path && pools.is_empty(), &targets) {
            return Err("无可安全让出并满足整组需求的持有者".into());
        }
        Ok(plan)
    }

    pub fn request_yield(&mut self, head: u64) -> Result<Vec<Ticket>> {
        let plan = self.yield_plan(head)?;
        for t in &plan {
            self.jobs.get_mut(&t.job).unwrap().requested_by = Some(head);
        }
        Ok(plan)
    }

    /// 原持有者可拒绝。接受前以最新授权、等待图、保护状态及回读检查点复验。
    pub fn answer_yield(&mut self, t: Ticket, head: u64, proof: Option<Checkpoint>) -> Result<()> {
        if self.holder(t)?.requested_by != Some(head) {
            return Err("未收到该让出请求".into());
        }
        let Some(proof) = proof else {
            self.jobs.get_mut(&t.job).unwrap().requested_by = None;
            return Ok(());
        };
        if proof.ticket != t
            || proof.digest == [0; 32]
            || proof.next.trim().is_empty()
            || !self.jobs[&t.job].matches_recovery(&proof)?
            || !self.yield_plan(head)?.contains(&t)
        {
            return Err("让出条件已变或检查点不符".into());
        }
        self.jobs.get_mut(&t.job).unwrap().checkpoint = Some(proof);
        self.release_to(t, Phase::Parked);
        Ok(())
    }

    pub fn resume(&mut self, proof: &Checkpoint) -> Result<()> {
        self.requeue(proof, None)
    }

    /// 详细检查点在重新竞争前，还须由宿主重新核实原操作效果。
    pub fn resume_checked(&mut self, proof: &Checkpoint, original: Gate) -> Result<()> {
        self.requeue(proof, Some(original))
    }

    fn requeue(&mut self, proof: &Checkpoint, original: Option<Gate>) -> Result<()> {
        let id = proof.ticket.job;
        let j = self.jobs.get(&id).ok_or("未知原单")?;
        if j.phase != Phase::Parked
            || j.ticket != Some(proof.ticket)
            || j.checkpoint.as_ref() != Some(proof)
            || j.uncertain
            || !self.admissible(j)
            || self.budget.pending(proof.ticket)
            || original.is_some_and(|gate| gate != Gate::Safe)
            || (j.recovery.is_some() && original.is_none())
            || !j.matches_recovery(proof)?
        {
            return Err("原单已变、停令或检查点不符".into());
        }
        let j = self.jobs.get_mut(&id).unwrap();
        j.phase = Phase::Waiting;
        j.ready_seq = 0;
        j.waited = 0;
        self.refresh_ready();
        Ok(())
    }
}
