//! 岗位收件与本地竞争演练。宿主认证岗位、检查停令和版本，并在同一事务持久化命令与结果。
//! 模拟单号和两项资源只在本收件箱有效，不会启动执行器或授予真实工单的办理权。
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

const CONTROL: u64 = 1;
const DENIED: &str = "无权办理或收件资格已失效";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Inbox {
    directory: u64,
    roles: BTreeMap<u64, Role>,
    messages: Vec<Message>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Role {
    groups: BTreeSet<String>,
    active: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    Notice,
    Each,
    Race,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Delivery {
    mode: Mode,
    #[serde(default)]
    roles: BTreeSet<u64>,
    #[serde(default)]
    groups: BTreeSet<String>,
    summary: String,
    #[serde(default)]
    material: String,
    task: Option<u64>,
    until: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Recipient {
    role: u64,
    // 显式指定和选组重叠时仍须保留全部组资格，显式路径不能绕过离组。
    groups: BTreeSet<String>,
    revoked_at_directory: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revoked_at: Option<u64>,
    taken_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Replacement {
    directory: u64,
    version: u64,
    previous: Recipient,
    new: u64,
    reason: String,
    at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Message {
    id: u64,
    directory: u64,
    delivery: Delivery,
    recipients: Vec<Recipient>,
    changes: Vec<Replacement>,
    reservations: Vec<Reservation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Open,
    Reserved,
    Compensating,
    Released,
    Ready,
    Started,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Proof {
    at: u64,
    evidence: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Allocation {
    granted: u8,
    proof: Proof,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Reservation {
    round: u64,
    winner: u64,
    at: u64,
    // 模拟分配器先取得第一项。第二项失败时第一项仍占用，必须另行确认释放。
    allocation: Option<Allocation>,
    release: Option<Proof>,
    reopen: Option<Proof>,
    started_at: Option<u64>,
}

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
enum Command {
    #[serde(rename = "inbox_role")]
    Role {
        role: u64,
        #[serde(default)]
        groups: BTreeSet<String>,
        active: bool,
    },
    #[serde(rename = "inbox_send")]
    Send(Delivery),
    #[serde(rename = "inbox_replace")]
    Replace {
        id: u64,
        old: u64,
        new: u64,
        reason: String,
    },
    #[serde(rename = "inbox_take")]
    Take { id: u64 },
    #[serde(rename = "inbox_claim")]
    Claim { id: u64, round: u64 },
    #[serde(rename = "inbox_allocate")]
    Allocate {
        id: u64,
        round: u64,
        success: bool,
        evidence: String,
    },
    #[serde(rename = "inbox_release")]
    Release {
        id: u64,
        round: u64,
        evidence: String,
    },
    #[serde(rename = "inbox_reopen")]
    Reopen { id: u64, round: u64, reason: String },
    #[serde(rename = "inbox_start")]
    Start { id: u64, round: u64 },
}

fn check_text(text: &str, limit: usize) -> Result<(), String> {
    if text.trim().is_empty() || text.chars().count() > limit {
        return Err(format!("内容不能为空或超过 {limit} 字"));
    }
    Ok(())
}

impl Inbox {
    fn role(&mut self, role: u64, next: Role, now: u64) -> Result<Value, String> {
        if !(2..=1_000_000).contains(&role) {
            return Err("收件岗位编号范围为 2 至 1000000".into());
        }
        for g in &next.groups {
            check_text(g, 48)?;
            if g.trim() != g {
                return Err("组名首尾不能有空白".into());
            }
        }
        self.directory = self.directory.checked_add(1).ok_or("目录版本耗尽")?;
        // 把撤权写入旧分支。重新入组或恢复账号只影响后续投递。
        for msg in &mut self.messages {
            if let Some(r) = msg.recipients.iter_mut().find(|r| r.role == role)
                && r.revoked_at_directory.is_none()
                && (!next.active || !r.groups.is_subset(&next.groups))
            {
                r.revoked_at_directory = Some(self.directory);
                r.revoked_at = Some(now);
            }
        }
        self.roles.insert(role, next);
        Ok(json!({"role": role, "directory": self.directory}))
    }

    fn send(&mut self, d: Delivery, now: u64) -> Result<Value, String> {
        check_text(&d.summary, 160)?;
        if d.material.chars().count() > 4096 || d.until <= now {
            return Err("材料超过 4096 字或已过期".into());
        }
        match (d.mode, d.task) {
            (Mode::Race, Some(1..)) => {
                if self.messages.iter().any(|m| m.delivery.task == d.task) {
                    return Err("模拟工单已投递，请沿原号办理".into());
                }
            }
            (Mode::Notice | Mode::Each, None) => {}
            _ => return Err("仅竞争领取须指定正整数模拟工单号".into()),
        }
        if d.roles
            .iter()
            .any(|id| !self.roles.get(id).is_some_and(|r| r.active))
        {
            return Err("指定岗位缺失或已撤权".into());
        }
        let mut recipients = Vec::new();
        let mut missing = d.groups.clone();
        for (&role, r) in &self.roles {
            if !r.active {
                continue;
            }
            let groups: BTreeSet<_> = r.groups.intersection(&d.groups).cloned().collect();
            if groups.is_empty() && !d.roles.contains(&role) {
                continue;
            }
            for g in &groups {
                missing.remove(g);
            }
            recipients.push(Recipient {
                role,
                groups,
                revoked_at_directory: None,
                revoked_at: None,
                taken_at: None,
            });
        }
        if recipients.is_empty() || !missing.is_empty() {
            return Err("收件名单为空或指定组无合格岗位".into());
        }
        let id = self.messages.len() as u64 + 1;
        let message = Message {
            id,
            delivery: d,
            directory: self.directory,
            recipients,
            changes: Vec::new(),
            reservations: Vec::new(),
        };
        let required = message.required();
        self.messages.push(message);
        Ok(json!({"id": id, "required": required, "version": 1}))
    }

    pub fn apply(&mut self, actor: u64, body: &Value, now: u64) -> Result<Value, String> {
        use Command::*;
        let command: Command =
            serde_json::from_value(body.clone()).map_err(|_| "收件命令字段或格式不正确")?;
        if actor != CONTROL && !matches!(command, Take { .. } | Claim { .. } | Start { .. }) {
            return Err(DENIED.into());
        }
        let id = match command {
            Role {
                role,
                groups,
                active,
            } => return self.role(role, self::Role { groups, active }, now),
            Send(d) => return self.send(d, now),
            Replace { id, .. }
            | Take { id }
            | Claim { id, .. }
            | Allocate { id, .. }
            | Release { id, .. }
            | Reopen { id, .. }
            | Start { id, .. } => id,
        };
        let msg = self
            .messages
            .iter_mut()
            .find(|m| m.id == id)
            .ok_or(DENIED)?;
        if actor != CONTROL && !msg.eligible(actor, now) {
            return Err(DENIED.into());
        }
        if msg.archived(now) {
            return Err("逐岗收件已归档，仅可查阅".into());
        }
        match command {
            Take { .. } => {
                let r = msg
                    .recipients
                    .iter_mut()
                    .find(|r| r.role == actor)
                    .ok_or(DENIED)?;
                let taken = *r.taken_at.get_or_insert(now);
                Ok(json!({"id": id, "taken": taken}))
            }
            Replace {
                old, new, reason, ..
            } => {
                check_text(&reason, 512)?;
                if msg.delivery.until <= now
                    || !matches!(msg.phase(), Phase::Open | Phase::Released)
                {
                    return Err("已过期或原预留未结清".into());
                }
                if msg.recipients.iter().any(|r| r.role == new)
                    || msg.changes.iter().any(|c| c.previous.role == new)
                {
                    return Err("补位岗已在本件名单中".into());
                }
                let r = msg
                    .recipients
                    .iter_mut()
                    .find(|r| r.role == old && r.revoked_at_directory.is_some())
                    .ok_or("只能替换已失权岗位")?;
                if !self
                    .roles
                    .get(&new)
                    .is_some_and(|n| n.active && r.groups.is_subset(&n.groups))
                {
                    return Err("补位岗不具备原资格".into());
                }
                let version = msg.changes.len() as u64 + 2;
                msg.changes.push(Replacement {
                    directory: self.directory,
                    version,
                    previous: r.clone(),
                    new,
                    reason,
                    at: now,
                });
                r.role = new;
                r.taken_at = None;
                r.revoked_at_directory = None;
                r.revoked_at = None;
                Ok(json!({"id": id, "version": version, "required": msg.required()}))
            }
            other => msg.competition(actor, other, now),
        }
    }

    pub fn active(&self, actor: u64) -> bool {
        self.roles.get(&actor).is_some_and(|role| role.active)
    }
    pub fn groups(&self, actor: u64) -> Option<&BTreeSet<String>> {
        self.roles.get(&actor).map(|role| &role.groups)
    }
    pub fn view(&self, actor: u64, now: u64) -> Value {
        let roles: Vec<_> = self
            .roles
            .iter()
            .filter(|(id, r)| actor == CONTROL || (actor == **id && r.active))
            .map(|(id, r)| json!({"role": id, "groups": r.groups, "active": r.active}))
            .collect();
        let messages: Vec<_> = self
            .messages
            .iter()
            .filter(|m| actor == CONTROL || m.eligible(actor, now))
            .map(|m| m.view(actor, now))
            .collect();
        json!({"roles": roles, "messages": messages})
    }
}

impl Message {
    // 归档只描述收件终态，按当前名单和原始回执推导，不写入账本或改变竞争阶段。
    fn archived(&self, now: u64) -> bool {
        self.delivery.mode == Mode::Each
            && self.delivery.until <= now
            && self.delivery.task.is_none()
            && self.reservations.is_empty()
            && !self.recipients.is_empty()
            && self.recipients.iter().all(|r| {
                r.taken_at.is_some_and(|at| at < self.delivery.until)
                    && (r.revoked_at_directory.is_none()
                        || r.revoked_at.is_some_and(|at| at >= self.delivery.until))
            })
    }

    fn required(&self) -> usize {
        match self.delivery.mode {
            Mode::Each => self.recipients.len(),
            Mode::Race => 1,
            Mode::Notice => 0,
        }
    }

    fn eligible(&self, actor: u64, now: u64) -> bool {
        self.delivery.until > now
            && self
                .recipients
                .iter()
                .any(|r| r.role == actor && r.revoked_at_directory.is_none())
    }

    fn phase(&self) -> Phase {
        match self.reservations.last() {
            None => Phase::Open,
            Some(r) if r.reopen.is_some() => Phase::Open,
            Some(r) if r.started_at.is_some() => Phase::Started,
            Some(r) if r.release.is_some() => Phase::Released,
            Some(r) => match &r.allocation {
                None => Phase::Reserved,
                Some(a) if a.granted == 2 => Phase::Ready,
                Some(_) => Phase::Compensating,
            },
        }
    }

    fn round(&self) -> u64 {
        self.reservations.len() as u64 + u64::from(self.phase() == Phase::Open)
    }

    fn competition(&mut self, actor: u64, cmd: Command, now: u64) -> Result<Value, String> {
        use Command::*;
        let round = match cmd {
            Claim { round, .. }
            | Allocate { round, .. }
            | Release { round, .. }
            | Reopen { round, .. }
            | Start { round, .. } => round,
            _ => return Err(DENIED.into()),
        };
        if self.delivery.mode != Mode::Race || round != self.round() {
            return Err("非竞争单或轮次不符".into());
        }
        let phase = self.phase();
        let proof = |evidence: String| -> Result<Proof, String> {
            check_text(&evidence, 512)?;
            Ok(Proof { at: now, evidence })
        };
        if matches!(cmd, Claim { .. }) {
            if phase != Phase::Open
                || !self
                    .recipients
                    .iter()
                    .any(|r| r.role == actor && r.taken_at.is_some())
            {
                return Err("请先收件，且仅可领取开放中的竞争单".into());
            }
            self.reservations.push(Reservation {
                round,
                winner: actor,
                at: now,
                allocation: None,
                release: None,
                reopen: None,
                started_at: None,
            });
        } else {
            let winner = self.reservations.last().ok_or("尚无预留")?.winner;
            let valid = self.eligible(winner, now);
            let can_reopen = self.delivery.until > now
                && self
                    .recipients
                    .iter()
                    .any(|r| r.revoked_at_directory.is_none());
            let r = self.reservations.last_mut().ok_or("尚无预留")?;
            match (cmd, phase) {
                (
                    Allocate {
                        success, evidence, ..
                    },
                    Phase::Reserved,
                ) => {
                    r.allocation = Some(Allocation {
                        granted: if success { 2 } else { 1 },
                        proof: proof(evidence)?,
                    });
                }
                // 撤权、到期不影响主控对原轮次的对账权限。未明预留仍须先取得申请结果。
                (Release { evidence, .. }, Phase::Compensating | Phase::Ready)
                    if phase == Phase::Compensating || !valid =>
                {
                    r.release = Some(proof(evidence)?);
                }
                (Reopen { reason, .. }, Phase::Released) if can_reopen => {
                    r.reopen = Some(proof(reason)?);
                }
                (Start { .. }, Phase::Ready) if actor == winner && valid => {
                    r.started_at = Some(now);
                }
                _ => return Err("当前预留阶段、资格或补偿依据不允许此操作".into()),
            }
        }
        Ok(json!({"id": self.id, "round": self.round(), "phase": self.phase()}))
    }

    fn view(&self, actor: u64, now: u64) -> Value {
        let admin = actor == CONTROL;
        let phase = self.phase();
        let winner = self
            .reservations
            .last()
            .filter(|_| phase != Phase::Open)
            .map(|r| r.winner);
        let recipients: Vec<_> = self.recipients.iter()
            .filter(|r| admin || r.role == actor)
            .map(|r| json!({"role": r.role, "eligible": self.delivery.until > now && r.revoked_at_directory.is_none(),
                "taken": r.taken_at.is_some(), "taken_at": r.taken_at,
                "revoked_at_directory": r.revoked_at_directory}))
            .collect();
        let mut result = json!({
            "id": self.id, "mode": self.delivery.mode, "summary": self.delivery.summary,
            "until": self.delivery.until, "expired": self.delivery.until <= now, "version": self.changes.len() + 1,
            "required": self.required(), "recipients": recipients,
            "task": self.delivery.task, "phase": phase, "round": self.round(),
            "winner": winner.filter(|&w| admin || w == actor),
        });
        if admin {
            result["archived"] = json!(self.archived(now));
            result["directory"] = json!(self.directory);
            result["roles"] = json!(self.delivery.roles);
            result["groups"] = json!(self.delivery.groups);
            result["changes"] = json!(self.changes);
            result["reservations"] = json!(self.reservations);
            result["held"] = match phase {
                Phase::Open | Phase::Released => json!(0),
                Phase::Reserved => Value::Null,
                Phase::Compensating => json!(1),
                Phase::Ready | Phase::Started => json!(2),
            };
        }
        let may_read = match self.delivery.mode {
            Mode::Race => winner == Some(actor) && matches!(phase, Phase::Ready | Phase::Started),
            _ => self
                .recipients
                .iter()
                .any(|r| r.role == actor && r.taken_at.is_some()),
        };
        if admin || may_read {
            result["material"] = json!(self.delivery.material);
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl Inbox {
        fn ok(&mut self, actor: u64, cmd: Value) -> Value {
            self.apply(actor, &cmd, 10).unwrap()
        }

        fn rejected(&mut self, actor: u64, cmd: Value) {
            let original = json!(self);
            assert!(self.apply(actor, &cmd, 10).is_err(), "{cmd}");
            assert_eq!(json!(self), original);
        }

        fn register(&mut self, role: u64, groups: &[&str]) {
            self.ok(
                CONTROL,
                json!({"op":"inbox_role","role":role,"groups":groups,"active":true}),
            );
        }

        fn inspect(&self) -> Value {
            self.view(CONTROL, 10)["messages"][0].clone()
        }
    }

    fn directory() -> Inbox {
        let mut inbox = Inbox::default();
        inbox.register(2, &["甲", "乙"]);
        inbox.register(3, &["甲"]);
        inbox
    }

    fn take() -> Value {
        json!({"op":"inbox_take","id":1})
    }

    #[test]
    fn expired_each_archive_is_read_only_and_preserves_receipts_across_reload() {
        let mut b = directory();
        b.ok(
            CONTROL,
            json!({"op":"inbox_send","mode":"each","groups":["甲"],
            "summary":"逐岗核对","until":20}),
        );
        b.ok(2, take());
        assert_eq!(b.view(CONTROL, 20)["messages"][0]["archived"], false);
        b.apply(3, &take(), 19).unwrap();
        let bytes = serde_json::to_vec(&b).unwrap();
        let mut b: Inbox = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(b.view(CONTROL, 19)["messages"][0]["archived"], false);
        assert!(b.view(2, 19)["messages"][0].get("archived").is_none());
        assert_eq!(b.view(2, 20)["messages"], json!([]));
        let view = b.view(CONTROL, 20);
        let msg = &view["messages"][0];
        assert_eq!(msg["archived"], true);
        assert_eq!(msg["phase"], "open");
        assert_eq!(msg["held"], 0);
        assert_eq!(msg["version"], 1);
        assert_eq!(msg["recipients"][0]["taken_at"], 10);
        assert_eq!(msg["recipients"][1]["taken_at"], 19);
        assert!(b.apply(2, &take(), 20).is_err());
        let replace = json!({"op":"inbox_replace","id":1,"old":2,"new":4,"reason":"补位"});
        assert!(b.apply(CONTROL, &replace, 20).is_err());
        assert_eq!(serde_json::to_vec(&b).unwrap(), bytes);
    }

    #[test]
    fn revoke_before_deadline_needs_attention_but_later_changes_preserve_receipts() {
        for at in [15, 20, 25] {
            let mut b = directory();
            b.ok(
                CONTROL,
                json!({"op":"inbox_send","mode":"each","roles":[2],"summary":"test","until":20}),
            );
            b.ok(2, take());
            let revoke = json!({"op":"inbox_role","role":2,"active":false});
            b.apply(CONTROL, &revoke, at).unwrap();
            b.apply(CONTROL, &revoke, 30).unwrap();
            assert_eq!(b.view(CONTROL, 31)["messages"][0]["archived"], at >= 20);
        }
    }

    #[test]
    fn archive_excludes_notices_races_and_inconsistent_each_records() {
        let mut b = directory();
        b.ok(
            CONTROL,
            json!({"op":"inbox_send","mode":"notice","roles":[2],
            "summary":"通告","until":20}),
        );
        b.ok(2, take());
        assert_eq!(b.view(CONTROL, 20)["messages"][0]["archived"], false);
        let mut b = reserved();
        assert_eq!(b.view(CONTROL, 20)["messages"][0]["archived"], false);
        let msg = &mut b.messages[0];
        msg.delivery.mode = Mode::Each;
        msg.delivery.task = None;
        assert!(!msg.archived(20));
        msg.reservations.clear();
        msg.recipients[0].taken_at = Some(20);
        assert!(!msg.archived(20));
        msg.recipients.clear();
        assert!(!msg.archived(20));
    }

    #[test]
    fn b1_overlap_departure_late_join_and_explicit_replacement() {
        let mut b = directory();
        let result = b.ok(CONTROL, json!({"op":"inbox_send","mode":"each",
            "roles":[2,2],"groups":["甲","乙"],"summary":"逐岗核对","material":"分支材料","until":20}));
        assert_eq!(result, json!({"id":1,"version":1,"required":2}));
        assert_eq!(b.inspect()["recipients"].as_array().unwrap().len(), 2);
        let first = b.ok(3, take());
        assert_eq!(b.apply(3, &take(), 11).unwrap(), first);
        assert_eq!(b.view(3, 11)["messages"][0]["material"], "分支材料");
        b.register(2, &["甲"]);
        b.register(4, &["甲"]);
        b.rejected(2, take());
        b.rejected(4, take());
        b.register(2, &["甲", "乙"]);
        b.rejected(2, take());
        assert_eq!(b.view(2, 11)["messages"], json!([]));
        assert_eq!(b.inspect()["required"], 2);
        let replace = json!({"op":"inbox_replace","id":1,"old":2,"new":4,"reason":"原岗离组"});
        b.rejected(CONTROL, replace.clone());
        b.register(4, &["甲", "乙"]);
        b.rejected(4, replace.clone());
        assert_eq!(b.ok(CONTROL, replace)["version"], 2);
        assert_eq!(b.inspect()["changes"][0]["previous"]["role"], 2);
        assert_eq!(b.inspect()["required"], 2);
        assert_eq!(b.view(CONTROL, 20)["messages"][0]["archived"], false);
        assert_eq!(b.ok(3, take()), first);
        b.ok(4, take());
        assert_eq!(b.view(CONTROL, 20)["messages"][0]["archived"], true);
        assert_eq!(
            b.view(4, 11)["messages"][0]["recipients"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        b.ok(CONTROL, json!({"op":"inbox_role","role":4,"active":false}));
        b.rejected(4, take());
        assert_eq!(b.view(4, 11)["messages"], json!([]));
        assert_eq!(b.view(3, 20)["messages"], json!([]));
        assert!(b.apply(3, &take(), 20).is_err());
    }

    #[test]
    fn no_partial_delivery_or_actor_override_and_notice_cannot_claim() {
        let mut b = directory();
        b.rejected(
            CONTROL,
            json!({"op":"inbox_role","role":1_000_001,"active":true}),
        );
        let mut notice = json!({"op":"inbox_send","mode":"notice","summary":"通告","until":20});
        b.rejected(CONTROL, notice.clone());
        notice["roles"] = json!([2, 9]);
        b.rejected(CONTROL, notice.clone());
        notice["roles"] = json!([2]);
        notice["groups"] = json!(["缺失组"]);
        b.rejected(CONTROL, notice.clone());
        notice["groups"] = json!([]);
        b.rejected(2, notice.clone());
        assert_eq!(b.ok(CONTROL, notice)["required"], 0);
        b.rejected(CONTROL, take());
        b.rejected(3, json!({"op":"inbox_take","actor":2,"id":1}));
        b.rejected(3, json!({"op":"inbox_role","role":3,"active":true}));
        b.ok(2, take());
        b.rejected(2, json!({"op":"inbox_claim","id":1,"round":1}));
    }

    fn reserved() -> Inbox {
        let mut b = directory();
        let race = json!({"op":"inbox_send","mode":"race","roles":[2,3],"task":30,
            "summary":"竞争单","material":"限胜者查看","until":20});
        b.ok(CONTROL, race.clone());
        b.rejected(CONTROL, race);
        let claim = json!({"op":"inbox_claim","id":1,"round":1});
        b.rejected(2, claim.clone());
        b.ok(2, take());
        b.ok(3, take());
        b.ok(2, claim.clone());
        b.rejected(3, claim);
        assert_eq!(b.inspect()["reservations"].as_array().unwrap().len(), 1);
        assert!(b.view(2, 10)["messages"][0].get("material").is_none());
        b
    }

    #[test]
    fn b2_partial_failure_holds_the_slot_until_release_and_separate_reopen() {
        let mut b = reserved();
        let claim = json!({"op":"inbox_claim","id":1,"round":2});
        let start = json!({"op":"inbox_start","id":1,"round":1});
        let fail =
            json!({"op":"inbox_allocate","id":1,"round":1,"success":false,"evidence":"第二项拒绝"});
        let release = json!({"op":"inbox_release","id":1,"round":1,"evidence":"第一项已释放"});
        let reopen = json!({"op":"inbox_reopen","id":1,"round":1,"reason":"已核实资源恢复"});
        b.rejected(2, start.clone());
        b.rejected(CONTROL, release.clone());
        b.rejected(2, fail.clone());
        b.ok(CONTROL, fail.clone());
        let mut b: Inbox = serde_json::from_slice(&serde_json::to_vec(&b).unwrap()).unwrap();
        assert_eq!(b.inspect()["phase"], "compensating");
        assert_eq!(b.inspect()["held"], 1);
        b.rejected(2, start.clone());
        b.rejected(3, start);
        b.rejected(3, claim.clone());
        b.rejected(CONTROL, reopen.clone());
        b.rejected(2, release.clone());
        b.ok(CONTROL, release);
        assert_eq!(b.inspect()["held"], 0);
        b.rejected(3, claim.clone());
        b.rejected(
            CONTROL,
            json!({"op":"inbox_reopen","id":1,"round":1,"reason":"  "}),
        );
        assert_eq!(b.ok(CONTROL, reopen)["round"], 2);
        b.ok(3, claim);
        b.rejected(CONTROL, fail);
        b.ok(
            CONTROL,
            json!({"op":"inbox_allocate","id":1,"round":2,"success":true,"evidence":"两项确认"}),
        );
        let start = json!({"op":"inbox_start","id":1,"round":2});
        b.rejected(2, start.clone());
        assert!(b.view(2, 10)["messages"][0].get("material").is_none());
        assert_eq!(b.view(3, 10)["messages"][0]["material"], "限胜者查看");
        b.ok(3, start.clone());
        b.rejected(3, start);
        assert_eq!(b.inspect()["phase"], "started");
        assert_eq!(b.inspect()["winner"], 3);
        assert_eq!(b.inspect()["reservations"][0]["winner"], 2);
    }

    #[test]
    fn revoked_winner_cannot_start_but_original_round_still_reconciles() {
        let mut b = reserved();
        b.ok(CONTROL, json!({"op":"inbox_role","role":2,"active":false}));
        b.register(4, &[]);
        b.rejected(
            CONTROL,
            json!({"op":"inbox_replace","id":1,"old":2,"new":4,"reason":"撤权"}),
        );
        b.ok(
            CONTROL,
            json!({"op":"inbox_allocate","id":1,"round":1,"success":true,"evidence":"原申请成功"}),
        );
        b.rejected(2, json!({"op":"inbox_start","id":1,"round":1}));
        b.rejected(3, json!({"op":"inbox_claim","id":1,"round":1}));
        assert_eq!(b.inspect()["held"], 2);
        b.apply(
            CONTROL,
            &json!({"op":"inbox_release","id":1,"round":1,"evidence":"原件释放完毕"}),
            21,
        )
        .unwrap();
        assert!(
            b.apply(
                CONTROL,
                &json!({"op":"inbox_reopen","id":1,"round":1,"reason":"超期"}),
                21
            )
            .is_err()
        );
        assert_eq!(b.inspect()["held"], 0);
    }
}
