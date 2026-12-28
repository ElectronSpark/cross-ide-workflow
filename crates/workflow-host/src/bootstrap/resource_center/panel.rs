//! The resource projection uses one ledger snapshot and never advances the scheduler.
use super::*;
use crate::bootstrap::{REPLAY_DISPUTE_ACTION, REPLAY_DISPUTE_REASON};

fn earlier_gate(order: &[u64], target: u64, awaiting: &[u64]) -> Option<u64> {
    let mut seen = std::collections::HashSet::new();
    for &id in order {
        if id == 0 || !seen.insert(id) {
            return None;
        }
    }
    let target_index = order.iter().position(|&id| id == target)?;
    order[..target_index]
        .iter()
        .copied()
        .find(|id| awaiting.contains(id))
}

// Group IDs identify authorizations. The UI always links to the actual job,
// including a group's second or later child waiting for acceptance.
fn wait_for(row: &mut Value, job: &Job) {
    let (state, reason, next) = match job.state.as_str() {
        "acceptance" => ("acceptance", "待签收", "核对候选与独验意见后签收或退回"),
        "running" => ("running", "在途", "等待原操作交回，禁止补发"),
        "reviewing" => ("reviewing", "在途", "等待原操作交回，禁止补发"),
        "uncertain" => ("uncertain", "原操作待核", "核对原票、回件及占用，禁止补发"),
        "blocked" => ("blocked", "执行受阻", "核查错误和平台权限"),
        "returned" => ("returned", "已退回", "沿原单补证"),
        _ if job.plan.held => ("held", "已暂挂", "在看板核对原卡片"),
        _ if job.plan.cancelled => ("cancelled", "已取消", "在看板核对原条款"),
        _ if row["barrier_state"] == "scheduled" => {
            ("scheduled", "排在本次领取前", "按调度顺位等待")
        }
        _ => (
            "approval",
            "未获通道核准",
            "核对当前授权范围，禁止越过未批目标",
        ),
    };
    row["queue_barrier"] = json!(job.id);
    row["barrier_state"] = json!(state);
    row["reason"] = json!(format!("工单 #{} {reason}", job.id));
    row["owner"] = json!(if matches!(state, "running" | "reviewing" | "scheduled") {
        "调度器"
    } else {
        "指挥者"
    });
    row["next"] = json!(format!("先核对工单 #{}，{next}", job.id));
    row["eligible"] = json!(state == "scheduled");
}

fn usage_band(total: u64, used: u64, available: bool) -> &'static str {
    if total == 0 || used > total {
        "invalid"
    } else if !available {
        "offline"
    } else if used == total {
        "full"
    } else if used == 0 {
        "free"
    } else {
        "shared"
    }
}

impl Center {
    pub(super) fn sprint_reason(&self, j: &Job, epoch: &str, at: u64) -> Option<&'static str> {
        self.sprint
            .reason(j, at, || self.assess(j, &j.phase, epoch, at))
    }
    pub(super) fn usage(&self, p: &Pool, at: u64) -> Value {
        let mut row = json!(p);
        let held = self.held(&p.name);
        let online = p.ready(at) && !self.faulty(&p.name);
        let free = if online && self.admits(p, 1, false) {
            p.capacity.saturating_sub(held)
        } else {
            0
        };
        row["held"] = json!(held);
        row["free"] = json!(free);
        row["band"] = json!(usage_band(p.capacity, held, online));
        row["available"] = json!(online);
        row
    }
    fn guidance(
        &self,
        s: &Office,
        j: &Job,
        epoch: &str,
        at: u64,
    ) -> (&'static str, &'static str, &'static str) {
        if ((j.state == "queued" && !s.paused && !j.plan.held && !j.plan.cancelled)
            || j.state == "acceptance")
            && let Some(reason) = self.workflow.reason(j, at)
        {
            return ("工作流待核", "指挥者", reason);
        }
        match j.state.as_str() {
            "uncertain" => return ("原操作未决", "指挥者", "核对原票、回件及占用，禁止补派"),
            "running" | "reviewing" => return ("在途", "执行岗", "等待原号交回"),
            "acceptance" => return ("待签收", "指挥者", "核对候选与独验意见"),
            "blocked" | "returned" => return ("已阻塞或退回", "指挥者", "查看原单并补充依据"),
            _ => {}
        }
        if s.paused || j.plan.held || j.plan.cancelled {
            return ("已停派", "指挥者", "核对停令和工单状态");
        }
        if j.state == "queued" && s.replay_disputes.contains(&j.id) {
            return (REPLAY_DISPUTE_REASON, "指挥者", REPLAY_DISPUTE_ACTION);
        }
        if let Some(reason) = self.sprint_reason(j, epoch, at) {
            return (reason, "主控", "核对 Sprint 范围、边界及跨期许可");
        }
        if self.priority_blocked(j.id, at) {
            return (
                "优先级待核定",
                "主控",
                "重新核定本单等级。P0 须逐单批准并指定期限",
            );
        }
        if self.cycle(s).contains(&j.id) {
            return ("等待成环", "指挥者", "核查前置与持有者，确认安全让出点");
        }
        if !self.predecessors(s, j.id).is_empty() {
            return ("前置未签收", "前置工单负责人", "先完成所列前置");
        }
        let a = self.assess(j, &j.phase, epoch, at);
        for part in a["parts"].as_array().into_iter().flatten() {
            if part["skipped"] == true || part["required"].as_u64() <= part["picked"].as_u64() {
                continue;
            }
            for r in part["candidates"].as_array().into_iter().flatten() {
                match r["status"].as_str() {
                    Some("ready") => continue,
                    Some("unregistered") => {
                        return ("待登记", "资源管理员", "核实规范名称、别名与单位");
                    }
                    Some("permission") => {
                        return ("缺使用许可", "主控", "核对资源、动作、数量与时限");
                    }
                    Some("offline") => return ("资源离线", "维护岗", "复查状态与未结故障"),
                    Some("busy") => return ("容量不足", "持有者", "按原操作结清占用"),
                    _ => return ("需求冲突", "工单负责人", "核对别名、容量与单位"),
                }
            }
        }
        if s.native.pending().is_some() {
            return ("执行席占用中", "调度器", "等候原操作结算");
        }
        if !s.native.ready_for(epoch, j.group) {
            return ("通道待核准", "主控", "在指挥与审批中复核本组额度和期限");
        }
        ("已具备条件", "调度器", "按调度顺序复查并领取")
    }
    pub(super) fn panel(&self, s: &Office, epoch: &str, at: u64) -> (Vec<Value>, Value) {
        let mut rows = Vec::new();
        // Retain the original scope across a restart for diagnosis only.
        let conflict = self.scope_conflict(s, &s.native, None);
        let mut blocked = 0;
        let selected = self.choose(s, epoch).map(|i| &s.items[i]);
        let order: Vec<_> = s
            .unfinished_groups()
            .into_iter()
            .filter(|&g| s.native.grant_reason(epoch, at, Some(g)).is_empty())
            .collect();
        let awaiting: Vec<_> = s
            .items
            .iter()
            .filter(|j| j.state == "acceptance")
            .map(|j| j.group)
            .collect();
        let mut seen = BTreeSet::new();
        let mut barrier: Option<&Job> = None;
        for (j, mut row) in self.queue(s, at) {
            let (reason, owner, next) = self.guidance(s, j, epoch, at);
            row["reason"] = json!(reason);
            row["owner"] = json!(owner);
            row["next"] = json!(next);
            if reason == REPLAY_DISPUTE_REASON {
                row["kind"] = json!("blocked");
                row["replay_state"] = json!("different");
            }
            if j.state == "queued" && self.sprint_reason(j, epoch, at).is_some() {
                row["sprint_blocked"] = json!(true);
            }
            let chosen = selected.is_some_and(|p| p.id == j.id);
            row["selected"] = json!(chosen);
            row["eligible"] = json!(reason == "已具备条件" && self.eligible(s, j, epoch, at));
            if seen.insert(j.group) && !Self::queue_open(s, j, epoch) {
                barrier.get_or_insert(j);
            }
            if let Some(focus) = selected.filter(|_| !chosen) {
                if reason == "执行席占用中"
                    && matches!(focus.state.as_str(), "running" | "reviewing" | "uncertain")
                {
                    wait_for(&mut row, focus);
                } else if reason == "已具备条件" {
                    // A priority winner can itself await acceptance later in plan order.
                    let earlier = earlier_gate(&order, j.group, &awaiting);
                    if focus.state == "acceptance"
                        && (earlier == Some(focus.group) || earlier.is_none())
                    {
                        wait_for(&mut row, focus);
                    } else if let Some(gate) = barrier.filter(|p| p.id != j.id) {
                        wait_for(&mut row, gate);
                    } else {
                        row["barrier_state"] = json!("scheduled");
                        wait_for(&mut row, focus);
                    }
                }
            }
            if let Some(c) = &conflict
                && (c.path.contains(&j.id) || c.barrier == j.group)
            {
                row["scope_conflict"] = json!(c);
                let message = c.explanation();
                row["eligible"] = json!(false);
                if matches!(reason, "前置未签收" | "已具备条件") {
                    row["reason"] = json!("前置与核准范围冲突");
                    row["owner"] = json!("主控");
                    row["next"] = json!(message);
                } else {
                    row["next"] = json!(format!("{next}。{message}"));
                }
            }
            if j.state == "blocked"
                || j.state == "uncertain"
                || (j.state == "queued"
                    && (row.get("scope_conflict").is_some()
                        || (row.get("queue_barrier").is_some() && row["eligible"] != true)
                        || !self.eligible(s, j, epoch, at)))
            {
                blocked += 1
            }
            rows.push(row);
        }
        (
            rows,
            json!({"pools":self.pools.len(),"online":self.pools.values().filter(|p|p.ready(at)).count(),
             "held":self.leases.iter().filter(|l|l.state=="held").count(),"blocked":blocked}),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn earlier_signoff_uses_the_order_of_approved_groups() {
        assert_eq!(earlier_gate(&[8, 3, 5], 5, &[3, 8]), Some(8));
        assert_eq!(earlier_gate(&[8, 3, 5], 3, &[5, 3]), None);
        for order in [vec![8, 5, 0], vec![8, 5, 5], vec![8, 3], vec![]] {
            assert_eq!(earlier_gate(&order, 5, &[8]), None);
        }
    }

    fn jobs(groups: &[u64], approved: &[u64]) -> Office {
        let mut s = Office::default();
        for (n, &group) in groups.iter().enumerate() {
            s.items.push(Job {
                id: n as u64 + 1,
                group,
                state: "queued".into(),
                phase: "work".into(),
                ..Job::default()
            });
        }
        let unfinished = s.unfinished_groups();
        let budget = json!({"op":"codex_budget","version":0,"limit":9,"until":now()+300,
            "evidence":"isolated","groups":approved});
        s.native
            .apply(&budget, "trial", now(), &unfinished)
            .unwrap();
        s
    }

    #[test]
    fn selected_job_and_the_blocker_identify_the_actual_child() {
        let c = Center::default();
        let mut s = jobs(&[1, 1, 3], &[1, 3]);
        s.items[0].state = "done".into();
        for state in [
            "acceptance",
            "returned",
            "blocked",
            "uncertain",
            "running",
            "reviewing",
        ] {
            s.items[1].state = state.into();
            if matches!(state, "uncertain" | "running" | "reviewing")
                && s.native.pending().is_none()
            {
                s.native.reserve_for(3, "trial", 1).unwrap();
            }
            let (rows, _) = c.panel(&s, "trial", now());
            assert_eq!(rows[0]["selected"], true);
            assert_eq!(rows[1]["eligible"], false);
            assert_eq!(rows[1]["queue_barrier"], 2);
            assert_eq!(rows[1]["barrier_state"], state);
        }
    }

    #[test]
    fn a_later_priority_winner_waits_for_acceptance_before_earlier_jobs_resume() {
        let mut c = Center::default();
        let mut s = jobs(&[1, 2], &[1, 2]);
        c.priority.insert(2, 1);
        s.items[1].state = "acceptance".into();
        let (rows, _) = c.panel(&s, "trial", now());
        assert_eq!(rows[1]["selected"], true);
        assert_eq!(rows[0]["queue_barrier"], 2);
        assert_eq!(rows[0]["barrier_state"], "acceptance");
        assert_eq!(rows[0]["eligible"], false);
        s.items[1].state = "done".into();
        let (rows, _) = c.panel(&s, "trial", now());
        assert_eq!(rows[0]["selected"], true);
        assert_eq!(rows[0]["eligible"], true);
    }

    #[test]
    fn legacy_scope_conflict_is_visible_on_all_three_originals() {
        let mut c = Center::default();
        let s = jobs(&[1, 2, 3], &[1, 3]);
        // A restored contradiction cannot be created through today's grant gate.
        c.links.insert(1, vec![3]);
        for epoch in ["trial", "restarted"] {
            let (rows, _) = c.panel(&s, epoch, now());
            assert_eq!(rows[0]["selected"], true);
            for row in &rows {
                assert_eq!(
                    row["scope_conflict"],
                    json!({"path":[1,3],"barrier":2,"groups":[1,3]})
                );
                assert_eq!(row["eligible"], false);
                assert!(
                    row["next"]
                        .as_str()
                        .unwrap()
                        .contains("#1 等 #3，目标 2 未批")
                );
            }
        }
    }

    #[test]
    fn bands_respect_capacity_and_offline() {
        for (n, c, on, v) in [
            (0, 0, true, "invalid"),
            (1, 2, true, "invalid"),
            (1, 0, false, "offline"),
            (2, 0, true, "free"),
            (2, 1, true, "shared"),
            (2, 2, true, "full"),
        ] {
            assert_eq!(usage_band(n, c, on), v);
        }
    }
}
