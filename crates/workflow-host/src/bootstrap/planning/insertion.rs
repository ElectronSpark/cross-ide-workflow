//! Insert newly registered escalation work before its original target.
use super::*;
use workflow_application::resources::{Phase, logical_seat};

impl Office {
    pub(in crate::bootstrap) fn stage_before(
        &mut self,
        tx: &dyn Tx,
        parent: u64,
        ids: &[u64],
        reason: &str,
    ) -> Result<R<()>, Error> {
        let reason = reason.trim();
        let at = now();
        if reason.is_empty()
            || reason.chars().count() > 400
            || reason.chars().any(char::is_control)
            || team::filter::sensitive(reason)
            || !self.check_orders()
        {
            return Ok(Err("请核对原排程和脱敏改序依据".into()));
        }
        // A staged insert has no authority to retire any recorded grant or
        // reconcile a reservation. An unexpired grant also blocks a cold epoch.
        if self.paused
            || !self.issue.is_empty()
            || self.native.order_locked("")
            || (self.native.expires() > at && self.native.recorded_scope().is_some())
            || self
                .items
                .iter()
                .any(|job| matches!(job.state.as_str(), "running" | "reviewing" | "uncertain"))
            || logical_seat(tx, "office-codex")?
                .is_some_and(|(_, state)| !matches!(state, Phase::Done | Phase::Cancelled))
            || !validation::idle(tx)?
        {
            return Ok(Err("请先核清停令、在途和通道额度".into()));
        }
        let Some(first) = self.items.len().checked_sub(ids.len()) else {
            return Ok(Err("请提供本次新登记的独立目标".into()));
        };
        let before = self.unfinished_groups();
        let Some(previous) = before.strip_suffix(ids) else {
            return Ok(Err("本次新目标须连续位于原队尾".into()));
        };
        let Some(index) = previous.iter().position(|&id| id == parent) else {
            return Ok(Err("找不到未完成的父目标".into()));
        };
        if ids.is_empty()
            || self
                .orders
                .iter()
                .any(|order| order.groups.iter().any(|id| ids.contains(id)))
            || self.items[first..]
                .iter()
                .zip(ids)
                .enumerate()
                .any(|(offset, (job, &id))| {
                    id != (first + offset + 1) as u64
                        || job.id != id
                        || job.group != id
                        || job.state != "queued"
                        || job.phase != "work"
                        || job.task != 0
                        || job.run != 0
                        || job.attempt != 0
                        || job.plan.held
                        || job.plan.cancelled
                })
        {
            return Ok(Err("新目标须连续、独立、排队且未领取".into()));
        }
        let groups = [&previous[..index], ids, &previous[index..]].concat();
        if !command_center::order_audit_ok(tx)? {
            return Ok(Err("审批历史异常，请保留原件".into()));
        }
        if !resource_center::order_ok(tx, self, &groups)? {
            return Ok(Err("前置关系或在途租约禁止改序".into()));
        }
        self.revision
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        let version = self
            .order_version()
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        // Office::put advances the revision and validates the complete history.
        self.orders.push(Order {
            version,
            revision: self.revision,
            at,
            before,
            groups,
            reason: reason.into(),
        });
        Ok(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_store::MemoryLedger;

    fn job(id: u64, group: u64, state: &str) -> Job {
        Job {
            id,
            group,
            state: state.into(),
            phase: "work".into(),
            ..Job::default()
        }
    }

    fn fixture() -> Office {
        let mut office = Office {
            revision: 5,
            items: vec![
                job(1, 1, "done"),
                job(2, 1, "returned"),
                job(3, 3, "queued"),
            ],
            ..Office::default()
        };
        office.test_order(vec![3, 1]);
        office.revision += 1;
        office
            .items
            .extend([job(4, 4, "queued"), job(5, 5, "queued")]);
        office
    }

    #[test]
    fn inserts_only_new_tail_goals_before_original_target_and_round_trips() {
        let ledger = MemoryLedger::default();
        let mut office = fixture();
        let before = office.clone();
        ledger
            .transact(|tx| {
                office
                    .stage_before(tx, 1, &[4, 5], "原上报的设计与复核")?
                    .unwrap();
                office.put(tx)
            })
            .unwrap();
        let saved = ledger.transact(|tx| Office::get(tx)).unwrap();
        assert_eq!(saved.items, before.items);
        assert_eq!(saved.orders[0], before.orders[0]);
        assert_eq!(saved.orders[1].before, vec![3, 1, 4, 5]);
        assert_eq!(saved.unfinished_groups(), vec![3, 4, 5, 1]);
        assert_eq!(saved.native, before.native);
        assert!(saved.check_orders());
    }

    #[test]
    fn denies_invalid_parents_non_tail_children_and_locked_budget() {
        let ledger = MemoryLedger::default();
        ledger
            .transact(|tx| {
                for (parent, ids) in [
                    (2, vec![4, 5]),
                    (1, vec![5, 4]),
                    (4, vec![4, 5]),
                    (1, vec![]),
                ] {
                    let mut office = fixture();
                    let before = office.clone();
                    assert!(office.stage_before(tx, parent, &ids, "原案核对")?.is_err());
                    assert_eq!(office, before);
                }
                let mut office = fixture();
                office.items[4].group = 4;
                let before = office.clone();
                assert!(office.stage_before(tx, 1, &[4, 5], "原案核对")?.is_err());
                assert_eq!(office, before);

                let mut office = fixture();
                let at = now();
                office
                    .native
                    .apply(
                        &json!({"op":"codex_budget","version":0,"limit":2,
                "until":at+600,"groups":[3],"evidence":"合成通道额度"}),
                        "old-epoch",
                        at,
                        &[3, 1],
                    )
                    .unwrap();
                let before = office.clone();
                assert!(office.stage_before(tx, 1, &[4, 5], "原案核对")?.is_err());
                assert_eq!(office, before);
                Ok(())
            })
            .unwrap();
    }
}
