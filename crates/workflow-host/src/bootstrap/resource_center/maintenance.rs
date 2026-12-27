//! Discovery and verification never mint usage rights.
use super::*;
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
    fn eligible(&self, reviewer: &team::Reviewer, epoch: &str, at: u64) -> bool {
        self.state == "verifying"
            && self.epoch == epoch
            && self.until > at
            && self.ticket.is_some_and(|id| id != 0)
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
        if !(2..=1_000_000).contains(&verifier)
            || verifier == antigravity::ACTOR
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
        i.log
            .push(json!({"time":at,"op":"repair","verifier":verifier,"ticket":ticket,"issued":binding,"evidence":note}));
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
