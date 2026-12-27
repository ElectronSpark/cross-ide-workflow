//! 单一模拟账户池。只登记合成样本摘要，不连接适配器。宿主在同一事务内串行办理。
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Routes {
    active: Option<String>,
    grants: BTreeMap<String, Grant>,
    orders: BTreeMap<String, Order>,
    failures: u8,
    cooldown: Option<u64>,
    probes: u64,
    flight: Option<ProbeFlight>,
    #[serde(default)]
    probe_closures: BTreeMap<String, ProbeClosure>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ProbeClosure {
    flight: ProbeFlight,
    actor: u64,
    epoch: String,
    at: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct ProbeFlight {
    evidence: String,
    round: u64,
    started: u64,
    until: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Grant {
    actor: u64,
    epoch: String,
    at: u64,
    remaining: Option<u64>,
    proof: Proof,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Proof {
    evidence: String,
    path: Path,
    level: Level,
    until: u64,
    quota: Option<u64>,
    capable: bool,
    probe: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Path {
    Native,
    Acp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Level {
    Synthetic,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Order {
    evidence: String,
    epoch: String,
    actor: u64,
    path: Path,
    level: Level,
    sample_hash: String,
    queued_at: u64,
    sent_at: Option<u64>,
    archive: Option<Archive>,
    confirmation: Option<(String, u64)>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Archive {
    epoch: String,
    at: u64,
    digest: String,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Command {
    Grant(Proof),
    Revoke {},
    Queue {
        id: String,
        path: Path,
        level: Level,
        sample: String,
    },
    Send {
        id: String,
        path: Path,
    },
    Archive {
        id: String,
        path: Path,
        origin: String,
        receipt: String,
    },
    Confirm {
        id: String,
        path: Path,
        receipt: String,
    },
    Failure {},
    Probe {
        round: u64,
        ok: Option<bool>,
    },
    ProbeResult {
        round: u64,
        ok: bool,
    },
    ProbeClose {
        round: u64,
        evidence: String,
    },
}

fn digest(id: &str) -> Result<String, String> {
    if id.is_empty()
        || id.len() > 96
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err("仅限 1–96 位合成标识".into());
    }
    Ok(format!("{:x}", Sha256::digest(id.as_bytes())))
}

impl Routes {
    fn current(&self) -> Option<&Grant> {
        self.grants.get(self.active.as_ref()?)
    }

    fn needs_close(&self, flight: &ProbeFlight, now: u64, epoch: &str) -> bool {
        now >= flight.until
            || self
                .current()
                .is_none_or(|g| g.epoch != epoch || g.proof.evidence != flight.evidence)
    }

    fn admit(&self, now: u64, epoch: &str, paused: bool, probe: bool) -> Result<&Grant, String> {
        if paused {
            return Err("停令生效".into());
        }
        if self.flight.is_some() {
            return Err("原轮探测未决，等待回件或凭终止证据核销".into());
        }
        let g = self.current().ok_or("需本代重新授权")?;
        if g.epoch != epoch || g.actor != 1 || now < g.at || now >= g.proof.until {
            return Err("授权代次或时效不符".into());
        }
        if !g.proof.capable || g.remaining.unwrap_or(0) == 0 {
            return Err("能力不足、余量未知或耗尽，等待刷新证明".into());
        }
        match (probe, self.cooldown) {
            (false, None) => Ok(g),
            (true, Some(until)) if g.proof.probe && now >= until => Ok(g),
            _ => Err("通道熔断或未满足受限探测条件".into()),
        }
    }

    // 模拟发送和无材料探测各占一份。回件不再重复扣减。
    fn charge(&mut self) -> Result<(), String> {
        let key = self.active.as_ref().ok_or("缺少授权")?;
        let n = self
            .grants
            .get_mut(key)
            .and_then(|g| g.remaining.as_mut())
            .ok_or("余量未知")?;
        *n = n.checked_sub(1).ok_or("余量耗尽")?;
        Ok(())
    }

    fn finish_probe(&mut self, now: u64, ok: bool) {
        self.flight = None;
        if ok {
            self.cooldown = None;
            self.failures = 0;
            self.active = None; // 探测结果不能代替新额度与能力证明。
        } else {
            self.failures = self.failures.saturating_add(1);
            self.cooldown = Some(now.saturating_add(1u64 << (self.failures - 1).min(6)));
        }
    }

    /// 不含宿主实时条件的快照。在线展示使用 view_at。
    pub fn view(&self, now: u64) -> Value {
        let epoch = self.current().map_or("", |g| g.epoch.as_str());
        self.view_at(now, epoch, false)
    }

    pub fn view_at(&self, now: u64, epoch: &str, paused: bool) -> Value {
        let gate = self.admit(now, epoch, paused, false);
        let sent = self.orders.values().filter(|o| o.sent_at.is_some()).count();
        let effects = self
            .orders
            .values()
            .filter(|o| o.confirmation.is_some())
            .count();
        json!({"simulation":true,"grant":self.current(),"ready":gate.is_ok(),"reason":gate.err(),
            "orders":self.orders,"sent":sent,"effects":effects,"pending":sent-effects,
            "probes":self.probes,"round":self.probes.saturating_add(1),"cooldown":self.cooldown,
            "probe_closures":self.probe_closures,
            "can_close":self.flight.as_ref().is_some_and(|f|now>=f.started && self.needs_close(f,now,epoch)),
            "failures":self.failures,"flight":self.flight,"can_probe":self.admit(now,epoch,paused,true).is_ok()})
    }

    pub fn apply(
        &mut self,
        actor: u64,
        b: &Value,
        now: u64,
        epoch: &str,
        paused: bool,
    ) -> Result<Value, String> {
        if actor != 1 || epoch.is_empty() || b["epoch"] != epoch {
            return Err("仅当前宿主代次的主控可操作".into());
        }
        let mut body = b.clone();
        body.as_object_mut().ok_or("请求格式错误")?.remove("epoch");
        let cmd: Command =
            serde_json::from_value(body).map_err(|_| "模拟操作字段、渠道或材料级别无效")?;
        if paused
            && !matches!(
                cmd,
                Command::Revoke {}
                    | Command::Archive { .. }
                    | Command::Confirm { .. }
                    | Command::ProbeClose { .. }
            )
        {
            return Err("停令下只允许撤权和原号核实".into());
        }
        match cmd {
            Command::Grant(proof) => {
                digest(&proof.evidence)?;
                if proof.until <= now
                    || self.grants.contains_key(&proof.evidence)
                    || self.probe_closures.contains_key(&proof.evidence)
                {
                    return Err("授权已过期或证据已使用".into());
                }
                let key = proof.evidence.clone();
                self.grants.insert(
                    key.clone(),
                    Grant {
                        actor,
                        epoch: epoch.into(),
                        at: now,
                        remaining: proof.quota,
                        proof,
                    },
                );
                // 变更路径或重授不能清除同一账户池的熔断。
                self.active = Some(key);
            }
            Command::Revoke {} => self.active = None,
            Command::Queue {
                id,
                path,
                level,
                sample,
            } => {
                let g = self.admit(now, epoch, paused, false)?;
                digest(&id)?;
                let sample_hash = digest(&sample)?;
                if path != g.proof.path
                    || level != g.proof.level
                    || self.orders.contains_key(&id)
                    || self.orders.values().any(|o| {
                        o.sample_hash == sample_hash
                            && (o.sent_at.is_some() || o.evidence == g.proof.evidence)
                    })
                {
                    return Err("排队资格不符或样本已登记，请核对原号".into());
                }
                let order = Order {
                    actor,
                    epoch: epoch.into(),
                    path,
                    level,
                    evidence: g.proof.evidence.clone(),
                    sample_hash,
                    queued_at: now,
                    sent_at: None,
                    archive: None,
                    confirmation: None,
                };
                self.orders.insert(id, order);
            }
            Command::Send { id, path } => {
                let g = self.admit(now, epoch, paused, false)?;
                let o = self.orders.get(&id).ok_or("原操作不存在")?;
                if o.sent_at.is_some()
                    || o.path != path
                    || g.proof.path != path
                    || g.proof.level != o.level
                    || o.evidence != g.proof.evidence
                    || o.epoch != epoch
                    || o.actor != actor
                    || now < o.queued_at
                {
                    return Err("原操作已发或排队证据失效，禁止补发".into());
                }
                self.charge()?;
                self.orders.get_mut(&id).ok_or("原操作不存在")?.sent_at = Some(now);
            }
            Command::Archive {
                id,
                path,
                origin,
                receipt,
            } => {
                let hash = digest(&receipt)?;
                if self.orders.iter().any(|(key, o)| {
                    key != &id && o.archive.as_ref().is_some_and(|a| a.digest == hash)
                }) {
                    return Err("回件已归属其他原号".into());
                }
                let o = self.orders.get_mut(&id).ok_or("原操作不存在")?;
                if o.sent_at.is_none() || o.path != path || o.epoch != origin || o.actor != actor {
                    return Err("原代次、主体、路径或发送状态不符".into());
                }
                match &o.archive {
                    Some(a) if a.digest != hash => return Err("原号已有不同回件".into()),
                    Some(_) => {}
                    None => {
                        o.archive = Some(Archive {
                            epoch: epoch.into(),
                            at: now,
                            digest: hash,
                        })
                    }
                }
            }
            Command::Confirm { id, path, receipt } => {
                let hash = digest(&receipt)?;
                let o = self.orders.get_mut(&id).ok_or("原操作不存在")?;
                if o.path != path
                    || o.actor != actor
                    || o.archive.as_ref().is_none_or(|a| a.digest != hash)
                {
                    return Err("必须按原号及原路径核对已归档的结果".into());
                }
                if o.confirmation.is_none() {
                    o.confirmation = Some((epoch.into(), now));
                    if self.cooldown.is_none()
                        && self.active.as_ref() == Some(&o.evidence)
                        && o.epoch == epoch
                    {
                        self.failures = 0;
                    }
                }
            }
            Command::Failure {} => {
                self.admit(now, epoch, paused, false)?;
                self.failures = self.failures.saturating_add(1);
                if self.failures >= 2 {
                    self.cooldown = Some(now.saturating_add(2))
                }
            }
            Command::Probe { round, ok } => {
                let grant = self.admit(now, epoch, paused, true)?;
                if self.probes.checked_add(1) != Some(round) {
                    return Err("探测轮次已失效".into());
                }
                let until = grant.proof.until.min(now.saturating_add(5));
                let evidence = grant.proof.evidence.clone();
                self.charge()?;
                self.probes = round;
                if let Some(ok) = ok {
                    self.finish_probe(now, ok);
                } else {
                    // 超时只允许主控核销。计时器和换代都不能解除在途占用。
                    self.flight = Some(ProbeFlight {
                        evidence,
                        round,
                        started: now,
                        until,
                    });
                }
            }
            Command::ProbeResult { round, ok } => {
                let flight = self.flight.as_ref().ok_or("没有在途探测")?;
                if flight.round != round
                    || now < flight.started
                    || self.needs_close(flight, now, epoch)
                {
                    return Err("探测迟到或原授权已变".into());
                }
                self.finish_probe(now, ok);
            }
            Command::ProbeClose { round, evidence } => {
                let flight = self.flight.as_ref().ok_or("没有在途探测")?;
                if flight.round != round
                    || now < flight.started
                    || !self.needs_close(flight, now, epoch)
                {
                    return Err("仅可核销超时或原授权失效的对应轮次".into());
                }
                digest(&evidence)?;
                if self.probe_closures.contains_key(&evidence)
                    || self.grants.contains_key(&evidence)
                {
                    return Err("请提供本轮独立的终止证据".into());
                }
                self.probe_closures.insert(
                    evidence,
                    ProbeClosure {
                        flight: flight.clone(),
                        actor,
                        epoch: epoch.into(),
                        at: now,
                    },
                );
                self.finish_probe(now, false);
            }
        }
        Ok(self.view_at(now, epoch, paused))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn grant(evidence: &str) -> Value {
        json!({"op":"grant","epoch":"a","evidence":evidence,"path":"native","level":"synthetic",
            "until":100,"quota":3,"capable":true,"probe":true})
    }
    fn queue() -> Value {
        json!({"op":"queue","epoch":"a","id":"one","sample":"fixture","level":"synthetic","path":"native"})
    }
    fn send() -> Value {
        json!({"op":"send","epoch":"a","id":"one","path":"native"})
    }
    fn run(r: &mut Routes, b: Value, now: u64) -> Result<Value, String> {
        r.apply(1, &b, now, "a", false)
    }
    fn queued() -> Routes {
        let mut r = Routes::default();
        run(&mut r, grant("p"), 1).unwrap();
        run(&mut r, queue(), 2).unwrap();
        r
    }

    #[test]
    fn revocation_regrant_path_drift_and_expiry_do_not_resurrect_queue() {
        let mut r = queued();
        assert!(r.apply(2, &send(), 3, "a", false).is_err());
        assert!(r.apply(1, &send(), 3, "a", true).is_err());
        assert!(run(&mut r, send(), 100).is_err());
        for (key, value) in [
            ("path", "acp"),
            ("provider", "paid"),
            ("level", "private"),
            ("epoch", "old"),
        ] {
            let mut b = send();
            b[key] = json!(value);
            assert!(run(&mut r, b, 3).is_err());
        }
        run(&mut r, json!({"op":"revoke","epoch":"a"}), 4).unwrap();
        assert!(run(&mut r, send(), 5).is_err());
        assert!(run(&mut r, grant("p"), 5).is_err());
        run(&mut r, grant("fresh"), 6).unwrap();
        assert!(run(&mut r, send(), 7).is_err());
        assert_eq!(r.view(7)["sent"], 0);
    }

    #[test]
    fn lost_ack_old_epoch_can_only_be_archived_then_confirmed_once() {
        let mut r = queued();
        run(&mut r, send(), 3).unwrap();
        assert!(run(&mut r, send(), 3).is_err());
        let mut r: Routes = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        assert_eq!(r.view_at(4, "b", false)["ready"], false);
        assert!(r.apply(1, &send(), 4, "b", false).is_err());
        let mut changed = grant("new");
        changed["epoch"] = json!("b");
        changed["path"] = json!("acp");
        r.apply(1, &changed, 4, "b", false).unwrap();
        let mut other = queue();
        other["id"] = json!("two");
        other["epoch"] = json!("b");
        other["path"] = json!("acp");
        assert!(r.apply(1, &other, 4, "b", false).is_err());
        let archive = json!({"op":"archive","epoch":"b","id":"one","path":"native","origin":"a","receipt":"r1"});
        let confirm = json!({"op":"confirm","epoch":"b","id":"one","path":"native","receipt":"r1"});
        assert!(r.apply(1, &confirm, 4, "b", true).is_err());
        assert!(r.apply(2, &archive, 4, "b", true).is_err());
        for (key, value) in [
            ("origin", "b"),
            ("epoch", "a"),
            ("id", "two"),
            ("path", "acp"),
        ] {
            let mut b = archive.clone();
            b[key] = json!(value);
            assert!(r.apply(1, &b, 4, "b", true).is_err());
        }
        r.apply(1, &archive, 5, "b", true).unwrap();
        assert_eq!(r.view(5)["effects"], 0);
        r.apply(1, &confirm, 6, "b", true).unwrap();
        let before = r.view(6);
        for mut b in [archive, confirm] {
            r.apply(1, &b, 7, "b", true).unwrap();
            b["receipt"] = json!("conflict");
            assert!(r.apply(1, &b, 8, "b", true).is_err());
        }
        assert_eq!(before, r.view(8));
        assert_eq!(
            (before["sent"].as_u64(), before["effects"].as_u64()),
            (Some(1), Some(1))
        );
    }

    #[test]
    fn in_flight_probe_blocks_new_work_and_late_success_cannot_unlock() {
        let mut r = queued();
        for _ in 0..2 {
            run(&mut r, json!({"op":"failure","epoch":"a"}), 3).unwrap();
        }
        let mut probe = json!({"op":"probe","epoch":"a","round":1});
        let mut result = json!({"op":"probe_result","epoch":"a","round":1,"ok":true});
        run(&mut r, probe.clone(), 5).unwrap();
        let mut r: Routes = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        assert!(run(&mut r, send(), 6).is_err());
        let mut fresh = queue();
        fresh["sample"] = json!("other");
        fresh["id"] = json!("other");
        assert!(run(&mut r, fresh.clone(), 6).is_err());
        probe["round"] = json!(2);
        assert!(run(&mut r, probe.clone(), 6).is_err());
        assert!(run(&mut r, result.clone(), 10).is_err());
        run(
            &mut r,
            json!({"op":"probe_close","epoch":"a","round":1,"evidence":"stopped"}),
            10,
        )
        .unwrap();
        assert!(run(&mut r, fresh.clone(), 14).is_err());
        run(&mut r, probe, 14).unwrap();
        assert!(run(&mut r, result.clone(), 15).is_err());
        assert_eq!(r.view(15)["ready"], false);
        result["round"] = json!(2);
        let mut revoked = r.clone();
        run(&mut revoked, grant("replacement"), 15).unwrap();
        assert!(run(&mut revoked, result.clone(), 16).is_err());
        assert!(run(&mut revoked, fresh.clone(), 16).is_err());
        run(&mut r, result, 16).unwrap();
        assert!(run(&mut r, fresh.clone(), 17).is_err());
        run(&mut r, grant("new"), 17).unwrap();
        run(&mut r, fresh, 17).unwrap();
    }

    #[test]
    fn timeout_revocation_or_restart_require_explicit_termination_before_next_round() {
        let mut r = queued();
        for _ in 0..2 {
            run(&mut r, json!({"op":"failure","epoch":"a"}), 3).unwrap();
        }
        run(&mut r, json!({"op":"probe","epoch":"a","round":1}), 5).unwrap();
        let close = json!({"op":"probe_close","epoch":"a","round":1,"evidence":"terminated-1"});
        let next = json!({"op":"probe","epoch":"a","round":2,"ok":true});
        let late = json!({"op":"probe_result","epoch":"a","round":1,"ok":true});
        assert!(run(&mut r, close.clone(), 6).is_err());
        let mut restarted = r.clone();
        assert!(restarted.apply(1, &close, 6, "b", true).is_err());
        let mut current = close.clone();
        current["epoch"] = json!("b");
        restarted.apply(1, &current, 6, "b", true).unwrap();
        assert_eq!(
            restarted.view(6)["probe_closures"]["terminated-1"]["epoch"],
            "b"
        );
        let mut revoked = r.clone();
        run(&mut revoked, json!({"op":"revoke","epoch":"a"}), 6).unwrap();
        assert!(run(&mut revoked, late.clone(), 6).is_err());
        revoked.apply(1, &close, 6, "a", true).unwrap();
        run(&mut revoked, grant("fresh"), 7).unwrap();
        assert!(run(&mut revoked, next.clone(), 9).is_err());
        assert_eq!(revoked.view(10)["ready"], false);
        run(&mut revoked, next.clone(), 10).unwrap();

        let mut r: Routes = serde_json::from_slice(&serde_json::to_vec(&r).unwrap()).unwrap();
        assert_eq!(r.view(50)["can_probe"], false);
        assert_eq!(r.view(50)["can_close"], true);
        assert!(run(&mut r, next.clone(), 50).is_err());
        assert!(r.apply(2, &close, 50, "a", false).is_err());
        for (key, value) in [
            ("round", json!(2)),
            ("evidence", json!("")),
            ("evidence", json!("原件")),
        ] {
            let mut b = close.clone();
            b[key] = value;
            assert!(run(&mut r, b, 50).is_err());
        }
        run(&mut r, close.clone(), 50).unwrap();
        assert!(run(&mut r, close, 51).is_err());
        assert!(run(&mut r, late, 51).is_err());
        assert!(run(&mut r, next.clone(), 53).is_err());
        assert_eq!(r.view(54)["can_probe"], true);
        assert_eq!(r.view(54)["ready"], false);
        assert_eq!(r.view(54)["probes"], 1);
        run(&mut r, next, 54).unwrap();
        assert_eq!(r.view(54)["ready"], false);
    }

    #[test]
    fn cooldown_one_material_free_probe_per_round_and_fresh_proof() {
        let mut r = queued();
        for _ in 0..2 {
            run(&mut r, json!({"op":"failure","epoch":"a"}), 3).unwrap();
        }
        let mut probe = json!({"op":"probe","epoch":"a","round":1,"ok":false});
        assert!(run(&mut r, probe.clone(), 4).is_err());
        assert!(run(&mut r, send(), 5).is_err());
        let mut loaded = probe.clone();
        loaded["sample"] = json!("fixture");
        assert!(run(&mut r, loaded, 5).is_err());
        assert!(r.apply(1, &probe, 5, "a", true).is_err());
        run(&mut r, json!({"op":"revoke","epoch":"a"}), 5).unwrap();
        assert!(run(&mut r, probe.clone(), 5).is_err());
        for (key, val) in [
            ("quota", Value::Null),
            ("quota", json!(0)),
            ("capable", json!(false)),
            ("probe", json!(false)),
        ] {
            let mut p = grant(&format!("p{}", r.grants.len()));
            p[key] = val;
            run(&mut r, p, 5).unwrap();
            assert!(run(&mut r, probe.clone(), 5).is_err());
            assert!(run(&mut r, queue(), 5).is_err());
        }
        assert_eq!(r.view(5)["probes"], 0);
        run(&mut r, grant("new"), 5).unwrap();
        run(&mut r, probe.clone(), 5).unwrap();
        assert!(run(&mut r, probe.clone(), 9).is_err());
        probe["round"] = json!(2);
        probe["ok"] = json!(true);
        assert!(run(&mut r, probe.clone(), 8).is_err());
        run(&mut r, probe, 9).unwrap();
        assert_eq!(r.view(9)["probes"], 2);
        assert_eq!(r.view(9)["ready"], false);
        let mut fresh = grant("fresh");
        fresh["quota"] = json!(1);
        run(&mut r, fresh, 10).unwrap();
        assert!(run(&mut r, send(), 10).is_err());
        let mut b = queue();
        b["id"] = json!("two");
        run(&mut r, b, 11).unwrap();
        let mut b = send();
        b["id"] = json!("two");
        run(&mut r, b, 12).unwrap();
        assert_eq!(r.view(12)["ready"], false);
    }
}
