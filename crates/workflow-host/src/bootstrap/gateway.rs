//! 只控制已绑定的一条真实入口。每个真实进程（含自检和独验）预占一次。
use super::*;
#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Budget {
    version: u64,
    epoch: String,
    remaining: Option<u64>,
    used: u64,
    until: u64,
    failures: u64,
    cooldown: u64,
    pending: Option<u64>,
    evidence: String,
}
impl Budget {
    pub(super) fn pending(&self) -> Option<u64> {
        self.pending
    }

    fn reason(&self, epoch: &str, at: u64) -> &'static str {
        if self.pending.is_some() {
            "等待原操作回件或核对"
        } else if self.cooldown > at {
            "连续故障，冷却中"
        } else if self.remaining.is_none() {
            "需核对订阅可用性并设置派发上限"
        } else if self.epoch != epoch {
            "入口代次已变，需重新核对"
        } else if self.until <= at {
            "核准已过期"
        } else if self.remaining == Some(0) {
            "本轮上限已用尽或授权已撤销"
        } else {
            ""
        }
    }
    pub fn ready(&self, epoch: &str) -> bool {
        self.reason(epoch, now()).is_empty()
    }
    pub fn apply(&mut self, b: &Value, epoch: &str, at: u64) -> R<Value> {
        if b["version"].as_u64() != Some(self.version) {
            return Err("通道版本已变化".into());
        }
        match b["op"].as_str() {
            Some("codex_stop") => {
                self.remaining = Some(0);
                // 撤销不改变原派发的代次；否则旧回件会被当作本代回件。
                self.until = at;
            }
            Some("codex_budget") => {
                if self.pending.is_some() || self.cooldown > at {
                    return Err("请先核对在途或等待冷却".into());
                }
                let limit = b["limit"]
                    .as_u64()
                    .filter(|x| (1..=30).contains(x))
                    .ok_or("上限须为 1 至 30")?;
                let until = b["until"]
                    .as_u64()
                    .filter(|x| *x > at && *x - at <= 86400)
                    .ok_or("有效期应在一天内")?;
                let evidence = b["evidence"]
                    .as_str()
                    .map(str::trim)
                    .filter(|x| !x.is_empty() && x.chars().count() <= 200)
                    .ok_or("须给出本次额度与能力核对依据")?;
                self.remaining = Some(limit);
                self.epoch = epoch.into();
                self.until = until;
                self.evidence = evidence.to_owned();
            }
            _ => return Err("不支持的通道操作".into()),
        }
        self.version += 1;
        Ok(json!({"version":self.version}))
    }
    pub fn reserve(&mut self, run: u64, epoch: &str) -> Result<(), Error> {
        if !self.ready(epoch) {
            return Err(Error::Pending);
        }
        self.remaining = self.remaining.and_then(|n| n.checked_sub(1));
        self.pending = Some(run);
        self.used += 1;
        self.version += 1;
        Ok(())
    }
    pub fn stale(&self, epoch: &str) -> bool {
        self.pending.is_some() && self.epoch != epoch
    }
    pub fn settle(&mut self, run: u64, success: bool) -> Result<(), Error> {
        if let Some(p) = self.pending {
            if p != run {
                return Err(Error::StaleVersion);
            }
            self.pending = None;
            self.failures = if success { 0 } else { self.failures + 1 };
            if !success {
                // 任何执行器故障都须重新核对，连续故障额外冷却。
                self.remaining = None;
                if self.failures >= 2 {
                    self.cooldown = now() + 60
                }
            }
            self.version += 1;
        }
        Ok(())
    }
    pub fn view(&self, epoch: &str, paused: bool) -> Value {
        let reason = self.reason(epoch, now());
        json!({"enabled":reason.is_empty()&&!paused,"reason":if paused{"已暂停新派发"}else{reason},
          "pending":self.pending,"until":self.until,"remaining":self.remaining,"used":self.used,
          "failures":self.failures,"version":self.version,"cooldown":self.cooldown})
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hello {
    protocol: u32,
    surface: String,
    capability: String,
}
pub(super) fn summary(
    actor: u64,
    b: &Value,
    version: u64,
    paused: bool,
    pending: usize,
) -> R<Value> {
    let h: Hello = serde_json::from_value(b.clone()).map_err(|_| "协商字段无效")?;
    if h.protocol != 1
        || h.capability != "observe"
        || !(1..=64).contains(&h.surface.len())
        || !h
            .surface
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
    {
        return Err("本入口仅接受摘要协议 1 的 observe".into());
    }
    Ok(json!({"protocol":1,"actor":actor,"version":version,"paused":paused,"pending":pending}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn real_native_channel_needs_current_epoch_budget_and_original_receipt() {
        let mut gate = Budget::default();
        let grant = json!({"op":"codex_budget","version":0,"limit":1,"until":now()+300,"evidence":"verified"});
        assert!(gate.reserve(1, "a").is_err());
        gate.apply(&grant, "a", now()).unwrap();
        assert!(!gate.ready("b"));
        gate.reserve(2, "a").unwrap();
        assert!(gate.stale("b"));
        gate.apply(
            &json!({"op":"codex_stop","version":gate.version}),
            "b",
            now(),
        )
        .unwrap();
        assert!(gate.stale("b"));
        assert!(gate.reserve(2, "a").is_err());
        assert!(gate.settle(3, true).is_err());
        assert!(gate.apply(&grant, "a", now()).is_err());
        gate.settle(2, true).unwrap();
        assert_eq!(gate.remaining, Some(0));
        assert!(!gate.ready("a"));
    }
    #[test]
    fn failures_require_new_evidence_and_two_failures_trigger_cooling() {
        let mut g = Budget::default();
        for run in 1..=2 {
            g.apply(&json!({"op":"codex_budget","version":g.version,"limit":3,"until":now()+300,"evidence":"trial"}),"one",now()).unwrap();
            g.reserve(run, "one").unwrap();
            g.settle(run, false).unwrap();
            assert!(!g.ready("one"));
        }
        assert!(g.cooldown > now());
        assert!(g.apply(&json!({"op":"codex_budget","version":g.version,"limit":3,"until":now()+300,"evidence":"trial"}),"one",now()).is_err());
    }
}
