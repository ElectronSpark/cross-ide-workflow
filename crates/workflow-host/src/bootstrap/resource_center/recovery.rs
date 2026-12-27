//! Never recycle capacity from expiry or a lost acknowledgement.
use super::*;
fn disposition(pending: bool, receipt: bool, sealed: bool, epoch_ok: bool) -> &'static str {
    match (receipt, sealed) {
        (true, true) => "conflict",
        (true, false) => "settle",
        (false, true) => "release",
        (false, false) if pending && epoch_ok => "hold",
        (false, false) => "reconcile",
    }
}

impl Center {
    fn current_lease(&self, l: &admission::Lease, epoch: &str, at: u64) -> bool {
        l.epoch == epoch
            && l.until > at
            && self.live(l.grant, epoch, at)
            && self
                .pools
                .get(&l.pool)
                .is_some_and(|p| p.generation == l.generation && p.ready(at))
    }
    pub(super) fn recovery(&self, s: &Office, epoch: &str, at: u64) -> Vec<Value> {
        self.leases.iter().map(|l|{
            let owner=s.items.iter().find(|j|j.run==l.run&&j.id==l.job);
            let live=owner.is_some_and(|j|matches!(j.state.as_str(),"running"|"reviewing")) && self.current_lease(l,epoch,at);
            let done=l.state=="released";
            let sealed=l.end=="sealed";
            json!({"run":l.run,"job":l.job,"pool":l.pool,"fence":l.fence,"source":l.end,
              "decision":disposition(s.native.pending()==Some(l.run),done&&!sealed,done&&sealed,live)})
        }).collect()
    }
    pub(super) fn renew(
        &mut self,
        s: &Office,
        epoch: &str,
        run: u64,
        fences: Vec<u64>,
        until: u64,
    ) -> R<Value> {
        let at = now();
        let active = self
            .leases
            .iter()
            .filter(|l| l.run == run && l.state == "held")
            .collect::<Vec<_>>();
        if s.paused
            || s.native.pending() != Some(run)
            || !s.items.iter().any(|j| {
                j.run == run
                    && matches!(j.state.as_str(), "running" | "reviewing")
                    && !j.plan.held
                    && !j.plan.cancelled
            })
            || active.is_empty()
            || active.iter().map(|l| l.fence).ne(fences.iter().copied())
            || active.iter().any(|l| {
                !self.current_lease(l, epoch, at)
                    || until <= l.until
                    || self.valid_until(l.grant).is_none_or(|t| until > t)
                    || self
                        .pools
                        .get(&l.pool)
                        .is_none_or(|p| p.mode != "logical" && p.until < until)
            })
        {
            return Err("原票、栅栏或资格已变，不能续期".into());
        }
        for l in self.leases.iter_mut().filter(|l| l.run == run) {
            l.until = until;
        }
        Ok(json!({"run":run,"fences":fences,"until":until}))
    }
}

// Simulate retirement in a private view. A refused replacement must not undo a proven seal.
pub(in crate::bootstrap) fn can_replace(
    tx: &dyn Tx,
    s: &Office,
    idx: usize,
    grant: &gateway::Budget,
    epoch: &str,
) -> Result<bool, Error> {
    let mut c = Center::load(tx)?;
    let j = &s.items[idx];
    let at = now();
    if c.leases
        .iter()
        .filter(|l| l.run == j.run)
        .any(|l| !c.current_lease(l, epoch, at) || l.state != "held")
    {
        return Ok(false);
    }
    for l in c.leases.iter_mut().filter(|l| l.run == j.run) {
        l.state = "released".into()
    }
    let mut trial = s.clone();
    trial.native = grant.clone();
    trial.items[idx].state = "queued".into();
    Ok(c.choose(&trial, epoch) == Some(idx) && c.assess(j, &j.phase, epoch, at)["ready"] == true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn requires_positive_closure() {
        assert_eq!(disposition(true, false, false, false), "reconcile");
        assert_eq!(disposition(true, false, false, true), "hold");
        assert_eq!(disposition(true, true, true, true), "conflict");
        assert_eq!(disposition(false, true, false, false), "settle");
        assert_eq!(disposition(false, false, true, false), "release");
    }
}
