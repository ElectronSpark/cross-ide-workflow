use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Deserialize)]
struct Policy {
    zone: String,
    owner: String,
    batches: Vec<Batch>,
    jobs: Vec<Original>,
    deferred: Vec<u64>,
}

#[derive(Deserialize)]
struct Batch {
    name: String,
    goal: String,
    jobs: Vec<u64>,
}

#[derive(Deserialize)]
struct Original {
    id: u64,
}

fn rows<'a>(value: &'a Value, field: &str) -> Result<&'a [Value], String> {
    value[field]
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| format!("missing array {field}"))
}

fn number(value: &Value, field: &str) -> Result<u64, String> {
    value[field]
        .as_u64()
        .ok_or_else(|| format!("missing number {field}"))
}

fn ids(values: &[Value]) -> Result<Vec<u64>, String> {
    values
        .iter()
        .map(|id| {
            id.as_u64()
                .filter(|&id| id > 0)
                .ok_or("invalid original ID".into())
        })
        .collect()
}

fn unique(values: impl IntoIterator<Item = u64>) -> Result<BTreeSet<u64>, String> {
    let mut result = BTreeSet::new();
    for id in values {
        if id == 0 || !result.insert(id) {
            return Err("zero or duplicate original ID".into());
        }
    }
    Ok(result)
}

fn index<'a>(values: &'a [Value], field: &str) -> Result<BTreeMap<u64, &'a Value>, String> {
    let keys = values
        .iter()
        .map(|row| number(row, field))
        .collect::<Result<Vec<_>, _>>()?;
    unique(keys.iter().copied())?;
    Ok(keys.into_iter().zip(values).collect())
}

fn wait(reason: &str) -> Value {
    json!({"wait":reason})
}

fn job_action(id: u64, phase: &str) -> Value {
    json!({"job":id,"phase":phase})
}

fn team(area: &str, body: Value) -> Value {
    json!({"api":"team","area":area,"body":body})
}

struct Office<'a> {
    items: BTreeMap<u64, &'a Value>,
    queue: &'a [Value],
    by_job: BTreeMap<u64, &'a Value>,
    dependencies: BTreeMap<u64, Vec<u64>>,
    mappings: BTreeMap<u64, &'a Value>,
    assessments: &'a [Value],
    sprints: &'a [Value],
    allowed: BTreeSet<u64>,
    deferred: BTreeSet<u64>,
    batch_jobs: BTreeSet<u64>,
    groups: Vec<u64>,
    command: &'a Value,
    gateway: &'a Value,
    planning: &'a Value,
}

impl<'a> Office<'a> {
    fn read(s: &'a Value, p: &Policy) -> Result<Self, String> {
        let allowed = unique(p.jobs.iter().map(|job| job.id))?;
        let deferred = unique(p.deferred.iter().copied())?;
        let batch_jobs = unique(
            p.batches
                .iter()
                .flat_map(|batch| batch.jobs.iter().copied()),
        )?;
        let mut names = BTreeSet::new();
        if !batch_jobs.is_subset(&allowed)
            || !batch_jobs.is_disjoint(&deferred)
            || p.owner.trim().is_empty()
            || p.zone.trim().is_empty()
            || p.batches.iter().any(|batch| {
                batch.jobs.is_empty()
                    || batch.name.trim().is_empty()
                    || batch.goal.trim().is_empty()
                    || !names.insert(batch.name.as_str())
            })
        {
            return Err("invalid or overlapping coordinator Sprint scope".into());
        }

        let team = &s["team"];
        let planning = &team["planning"];
        let resources = &team["resource_center"];
        let sprint = &team["sprint"];
        let items = index(rows(s, "items")?, "id")?;
        let queue = rows(resources, "queue")?;
        let by_job = index(queue, "job")?;
        let mappings = index(rows(sprint, "mapping")?, "job")?;
        let groups = ids(rows(planning, "groups")?)?;
        unique(groups.iter().copied())?;
        let mut group_sequence = Vec::new();
        let mut dependencies = BTreeMap::new();
        let mut selected = 0;
        let mut seen = BTreeSet::new();
        for row in queue {
            let id = number(row, "job")?;
            let item = items.get(&id).ok_or("queue misses original job")?;
            let group = number(item, "group")?;
            if row["group"] != group || row["state"] != item["state"] || item["state"] == "done" {
                return Err("queue and original jobs disagree".into());
            }
            selected += usize::from(row["selected"] == true);
            if seen.insert(group) {
                group_sequence.push(group);
            }
            dependencies.insert(id, ids(rows(row, "after")?)?);
        }
        if group_sequence != groups
            || selected != usize::from(!queue.is_empty())
            || items.iter().any(|(id, item)| {
                (item["state"] != "done") != by_job.contains_key(id) || !mappings.contains_key(id)
            })
            || allowed
                .iter()
                .chain(deferred.iter())
                .any(|id| !items.contains_key(id))
        {
            return Err("incomplete or inconsistent controller projection".into());
        }

        Ok(Self {
            items,
            queue,
            by_job,
            dependencies,
            mappings,
            allowed,
            deferred,
            batch_jobs,
            groups,
            assessments: rows(&resources["dependencies"], "current")?,
            sprints: rows(sprint, "rows")?,
            command: &team["command_center"],
            gateway: &team["gateway"]["codex"],
            planning,
        })
    }

    fn selected(&self, id: u64) -> bool {
        self.allowed.contains(&id)
            && !self.deferred.contains(&id)
            && self.items[&id]["plan"]["held"] == false
            && self.items[&id]["plan"]["cancelled"] == false
    }

    fn group_selected(&self, group: u64) -> bool {
        self.queue
            .iter()
            .filter(|row| row["group"] == group)
            .all(|row| row["job"].as_u64().is_some_and(|id| self.selected(id)))
    }

    fn group_promotable(&self, group: u64, active: Option<u64>) -> bool {
        self.group_selected(group)
            && self
                .queue
                .iter()
                .filter(|row| row["group"] == group)
                .all(|row| {
                    row["job"].as_u64().is_some_and(|id| {
                        let mapping = self.mappings[&id];
                        match mapping["line"].as_str() {
                            Some("member") => active.is_some_and(|sid| mapping["sprint"] == sid),
                            Some("unmapped" | "continuous" | "backlog") => {
                                !self.in_other_draft(id, None)
                            }
                            _ => false,
                        }
                    })
                })
    }

    fn in_other_draft(&self, id: u64, keep: Option<u64>) -> bool {
        self.sprints.iter().any(|row| {
            row["state"] == "draft"
                && keep.is_none_or(|own| row["id"] != own)
                && row["jobs"]
                    .as_array()
                    .is_some_and(|jobs| jobs.contains(&json!(id)))
        })
    }

    fn fresh(&self, id: u64) -> bool {
        let item = self.items[&id];
        item["state"] == "queued"
            && item["phase"] == "work"
            && item["attempt"] == 0
            && item["run"] == 0
            && item["task"] == 0
    }

    fn head(&self) -> Option<u64> {
        self.queue.first().and_then(|row| row["job"].as_u64())
    }

    fn advice(&self, id: u64) -> &Value {
        &self.command["next"][id.to_string()]
    }

    fn request_ready(&self, id: u64) -> Result<bool, String> {
        let item = self.items[&id];
        let advice = self.advice(id);
        if !matches!(advice["kind"].as_str(), Some("approval" | "activate")) {
            return Ok(false);
        }
        let mut requests = rows(self.command, "requests")?
            .iter()
            .filter(|r| r["active"] == true && r["kind"] == "dispatch" && r["job"] == id);
        let Some(r) = requests.next() else {
            return Ok(false);
        };
        let affected = ids(rows(r, "affected")?)?;
        let group = number(item, "group")?;
        let originals = self
            .queue
            .iter()
            .filter(|row| row["group"] == group)
            .map(|row| number(row, "job"))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(requests.next().is_none()
            && r["id"].as_u64().is_some_and(|n| n > 0)
            && r["id"] == advice["request"]
            && r["key"] == advice["key"]
            && r["key"].as_str().is_some_and(|key| !key.is_empty())
            && r["approval"] == advice["kind"]
            && r["group"] == group
            && r["version"] == self.gateway["version"]
            && r["phase"] == item["phase"]
            && r["run"] == item["run"]
            && r["attempt"] == item["attempt"]
            && unique(affected)? == unique(originals)?)
    }

    fn dispatch_gate(&self, id: u64, active: Option<u64>) -> Result<Option<&'static str>, String> {
        let item = self.items[&id];
        let row = self.by_job[&id];
        let mapping = self.mappings[&id];
        let in_scope = match mapping["line"].as_str() {
            Some("member") => active.is_some_and(|sid| mapping["sprint"] == sid),
            Some("unmapped" | "continuous") => {
                (!self.batch_jobs.contains(&id) || !self.fresh(id))
                    && !self.in_other_draft(id, None)
            }
            _ => false,
        };
        let group = number(item, "group")?;
        Ok(
            if item["plan"]["held"] == true
                || item["plan"]["cancelled"] == true
                || self.deferred.contains(&id)
            {
                Some("保留挂起、取消或延期")
            } else if item["state"] == "acceptance" {
                Some("核对原单签收权限和验收证据")
            } else if !self.selected(id) {
                Some("核对原单分类、许可及 inventory 补证清单")
            } else if !self.group_selected(group) {
                Some("核对同组未结条款的许可")
            } else if item["state"] != "queued" {
                Some("核对原操作回件及处置决定")
            } else if !self.dependencies[&id].is_empty() {
                Some("等待原前置")
            } else if !in_scope || row["sprint_blocked"] == true {
                Some("核对 Sprint 范围、积压池或跨期许可")
            } else if !row["scope_conflict"].is_null() {
                Some("核对范围冲突")
            } else if !self.resource_ready(id) {
                Some("核对本阶段资源及使用许可")
            } else if !self.request_ready(id)? {
                Some("核对原派发申请、版本和影响范围")
            } else {
                None
            },
        )
    }

    fn resource_ready(&self, id: u64) -> bool {
        self.assessments
            .iter()
            .filter(|row| row["job"] == id && row["phase"] == self.items[&id]["phase"])
            .all(|row| row["ready"] == true)
    }

    fn ordered(&self, groups: &[u64]) -> bool {
        let rank: BTreeMap<_, _> = groups
            .iter()
            .enumerate()
            .map(|(i, &group)| (group, i))
            .collect();
        self.dependencies.iter().all(|(&id, after)| {
            after.iter().all(|prior| {
                let Some(predecessor) = self.items.get(prior) else {
                    return false;
                };
                let group = self.items[&id]["group"].as_u64();
                let before = predecessor["group"].as_u64();
                match (group, before) {
                    (Some(group), Some(before)) if group == before => *prior < id,
                    (Some(group), Some(before)) => match (rank.get(&before), rank.get(&group)) {
                        (Some(before), Some(after)) => before < after,
                        _ => false,
                    },
                    _ => false,
                }
            })
        })
    }

    fn promoted(&self, target: u64, active: Option<u64>) -> Option<Vec<u64>> {
        if !self.group_promotable(target, active) {
            return None;
        }
        let mut groups = self.groups.clone();
        let i = groups.iter().position(|&group| target == group)?;
        groups.remove(i);
        groups.insert(0, target);
        if !self.ordered(&groups) {
            return None;
        }
        if self.items.values().any(|j| {
            j["state"] == "returned" || j["state"] == "acceptance" || j["state"] == "blocked"
        }) {
            return (groups != self.groups).then_some(groups);
        }
        let mut insert_at = 1;
        for &group in self
            .groups
            .iter()
            .filter(|&&g| g != target && self.group_promotable(g, active))
        {
            let i = groups.iter().position(|&id| group == id)?;
            let mut proposed = groups.clone();
            proposed.remove(i);
            proposed.insert(insert_at, group);
            if self.ordered(&proposed) {
                groups = proposed;
                insert_at += 1;
            }
        }
        (groups != self.groups).then_some(groups)
    }

    fn order_action(&self, id: u64, active: Option<u64>) -> Result<Option<Value>, String> {
        if self.planning["blocked"] != "" {
            return Ok(None);
        }
        let group = number(self.items[&id], "group")?;
        let Some(groups) = self.promoted(group, active) else {
            return Ok(None);
        };
        Ok(Some(team(
            "planning",
            json!({
                "op":"order","version":number(self.planning, "version")?,"groups":groups,
                "reason":"按已核准任务范围提升可办目标，保留原前置和挂起状态"
            }),
        )))
    }
}

enum SprintPlan<'a> {
    Empty,
    Waiting(&'static str),
    Draft(&'a Batch, Vec<u64>),
    Active(u64),
    Step(Value),
}

fn sprint_step(row: &Value, op: &str) -> Result<Value, String> {
    let mut body = json!({
        "op":op,"id":number(row,"id")?,"version":number(row,"version")?,"approved":true,
        "reason":"核对自主调度原批次、目标条款及已结记录"
    });
    if op == "close" {
        body["backlog"] = json!([]);
        body["carry"] = json!([]);
    }
    Ok(team("sprint", body))
}

pub(super) fn goal_matches(row: &Value, owner: &str, zone: &str, goal: &str) -> bool {
    row["owner"] == owner
        && row["goal"] == goal
        && row["zone"] == zone
        && row["unit"] == "dispatch"
        && row["target"] == true
        && row["mode"] == "goal"
        && row.get("deadline") == Some(&Value::Null)
        && row.get("budget") == Some(&Value::Null)
}

fn sprint_plan<'a>(office: &Office<'_>, policy: &'a Policy) -> Result<SprintPlan<'a>, String> {
    for batch in &policy.batches {
        let remaining: Vec<_> = batch
            .jobs
            .iter()
            .copied()
            .filter(|id| office.items[id]["state"] != "done")
            .collect();
        let mut named = office
            .sprints
            .iter()
            .filter(|row| row["name"] == batch.name);
        let Some(row) = named.next() else {
            if !remaining.is_empty() {
                if remaining.iter().all(|&id| {
                    office.selected(id)
                        && office.fresh(id)
                        && matches!(
                            office.mappings[&id]["line"].as_str(),
                            Some("unmapped" | "backlog")
                        )
                        && office.mappings[&id]["sprint"].is_null()
                        && office.mappings[&id]["renew"] == false
                        && !office.in_other_draft(id, None)
                }) {
                    return Ok(SprintPlan::Draft(batch, remaining));
                }
                return Ok(SprintPlan::Waiting("Sprint 原单范围、状态或跨期许可需核对"));
            }
            continue;
        };
        let members = unique(ids(rows(row, "jobs")?)?)?;
        let initial = unique(ids(rows(row, "initial")?)?)?;
        let sid = number(row, "id")?;
        if named.next().is_some()
            || members.is_empty()
            || members != initial
            || !members.iter().all(|id| batch.jobs.contains(id))
            || remaining.iter().any(|id| !members.contains(id))
            || !goal_matches(row, &policy.owner, &policy.zone, &batch.goal)
            || !rows(row, "references")?.is_empty()
        {
            return Ok(SprintPlan::Waiting("同名 Sprint 原件与本批范围不符"));
        }
        let complete = remaining.is_empty()
            && row["covered"].as_u64() == Some(members.len() as u64)
            && rows(row, "missing")?.is_empty()
            && row["pending"] == 0
            && row["reasons"] == json!(["goal"]);
        let belongs = |id: &u64| {
            office.mappings[id]["line"] == "member" && office.mappings[id]["sprint"] == sid
        };
        let untouched = |id: &u64| office.selected(*id) && office.fresh(*id);
        return match row["state"].as_str() {
            Some("closed") if complete => continue,
            Some("stopped") if complete && members.iter().all(belongs) => {
                Ok(SprintPlan::Step(sprint_step(row, "close")?))
            }
            Some("draft")
                if members.iter().all(untouched)
                    && members.iter().all(|id| {
                        office.mappings[id]["sprint"].is_null()
                            && matches!(
                                office.mappings[id]["line"].as_str(),
                                Some("unmapped" | "backlog")
                            )
                            && office.mappings[id]["renew"] == false
                            && !office.in_other_draft(*id, Some(sid))
                    }) =>
            {
                Ok(SprintPlan::Step(sprint_step(row, "freeze")?))
            }
            Some("frozen") if members.iter().all(untouched) && members.iter().all(belongs) => {
                Ok(SprintPlan::Step(sprint_step(row, "start")?))
            }
            Some("active") if members.iter().all(belongs) => Ok(SprintPlan::Active(sid)),
            _ => Ok(SprintPlan::Waiting(
                "Sprint 原批需人工核对或等待完整签收证据",
            )),
        };
    }
    Ok(SprintPlan::Empty)
}

/// Plan exactly one action against the complete controller status. The caller
/// supplies the bound policy and applies the host's revision and request guards.
pub fn plan(s: &Value, policy: &Value) -> Result<Value, String> {
    let local_wait = policy.get("local_wait").and_then(Value::as_array);
    let policy: Policy = serde_json::from_value(policy.clone()).map_err(|e| e.to_string())?;
    let office = Office::read(s, &policy)?;
    let scheduler = &s["scheduler"];
    let resources = &s["team"]["resource_center"];
    if s["paused"] != false
        || s["issue"] != ""
        || s["busy"] != false
        || office.command["audit"]["ok"] != true
        || s["executor_seat"]["state"] != "free"
        || office.gateway.get("pending") != Some(&Value::Null)
        || matches!(
            scheduler["state"].as_str(),
            Some("conflict" | "fault" | "uncertain")
        )
        || office.items.values().any(|item| {
            matches!(
                item["state"].as_str(),
                Some("running" | "reviewing" | "uncertain")
            )
        })
        || rows(resources, "leases")?
            .iter()
            .any(|lease| lease["state"] == "held")
    {
        return Ok(wait("停令、在途、未决占用或审计状态需核对"));
    }
    let head = office.head();
    if let Some(id) = head
        && office.items[&id]["state"] == "acceptance"
        && !local_wait.is_some_and(|list| list.contains(&json!(id)))
    {
        return Ok(
            if office.selected(id)
                && office.by_job[&id]["selected"] == true
                && scheduler["item"] == id
                && office.advice(id)["kind"] == "acceptance"
            {
                job_action(id, "accept")
            } else {
                wait("队首原单待签收核对")
            },
        );
    }
    if office.gateway["enabled"] != false
        || (office.gateway["same_epoch"] == true
            && office.gateway["remaining"]
                .as_u64()
                .is_some_and(|remaining| remaining > 0)
            && office.planning["blocked"] != "")
    {
        return Ok(wait("现有通道额度由原调度领取或核清"));
    }

    let sprint = sprint_plan(&office, &policy)?;
    let active = match sprint {
        SprintPlan::Step(action) => return Ok(action),
        SprintPlan::Active(id) => Some(id),
        _ => None,
    };
    // A disjoint continuous job keeps its own scope on RETURN. Never move
    // it into the other Sprint or resume a parked backlog item here.
    if let Some(id) = head
        && (office.items[&id]["state"] == "returned"
            || (office.items[&id]["state"] == "blocked"
                && office.command["audit"]["operations"]
                    .as_array()
                    .is_some_and(|rows| {
                        rows.iter().any(|row| {
                            row["event"] == "cost_pending"
                                && row["job"] == id
                                && row["run"] == office.items[&id]["run"]
                                && row["attempt"] == office.items[&id]["attempt"]
                        })
                    })))
        && office.selected(id)
        && office.group_selected(number(office.items[&id], "group")?)
        && office.by_job[&id]["selected"] == true
        && scheduler["item"] == id
        && office.dependencies[&id].is_empty()
        && office.resource_ready(id)
        && office.by_job[&id]["scope_conflict"].is_null()
        && office.by_job[&id]["sprint_blocked"] != true
        && match office.mappings[&id]["line"].as_str() {
            Some("member") => active.is_some_and(|sid| office.mappings[&id]["sprint"] == sid),
            Some("unmapped" | "continuous") => {
                !office.in_other_draft(id, None)
                    && (office.items[&id]["state"] == "blocked"
                        || (office.mappings[&id].get("sprint") == Some(&Value::Null)
                            && office.mappings[&id]["renew"] == false
                            && !office.batch_jobs.contains(&id)))
            }
            _ => false,
        }
    {
        return Ok(job_action(id, "repair"));
    }
    // Preserve the current head's approval and continue an already-started stage.
    if let Some(id) = head
        && (!office.fresh(id) || office.advice(id)["kind"] == "activate")
        && office.by_job[&id]["selected"] == true
        && scheduler["item"] == id
        && office.dispatch_gate(id, active)?.is_none()
    {
        return Ok(job_action(id, "dispatch"));
    }
    if let SprintPlan::Draft(batch, members) = &sprint {
        let mut next = None;
        for &id in members {
            let group = number(office.items[&id], "group")?;
            if office.dependencies[&id].is_empty()
                && office.group_selected(group)
                && office.resource_ready(id)
                && office.by_job[&id]["scope_conflict"].is_null()
                && office.advice(id)["kind"] != "blocked"
                && office.advice(id)["kind"] != "paused"
            {
                if let Some(action) = office.order_action(id, active)? {
                    return Ok(action);
                }
                if head == Some(id) {
                    next = Some(id);
                    break;
                }
            }
        }
        if next.is_some() {
            return Ok(team(
                "sprint",
                json!({
                    "op":"draft","name":batch.name,"goal":batch.goal,"owner":policy.owner,
                    "zone":policy.zone,"unit":"dispatch","jobs":members,"references":[],
                    "deadline":null,"budget":null,"target":true
                }),
            ));
        }
    }

    // Prefer the active scope, and keep disjoint continuous work available when
    // a different target lacks an approved prerequisite or is held.
    let mut gates = Vec::new();
    let mut eligible = false;
    for active_first in [true, false] {
        for row in office.queue {
            let id = number(row, "job")?;
            let member = active.is_some_and(|sid| office.mappings[&id]["sprint"] == sid);
            if active_first != member {
                continue;
            }
            if let Some(reason) = office.dispatch_gate(id, active)? {
                gates.push(json!({"job":id,"reason":reason,"after":office.dependencies[&id]}));
                continue;
            }
            if let Some(action) = office.order_action(id, active)? {
                return Ok(action);
            }
            if head == Some(id) && row["selected"] == true && scheduler["item"] == id {
                return Ok(job_action(id, "dispatch"));
            }
            eligible = true;
            gates.push(json!({"job":id,"reason":"核对队首、排程锁及实际调度选择"}));
        }
    }
    let mut result = match sprint {
        SprintPlan::Waiting(reason) => wait(reason),
        _ => json!({"wait":"没有可按原号领取或签收的已核任务","idle":!eligible}),
    };
    result["gates"] = Value::Array(gates);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn policy(list: &[u64], batches: Value) -> Value {
        let jobs: Vec<_> = list.iter().map(|id| json!({"id":id})).collect();
        json!({"zone":"-05:00","owner":"协调岗 · fixture","deferred":[60],"jobs":jobs,"batches":batches})
    }

    fn status(originals: &[(u64, u64, &str)]) -> Value {
        let mut items = Vec::new();
        let mut queue = Vec::new();
        let mut groups = Vec::new();
        let mut requests = Vec::new();
        let mut next = json!({});
        let mut mapping = Vec::new();
        for &(id, group, state) in originals {
            items.push(json!({"id":id,"group":group,"state":state,"phase":"work",
                "run":0,"attempt":0,"task":0,"plan":{"held":id==60,"cancelled":false}}));
            mapping.push(json!({"job":id,"line":"unmapped","sprint":null,"renew":false}));
            if state == "done" {
                continue;
            }
            let after: Vec<_> = originals
                .iter()
                .filter_map(|&(pid, pg, ps)| {
                    (pg == group && pid + 1 == id && ps != "done").then_some(pid)
                })
                .collect();
            queue.push(json!({"job":id,"group":group,"state":state,"selected":queue.is_empty(),"after":after}));
            if !groups.contains(&group) {
                groups.push(group);
            }
            let kind = if id == 60 {
                "paused"
            } else if state == "acceptance" {
                "acceptance"
            } else {
                "approval"
            };
            let key = format!("fixture-{id}");
            next[id.to_string()] = json!({"kind":kind,"request":id,"key":key});
            let affected: Vec<_> = originals
                .iter()
                .filter_map(|&(pid, pg, ps)| (pg == group && ps != "done").then_some(pid))
                .collect();
            if kind == "approval" {
                requests.push(json!({"id":id,"key":key,"job":id,"group":group,"phase":"work",
                    "run":0,"attempt":0,"version":5,"active":true,"kind":"dispatch","approval":kind,"affected":affected}));
            }
        }
        json!({
            "paused":false,"busy":false,"issue":"","items":items,"executor_seat":{"state":"free"},
            "scheduler":{"state":"approval","item":queue.first().map(|row| &row["job"])},
            "team":{
                "planning":{"version":8,"groups":groups,"blocked":""},
                "resource_center":{"queue":queue,"leases":[],"dependencies":{"current":[]}},
                "sprint":{"rows":[],"mapping":mapping},
                "command_center":{"audit":{"ok":true},"next":next,"requests":requests},
                "gateway":{"codex":{"enabled":false,"pending":null,"remaining":0,"same_epoch":true,"version":5}}
            }
        })
    }

    fn sprint(state: &str, completed: bool) -> Value {
        json!({"id":2,"version":3,"name":"批次一","goal":"原单条款","owner":"协调岗 · fixture",
            "zone":"-05:00","unit":"dispatch","target":true,"mode":"goal","deadline":null,"budget":null,
            "jobs":[89],"initial":[89],"references":[],"state":state,"pending":0,
            "covered":u64::from(completed),"missing":if completed{vec![]}else{vec![89]},
            "reasons":if completed{vec!["goal"]}else{vec![]}})
    }

    fn first_batch() -> Value {
        json!({"name":"批次一","goal":"原单条款","jobs":[89]})
    }

    #[test]
    fn routine_model_wait_preserves_local_scope_until_the_first_decision() {
        let mut pinned = policy(&[], json!([]));
        pinned["observations"] = json!([]);
        pinned["runtime_sha256"] = json!("a".repeat(64));
        pinned["routine"] =
            json!({"version":1,"after":0,"enabled":true,"until":u64::MAX,"harness":true});
        let derive = |s: &Value| {
            let mut p = pinned.clone();
            crate::routine::derive(s, &mut p, std::path::Path::new(".")).unwrap();
            p
        };
        for stage in ["draft", "frozen", "active"] {
            let mut s = status(&[(89, 89, "queued"), (90, 90, "queued"), (60, 60, "queued")]);
            for (i, origin) in ["KM-R1/complex/89", "KM-R1/simple/90"].iter().enumerate() {
                let item = &mut s["items"][i];
                item["origin"] = json!(origin);
                item["split"] = json!(false);
                item["title"] = json!("fixture");
                item["detail"] = json!("body");
            }
            let mut row = sprint(stage, false);
            row["name"] = json!(format!("R1-89-{}", &crate::sha("fixture\nbody")[..10]));
            row["goal"] = json!("日常单按原件完成独验和签收");
            s["team"]["sprint"]["rows"] = json!([row]);
            if stage != "draft" {
                s["team"]["sprint"]["mapping"][0] =
                    json!({"job":89,"line":"member","sprint":2,"renew":false});
            }
            let effective = workflow_application::model_policy::resolve(&[]).unwrap();
            s["team"]["resource_center"]["models"] = json!({"version":1,
                "account_status":"unknown","account_exhaustion":null,
                "jobs":[{"job":89,"effective":effective},{"job":90,"effective":effective}]});
            s["team"]["resource_center"]["models"]["jobs"][0]["effective"]["prefer"] =
                json!("deepseek");
            s["team"]["command_center"]["audit"]["operations"] = json!([]);
            s["team"]["command_center"]["permits"] = json!([]);
            s["team"]["command_center"]["answers"] = json!([]);
            let scoped = derive(&s);
            assert_eq!(scoped["observations"][0]["id"], 89);
            assert_eq!(scoped["jobs"][0]["id"], 90);
            let order = plan(&s, &scoped).unwrap();
            assert_eq!(order["body"]["op"], "order", "{stage}: {order}");
            assert_eq!(order["body"]["groups"], json!([90, 89, 60]));
            let mut blocked = s.clone();
            blocked["team"]["resource_center"]["queue"][1]["sprint_blocked"] = json!(true);
            assert!(plan(&blocked, &derive(&blocked)).unwrap()["wait"].is_string());
            for (path, value) in [
                ("/team/sprint/rows/0/owner", json!("other controller")),
                ("/team/sprint/rows/0/references", json!([90])),
                (
                    "/team/command_center/answers",
                    json!([{"group":89,"choice":"explain"}]),
                ),
                ("/team/command_center/permits", json!([{"groups":[89]}])),
                ("/team/command_center/audit/operations", json!([{"job":89}])),
            ] {
                let mut prior = s.clone();
                *prior.pointer_mut(path).unwrap() = value;
                assert_eq!(derive(&prior)["observations"], json!([]), "{stage}: {path}");
            }
            s["team"]["resource_center"]["models"]["jobs"][0]["effective"]["prefer"] =
                json!("auto");
            let restored = plan(&s, &derive(&s)).unwrap();
            match stage {
                "draft" => assert_eq!(restored["body"]["op"], "freeze"),
                "frozen" => assert_eq!(restored["body"]["op"], "start"),
                _ => assert_eq!(restored, job_action(89, "dispatch")),
            }
        }
    }

    #[test]
    fn independent_return_and_acceptance_leave_manual_sprint_untouched() {
        let mut p = policy(&[122, 110], json!([]));
        p["local_wait"] = json!([110]);
        let mut s = status(&[
            (122, 122, "returned"),
            (110, 110, "acceptance"),
            (60, 60, "queued"),
        ]);
        s["team"]["sprint"]["rows"] = json!([{"id":5,"state":"active","jobs":[110]}]);
        s["team"]["sprint"]["mapping"][1] =
            json!({"job":110,"sprint":5,"line":"member","renew":false});
        s["team"]["command_center"]["next"]["122"] = json!({"kind":"blocked","reason":"独验退回"});
        s["items"][0]["attempt"] = json!(1);
        s["items"][0]["run"] = json!(862);
        s["scheduler"]["state"] = json!("returned");
        for line in ["unmapped", "continuous"] {
            s["team"]["sprint"]["mapping"][0]["line"] = json!(line);
            assert_eq!(plan(&s, &p).unwrap(), job_action(122, "repair"));
        }
        for (path, value) in [
            ("/team/sprint/mapping/0/renew", json!(true)),
            ("/team/sprint/mapping/0/sprint", json!(5)),
            ("/team/sprint/mapping/0/line", json!("backlog")),
            ("/team/sprint/mapping/0/line", json!("member")),
            ("/team/sprint/rows", json!([{"state":"draft","jobs":[122]}])),
            ("/team/resource_center/queue/0/after", json!([110])),
            (
                "/team/resource_center/dependencies/current",
                json!([{"job":122,"phase":"work","ready":false}]),
            ),
            ("/team/gateway/codex/enabled", json!(true)),
            ("/scheduler/item", json!(110)),
            ("/items/0/plan/held", json!(true)),
        ] {
            let mut bad = s.clone();
            *bad.pointer_mut(path).unwrap() = value;
            assert!(plan(&bad, &p).unwrap()["wait"].is_string(), "{path}");
        }
        for field in ["scope_conflict", "sprint_blocked"] {
            let mut bad = s.clone();
            bad["team"]["resource_center"]["queue"][0][field] = json!(true);
            assert!(plan(&bad, &p).unwrap()["wait"].is_string());
        }
        s["items"][0]["state"] = json!("acceptance");
        s["team"]["resource_center"]["queue"][0]["state"] = json!("acceptance");
        s["team"]["command_center"]["next"]["122"]["kind"] = json!("acceptance");
        s["scheduler"]["state"] = json!("acceptance");
        assert_eq!(plan(&s, &p).unwrap(), job_action(122, "accept"));
    }

    #[test]
    fn wait_explains_originals_outside_scope_or_missing_a_prerequisite() {
        let mut p = policy(&[110, 116, 117], json!([]));
        p["local_wait"] = json!([110]);
        let mut s = status(&[
            (110, 110, "acceptance"),
            (60, 60, "queued"),
            (115, 115, "queued"),
            (116, 116, "queued"),
            (117, 117, "queued"),
        ]);
        s["team"]["resource_center"]["queue"][3]["after"] = json!([115]);
        s["team"]["resource_center"]["dependencies"]["current"] =
            json!([{"job":117,"phase":"work","ready":false}]);
        let a = plan(&s, &p).unwrap();
        assert!(a["wait"].is_string());
        assert_eq!(a["gates"][0]["job"], 110);
        assert_eq!(a["gates"][1]["reason"], "保留挂起、取消或延期");
        assert_eq!(a["gates"][2]["job"], 115);
        assert_eq!(
            a["gates"][2]["reason"],
            "核对原单分类、许可及 inventory 补证清单"
        );
        assert_eq!(a["gates"][3]["after"], json!([115]));
        assert_eq!(a["gates"][4]["reason"], "核对本阶段资源及使用许可");
        s["team"]["resource_center"]["dependencies"]["current"][0]["ready"] = json!(true);
        assert_eq!(
            plan(&s, &p).unwrap()["body"]["groups"],
            json!([117, 110, 60, 115, 116])
        );
    }

    #[test]
    fn existing_acceptance_precedes_reordering_and_drafting() {
        let p = policy(&[88, 89], json!([first_batch()]));
        let mut s = status(&[
            (88, 88, "acceptance"),
            (60, 60, "queued"),
            (89, 89, "queued"),
        ]);
        s["team"]["planning"]["blocked"] = json!("已启动");
        assert_eq!(plan(&s, &p).unwrap(), job_action(88, "accept"));
        s["team"]["command_center"]["next"]["88"]["kind"] = json!("blocked");
        assert!(plan(&s, &p).unwrap()["wait"].is_string());
        s["executor_seat"]["state"] = json!("conflict");
        assert!(plan(&s, &p).unwrap()["wait"].is_string());
    }

    #[test]
    fn blocked_prefix_does_not_authorize_or_reorder_a_prerequisite() {
        let p = policy(&[89, 91, 92], json!([]));
        let mut s = status(&[
            (60, 60, "queued"),
            (80, 80, "queued"),
            (89, 89, "queued"),
            (90, 89, "queued"),
            (91, 91, "queued"),
            (92, 92, "queued"),
            (93, 93, "queued"),
        ]);
        s["team"]["resource_center"]["queue"][4]["after"] = json!([60]);
        let action = plan(&s, &p).unwrap();
        assert_eq!(action["area"], "planning");
        assert_eq!(action["body"]["groups"], json!([92, 60, 80, 89, 91, 93]));
        s["team"]["gateway"]["codex"]["enabled"] = json!(true);
        assert!(plan(&s, &p).unwrap()["wait"].is_string());
    }

    #[test]
    fn sprint_goal_lifecycle_and_next_batch_follow_original_evidence() {
        let p = policy(
            &[89, 91],
            json!([first_batch(), {"name":"批次二","goal":"原单条款","jobs":[91]}]),
        );
        let mut s = status(&[(89, 89, "queued"), (91, 91, "queued"), (60, 60, "queued")]);
        s["team"]["sprint"]["mapping"][0]["line"] = json!("backlog");
        s["team"]["resource_center"]["queue"][0]["sprint_blocked"] = json!(true);
        let draft = plan(&s, &p).unwrap();
        assert_eq!(draft["body"]["op"], "draft");
        assert_eq!(draft["body"]["jobs"], json!([89]));
        assert_eq!(draft["body"]["target"], true);
        s["team"]["sprint"]["rows"] = json!([sprint("draft", false)]);
        assert_eq!(plan(&s, &p).unwrap()["body"]["op"], "freeze");
        s["team"]["sprint"]["rows"] = json!([sprint("frozen", false)]);
        s["team"]["sprint"]["mapping"][0] =
            json!({"job":89,"line":"member","sprint":2,"renew":false});
        assert_eq!(plan(&s, &p).unwrap()["body"]["op"], "start");
        s["team"]["sprint"]["rows"] = json!([sprint("active", false)]);
        s["team"]["resource_center"]["queue"][0]["sprint_blocked"] = json!(false);
        s["team"]["command_center"]["next"]["89"]["kind"] = json!("activate");
        s["team"]["command_center"]["requests"][0]["approval"] = json!("activate");
        assert_eq!(plan(&s, &p).unwrap(), job_action(89, "dispatch"));
        s["team"]["sprint"]["rows"][0] = sprint("stopped", false);
        assert!(plan(&s, &p).unwrap()["wait"].is_string());

        let mut s = status(&[(89, 89, "done"), (91, 91, "queued"), (60, 60, "queued")]);
        s["team"]["sprint"]["rows"] = json!([sprint("stopped", true)]);
        s["team"]["sprint"]["mapping"][0] =
            json!({"job":89,"line":"member","sprint":2,"renew":false});
        let close = plan(&s, &p).unwrap();
        assert_eq!(close["body"]["op"], "close");
        assert_eq!(close["body"]["backlog"], json!([]));
        assert_eq!(close["body"]["carry"], json!([]));
        s["team"]["sprint"]["rows"][0]["state"] = json!("closed");
        s["team"]["sprint"]["mapping"][0] =
            json!({"job":89,"line":"delivered","sprint":null,"renew":false});
        assert_eq!(plan(&s, &p).unwrap()["body"]["name"], "批次二");
    }

    #[test]
    fn foreign_sprint_and_stale_approval_do_not_advance() {
        let p = policy(&[89, 91], json!([first_batch()]));
        let mut s = status(&[(89, 89, "queued"), (91, 91, "queued"), (60, 60, "queued")]);
        let mut foreign = sprint("draft", false);
        foreign["owner"] = json!("other controller");
        s["team"]["sprint"]["rows"] = json!([foreign]);
        let action = plan(&s, &p).unwrap();
        assert_eq!(action["area"], "planning");
        assert_eq!(action["body"]["groups"], json!([91, 89, 60]));
        let mut s = status(&[(91, 91, "queued"), (60, 60, "queued")]);
        let p = policy(&[91], json!([]));
        s["team"]["command_center"]["requests"][0]["version"] = json!(4);
        assert!(plan(&s, &p).unwrap()["wait"].is_string());
        s["team"]["command_center"]["requests"][0]["version"] = json!(5);
        assert_eq!(plan(&s, &p).unwrap(), job_action(91, "dispatch"));
        s["team"]["resource_center"]["leases"] = json!([{"state":"held"}]);
        assert!(plan(&s, &p).unwrap()["wait"].is_string());
    }
}
