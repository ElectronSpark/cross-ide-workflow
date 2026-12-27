//! The resource projection uses one ledger snapshot and never advances the scheduler.
use super::*;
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
        let mut last_group = None;
        let mut barrier = None;
        for (j, mut row) in self.queue(s, at) {
            let (reason, owner, next) = self.guidance(s, j, epoch, at);
            row["reason"] = json!(reason);
            row["owner"] = json!(owner);
            row["next"] = json!(next);
            if s.has_order() && last_group != Some(j.group) {
                last_group = Some(j.group);
                if !Self::queue_open(s, j, epoch) {
                    barrier.get_or_insert(j.id);
                }
            }
            if let Some(id) = barrier
                && reason == "已具备条件"
            {
                row["queue_barrier"] = json!(id);
                row["reason"] = json!("前序目标待处理");
                row["owner"] = json!("指挥者");
                row["next"] = json!(format!("先核对前序工单 #{id} 的状态与核准范围"));
            }
            if let Some(c) = &conflict
                && (c.path.first() == Some(&j.id) || c.path.last() == Some(&j.id))
            {
                row["scope_conflict"] = json!(c);
                let message = c.explanation();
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
                        || row.get("queue_barrier").is_some()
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
