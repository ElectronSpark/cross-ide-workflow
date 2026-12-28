//! Only queued work can yield its place. A live process always keeps the original ticket.
use super::*;
// Same representable deadline as a design approval in the browser.
const MAX_UNTIL: u64 = 8_640_000_000_000;
fn effective_rank(
    base: u8,
    elapsed_seconds: u64,
    urgent_until: Option<u64>,
    now: u64,
) -> Option<u8> {
    match base {
        0 => urgent_until.filter(|&until| until > now).map(|_| 0),
        1..=4 => {
            let promotion = (elapsed_seconds / 1800).min(u64::from(base - 1));
            Some(base - promotion as u8)
        }
        _ => None,
    }
}

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Clock {
    since: Option<u64>,
    credit: u64,
    sequence: u64,
    passed: u8,
    epoch: String,
}
impl Clock {
    fn elapsed(&self, at: u64) -> u64 {
        self.credit
            .saturating_add(self.since.map_or(0, |t| at.saturating_sub(t)))
    }
}
impl Center {
    pub(super) fn rank(
        &mut self,
        s: &Office,
        job: u64,
        priority: u8,
        urgent: bool,
        until: Option<u64>,
        reason: String,
    ) -> R<Value> {
        evidence(&reason)?;
        let at = now();
        if effective_rank(priority, 0, until, at).is_none()
            || (priority == 0) != urgent
            || until.is_some() != urgent
            || until.is_some_and(|t| t > MAX_UNTIL)
            || !s
                .items
                .iter()
                .any(|j| j.id == job && j.state == "queued" && !j.plan.cancelled)
        {
            return Err("请核对队列与调级依据。P0 需主控逐单批准并指定未来的截止时间。".into());
        }
        let before = self.base(job);
        // apply() appends this receipt and advances the reader floor in the same transaction.
        self.priority_receipts.insert(job, self.events.len() + 1);
        self.priority.insert(job, priority);
        Ok(
            json!({"job":job,"priority":priority,"urgent":urgent,"reason":reason,
            "actor":1,"before":before,"approved_at":at,"until":until}),
        )
    }
    fn base(&self, job: u64) -> u8 {
        self.priority.get(&job).copied().unwrap_or(2)
    }

    fn approval(&self, job: u64) -> Option<&Value> {
        let receipt = self.priority_receipts.get(&job)?;
        self.events.get(receipt.checked_sub(1)?)
    }

    pub(super) fn ranks_consistent(&self) -> bool {
        // Older ranks have no pointer. They retain their old record, but never prove P0.
        let mut latest = BTreeMap::new();
        for (i, event) in self.events.iter().enumerate() {
            if event["op"] != "rank" || event["detail"]["actor"].is_null() {
                continue;
            }
            let d = &event["detail"];
            let (Some(job), Some(priority), Some(at)) = (
                d["job"].as_u64(),
                d["priority"].as_u64(),
                d["approved_at"].as_u64(),
            ) else {
                return false;
            };
            if event["id"] != i + 1
                || job == 0
                || d["actor"] != 1
                || priority > 4
                || d["urgent"] != (priority == 0)
                || d["before"].as_u64().is_none_or(|n| n > 4)
                || d["reason"].as_str().is_none_or(|s| evidence(s).is_err())
                || (if priority == 0 {
                    d["until"]
                        .as_u64()
                        .is_none_or(|until| until <= at || until > MAX_UNTIL)
                } else {
                    !d["until"].is_null()
                })
            {
                return false;
            }
            latest.insert(job, i + 1);
        }
        latest == self.priority_receipts
            && latest.keys().all(|&job| {
                self.priority.get(&job).is_some_and(|&p| {
                    self.approval(job)
                        .is_some_and(|r| r["detail"]["priority"] == p)
                })
            })
    }

    pub(super) fn urgent_until(&self, id: u64) -> Option<u64> {
        self.approval(id)?["detail"]["until"].as_u64()
    }

    pub(super) fn priority_blocked(&self, id: u64, at: u64) -> bool {
        effective_rank(self.base(id), 0, self.urgent_until(id), at).is_none()
    }

    fn aged(&self, s: &Office, id: u64, at: u64) -> Option<u8> {
        let elapsed = if self.predecessors(s, id).is_empty() {
            self.clocks.get(&id).map_or(0, |c| c.elapsed(at))
        } else {
            0
        };
        effective_rank(self.base(id), elapsed, self.urgent_until(id), at)
    }
    fn ranks(&self, s: &Office, at: u64) -> BTreeMap<u64, u8> {
        let mut out = s
            .items
            .iter()
            .filter(|j| j.state != "done")
            .filter_map(|j| self.aged(s, j.id, at).map(|p| (j.id, p)))
            .collect();
        self.inherited(s, &mut out, at);
        out
    }
    fn band(&self, j: &Job) -> u8 {
        if j.phase != "work" || self.base(j.id) == 0 {
            0
        } else if self.clocks.get(&j.id).is_some_and(|c| c.passed >= 3) {
            1
        } else {
            2
        }
    }
    fn ordering(&self, s: &Office, j: &Job, ranks: &BTreeMap<u64, u8>, at: u64) -> Value {
        let c = self.clocks.get(&j.id);
        let base = self.base(j.id);
        let aged = self.aged(s, j.id, at);
        let effective = ranks.get(&j.id).copied();
        let reason = match (aged, effective) {
            (Some(a), Some(e)) => {
                let mut reasons = vec![match self.band(j) {
                    0 if j.phase != "work" => "自检与独验优先接续",
                    0 => "本单紧急批准",
                    1 => "被越过三次，保留先领顺位",
                    _ if self.priority.is_empty() && self.links.is_empty() => "按原计划顺序",
                    _ => "常规排队",
                }];
                if a < base {
                    reasons.push("就绪老化");
                }
                if e < a {
                    reasons.push("继承等待者优先级");
                }
                reasons.push("同档同级按就绪序号，平序按计划");
                reasons.join(" · ")
            }
            _ if self.urgent_until(j.id).is_some() => "紧急批准到期，等待重新核定".to_owned(),
            _ => "缺少有效调级依据，等待重新核定".to_owned(),
        };
        json!({"job":j.id,"group":j.group,"phase":j.phase,"base":base,"aged":aged,
            "effective":effective,"rank_reason":reason,"priority_blocked":aged.is_none(),
            "approval_event": self.priority_receipts.get(&j.id),
            "passed":c.map_or(0,|c|c.passed),"ready_seconds":c.map_or(0,|c|c.elapsed(at)),
            "order":c.map(|c|c.sequence),"band":aged.map(|_|self.band(j))})
    }
    pub(super) fn ranked_claim(&mut self, s: &Office, j: &Job, epoch: &str, at: u64) {
        let mut receipt = self.ordering(s, j, &self.ranks(s, at), at);
        receipt["run"] = json!(j.run);
        receipt["attempt"] = json!(j.attempt);
        receipt["epoch"] = json!(epoch);
        self.event("ranked_claim", &receipt);
    }
    pub(super) fn queue<'a>(&self, s: &'a Office, at: u64) -> Vec<(&'a Job, Value)> {
        let ranks = self.ranks(s, at);
        s.ordered_indices()
            .into_iter()
            .map(|i| &s.items[i])
            .filter(|j| j.state != "done")
            .map(|j| {
                let mut row = self.ordering(s, j, &ranks, at);
                row["title"] = json!(j.title);
                row["state"] = json!(j.state);
                row["after"] = json!(self.predecessors(s, j.id));
                row["approval"] = json!(self.approval(j.id));
                if matches!(j.state.as_str(), "running" | "reviewing" | "uncertain") {
                    let ticket = self.events.iter().rev().find(|r| {
                        r["op"] == "ranked_claim"
                            && r["detail"]["run"] == j.run
                            && r["detail"]["job"] == j.id
                    });
                    row["claim"] = json!(ticket);
                    if let Some(event) = ticket {
                        row["effective"] = event["detail"]["effective"].clone();
                        row["rank_reason"] = json!("在途保留领取时的顺位，等待原操作交回");
                    }
                }
                (j, row)
            })
            .collect()
    }
    pub(super) fn eligible(&self, s: &Office, j: &Job, epoch: &str, at: u64) -> bool {
        !s.replay_disputes.contains(&j.id)
            && self.workflow.reason(j, at).is_none()
            && self.sprint_reason(j, epoch, at).is_none()
            && !self.priority_blocked(j.id, at)
            && self.predecessors(s, j.id).is_empty()
            && ((self.links.is_empty() && !self.leases.iter().any(|l| l.state == "held"))
                || !self.cycle(s).contains(&j.id))
            && self.assess(j, &j.phase, epoch, at)["ready"] == true
    }
    pub(super) fn tick(&mut self, s: &Office, epoch: &str, at: u64) {
        if self.priority.is_empty() && self.links.is_empty() {
            return;
        }
        self.clocks.retain(|id, _| {
            s.items
                .iter()
                .any(|j| j.id == *id && j.state == "queued" && !j.plan.cancelled)
        });
        for j in s
            .ordered_indices()
            .into_iter()
            .map(|i| &s.items[i])
            .filter(|j| j.state == "queued" && !j.plan.cancelled)
        {
            let active = !s.paused
                && !j.plan.held
                && s.native.grant_reason(epoch, at, Some(j.group)).is_empty()
                && self.eligible(s, j, epoch, at);
            if active && !self.clocks.contains_key(&j.id) {
                self.sequence = self.sequence.saturating_add(1);
                self.clocks.insert(
                    j.id,
                    Clock {
                        sequence: self.sequence,
                        ..Default::default()
                    },
                );
            }
            if let Some(t) = self.clocks.get_mut(&j.id) {
                if t.epoch != epoch {
                    t.since = None;
                    t.epoch = epoch.into();
                }
                if active {
                    t.since.get_or_insert(at);
                } else if t.since.is_some() {
                    t.credit = t.elapsed(at);
                    t.since = None;
                }
            }
        }
    }
    pub(super) fn charged(&mut self, id: u64) {
        if let Some(granted) = self.clocks.remove(&id) {
            // All participating jobs require the one native executor seat.
            for clock in self
                .clocks
                .values_mut()
                .filter(|t| t.sequence < granted.sequence && t.since.is_some())
            {
                clock.passed = clock.passed.saturating_add(1).min(3)
            }
        }
    }
    pub(super) fn preferred(&self, s: &Office, candidates: &[usize], at: u64) -> Option<usize> {
        let ranks = self.ranks(s, at);
        candidates
            .iter()
            .copied()
            .filter(|&i| ranks.contains_key(&s.items[i].id))
            .min_by_key(|&i| {
                let j = &s.items[i];
                let c = self.clocks.get(&j.id);
                // No change of owner inside a ready blind check / review pair.
                let rank = ranks[&j.id];
                let band = self.band(j);
                // min_by_key retains the first candidate on ties. Candidate
                // order is the explicit group order, or the legacy job order.
                (band, rank, c.map_or(u64::MAX, |t| t.sequence))
            })
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn queue_pair() -> Office {
        Office {
            items: (1..=2)
                .map(|id| Job {
                    id,
                    group: id,
                    state: "queued".into(),
                    phase: "work".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    #[test]
    fn old_unbounded_emergency_needs_a_fresh_receipt_even_on_a_restored_ledger() {
        let ledger = workflow_store::MemoryLedger::default();
        let s = queue_pair();
        ledger
            .transact(|tx| {
                let mut old = Center::default();
                old.priority.insert(1, 0);
                old.event(
                    "rank",
                    &json!({"job":1,"urgent":true,"priority":0,"reason":"old"}),
                );
                old.save(tx)?;
                let at = now();
                let mut c = Center::load(tx)?;
                assert_eq!(c.preferred(&s, &[0, 1], at), Some(1));
                assert!(c.queue(&s, at)[0].1["effective"].is_null());
                assert!(!c.eligible(&s, &s.items[0], "e", at));
                let until = at + 300;
                let approved = c.rank(&s, 1, 0, true, Some(until), "fresh".into()).unwrap();
                c.event("rank", &approved);
                c.save(tx)?;
                assert!(Center::load(tx).is_err());
                tx.put("office", "priority_version", b"1".to_vec())?;
                let mut verified = Center::load(tx)?;
                assert_eq!(verified.preferred(&s, &[0, 1], until - 1), Some(0));
                assert_eq!(verified.preferred(&s, &[0, 1], until), Some(1));
                verified.events[1]["detail"]["job"] = json!(2);
                verified.save(tx)?;
                assert!(Center::load(tx).is_err());
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn titles_never_rank_a_job_or_revive_expired_inheritance() {
        let mut s = queue_pair();
        let mut c = Center::default();
        let until = now() + 90;
        let before = c.queue(&s, until)[1].1.clone();
        s.items[1].title = "P0 紧急".into();
        let after = c.queue(&s, until)[1].1.clone();
        assert_ne!(before["title"], after["title"]);
        assert_eq!(before["effective"], after["effective"]);
        assert_eq!(c.preferred(&s, &[0, 1], until), Some(0));
        let approved = c
            .rank(&s, 2, 0, true, Some(until), "temporary".into())
            .unwrap();
        c.event("rank", &approved);
        c.links.insert(2, vec![1]);
        let inherited = c.queue(&s, until - 1)[0].1.clone();
        assert_eq!(inherited["base"], 2);
        assert_eq!(inherited["effective"], 0);
        assert!(inherited["approval"].is_null());
        assert_eq!(c.queue(&s, until)[0].1["effective"], 2);
        s.items[1].plan.cancelled = true;
        assert_eq!(c.queue(&s, until - 1)[0].1["effective"], 2);
    }

    #[test]
    fn no_aging_into_emergency() {
        assert_eq!(effective_rank(4, 5400, None, 0), Some(1));
        assert_eq!(effective_rank(4, u64::MAX, None, 0), Some(1));
        assert_eq!(effective_rank(0, u64::MAX, Some(11), 10), Some(0));
        assert_eq!(effective_rank(0, 0, Some(11), 11), None);
        assert_eq!(effective_rank(0, 0, None, 0), None);
        assert_eq!(effective_rank(2, 1799, None, 0), Some(2));
        assert_eq!(effective_rank(2, 1800, None, 0), Some(1));
        assert_eq!(effective_rank(5, 1800, None, 0), None);
    }
    #[test]
    fn three_successful_overtakes_protect_the_waiter() {
        let mut c = Center::default();
        let mut s = Office::default();
        for id in 1..=5 {
            s.items.push(Job {
                id,
                group: id,
                state: "queued".into(),
                phase: "work".into(),
                ..Default::default()
            });
            c.clocks.insert(
                id,
                Clock {
                    sequence: id,
                    since: Some(1),
                    ..Default::default()
                },
            );
            c.priority.insert(id, if id == 1 { 4 } else { 1 });
        }
        for i in 1..=3 {
            assert_eq!(c.preferred(&s, &[0, i], 1), Some(i));
            c.charged(i as u64 + 1)
        }
        assert_eq!(c.preferred(&s, &[0, 4], 1), Some(0));
    }
}
