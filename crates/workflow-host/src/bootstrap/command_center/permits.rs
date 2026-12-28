//! One shared native budget. A child scope replaces (and consumes) its parent's balance.
use super::*;

fn bounded(
    parent: &[u64],
    child: &[u64],
    remaining: u64,
    limit: u64,
    expires: u64,
    until: u64,
    now: u64,
) -> bool {
    if child.is_empty()
        || !parent.starts_with(child)
        || limit == 0
        || limit > remaining
        || now >= until
        || until > expires
    {
        return false;
    }

    let mut rest = parent;
    while let Some((value, tail)) = rest.split_first() {
        if *value == 0 || tail.contains(value) {
            return false;
        }
        rest = tail;
    }

    true
}

fn list(v: &Value) -> R<Vec<u64>> {
    serde_json::from_value(v.clone()).map_err(|_| "目标列表无效".into())
}

pub(super) fn latest<'a>(c: &'a Center, key: &Value) -> Option<&'a Value> {
    c.answers
        .iter()
        .rev()
        .find(|a| a["key"] == *key && a["choice"] != "explain")
}

pub(super) fn live(a: &Value, r: &Value, at: u64, epoch: &str) -> bool {
    a["choice"] == "approve"
        && a["epoch"] == epoch
        && a["until"].as_u64().is_some_and(|t| t > at)
        && r["key"] == a["key"]
        && r["references"] == a["references"]
        && r["references"]
            .as_array()
            .is_some_and(|links| links.iter().all(|x| x["valid"] == true))
}

fn permits_live(c: &Center, decisions: &Value, ids: &[u64], at: u64, epoch: &str) -> bool {
    if ids.is_empty() {
        return true;
    }
    let (rows, _) = routing::project(c, decisions);
    ids.iter().all(|id| {
        let Some(a) = c.answers.iter().find(|a| a["id"] == *id) else {
            return false;
        };
        rows.iter().any(|r| live(a, r, at, epoch))
    })
}

fn eligible(c: &Center, b: &Value, unfinished: &[u64], at: u64) -> R<(Vec<u64>, Vec<u64>)> {
    let keys = b["keys"].as_array().ok_or("请指定申请")?;
    let mut groups = Vec::new();
    let mut ids = Vec::new();
    for key in keys {
        let row = c
            .requests
            .iter()
            .find(|r| r["key"] == *key && r["active"] == true && r["kind"] == "dispatch")
            .ok_or("请重新核对派发申请")?;
        let answer = latest(c, key).ok_or("请先明确答复")?;
        if answer["role_policy"] != resource_center::models::ROLE_POLICY_VERSION {
            return Err("旧答复须按现行模型分工重新核准".into());
        }
        if answer["models"] != b["models"]
            || (!b["models"].is_null() && keys.len() != 1)
            || answer["route"] != b["route"]
            || (!b["route"].is_null() && (keys.len() != 1 || b["limit"] != 3))
        {
            return Err("执行端与原授权不一致".into());
        }
        let group = row["group"].as_u64().ok_or("目标无效")?;
        if unfinished.get(groups.len()) != Some(&group)
            || answer["group"] != group
            || answer["version"] != row["version"]
            || !bounded(
                &[group],
                &[group],
                answer["limit"].as_u64().unwrap_or_default(),
                b["limit"].as_u64().unwrap_or_default(),
                answer["until"].as_u64().unwrap_or_default(),
                b["until"].as_u64().unwrap_or_default(),
                at,
            )
        {
            return Err("请从队首逐项选取，不能扩大次数或期限".into());
        }
        groups.push(group);
        ids.push(answer["id"].as_u64().ok_or("答复编号无效")?);
    }
    if groups.is_empty() {
        return Err("请选择明确答复的申请".into());
    }
    Ok((groups, ids))
}

pub(super) fn change(
    tx: &dyn Tx,
    c: &mut Center,
    s: &mut Office,
    decisions: &Value,
    b: &Value,
    epoch: &str,
) -> R<Value> {
    let at = now();
    let unfinished = s.unfinished_groups();
    let gate = s.native.view(epoch, s.paused, unfinished.first().copied());
    let version = &gate["version"];
    let op = b["op"].as_str().ok_or("缺少核准操作")?;
    if op == "narrow" {
        if s.native.dual.is_some() || s.native.models.is_some() {
            return Err("双端单次许可只能停止，不能转成通用额度".into());
        }
        if s.native.role_policy != Some(resource_center::models::ROLE_POLICY_VERSION) {
            return Err("旧许可须按现行模型分工重新核准".into());
        }
    }
    let mut ids = Vec::new();
    let evidence = if op == "codex_stop" {
        "主控撤销原通道".to_owned()
    } else {
        field(b, "evidence", 200)?
    };
    let cmd = match op {
        // The existing controller-only channel explicitly issues a *new* parent decision.
        "codex_budget" | "codex_stop" => b.clone(),
        "withdraw" | "invalidate" => json!({"op":"codex_stop","version":version}),
        "activate" | "narrow" => {
            if (s.paused && op == "activate") || s.native.pending().is_some() {
                return Err("暂停时不可启用，在途时不可改批".into());
            }
            let remaining = gate["remaining"].as_u64().unwrap_or_default();
            let expires = gate["until"].as_u64().unwrap_or_default();
            let valid = remaining > 0 && expires > at && s.native.same_epoch(epoch);
            let groups = if op == "activate" {
                if valid {
                    return Err("请先撤销或收窄当前额度".into());
                }
                let (groups, answers) = eligible(c, b, &unfinished, at)?;
                ids = answers;
                groups
            } else {
                let groups = list(&b["groups"])?;
                let mut parent = list(&gate["groups"])?;
                if s.has_order() {
                    // A completed group cannot be granted again. Keep the
                    // original order and the single remaining balance.
                    parent.retain(|group| unfinished.contains(group));
                }
                if !valid
                    || !bounded(
                        &parent,
                        &groups,
                        remaining,
                        b["limit"].as_u64().unwrap_or_default(),
                        expires,
                        b["until"].as_u64().unwrap_or_default(),
                        at,
                    )
                {
                    return Err("不能改变代次、扩大范围、延长或补满余额".into());
                }
                if let Some(last) = c.permits.last() {
                    ids = list(&last["answers"])?;
                    ids.retain(|id| {
                        c.answers.iter().any(|a| {
                            a["id"] == *id
                                && a["group"].as_u64().is_some_and(|g| groups.contains(&g))
                        })
                    });
                }
                groups
            };
            if !permits_live(c, decisions, &ids, at, epoch) {
                return Err("答复或签认依据发生变化".into());
            }
            json!({"op":"codex_budget","version":version,"groups":groups,"evidence":evidence,
                "limit":b["limit"],"until":b["until"],"retry_unstarted":false})
        }
        _ => return Err("不支持的通道操作".into()),
    };
    // Check the exact proposed scope before publishing either the budget or its permit.
    let mut proposed = s.native.clone();
    let result = proposed.apply_in_order(&cmd, epoch, at, &unfinished, s.has_order())?;
    if !b["models"].is_null() {
        let approved = resource_center::models::freeze(tx, s, &b["models"], &b["limit"])?;
        if op != "activate"
            || !b["route"].is_null()
            || proposed.scope_groups() != [approved.grant.job]
            || ids.len() != 1
            || !c
                .answers
                .iter()
                .any(|a| a["id"] == ids[0] && a["model_binding"] == json!(approved))
        {
            return Err("模型选择范围与答复不一致".into());
        }
        proposed.models = Some(approved);
    } else if matches!(op, "activate" | "codex_budget" | "narrow")
        && resource_center::models::applies(tx, s, &proposed.scope_groups())?
        && (!b["route"].is_null()
            || !resource_center::models::continuing(s, &proposed.scope_groups()))
    {
        return Err("目标受模型策略约束，请通过模型许可启用".into());
    }
    if !b["route"].is_null() {
        let route = deepseek::parse(&b["route"])?;
        let bindings = resource_center::models::dual_roles(tx, s, &route)?;
        if op != "activate"
            || proposed.scope_groups() != [route.job]
            || ids.len() != 1
            || !c
                .answers
                .iter()
                .any(|a| a["id"] == ids[0] && a["role_bindings"] == bindings)
        {
            return Err("双端许可与待办或制作输入不符".into());
        }
        proposed.dual = Some(route);
    }
    if matches!(op, "activate" | "codex_budget") {
        resource_center::check_scope(tx, s, &proposed)?;
    }
    s.native = proposed;
    let current = s.native.view(epoch, s.paused, unfinished.first().copied());
    let id = c.permits.len() + 1;
    c.permits.push(json!({"id":id,"op":op,"groups":current["groups"],"answers":ids,
        "actor":if op=="invalidate"{0}else{1},"epoch":epoch,"time":at,"version":result["version"],"limit":current["remaining"],
        "until":current["until"],"evidence":evidence,"pending":gate["pending"],"used":gate["used"],"overlap":current["overlap"],"retry":current["retry_left"],"route":b["route"],"models":b["models"]}));
    Ok(result)
}

// Same transaction as the actual reservation. No cached UI state authorizes a new process.
pub(super) fn before_dispatch(tx: &mut dyn Tx, epoch: &str) -> Result<bool, Error> {
    let mut c = load(tx)?;
    let Some(last) = c.permits.last() else {
        return Ok(true);
    };
    let ids = list(&last["answers"]).map_err(|_| Error::InvalidData)?;
    let d = team::decisions(tx)?;
    if permits_live(&c, &d, &ids, now(), epoch) {
        return Ok(true);
    }
    let mut s = Office::get(tx)?;
    change(
        tx,
        &mut c,
        &mut s,
        &d,
        &json!({"op":"invalidate","evidence":"启动前核对未通过，停止后续领取"}),
        epoch,
    )
    .map_err(|_| Error::InvalidData)?;
    s.log("关联依据已变化，沿原号等待核对");
    save(tx, &mut c)?;
    s.put(tx)?;
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn activation_and_narrowing_follow_the_signed_prefix_not_numeric_ids() {
        let mut s = Office {
            items: (1..=3)
                .map(|id| Job {
                    id,
                    group: id,
                    state: "queued".into(),
                    phase: "work".into(),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        };
        s.test_order(vec![3, 1, 2]);
        let mut c = Center::default();
        let until = now() + 300;
        for id in 1..=3 {
            let key = id.to_string();
            c.requests
                .push(json!({"id":id,"key":key,"group":id,"kind":"dispatch",
                "active":true,"version":0,"affected":[id]}));
            c.answers
                .push(json!({"id":id,"key":key,"group":id,"choice":"approve",
                "version":0,"epoch":"e","references":[],"limit":5,"until":until,
                "role_policy":resource_center::models::ROLE_POLICY_VERSION}));
        }
        workflow_store::MemoryLedger::default()
            .transact(|tx| {
                let mut activate = json!({"op":"activate","keys":["1","3"],"limit":5,
                "until":until,"evidence":"isolated"});
                assert!(change(tx, &mut c, &mut s, &Value::Null, &activate, "e").is_err());
                let direct = json!({"op":"codex_budget","version":0,"groups":[3,2],
                "limit":5,"until":until,"evidence":"isolated"});
                assert!(change(tx, &mut c, &mut s, &Value::Null, &direct, "e").is_err());
                assert!(c.permits.is_empty());
                activate["keys"] = json!(["3", "1", "2"]);
                c.answers[2]["role_policy"] = Value::Null;
                assert!(change(tx, &mut c, &mut s, &Value::Null, &activate, "e").is_err());
                assert!(c.permits.is_empty());
                c.answers[2]["role_policy"] = json!(resource_center::models::ROLE_POLICY_VERSION);
                change(tx, &mut c, &mut s, &Value::Null, &activate, "e").unwrap();
                assert_eq!(c.permits[0]["groups"], json!([3, 1, 2]));
                assert_eq!(c.permits[0]["answers"], json!([3, 1, 2]));
                let mut narrow = json!({"op":"narrow","groups":[1],"limit":4,
                "until":until,"evidence":"reduce"});
                assert!(change(tx, &mut c, &mut s, &Value::Null, &narrow, "e").is_err());
                narrow["groups"] = json!([3, 1]);
                change(tx, &mut c, &mut s, &Value::Null, &narrow, "e").unwrap();
                assert_eq!(c.permits[1]["groups"], json!([3, 1]));
                s.native.reserve_for(7, "e", 3)?;
                s.native.settle(7, true)?;
                s.items[2].state = "done".into();
                narrow["groups"] = json!([1]);
                assert!(change(tx, &mut c, &mut s, &Value::Null, &narrow, "e").is_err());
                narrow["limit"] = json!(3);
                change(tx, &mut c, &mut s, &Value::Null, &narrow, "e").unwrap();
                assert_eq!(c.permits[2]["answers"], json!([1]));
                assert_eq!(c.permits[2]["used"], 1);
                assert_eq!(s.native.view("e", false, Some(1))["remaining"], 3);
                assert!(!s.native.ready_for("e", 2));
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn child_uses_one_balance() {
        assert!(bounded(&[1, 2], &[1], 3, 3, 100, 100, 50));
        for child in [&[2][..], &[], &[1, 1], &[1, 2, 3]] {
            assert!(!bounded(&[1, 2], child, 3, 3, 100, 99, 50));
        }
        assert!(!bounded(&[1, 2], &[1], 3, 4, 100, 99, 50));
        assert!(!bounded(&[1, 2], &[1], 3, 1, 100, 99, 99));
        assert!(!bounded(&[1, 2], &[1], 3, 1, 100, 101, 50));
        assert!(!permits_live(
            &Center::default(),
            &Value::Null,
            &[1],
            now(),
            "other"
        ));
    }
}
