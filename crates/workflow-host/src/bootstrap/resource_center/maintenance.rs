//! Discovery and verification never mint usage rights.
use super::*;
mod delegate;
pub(in crate::bootstrap) use delegate::repair_assignments;

fn repair_key(pool: &str, generation: u64, incident: u64) -> String {
    format!("{pool}/{generation}/{incident}")
}

#[derive(Serialize, Deserialize)]
pub(super) struct Incident {
    id: u64,
    key: String,
    pool: String,
    generation: u64,
    cause: String,
    state: String,
    jobs: BTreeSet<u64>,
    log: Vec<Value>,
    verifier: u64,
    epoch: String,
    until: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ticket: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issued: Option<(u64, u64, u64)>,
}
impl Incident {
    fn has_delegation(&self) -> bool {
        self.log.iter().any(|entry| {
            matches!(
                entry["op"].as_str(),
                Some("delegate_repair" | "withdraw_repair")
            ) || (entry["op"] == "repair"
                && (entry.get("worker").is_some() || entry.get("grant").is_some()))
        })
    }

    fn worked_by(&self, actor: u64) -> bool {
        self.log
            .iter()
            .any(|entry| entry["op"] == "repair" && entry["worker"].as_u64() == Some(actor))
    }

    fn eligible(&self, reviewer: &team::Reviewer, epoch: &str, at: u64) -> bool {
        self.state == "verifying"
            && self.epoch == epoch
            && self.until > at
            && self.ticket.is_some_and(|id| id != 0)
            && !self.worked_by(self.verifier)
            && self
                .issued
                .is_some_and(|binding| binding.0 == self.verifier)
            && reviewer.matches(self.issued)
    }
    fn withdraw(&mut self, reason: &str) {
        self.log.push(
            json!({"time":now(),"op":"withdraw","verifier":self.verifier,
            "ticket":self.ticket,"evidence":reason}),
        );
        self.state = "open".into();
        self.ticket = None;
        self.issued = None;
    }
}
impl Center {
    pub(super) fn has_repair_delegation(&self, id: u64) -> bool {
        self.incidents
            .iter()
            .any(|incident| incident.id == id && incident.has_delegation())
    }

    fn watch_incident(&self, id: u64) -> Option<(&Incident, &Pool, [u64; 3])> {
        let mut by_id = self.incidents.iter().filter(|incident| incident.id == id);
        let incident = by_id.next()?;
        let pool = self.pools.get(&incident.pool)?;
        if id == 0
            || by_id.next().is_some()
            || incident.generation == 0
            || pool.generation != incident.generation
            || pool.name != incident.pool
            || pool.mode != "logical"
        {
            return None;
        }
        match incident.state.as_str() {
            "open" | "verifying" if !pool.online => {}
            "verified" => {}
            _ => return None,
        }
        let reports = incident
            .log
            .iter()
            .filter(|event| event.get("op").and_then(Value::as_str) == Some("reported"))
            .count();
        let report = u64::try_from(reports).ok()?;
        (report != 0).then_some((incident, pool, [id, incident.generation, report]))
    }

    pub(super) fn faulty(&self, name: &str) -> bool {
        self.incidents
            .iter()
            .any(|i| i.pool == name && i.state != "verified")
    }
    pub(super) fn fault(
        &mut self,
        s: &Office,
        epoch: &str,
        pool: String,
        generation: u64,
        cause: String,
        note: String,
    ) -> R<Value> {
        evidence(&note)?;
        let cause = evidence(&cause)?.to_string();
        let p = self.pools.get(&pool).ok_or("请使用规范池名")?;
        if p.generation != generation || p.mode != "logical" {
            return Err("只能维护当前代逻辑池".into());
        }
        let at = now();
        let affected = self.dependencies(s, epoch, at)["reverse"][&pool]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|r| r["job"].as_u64())
            .collect::<BTreeSet<_>>();
        let idx = self
            .incidents
            .iter()
            .position(|i| {
                i.pool == pool
                    && i.generation == generation
                    && i.cause == cause
                    && i.state != "verified"
            })
            .unwrap_or(self.incidents.len());
        if idx == self.incidents.len() {
            let id = idx as u64 + 1;
            self.incidents.push(Incident {
                id,
                key: repair_key(&pool, generation, id),
                pool: pool.clone(),
                generation,
                cause,
                state: "open".into(),
                jobs: BTreeSet::new(),
                log: vec![],
                verifier: 0,
                epoch: String::new(),
                until: 0,
                ticket: None,
                issued: None,
            })
        }
        let i = &mut self.incidents[idx];
        i.jobs.extend(affected);
        if i.state == "verifying" {
            i.withdraw("故障再次报告，须重新复验");
        }
        i.state = "open".into();
        i.log
            .push(json!({"time":at,"op":"reported","evidence":note}));
        self.resumes.remove(&pool);
        self.pools.get_mut(&pool).ok_or("未知池")?.online = false;
        Ok(json!({"id":i.id,"pool":pool,"key":i.key,"jobs":i.jobs}))
    }
    pub(super) fn repair(
        &mut self,
        id: u64,
        ticket: u64,
        note: String,
        reviewer: &team::Reviewer,
        epoch: &str,
    ) -> R<Value> {
        self.open_repair(id, ticket, note, reviewer, epoch, None)
    }

    fn open_repair(
        &mut self,
        id: u64,
        ticket: u64,
        note: String,
        reviewer: &team::Reviewer,
        epoch: &str,
        delegated: Option<(u64, u64)>,
    ) -> R<Value> {
        evidence(&note)?;
        let binding = reviewer
            .binding()
            .ok_or("请先登记、启用复验岗位并在本次启动后发放可写密钥")?;
        let verifier = binding.0;
        let at = now();
        let i = self
            .incidents
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or("没有故障记录")?;
        if delegated.is_none() && i.has_delegation() {
            return Err("该故障已有处置交接记录，请沿原故障重新委派".into());
        }
        if !(2..=1_000_000).contains(&verifier)
            || verifier == antigravity::ACTOR
            || i.worked_by(verifier)
            || delegated.is_some_and(|(worker, _)| worker == verifier)
            || !(i.state == "open"
                || i.state == "verifying"
                    && (i.epoch != epoch
                        || i.until <= at
                        || i.ticket.is_none()
                        || i.issued.is_none()))
        {
            return Err("请核对故障状态与独立复验岗位".into());
        }
        if i.state == "verifying" {
            i.withdraw("上轮已过期、换代或缺少绑定，按原故障补位");
        }
        i.state = "verifying".into();
        i.verifier = verifier;
        i.ticket = Some(ticket);
        i.issued = Some(binding);
        i.epoch = epoch.to_string();
        i.until = at + 3600;
        let mut entry = json!({"time":at,"op":"repair","verifier":verifier,"ticket":ticket,"issued":binding,"evidence":note});
        if let Some((worker, grant)) = delegated {
            entry["worker"] = json!(worker);
            entry["grant"] = json!(grant);
        }
        i.log.push(entry);
        Ok(json!({"id":id,"pool":i.pool,"verifier":verifier,"ticket":ticket}))
    }
    pub(super) fn verify(
        &mut self,
        id: u64,
        ticket: u64,
        passed: bool,
        note: String,
        reviewer: &team::Reviewer,
        epoch: &str,
    ) -> R<Value> {
        evidence(&note)?;
        let at = now();
        let idx = self
            .incidents
            .iter()
            .position(|i| i.id == id && i.ticket == Some(ticket) && i.eligible(reviewer, epoch, at))
            .ok_or("须由原指派岗位持本轮有效复验票提交")?;
        let pool = self.incidents[idx].pool.clone();
        if passed && self.held(&pool) > 0 {
            return Err("原占用未核销".into());
        }
        let i = &mut self.incidents[idx];
        let actor = i.verifier;
        i.log
            .push(json!({"time":at,"op":"verify","actor":actor,"ticket":ticket,"passed":passed,"evidence":note}));
        i.state = if passed { "verified" } else { "open" }.into();
        i.ticket = None;
        i.issued = None;
        if passed && !self.faulty(&pool) {
            let p = self.pools.get_mut(&pool).ok_or("缺少原池")?;
            if p.generation != self.incidents[idx].generation {
                return Err("资源已换代".into());
            }
            p.online = true;
        }
        Ok(json!({"id":id,"passed":passed,"actor":actor,"ticket":ticket}))
    }
}

/// Scope a new observer to one report of an open, offline logical-pool incident.
pub(in crate::bootstrap) fn watch_scope(tx: &dyn Tx, id: u64) -> Result<Option<[u64; 3]>, Error> {
    let center = Center::load(tx)?;
    Ok(center
        .watch_incident(id)
        .filter(|(incident, _, _)| incident.state == "open")
        .map(|(_, _, scope)| scope))
}

/// Project only the incident state visible to an already authorized observer.
pub(in crate::bootstrap) fn watch_projection(
    tx: &dyn Tx,
    scope: [u64; 3],
) -> Result<Option<Value>, Error> {
    let center = Center::load(tx)?;
    let Some((incident, pool, current)) = center.watch_incident(scope[0]) else {
        return Ok(None);
    };
    if current != scope {
        return Ok(None);
    }
    let [id, generation, report] = current;
    Ok(Some(json!({
        "id": id,
        "generation": generation,
        "report": report,
        "state": incident.state,
        "online": pool.online,
        "affected": incident.jobs.len(),
    })))
}

pub(in crate::bootstrap) fn assigned(
    tx: &dyn Tx,
    actor: u64,
    epoch: &str,
) -> Result<Vec<Value>, Error> {
    let at = now();
    let reviewer = team::reviewer(tx, actor, epoch)?;
    Ok(Center::load(tx)?.incidents.into_iter().filter(|i|i.eligible(&reviewer, epoch, at))
      .map(|i|json!({"id":i.id,"pool":i.pool,"generation":i.generation,"cause":i.cause,"until":i.until,"ticket":i.ticket,"repair":i.log.last()})).collect())
}

pub(in crate::bootstrap) fn withdraw_reviewer(
    tx: &mut dyn Tx,
    actor: u64,
    reason: &str,
) -> Result<bool, Error> {
    let mut center = Center::load(tx)?;
    let mut changed = false;
    for item in &mut center.incidents {
        if item.state == "verifying" && item.verifier == actor {
            item.withdraw(reason);
            changed = true;
        }
    }
    if changed {
        center.save(tx)?;
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_store::MemoryLedger;

    const POOL: &str = "test-builder";

    fn report(center: &mut Center) {
        center
            .fault(
                &Office::default(),
                "test-epoch",
                POOL.into(),
                1,
                "test outage".into(),
                "test observation".into(),
            )
            .unwrap();
    }

    pub(super) fn fixture() -> Center {
        let mut center = Center::default();
        center
            .register(
                Pool {
                    name: POOL.into(),
                    aliases: vec![],
                    mode: "logical".into(),
                    capacity: 1,
                    unit: "slot".into(),
                    online: true,
                    generation: 1,
                    until: 0,
                    evidence: "test setup".into(),
                },
                true,
            )
            .unwrap();
        report(&mut center);
        center
    }

    #[test]
    fn observer_reads_only_its_original_report() {
        let db = MemoryLedger::default();
        let mut center = fixture();
        center.incidents[0].jobs.extend([12, 14]);
        db.transact(|tx| center.save(tx)).unwrap();
        let scope = [1, 1, 1];
        let revision = db.transact(|tx| Ok(tx.revision())).unwrap();
        assert_eq!(db.transact(|tx| watch_scope(tx, 1)), Ok(Some(scope)));
        assert_eq!(db.transact(|tx| watch_scope(tx, 2)), Ok(None));
        assert_eq!(
            db.transact(|tx| watch_projection(tx, scope)),
            Ok(Some(
                json!({"id":1,"generation":1,"report":1,"state":"open","online":false,"affected":2})
            ))
        );
        assert_eq!(db.transact(|tx| Ok(tx.revision())), Ok(revision));

        center.incidents[0].state = "verifying".into();
        center.incidents[0].log.push(json!({"op":"repair"}));
        db.transact(|tx| center.save(tx)).unwrap();
        assert_eq!(db.transact(|tx| watch_scope(tx, 1)), Ok(None));
        assert_eq!(
            db.transact(|tx| watch_projection(tx, scope))
                .unwrap()
                .unwrap()["state"],
            "verifying"
        );

        report(&mut center);
        db.transact(|tx| center.save(tx)).unwrap();
        assert_eq!(db.transact(|tx| watch_projection(tx, scope)), Ok(None));
        let new_scope = [1, 1, 2];
        assert_eq!(db.transact(|tx| watch_scope(tx, 1)), Ok(Some(new_scope)));

        center.incidents[0].state = "verified".into();
        center.pools.get_mut(POOL).unwrap().online = true;
        db.transact(|tx| center.save(tx)).unwrap();
        assert_eq!(db.transact(|tx| watch_scope(tx, 1)), Ok(None));
        assert_eq!(
            db.transact(|tx| watch_projection(tx, new_scope)),
            Ok(Some(
                json!({"id":1,"generation":1,"report":2,"state":"verified","online":true,"affected":2})
            ))
        );
        assert_eq!(db.transact(|tx| watch_projection(tx, [1, 2, 2])), Ok(None));
    }

    #[test]
    fn observer_rejects_ambiguous_or_out_of_scope_records() {
        let mut center = fixture();
        assert!(center.watch_incident(0).is_none());
        let duplicate = serde_json::to_value(&center.incidents[0]).unwrap();
        center
            .incidents
            .push(serde_json::from_value(duplicate).unwrap());
        assert!(center.watch_incident(1).is_none());
        center.incidents.truncate(1);

        let pool = center.pools.get_mut(POOL).unwrap();
        pool.generation = 2;
        assert!(center.watch_incident(1).is_none());
        let pool = center.pools.get_mut(POOL).unwrap();
        pool.generation = 1;
        pool.mode = "observed".into();
        assert!(center.watch_incident(1).is_none());
        let pool = center.pools.get_mut(POOL).unwrap();
        pool.mode = "logical".into();
        pool.online = true;
        assert!(center.watch_incident(1).is_none());
        center.pools.get_mut(POOL).unwrap().online = false;

        center.incidents[0].state = "unknown".into();
        assert!(center.watch_incident(1).is_none());
        center.incidents[0].state = "open".into();
        center.incidents[0].log.clear();
        assert!(center.watch_incident(1).is_none());
    }
}
