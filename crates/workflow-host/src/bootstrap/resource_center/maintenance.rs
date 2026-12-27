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
            })
        }
        let i = &mut self.incidents[idx];
        i.jobs.extend(affected);
        i.state = "open".into();
        i.log
            .push(json!({"time":at,"op":"reported","evidence":note}));
        self.resumes.remove(&pool);
        self.pools.get_mut(&pool).ok_or("未知池")?.online = false;
        Ok(json!({"id":i.id,"pool":pool,"key":i.key,"jobs":i.jobs}))
    }
    pub(super) fn repair(&mut self, id: u64, verifier: u64, note: String, epoch: &str) -> R<Value> {
        evidence(&note)?;
        let at = now();
        let i = self
            .incidents
            .iter_mut()
            .find(|i| i.id == id)
            .ok_or("没有故障记录")?;
        if !(2..=1_000_000).contains(&verifier)
            || verifier == antigravity::ACTOR
            || !(i.state == "open" || i.state == "verifying" && (i.epoch != epoch || i.until <= at))
        {
            return Err("请核对故障状态与独立复验岗位".into());
        }
        i.state = "verifying".into();
        i.verifier = verifier;
        i.epoch = epoch.to_string();
        i.until = at + 3600;
        i.log
            .push(json!({"time":at,"op":"repair","verifier":verifier,"evidence":note}));
        Ok(json!({"id":id,"pool":i.pool,"verifier":verifier}))
    }
    pub(super) fn verify(
        &mut self,
        id: u64,
        passed: bool,
        note: String,
        actor: u64,
        epoch: &str,
    ) -> R<Value> {
        evidence(&note)?;
        let at = now();
        let idx = self
            .incidents
            .iter()
            .position(|i| {
                i.id == id
                    && i.state == "verifying"
                    && i.verifier == actor
                    && actor != 1
                    && i.epoch == epoch
                    && i.until > at
            })
            .ok_or("需本轮指派的独立复验岗位")?;
        let pool = self.incidents[idx].pool.clone();
        if passed && self.held(&pool) > 0 {
            return Err("原占用未核销".into());
        }
        let i = &mut self.incidents[idx];
        i.log
            .push(json!({"time":at,"op":"verify","actor":actor,"passed":passed,"evidence":note}));
        i.state = if passed { "verified" } else { "open" }.into();
        if passed && !self.faulty(&pool) {
            let p = self.pools.get_mut(&pool).ok_or("缺少原池")?;
            if p.generation != self.incidents[idx].generation {
                return Err("资源已换代".into());
            }
            p.online = true;
        }
        Ok(json!({"id":id,"passed":passed,"actor":actor}))
    }
}
pub(in crate::bootstrap) fn assigned(
    tx: &dyn Tx,
    actor: u64,
    epoch: &str,
) -> Result<Vec<Value>, Error> {
    let at = now();
    Ok(Center::load(tx)?.incidents.into_iter().filter(|i|i.state=="verifying"&&i.verifier==actor&&i.epoch==epoch&&i.until>at)
      .map(|i|json!({"id":i.id,"pool":i.pool,"generation":i.generation,"cause":i.cause,"until":i.until,"repair":i.log.last()})).collect())
}
