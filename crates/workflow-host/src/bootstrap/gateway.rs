//! 只控制已绑定的一条真实入口。每个真实进程（含自检和独验）预占一次。
use super::*;
use std::collections::BTreeSet;

// 缺省目标与显式 null 不同。后者不能隐式授权队首。
fn selected<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Vec<u64>>, D::Error> {
    Vec::deserialize(d).map(Some)
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Change {
    CodexStop {
        version: u64,
    },
    CodexBudget {
        version: u64,
        limit: u64,
        until: u64,
        evidence: String,
        #[serde(default, deserialize_with = "selected")]
        groups: Option<Vec<u64>>,
        #[serde(default)]
        retry_unstarted: bool,
        #[serde(default)]
        overlap: bool,
    },
}

// 协作回执按规范化 JSON 计算摘要。先检查原文，避免重复字段被 Value 覆盖。
pub(super) fn check_call(bytes: &[u8]) -> R<()> {
    #[derive(Deserialize)]
    struct Envelope {
        #[serde(rename = "body")]
        _body: Change,
    }
    serde_json::from_slice::<Envelope>(bytes)
        .map(|_| ())
        .map_err(|_| "通道字段缺失、重复或无效".into())
}

#[derive(Default, Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(super) struct Budget {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) role_policy: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) dual: Option<deepseek::Route>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) models: Option<resource_center::models::Approved>,
    #[serde(default)]
    pub(super) deepseek_used: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) deepseek_exhaustion: Option<deepseek::Exhaustion>,
    version: u64,
    epoch: String,
    remaining: Option<u64>,
    used: u64,
    until: u64,
    failures: u64,
    cooldown: u64,
    pending: Option<u64>,
    evidence: String,
    #[serde(default)]
    groups: BTreeSet<u64>,
    // Membership is always checked against groups. Preserve the approved
    // prefix for audit and narrowing, including after a group is signed off.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    scope_order: Vec<u64>,
    #[serde(default)]
    pending_group: Option<u64>,
    #[serde(default)]
    retry_left: u8,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    overlap: bool,
}
impl Budget {
    // The recorded scope is also used to explain a cold-open wait. It never
    // substitutes for checking the live epoch, expiry and budget at dispatch.
    pub(super) fn recorded_scope(&self) -> Option<&BTreeSet<u64>> {
        self.remaining
            .is_some_and(|n| n > 0)
            .then_some(&self.groups)
    }
    pub(super) fn same_epoch(&self, epoch: &str) -> bool {
        self.epoch == epoch
    }
    pub(super) fn expires(&self) -> u64 {
        self.until
    }
    pub(super) fn pending(&self) -> Option<u64> {
        self.pending
    }
    pub(super) fn order_locked(&self, epoch: &str) -> bool {
        self.pending.is_some()
            || self.pending_group.is_some()
            || (self.same_epoch(epoch) && self.until > now() && self.recorded_scope().is_some())
    }
    pub(super) fn overlap_groups(&self) -> Option<&[u64]> {
        (self.overlap
            && self.scope_order.len() == 2
            && self.scope_order.iter().all(|id| self.groups.contains(id)))
        .then_some(&self.scope_order)
    }
    pub(super) fn scope_groups(&self) -> Vec<u64> {
        if self.scope_order.is_empty() {
            self.groups.iter().copied().collect()
        } else {
            self.scope_order.clone()
        }
    }

    pub(super) fn grant_reason(&self, epoch: &str, at: u64, group: Option<u64>) -> &'static str {
        if self.cooldown > at {
            "连续故障，冷却中"
        } else if self.remaining.is_none() {
            "需核对订阅可用性并设置派发上限"
        } else if self.epoch != epoch {
            "入口代次已变，需重新核对"
        } else if self.until <= at {
            "核准已过期"
        } else if self.remaining == Some(0) {
            "本轮上限已用尽或授权已撤销"
        } else if self.role_policy != Some(resource_center::models::ROLE_POLICY_VERSION) {
            "原许可须按现行模型分工重新核准"
        } else if group.is_none() {
            "没有未完成目标"
        } else if !group.is_some_and(|g| g > 0 && self.groups.contains(&g)) {
            "队首目标不在本次核准范围内"
        } else {
            ""
        }
    }
    fn reason(&self, epoch: &str, group: Option<u64>) -> &'static str {
        if self.pending.is_some() || self.pending_group.is_some() {
            "等待原操作回件或核对"
        } else {
            self.grant_reason(epoch, now(), group)
        }
    }
    pub fn ready_for(&self, epoch: &str, group: u64) -> bool {
        self.reason(epoch, Some(group)).is_empty()
    }
    pub fn apply(&mut self, b: &Value, epoch: &str, at: u64, unfinished: &[u64]) -> R<Value> {
        self.apply_in_order(b, epoch, at, unfinished, false)
    }
    pub(super) fn apply_in_order(
        &mut self,
        b: &Value,
        epoch: &str,
        at: u64,
        unfinished: &[u64],
        ordered: bool,
    ) -> R<Value> {
        let change: Change = serde_json::from_value(b.clone()).map_err(|_| "通道字段无效")?;
        let next = self.version.checked_add(1).ok_or("通道版本已耗尽")?;
        match change {
            Change::CodexStop { version } | Change::CodexBudget { version, .. }
                if version != self.version =>
            {
                return Err("通道版本已变化".into());
            }
            Change::CodexStop { .. } => {
                self.remaining = Some(0);
                self.retry_left = 0;
                // 撤销不改变原派发的代次；否则旧回件会被当作本代回件。
                self.until = at;
                self.overlap = false;
            }
            Change::CodexBudget {
                limit,
                until,
                evidence,
                groups,
                retry_unstarted,
                overlap,
                ..
            } => {
                if self.pending.is_some() || self.pending_group.is_some() || self.cooldown > at {
                    return Err("请先核对在途或等待冷却".into());
                }
                if !(1..=30).contains(&limit) {
                    return Err("上限须为 1 至 30".into());
                }
                if until <= at || until - at > 86400 {
                    return Err("有效期应在一天内".into());
                }
                let evidence = evidence.trim();
                if evidence.is_empty() || evidence.chars().count() > 200 {
                    return Err("须给出本次额度与能力核对依据".into());
                }
                let head = *unfinished.first().ok_or("请先建立待办目标")?;
                let selected = groups.unwrap_or_else(|| vec![head]);
                let mut scope = BTreeSet::new();
                if selected.is_empty()
                    || selected
                        .iter()
                        .any(|&id| id == 0 || !unfinished.contains(&id) || !scope.insert(id))
                {
                    return Err("请指定未完成的目标编号，不能留空或重复".into());
                }
                if overlap && (selected.len() != 2 || !unfinished.starts_with(&selected)) {
                    return Err("并行仅允许队首连续两个独立目标".into());
                }
                if ordered && !unfinished.starts_with(&selected) {
                    return Err("请按当前目标顺序从队首连续核准".into());
                }
                self.remaining = Some(limit);
                self.role_policy = Some(resource_center::models::ROLE_POLICY_VERSION);
                self.dual = None;
                self.models = None;
                self.epoch = epoch.into();
                self.until = until;
                self.evidence = evidence.to_owned();
                self.groups = scope;
                self.overlap = overlap;
                self.scope_order = if ordered || overlap {
                    selected
                } else {
                    Vec::new()
                };
                self.retry_left = u8::from(retry_unstarted);
            }
        }
        self.version = next;
        Ok(json!({"version":self.version}))
    }
    pub fn reserve_for(&mut self, run: u64, epoch: &str, group: u64) -> Result<(), Error> {
        if run == 0 || !self.ready_for(epoch, group) {
            return Err(Error::Pending);
        }
        let used = self.used.checked_add(1).ok_or(Error::SequenceExhausted)?;
        let next = self
            .version
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        self.remaining = self.remaining.and_then(|n| n.checked_sub(1));
        self.pending = Some(run);
        self.pending_group = Some(group);
        self.used = used;
        self.version = next;
        Ok(())
    }
    // 宿主在同一事务核对停令、原单、席位和未启动封存证据。原预扣不返还。
    pub fn retry_sealed(&mut self, run: u64, epoch: &str, group: u64) -> bool {
        let Some(next) = self.version.checked_add(1) else {
            return false;
        };
        if run == 0
            || self.pending != Some(run)
            || self.pending_group != Some(group)
            || self.retry_left != 1
            || !self.grant_reason(epoch, now(), Some(group)).is_empty()
        {
            return false;
        }
        self.pending = None;
        self.pending_group = None;
        self.retry_left = 0;
        self.version = next;
        true
    }
    pub fn stale(&self, epoch: &str) -> bool {
        self.pending.is_some() && self.epoch != epoch
    }
    pub(super) fn finish_selection(&mut self) {
        if self.pending.is_none() && self.remaining.is_some_and(|n| n > 0) {
            self.remaining = Some(0);
            self.retry_left = 0;
            self.version += 1;
        }
    }
    // Retire this grant, never refund or report a successful delivery.
    pub(super) fn retire_charge(&mut self, run: u64, group: u64) -> Result<(), Error> {
        if self.pending != Some(run) || self.pending_group != Some(group) || self.deepseek_used == 0
        {
            return Err(Error::StaleVersion);
        }
        self.pending = None;
        self.pending_group = None;
        self.remaining = Some(0);
        self.retry_left = 0;
        self.version = self
            .version
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        Ok(())
    }
    pub fn settle(&mut self, run: u64, success: bool) -> Result<(), Error> {
        if let Some(p) = self.pending {
            if p != run {
                return Err(Error::StaleVersion);
            }
            self.pending = None;
            self.pending_group = None;
            self.failures = if success { 0 } else { self.failures + 1 };
            if !success {
                // 任何执行器故障都须重新核对，连续故障额外冷却。
                self.remaining = None;
                self.retry_left = 0;
                if self.failures >= 2 {
                    self.cooldown = now() + 60
                }
            }
            self.version += 1;
        }
        Ok(())
    }
    pub fn view(&self, epoch: &str, paused: bool, group: Option<u64>) -> Value {
        let reason = self.reason(epoch, group);
        json!({"same_epoch":self.same_epoch(epoch),"enabled":reason.is_empty()&&!paused,"reason":if paused{"已暂停新派发"}else{reason},
          "route":self.dual,"models":self.models,"deepseek_used":self.deepseek_used,"codex_used":self.used.saturating_sub(self.deepseek_used),
          "pending":self.pending,"until":self.until,"remaining":self.remaining,"used":self.used,
          "groups":self.scope_groups(),"overlap":self.overlap,"retry_left":self.retry_left,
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

    fn grant(version: u64, limit: u64) -> Value {
        json!({"op":"codex_budget","version":version,"limit":limit,"until":now()+300,"evidence":"verified"})
    }

    #[test]
    fn only_explicit_plans_change_legacy_scope_and_default_head() {
        let mut gate = Budget::default();
        let mut req = grant(0, 3);
        req["groups"] = json!([4, 1]);
        gate.apply(&req, "a", now(), &[1, 3, 4]).unwrap();
        assert_eq!(gate.scope_groups(), [1, 4]);
        let old = json!(gate);
        assert!(old.get("scope_order").is_none());
        let mut gate: Budget = serde_json::from_value(old).unwrap();
        assert!(gate.order_locked("a"));
        assert!(!gate.order_locked("b"));
        let order = [4, 1, 3];
        let before = gate.clone();
        for bad in [
            json!([1]),
            json!([1, 4]),
            json!([4, 3]),
            json!([4, 4]),
            json!([]),
        ] {
            let mut invalid = grant(1, 3);
            invalid["groups"] = bad;
            assert!(
                gate.apply_in_order(&invalid, "b", now(), &order, true)
                    .is_err()
            );
            assert_eq!(gate, before);
        }
        gate.apply_in_order(&grant(1, 3), "b", now(), &order, true)
            .unwrap();
        assert_eq!(gate.scope_groups(), [4]);
        req["version"] = json!(2);
        gate.apply_in_order(&req, "b", now(), &order, true).unwrap();
        let mut gate: Budget = serde_json::from_value(json!(gate)).unwrap();
        assert_eq!(gate.view("b", false, Some(4))["groups"], json!([4, 1]));
        assert!(!gate.ready_for("b", 3));
        gate.reserve_for(8, "b", 4).unwrap();
        assert!(gate.order_locked("c"));
        let stop = json!({"op":"codex_stop", "version":gate.version});
        gate.apply(&stop, "c", now(), &[]).unwrap();
        assert!(gate.order_locked("c"));
        gate.settle(8, true).unwrap();
        assert!(!gate.order_locked("b"));
        gate.apply(&grant(gate.version, 1), "b", now(), &[1, 3, 4])
            .unwrap();
        assert_eq!(gate.scope_groups(), [1]);
        gate.until = now();
        assert!(!gate.order_locked("b"));
    }

    #[test]
    fn real_native_channel_needs_current_epoch_budget_and_original_receipt() {
        let mut gate = Budget::default();
        let grant = grant(0, 1);
        assert!(gate.reserve_for(1, "a", 1).is_err());
        gate.apply(&grant, "a", now(), &[1]).unwrap();
        assert!(!gate.ready_for("b", 1));
        gate.reserve_for(2, "a", 1).unwrap();
        assert!(gate.stale("b"));
        gate.apply(
            &json!({"op":"codex_stop","version":gate.version}),
            "b",
            now(),
            &[1],
        )
        .unwrap();
        assert!(gate.stale("b"));
        assert!(gate.reserve_for(2, "a", 1).is_err());
        assert!(gate.settle(3, true).is_err());
        assert!(gate.apply(&grant, "a", now(), &[1]).is_err());
        gate.settle(2, true).unwrap();
        assert_eq!(gate.remaining, Some(0));
        assert!(!gate.ready_for("a", 1));
    }
    #[test]
    fn failures_require_new_evidence_and_two_failures_trigger_cooling() {
        let mut g = Budget::default();
        for run in 1..=2 {
            g.apply(&grant(g.version, 3), "one", now(), &[1]).unwrap();
            g.reserve_for(run, "one", 1).unwrap();
            g.settle(run, false).unwrap();
            assert!(!g.ready_for("one", 1));
        }
        assert!(g.cooldown > now());
        assert!(g.apply(&grant(g.version, 3), "one", now(), &[1]).is_err());
    }

    #[test]
    fn grants_only_cover_existing_unfinished_groups() {
        let mut g = Budget::default();
        assert!(g.apply(&grant(0, 4), "a", now(), &[]).is_err());
        g.apply(&grant(0, 4), "a", now(), &[3, 6]).unwrap();
        assert!(g.ready_for("a", 3));
        assert_eq!(g.view("a", false, Some(3))["groups"], json!([3]));
        assert_eq!(g.view("a", false, Some(3))["retry_left"], 0);
        assert_eq!(g.view("a", true, Some(3))["enabled"], false);
        assert_eq!(g.view("a", false, None)["enabled"], false);
        let other = g.view("a", false, Some(6));
        assert_eq!(other["enabled"], false);
        assert!(!other["reason"].as_str().unwrap().is_empty());
        let before = g.clone();
        assert!(g.reserve_for(1, "a", 6).is_err());
        for bad in [
            json!(null),
            json!([]),
            json!([0]),
            json!([1]),
            json!([3, 4]),
            json!([3, 3]),
            json!(["3"]),
            json!([6, 9]),
        ] {
            let mut request = grant(g.version, 4);
            request["groups"] = bad;
            assert!(g.apply(&request, "a", now(), &[3, 6]).is_err());
        }
        for (field, bad) in [
            ("group", json!(3)),
            ("retry_unstarted", json!(null)),
            ("retry_unstarted", json!(1)),
            ("retry_unstarted", json!("true")),
        ] {
            let mut request = grant(g.version, 4);
            request[field] = bad;
            assert!(g.apply(&request, "a", now(), &[3, 6]).is_err());
        }
        assert_eq!(g, before);
        assert!(check_call(br#"{"body":{"op":"codex_stop","version":1,"version":1}}"#).is_err());
        assert!(check_call(br#"{"body":{"op":"codex_stop","version":1,"groups":[3]}}"#).is_err());
        assert!(check_call(br#"{"body":{"op":"codex_stop","version":1}}"#).is_ok());
    }

    fn opted_in(limit: u64) -> Budget {
        let mut g = Budget::default();
        let mut request = grant(0, limit);
        request["groups"] = json!([1, 3]);
        request["retry_unstarted"] = json!(true);
        g.apply(&request, "a", now(), &[1, 3]).unwrap();
        g.reserve_for(7, "a", 1).unwrap();
        g
    }

    #[test]
    fn sealed_retry_is_once_per_grant_and_does_not_refund_or_reset_failures() {
        let mut g = opted_in(4);
        g.failures = 1;
        let before = g.clone();
        assert!(!g.retry_sealed(8, "a", 1));
        assert!(!g.retry_sealed(7, "b", 1));
        assert!(!g.retry_sealed(7, "a", 3));
        assert!(g.apply(&grant(g.version, 5), "a", now(), &[1]).is_err());
        assert_eq!(g, before);
        assert!(g.retry_sealed(7, "a", 1));
        assert_eq!(g.version, before.version + 1);
        assert_eq!((g.pending(), g.retry_left, g.failures), (None, 0, 1));
        assert_eq!((g.used, g.remaining), (1, Some(3)));
        assert!(!g.retry_sealed(7, "a", 1));
        g.reserve_for(8, "a", 1).unwrap();
        g.settle(8, true).unwrap();
        g.reserve_for(9, "a", 3).unwrap();
        let before = g.clone();
        assert!(!g.retry_sealed(9, "a", 3));
        assert_eq!(g, before);
        assert_eq!((g.used, g.remaining), (3, Some(1)));
    }

    #[test]
    fn invalidated_or_missing_grant_never_clears_the_original_operation() {
        let mut normal = Budget::default();
        normal.apply(&grant(0, 3), "a", now(), &[1]).unwrap();
        normal.reserve_for(7, "a", 1).unwrap();
        let mut expired = opted_in(3);
        expired.until = now();
        let mut cooling = opted_in(3);
        cooling.cooldown = now() + 60;
        let mut revoked = opted_in(3);
        let stop = json!({"op":"codex_stop","version":revoked.version});
        revoked.apply(&stop, "a", now(), &[]).unwrap();
        for mut g in [normal, expired, cooling, revoked, opted_in(1)] {
            let before = g.clone();
            assert!(!g.retry_sealed(7, "a", 1));
            assert_eq!(g, before);
            g.settle(7, true).unwrap();
            assert_eq!(g.pending(), None);
        }
    }

    #[test]
    fn legacy_budget_can_settle_but_cannot_claim_or_retry_without_scope() {
        let mut g: Budget = serde_json::from_value(json!({
            "version":4,"epoch":"a","remaining":3,"used":1,"until":now()+300,
            "failures":0,"cooldown":0,"pending":7,"evidence":"legacy"
        }))
        .unwrap();
        assert!(!g.retry_sealed(7, "a", 1));
        g.settle(7, true).unwrap();
        assert!(!g.ready_for("a", 1));
        assert!(g.reserve_for(8, "a", 1).is_err());
        g.apply(&grant(g.version, 3), "a", now(), &[3]).unwrap();
        assert!(g.ready_for("a", 3));
    }
}
