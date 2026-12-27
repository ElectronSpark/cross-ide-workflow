//! Project missing current-stage requirements without creating votes, notices or grants.
use super::*;

fn cause_set(mut causes: Vec<(u64, String, String)>) -> Vec<(u64, String, String)> {
    let mut seen = std::collections::HashSet::new();
    causes.retain(|cause| seen.insert(cause.clone()));
    causes
}

fn digest(value: Value) -> String {
    format!("{:x}", Sha256::digest(value.to_string()))
}

fn advice(kind: &str) -> (&'static str, &'static str) {
    match kind {
        "permission" => ("缺使用许可", "核对本单阶段、资源代次、动作、数量和截止时间"),
        "offline" => (
            "资源离线",
            "在阶段需求中查看资源池，先核对状态、维护和独立复验",
        ),
        "busy" => (
            "容量不足",
            "在阶段需求中查看池的持有者和原操作，等待占用结清",
        ),
        "unregistered" => ("待登记", "在阶段需求中核对资源池名称、别名和单位"),
        _ => ("需求冲突", "在阶段需求中核对资源代次、容量、单位和重复别名"),
    }
}

fn stop_reason(s: &Office, audit_ok: bool) -> &'static str {
    if !audit_ok || !s.issue.is_empty() {
        "先核对运行故障与审批审计"
    } else if s.paused {
        "已暂停派发，请先核对停令"
    } else if s.native.pending().is_some()
        || s.items
            .iter()
            .any(|j| matches!(j.state.as_str(), "running" | "reviewing" | "uncertain"))
    {
        "有在途或待核操作，请等待原号结算"
    } else {
        ""
    }
}

// A missing first alternative need not be registered when a later one
// already satisfies every condition except the controller's permission.
pub(super) fn align(queue: &mut [Value], actions: &[Value]) {
    for row in queue {
        if !matches!(
            row["reason"].as_str(),
            Some("缺使用许可" | "待登记" | "资源离线" | "容量不足" | "需求冲突")
        ) || row.get("scope_conflict").is_some()
        {
            continue;
        }
        let Some(action) = actions
            .iter()
            .find(|a| a["job"] == row["job"] && a["can_grant"] == true)
        else {
            continue;
        };
        row["reason"] = action["reason"].clone();
        row["owner"] = json!("主控");
        row["next"] = action["next"].clone();
    }
}

impl Center {
    /// One action per unmet quorum. The alternatives describe a single need.
    /// An action carries no channel rights and has no command ballot identity.
    pub(super) fn actions(&self, s: &Office, epoch: &str, at: u64, audit_ok: bool) -> Vec<Value> {
        if self.contracts.is_empty() {
            return vec![];
        }
        let stop = stop_reason(s, audit_ok);
        let mut causes = Vec::new();
        let mut rows = BTreeMap::new();
        for j in s
            .ordered_indices()
            .into_iter()
            .map(|i| &s.items[i])
            .filter(|j| j.state == "queued" && !j.plan.cancelled)
        {
            let assessment = self.assess(j, &j.phase, epoch, at);
            if assessment["ready"] == true {
                continue;
            }
            let after = self.predecessors(s, j.id);
            let parts = assessment["parts"].as_array().into_iter().flatten();
            let conflict = parts.clone().any(|p| {
                p["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|r| r["status"] == "alias_conflict")
            });
            for (index, part) in parts.enumerate() {
                let (Some(required), Some(picked)) =
                    (part["required"].as_u64(), part["picked"].as_u64())
                else {
                    continue;
                };
                let issues: Vec<_> = part["candidates"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["status"] != "ready" && r["status"] != "skipped")
                    .collect();
                let alias_conflict = issues.iter().any(|r| r["status"] == "alias_conflict");
                if issues.is_empty()
                    || (!alias_conflict && (part["skipped"] == true || picked >= required))
                {
                    continue;
                }
                let candidates: Vec<_> = issues
                    .iter()
                    .copied()
                    .filter(|r| r["status"] == "permission")
                    .collect();
                let kind = if alias_conflict {
                    "alias_conflict"
                } else if !candidates.is_empty() {
                    "permission"
                } else {
                    issues[0]["status"].as_str().unwrap_or("incompatible")
                };
                let (reason, next) = advice(kind);
                let blocked = if !stop.is_empty() {
                    stop.to_owned()
                } else if j.plan.held {
                    "原单暂挂，请先核对看板".into()
                } else if let Some(id) = after.first() {
                    format!("先核对前置工单 #{id} 的签收")
                } else if self.priority_blocked(j.id, at) {
                    "请核对紧急批准和期限".into()
                } else if conflict {
                    advice("alias_conflict").1.into()
                } else if candidates.is_empty() {
                    next.into()
                } else {
                    String::new()
                };
                // Compare canonical names and actual use conditions across jobs,
                // independent of titles, aliases and declaration order.
                let mut conditions: Vec<_> = issues
                    .iter()
                    .map(|r| {
                        json!([
                            r["pool"],
                            r["generation"],
                            r["status"],
                            r["action"],
                            r["unit"],
                            r["units"],
                            r["exclusive"]
                        ])
                        .to_string()
                    })
                    .collect();
                conditions.sort();
                let cause = digest(json!([j.phase, part["kind"], required, picked, conditions]));
                // Grant, revoke and reappearance must not revive an old action key.
                let prior = self
                    .events
                    .iter()
                    .rev()
                    .find(|event| {
                        let detail = &event["detail"];
                        matches!(event["op"].as_str(), Some("grant" | "grant_need"))
                            && detail["jobs"]
                                .as_array()
                                .is_some_and(|ids| ids.contains(&json!(j.id)))
                            && issues.iter().any(|r| r["pool"] == detail["pool"])
                    })
                    .map(|e| &e["id"]);
                let key = digest(json!([
                    PROJECT,
                    epoch,
                    s.order_version(),
                    j.group,
                    j.id,
                    j.plan.version,
                    j.phase,
                    assessment["attempt"],
                    assessment["version"],
                    index + 1,
                    after,
                    prior,
                    cause
                ]));
                let label = (j.id, kind.to_owned(), cause.clone());
                causes.push(label.clone());
                rows.entry(label).or_insert_with(||json!({
                    "job":j.id,"group":j.group,"phase":j.phase,"attempt":assessment["attempt"],
                    "version":assessment["version"],"part":index+1,"after":after,
                    "kind":kind,"key":key,"cause":cause,"required":required,"picked":picked,
                    "missing":required.saturating_sub(picked),"issues":issues,"candidates":candidates,
                    "can_grant":blocked.is_empty(),"blocked":blocked,"reason":reason,"next":next
                }));
            }
        }
        cause_set(causes)
            .into_iter()
            .filter_map(|label| rows.remove(&label))
            .collect()
    }

    pub(super) fn grant_need(
        &mut self,
        s: &Office,
        epoch: &str,
        job: u64,
        (key, pool): (&str, &str),
        until: u64,
        note: String,
    ) -> R<Value> {
        let row = self
            .actions(s, epoch, now(), true)
            .into_iter()
            .find(|r| r["key"] == key && r["job"] == job && r["can_grant"] == true)
            .ok_or("原单、阶段需求或许可条件已变，请重新核对")?;
        let candidate = row["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| r["pool"] == pool)
            .ok_or("请从本项缺口中选择规范池名")?;
        // The caller can only choose a candidate and a deadline. Derive the
        // entire scope from the current assessment and use the ordinary grant gate.
        let scope = serde_json::from_value(json!({
            "pool":pool,"generation":candidate["generation"],"jobs":[job],
            "phases":[row["phase"]],"actions":[candidate["action"]],"units":candidate["units"],
            "until":until,"delegate":false,"parent":null,"evidence":note
        }))
        .map_err(|_| "缺少本版资源条件")?;
        let mut detail = self.grant(s, scope, epoch)?;
        for field in ["job", "phase", "version", "key", "part", "attempt", "cause"] {
            detail[field] = row[field].clone();
        }
        Ok(detail)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_kind_keeps_different_jobs_or_use_conditions_in_arrival_order() {
        let gap = |id, key: &str| (id, "permission".to_owned(), key.to_owned());
        let offline = (7, "offline".to_owned(), "alpha".to_owned());
        let events = vec![
            gap(7, "alpha"),
            gap(2, "alpha"),
            gap(7, "beta"),
            gap(7, "alpha"),
            offline.clone(),
            gap(2, "alpha"),
        ];
        assert_eq!(
            cause_set(events),
            [gap(7, "alpha"), gap(2, "alpha"), gap(7, "beta"), offline]
        );
        assert!(cause_set(Vec::new()).is_empty());
    }

    #[test]
    fn occupancy_and_maintenance_are_not_permissions() {
        let s = Office {
            items: vec![Job {
                id: 1,
                group: 1,
                state: "queued".into(),
                phase: "work".into(),
                ..Job::default()
            }],
            ..Office::default()
        };
        let mut c:Center=serde_json::from_value(json!({
            "pools":{"build":{"name":"build","aliases":[],"mode":"logical","capacity":1,
                "unit":"slot","online":true,"generation":1,"until":0,"evidence":"trial"}},
            "contracts":[{"job":1,"phase":"work","version":1,"time":8,"needs":[
                {"kind":"all","pools":["build"],"units":1,"unit":"slot","action":"read","exclusive":false}]}],
            "leases":[{"run":7,"job":2,"group":2,"phase":"work","attempt":1,"version":1,
                "pool":"build","generation":1,"grant":1,"units":1,"exclusive":false,"fence":1,
                "epoch":"e","until":90,"state":"held"}]
        })).unwrap();
        let check = |c: &Center, kind: &str| {
            let rows = c.actions(&s, "e", 10, true);
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0]["kind"], kind);
            assert_eq!(rows[0]["can_grant"], false);
            assert_eq!(rows[0]["candidates"], json!([]));
            assert_ne!(rows[0]["blocked"], "");
        };
        check(&c, "busy");
        c.pools.get_mut("build").unwrap().online = false;
        check(&c, "offline");
        c.pools.clear();
        check(&c, "unregistered");
    }
}
