//! A Pilot operator can prepare one already reported repair for independent verification.
use super::*;

const HOLD_SECONDS: u64 = 3600;
type SeatBinding = (u64, u64, u64);

#[derive(Serialize, Deserialize)]
struct Handoff {
    grant: u64,
    scope: [u64; 3],
    worker_binding: SeatBinding,
    verifier_binding: SeatBinding,
    epoch: String,
    time: u64,
    until: u64,
}

impl Handoff {
    fn last(incident: &Incident) -> Option<Self> {
        Self::from_event(incident.log.last()?)
    }

    fn from_event(event: &Value) -> Option<Self> {
        if event["op"] != "delegate_repair" {
            return None;
        }
        let handoff: Self = serde_json::from_value(event.clone()).ok()?;
        (event["worker"].as_u64() == Some(handoff.worker_binding.0)
            && event["verifier"].as_u64() == Some(handoff.verifier_binding.0))
        .then_some(handoff)
    }

    fn current(incident: &Incident, scope: [u64; 3]) -> Option<Self> {
        Self::last(incident).filter(|handoff| handoff.scope == scope && handoff.grant != 0)
    }

    fn permits_submit(&self, incident: &Incident, actor: u64, epoch: &str, at: u64) -> bool {
        self.active_at(epoch, at)
            && actor == self.worker_binding.0
            && actor != self.verifier_binding.0
            && !incident.worked_by(self.verifier_binding.0)
    }

    fn current_verifier(
        &self,
        tx: &dyn Tx,
        actor: u64,
        epoch: &str,
    ) -> Result<Option<team::Reviewer>, Error> {
        let worker = team::reviewer(tx, actor, epoch)?;
        let verifier = team::reviewer(tx, self.verifier_binding.0, epoch)?;
        Ok((worker.matches(Some(self.worker_binding))
            && verifier.matches(Some(self.verifier_binding)))
        .then_some(verifier))
    }

    fn active_at(&self, epoch: &str, at: u64) -> bool {
        self.epoch == epoch
            && self.time <= at
            && at < self.until
            && self.until - self.time <= HOLD_SECONDS
    }
}

impl Incident {
    fn stale_delegated_verification(
        &self,
        scope: [u64; 3],
        epoch: &str,
        at: u64,
    ) -> Option<&'static str> {
        if self.state != "verifying" || self.epoch.is_empty() || self.until == 0 {
            return None;
        }
        let reason = if self.epoch != epoch {
            "原委派复验票入口代次已变，按原故障重新委派"
        } else if self.until <= at {
            "原委派复验票已到期，按原故障重新委派"
        } else {
            return None;
        };
        let ticket = self.ticket.filter(|&ticket| ticket != 0)?;
        let issued = self.issued?;
        let (repair, prior) = self.log.split_last()?;
        let handoff = Handoff::from_event(prior.last()?)?;
        (repair["op"] == "repair"
            && repair["ticket"].as_u64() == Some(ticket)
            && repair["issued"] == json!(issued)
            && repair["verifier"].as_u64() == Some(self.verifier)
            && issued.0 == self.verifier
            && handoff.scope == scope
            && handoff.epoch == self.epoch
            && handoff.verifier_binding == issued
            && handoff.worker_binding.0 != self.verifier
            && repair["worker"].as_u64() == Some(handoff.worker_binding.0)
            && handoff.grant != 0
            && repair["grant"].as_u64() == Some(handoff.grant))
        .then_some(reason)
    }
}

pub(in crate::bootstrap) fn repair_assignments(
    tx: &dyn Tx,
    s: &Office,
    actor: u64,
    epoch: &str,
) -> Result<Vec<Value>, Error> {
    let mut rows = Vec::new();
    if !s.items.is_empty() || s.paused {
        return Ok(rows);
    }
    match workflow_application::control::check_global(tx) {
        Ok(()) => {}
        Err(Error::Stopped) => return Ok(rows),
        Err(error) => return Err(error),
    }
    let center = Center::load(tx)?;
    let at = now();
    for incident in &center.incidents {
        let Some((incident, _, scope)) = center.open_repair_scope(incident.id) else {
            continue;
        };
        let Some(handoff) = Handoff::current(incident, scope) else {
            continue;
        };
        if handoff.permits_submit(incident, actor, epoch, at)
            && handoff.current_verifier(tx, actor, epoch)?.is_some()
        {
            let [id, generation, report] = scope;
            rows.push(json!({"id":id,"generation":generation,"report":report,
                "grant":handoff.grant,"verifier":handoff.verifier_binding.0,"until":handoff.until}));
        }
    }
    Ok(rows)
}

impl Center {
    fn open_repair_scope(&self, id: u64) -> Option<(&Incident, &Pool, [u64; 3])> {
        self.watch_incident(id)
            .filter(|(incident, _, _)| incident.state == "open")
    }
    fn record_delegation(
        &mut self,
        id: u64,
        event: Value,
        withdraw_verification: Option<&str>,
    ) -> R<()> {
        let incident = self
            .incidents
            .iter_mut()
            .find(|incident| incident.id == id)
            .ok_or("没有故障记录")?;
        if let Some(reason) = withdraw_verification {
            incident.withdraw(reason);
        }
        incident.log.push(event);
        Ok(())
    }

    pub(in crate::bootstrap::resource_center) fn apply_repair_delegation(
        &mut self,
        tx: &dyn Tx,
        s: &Office,
        action: Change,
        pilot: bool,
        actor: u64,
        epoch: &str,
    ) -> Result<R<Value>, Error> {
        if !pilot {
            return Ok(Err("仅限隔离演练".into()));
        }
        let (id, note) = match &action {
            Change::DelegateRepair { id, evidence, .. }
            | Change::WithdrawRepair { id, evidence, .. }
                if actor == 1 =>
            {
                (*id, evidence)
            }
            Change::SubmitRepair { id, evidence, .. } if actor != 1 => (*id, evidence),
            _ => return Ok(Err("仅限指定岗位".into())),
        };
        if let Err(error) = evidence(note) {
            return Ok(Err(error));
        }
        if !matches!(action, Change::WithdrawRepair { .. }) {
            if !s.items.is_empty() {
                return Ok(Err("仅限无工单的隔离演练".into()));
            }
            if s.paused {
                return Ok(Err("派发已暂停，请先核对停令".into()));
            }
            workflow_application::control::check_global(tx)?;
        }
        let at = now();
        if let Change::DelegateRepair {
            worker, verifier, ..
        } = action
        {
            let Some((incident, _, scope)) = self.watch_incident(id) else {
                return Ok(Err("须使用当前代离线逻辑池的原故障".into()));
            };
            let withdraw_verification = if incident.state == "open" {
                None
            } else if let Some(reason) = incident.stale_delegated_verification(scope, epoch, at) {
                Some(reason)
            } else {
                return Ok(Err(
                    "仅可委派待处置故障，或重派已到期、入口换代的原委派复验".into(),
                ));
            };
            let (Some(worker_binding), Some(verifier_binding)) = (
                team::reviewer(tx, worker, epoch)?.binding(),
                team::reviewer(tx, verifier, epoch)?.binding(),
            ) else {
                return Ok(Err("处置与复验岗位都须启用登记并持有效可写密钥".into()));
            };
            if worker == verifier || incident.worked_by(verifier) {
                return Ok(Err("复验岗位须独立，历次处置人不得复验".into()));
            }
            let grant = s.revision.checked_add(1).ok_or(Error::SequenceExhausted)?;
            let until = at
                .checked_add(HOLD_SECONDS)
                .ok_or(Error::SequenceExhausted)?;
            let mut event = serde_json::to_value(Handoff {
                grant,
                scope,
                worker_binding,
                verifier_binding,
                epoch: epoch.into(),
                time: at,
                until,
            })
            .map_err(|_| Error::InvalidData)?;
            event["op"] = json!("delegate_repair");
            event["worker"] = json!(worker);
            event["verifier"] = json!(verifier);
            event["evidence"] = json!(note);
            return Ok(self
                .record_delegation(id, event, withdraw_verification)
                .map(|()| json!({"id":id,"grant":grant,"worker":worker,"verifier":verifier})));
        }

        let Some((incident, _, scope)) = self.open_repair_scope(id) else {
            return Ok(Err("须使用当前代离线逻辑池的原故障".into()));
        };
        let Some(handoff) = Handoff::current(incident, scope) else {
            return Ok(Err("原故障没有当前处置授权".into()));
        };
        match action {
            Change::WithdrawRepair { grant, .. } if grant == handoff.grant => Ok(self
                .record_delegation(
                    id,
                    json!({"time":at,"op":"withdraw_repair","grant":grant,"evidence":note}),
                    None,
                )
                .map(|()| json!({"id":id,"grant":grant,"withdrawn":true}))),
            Change::SubmitRepair {
                grant, evidence, ..
            } if grant == handoff.grant && handoff.permits_submit(incident, actor, epoch, at) => {
                let Some(verifier) = handoff.current_verifier(tx, actor, epoch)? else {
                    return Ok(Err("处置或复验岗位已变更，请重新授权".into()));
                };
                let ticket = s.revision.checked_add(1).ok_or(Error::SequenceExhausted)?;
                Ok(self.open_repair(id, ticket, evidence, &verifier, epoch, Some((actor, grant))))
            }
            _ => Ok(Err("处置授权不符或已失效".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_application::team::{decisions::Decisions, inbox::Inbox};
    use workflow_store::MemoryLedger;

    const EPOCH: &str = "test-epoch";
    const NEXT_EPOCH: &str = "test-next-epoch";

    fn seats(db: &MemoryLedger, worker_credential: u64) {
        seats_for_epoch(db, worker_credential, EPOCH);
    }

    fn seats_for_epoch(db: &MemoryLedger, worker_credential: u64, epoch: &str) {
        let registry = json!({
            "4":{"identity":1,"credential":worker_credential,"epoch":epoch,"writable":true},
            "5":{"identity":1,"credential":1,"epoch":EPOCH,"writable":true},
            "6":{"identity":1,"credential":1,"epoch":epoch,"writable":true},
        });
        db.transact(|tx| {
            tx.put(
                "office",
                "seat_registry",
                serde_json::to_vec(&registry).unwrap(),
            )
        })
        .unwrap();
    }

    fn delegate(worker: u64, verifier: u64) -> Value {
        json!({"op":"delegate_repair","id":1,"worker":worker,"verifier":verifier,"evidence":"test handoff"})
    }

    fn call(db: &MemoryLedger, office: &mut Office, actor: u64, body: Value) -> R<Value> {
        call_for_epoch(db, office, actor, EPOCH, body)
    }

    fn call_for_epoch(
        db: &MemoryLedger,
        office: &mut Office,
        actor: u64,
        epoch: &str,
        body: Value,
    ) -> R<Value> {
        db.transact(|tx| {
            let result = apply(tx, office, &body, true, epoch, actor)?;
            if result.is_ok() {
                office.put(tx)?;
            }
            Ok(result)
        })
        .unwrap()
    }

    fn office_with_incident() -> (MemoryLedger, Office) {
        let db = MemoryLedger::default();
        let mut office = Office::default();
        let mut inbox = Inbox::default();
        for actor in [4, 5, 6] {
            inbox
                .apply(
                    1,
                    &json!({"op":"inbox_role","role":actor,"active":true}),
                    now(),
                )
                .unwrap();
        }
        db.transact(|tx| {
            let team = json!({"inbox":inbox,"decisions":Decisions::default()});
            tx.put("team", "v1", serde_json::to_vec(&team).unwrap())?;
            super::super::tests::fixture().save(tx)
        })
        .unwrap();
        seats(&db, 1);
        db.transact(|tx| office.put(tx)).unwrap();
        (db, office)
    }

    fn job() -> Job {
        Job {
            id: 1,
            group: 1,
            state: "queued".into(),
            ..Job::default()
        }
    }

    fn verify(ticket: u64, passed: bool) -> Value {
        json!({"op":"verify_repair","id":1,"ticket":ticket,"passed":passed,"evidence":"test independent check"})
    }

    fn submit(grant: u64) -> Value {
        json!({"op":"submit_repair","id":1,"grant":grant,"evidence":"test correction"})
    }

    fn submitted_ticket(db: &MemoryLedger, office: &mut Office) -> u64 {
        let grant = call(db, office, 1, delegate(4, 5)).unwrap()["grant"]
            .as_u64()
            .unwrap();
        call(db, office, 4, submit(grant)).unwrap()["ticket"]
            .as_u64()
            .unwrap()
    }

    fn snapshot(db: &MemoryLedger) -> (u64, Vec<u8>, Vec<u8>) {
        db.transact(|tx| {
            Ok((
                tx.revision(),
                tx.get("office", "v1")?.unwrap(),
                tx.get("office", KEY)?.unwrap(),
            ))
        })
        .unwrap()
    }

    #[test]
    fn the_pilot_handoff_requires_current_roles_and_cannot_replace_verification() {
        let (db, mut office) = office_with_incident();

        assert!(call(&db, &mut office, 4, delegate(4, 5)).is_err());
        assert!(call(&db, &mut office, 1, delegate(4, 4)).is_err());
        assert_eq!(
            db.transact(|tx| tx.get("office", REPAIR_DELEGATION_VERSION_KEY)),
            Ok(None)
        );
        let first = call(&db, &mut office, 1, delegate(4, 5)).unwrap()["grant"]
            .as_u64()
            .unwrap();
        db.transact(|tx| {
            assert_eq!(
                tx.get("office", REPAIR_DELEGATION_VERSION_KEY)?,
                Some(b"1".to_vec())
            );
            let raw: Value = serde_json::from_slice(&tx.get("office", "v1")?.unwrap()).unwrap();
            assert_eq!(
                raw["reader_features"]["features"],
                json!(["repair-delegation-v1"])
            );
            assert_eq!(Office::get(tx)?.revision, first);
            Ok(())
        })
        .unwrap();
        let submit =
            |grant| json!({"op":"submit_repair","id":1,"grant":grant,"evidence":"test correction"});
        assert!(call(&db, &mut office, 5, submit(first)).is_err());
        office.paused = true;
        assert!(call(&db, &mut office, 1, delegate(4, 5)).is_err());
        assert!(call(&db, &mut office, 4, submit(first)).is_err());
        office.items.push(job());
        call(
            &db,
            &mut office,
            1,
            json!({"op":"withdraw_repair","id":1,"grant":first,"evidence":"test stop"}),
        )
        .unwrap();
        office.paused = false;
        assert!(call(&db, &mut office, 1, delegate(4, 5)).is_err());
        assert!(
            call(
                &db,
                &mut office,
                1,
                json!({"op":"repair","id":1,"verifier":5,"evidence":"test legacy route"})
            )
            .is_err()
        );
        office.items.clear();
        assert!(call(&db, &mut office, 4, submit(first)).is_err());

        let rotated = call(&db, &mut office, 1, delegate(4, 5)).unwrap()["grant"]
            .as_u64()
            .unwrap();
        seats(&db, 2);
        assert!(call(&db, &mut office, 4, submit(rotated)).is_err());
        let current = call(&db, &mut office, 1, delegate(4, 5)).unwrap()["grant"]
            .as_u64()
            .unwrap();
        let result = call(&db, &mut office, 4, submit(current)).unwrap();
        let ticket = result["ticket"].as_u64().unwrap();
        assert_eq!(ticket, current + 1);
        assert_eq!(result["verifier"], 5);
        assert!(call(&db, &mut office, 4, submit(current)).is_err());
        office.items.push(job());
        db.transact(|tx| office.put(tx)).unwrap();
        assert!(call(&db, &mut office, 5, verify(ticket, true)).is_err());
        db.transact(|tx| {
            let center = Center::load(tx)?;
            let incident = &center.incidents[0];
            assert_eq!(incident.state, "verifying");
            assert!(!center.pools[&incident.pool].online);
            let entry = incident.log.last().unwrap();
            assert_eq!(entry["op"], "repair");
            assert_eq!(entry["worker"], 4);
            assert_eq!(entry["grant"], current);
            assert_eq!(entry["evidence"], "test correction");
            Ok(())
        })
        .unwrap();
        let reject_repair = verify(ticket, false);
        assert!(call(&db, &mut office, 4, reject_repair.clone()).is_err());
        call(&db, &mut office, 5, reject_repair).unwrap();
        office.items.clear();
        assert!(call(&db, &mut office, 1, delegate(5, 4)).is_err());
        assert!(
            call(
                &db,
                &mut office,
                1,
                json!({"op":"repair","id":1,"verifier":4,"evidence":"test legacy route"})
            )
            .is_err()
        );
        db.transact(|tx| {
            tx.put("office", REPAIR_DELEGATION_VERSION_KEY, b"2".to_vec())?;
            assert_eq!(Office::get(tx), Err(Error::InvalidData));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_never_delegated_incident_keeps_the_legacy_path_with_work_present() {
        let (db, mut office) = office_with_incident();
        office.items.push(job());
        let ticket = call(
            &db,
            &mut office,
            1,
            json!({"op":"repair","id":1,"verifier":5,"evidence":"test legacy route"}),
        )
        .unwrap()["ticket"]
            .as_u64()
            .unwrap();
        call(&db, &mut office, 5, verify(ticket, true)).unwrap();
        db.transact(|tx| {
            let center = Center::load(tx)?;
            assert_eq!(center.incidents[0].state, "verified");
            assert!(center.pools[&center.incidents[0].pool].online);
            assert_eq!(tx.get("office", REPAIR_DELEGATION_VERSION_KEY)?, None);
            assert!(Office::get(tx).is_ok());
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn expiry_redelegates_only_after_validation_and_commits_one_handoff() {
        let (db, mut office) = office_with_incident();
        let old_ticket = submitted_ticket(&db, &mut office);
        let active = snapshot(&db);
        assert!(call(&db, &mut office, 1, delegate(4, 5)).is_err());
        assert_eq!(snapshot(&db), active);

        db.transact(|tx| {
            let mut center = Center::load(tx)?;
            let (incident, _, scope) = center.watch_incident(1).unwrap();
            assert_eq!(
                incident.stale_delegated_verification(scope, EPOCH, incident.until - 1),
                None
            );
            assert!(
                incident
                    .stale_delegated_verification(scope, EPOCH, incident.until)
                    .is_some()
            );
            center.incidents[0].until = now();
            center.save(tx)
        })
        .unwrap();
        let expired = snapshot(&db);
        assert!(call(&db, &mut office, 4, delegate(4, 5)).is_err());
        assert!(call(&db, &mut office, 1, delegate(5, 4)).is_err());
        assert!(call(&db, &mut office, 1, delegate(4, 7)).is_err());
        let mut missing_evidence = delegate(4, 5);
        missing_evidence["evidence"] = json!("");
        assert!(call(&db, &mut office, 1, missing_evidence).is_err());
        assert_eq!(snapshot(&db), expired);

        let aborted: Result<(), Error> = db.transact(|tx| {
            let mut state = Office::get(tx)?;
            assert!(apply(tx, &state, &delegate(4, 5), true, EPOCH, 1)?.is_ok());
            state.put(tx)?;
            Err(Error::InvalidData)
        });
        assert_eq!(aborted, Err(Error::InvalidData));
        assert_eq!(snapshot(&db), expired);

        let new_grant = call(&db, &mut office, 1, delegate(4, 5)).unwrap()["grant"]
            .as_u64()
            .unwrap();
        assert_eq!(snapshot(&db).0, expired.0 + 1);
        db.transact(|tx| {
            let center = Center::load(tx)?;
            let (incident, pool, scope) = center.open_repair_scope(1).unwrap();
            assert_eq!(scope, [1, 1, 1]);
            assert!(!pool.online);
            assert_eq!(incident.ticket, None);
            assert_eq!(incident.issued, None);
            let (new, prior) = incident.log.split_last().unwrap();
            assert_eq!(new["grant"], new_grant);
            assert_eq!(prior.last().unwrap()["op"], "withdraw");
            assert_eq!(prior.last().unwrap()["ticket"], old_ticket);
            assert_eq!(
                repair_assignments(tx, &office, 4, EPOCH)?[0]["grant"],
                new_grant
            );
            assert!(repair_assignments(tx, &office, 5, EPOCH)?.is_empty());
            Ok(())
        })
        .unwrap();
        let new_ticket = call(&db, &mut office, 4, submit(new_grant)).unwrap()["ticket"]
            .as_u64()
            .unwrap();
        assert_ne!(old_ticket, new_ticket);
        assert!(call(&db, &mut office, 5, verify(old_ticket, true)).is_err());
        assert!(call(&db, &mut office, 4, verify(new_ticket, true)).is_err());
        call(&db, &mut office, 5, verify(new_ticket, true)).unwrap();
        assert_eq!(
            db.transact(|tx| watch_projection(tx, [1, 1, 1]))
                .unwrap()
                .unwrap()["online"],
            true
        );
    }

    #[test]
    fn an_entry_epoch_change_leaves_other_tickets_alone() {
        let (db, mut office) = office_with_incident();
        let old_ticket = submitted_ticket(&db, &mut office);
        let pool = db
            .transact(|tx| Ok(Center::load(tx)?.incidents[0].pool.clone()))
            .unwrap();
        call(&db, &mut office, 1, json!({"op":"fault","pool":pool,"generation":1,"cause":"separate fault","evidence":"test observation"})).unwrap();
        let legacy = call(
            &db,
            &mut office,
            1,
            json!({"op":"repair","id":2,"verifier":5,"evidence":"test manual repair"}),
        )
        .unwrap();
        seats_for_epoch(&db, 2, NEXT_EPOCH);
        let existing = snapshot(&db);
        let mut legacy_handoff = delegate(4, 6);
        legacy_handoff["id"] = json!(2);
        assert!(call_for_epoch(&db, &mut office, 1, NEXT_EPOCH, legacy_handoff).is_err());
        assert_eq!(snapshot(&db), existing);

        let new_grant =
            call_for_epoch(&db, &mut office, 1, NEXT_EPOCH, delegate(4, 6)).unwrap()["grant"]
                .as_u64()
                .unwrap();
        let new_ticket = call_for_epoch(&db, &mut office, 4, NEXT_EPOCH, submit(new_grant))
            .unwrap()["ticket"]
            .as_u64()
            .unwrap();
        assert!(call_for_epoch(&db, &mut office, 6, NEXT_EPOCH, verify(old_ticket, true)).is_err());
        assert!(call_for_epoch(&db, &mut office, 5, NEXT_EPOCH, verify(new_ticket, true)).is_err());
        call_for_epoch(&db, &mut office, 6, NEXT_EPOCH, verify(new_ticket, true)).unwrap();
        let before: Value = serde_json::from_slice(&existing.2).unwrap();
        let after: Value = serde_json::from_slice(&snapshot(&db).2).unwrap();
        assert_eq!(after["incidents"][0]["state"], "verified");
        assert_eq!(after["incidents"][1], before["incidents"][1]);
        assert_eq!(after["incidents"][1]["ticket"], legacy["ticket"]);
        assert_eq!(
            db.transact(|tx| watch_projection(tx, [1, 1, 1]))
                .unwrap()
                .unwrap()["online"],
            false
        );
    }

    #[test]
    fn handoff_is_active_only_inside_its_epoch_and_bounded_interval() {
        let time = 10;
        let until = time + HOLD_SECONDS;
        let mut handoff = Handoff {
            grant: 1,
            scope: [1, 1, 1],
            worker_binding: (4, 1, 1),
            verifier_binding: (5, 1, 1),
            epoch: EPOCH.into(),
            time,
            until,
        };
        assert!(!handoff.active_at(EPOCH, time - 1));
        assert!(handoff.active_at(EPOCH, time));
        assert!(handoff.active_at(EPOCH, until - 1));
        assert!(!handoff.active_at(EPOCH, until));
        assert!(!handoff.active_at("other-epoch", time));
        handoff.until += 1;
        assert!(!handoff.active_at(EPOCH, time));
    }
}
