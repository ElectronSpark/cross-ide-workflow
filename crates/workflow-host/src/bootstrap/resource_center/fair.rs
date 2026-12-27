//! Only queued work can yield its place. A live process always keeps the original ticket.
use super::*;
fn age_rank(base: u8, waited: u64) -> u8 {
    if base == 0 {
        return 0;
    }
    let steps = u8::try_from(waited / 1800).unwrap_or(u8::MAX);
    base.min(4).saturating_sub(steps).max(1)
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
        reason: String,
    ) -> R<Value> {
        evidence(&reason)?;
        if priority > 4
            || (priority == 0) != urgent
            || !s
                .items
                .iter()
                .any(|j| j.id == job && j.state == "queued" && !j.plan.cancelled)
        {
            return Err("请核对队列与紧急批准。仅主控可逐单确认 P0".into());
        }
        self.priority.insert(job, priority);
        Ok(json!({"job":job,"priority":priority,"urgent":urgent,"reason":reason}))
    }
    fn base(&self, job: u64) -> u8 {
        self.priority.get(&job).copied().unwrap_or(2)
    }
    fn ranks(&self, s: &Office, at: u64) -> BTreeMap<u64, u8> {
        let mut out = s
            .items
            .iter()
            .filter(|j| j.state != "done")
            .map(|j| {
                let elapsed = self.clocks.get(&j.id).map_or(0, |c| c.elapsed(at));
                (j.id, age_rank(self.base(j.id), elapsed))
            })
            .collect();
        self.inherited(s, &mut out);
        out
    }
    pub(super) fn queue<'a>(&self, s: &'a Office, at: u64) -> Vec<(&'a Job, Value)> {
        let ranks = self.ranks(s, at);
        s.ordered_indices().into_iter()
            .map(|i| &s.items[i])
            .filter(|j| j.state != "done")
            .map(|j| {
                let c = self.clocks.get(&j.id);
                let row = json!({"job":j.id,"group":j.group,"phase":j.phase,"state":j.state,"base":self.base(j.id),"effective":ranks[&j.id],"after":self.predecessors(s,j.id),
                    "passed":c.map_or(0,|c|c.passed),"ready_seconds":c.map_or(0,|c|c.elapsed(at)),"order":c.map(|c|c.sequence)});
                (j, row)
            }).collect()
    }
    pub(super) fn eligible(&self, s: &Office, j: &Job, epoch: &str, at: u64) -> bool {
        self.predecessors(s, j.id).is_empty()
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
        candidates.iter().copied().min_by_key(|&i| {
            let j = &s.items[i];
            let c = self.clocks.get(&j.id);
            // No change of owner inside a ready blind check / review pair.
            let rank = ranks[&j.id];
            let band = if j.phase != "work" || self.base(j.id) == 0 {
                0
            } else if c.is_some_and(|t| t.passed >= 3) {
                1
            } else {
                2
            };
            // min_by_key retains the first candidate on ties. Candidate
            // order is the explicit group order, or the legacy job order.
            (band, rank, c.map_or(u64::MAX, |t| t.sequence))
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_aging_into_emergency() {
        assert_eq!(age_rank(4, 5400), 1);
        assert_eq!(age_rank(4, u64::MAX), 1);
        assert_eq!(age_rank(0, u64::MAX), 0);
        assert_eq!(age_rank(2, 1799), 2);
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
