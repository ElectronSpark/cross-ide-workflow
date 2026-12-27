//! Derive requests from the same jobs and gateway the dispatcher uses.
use super::*;

fn need_class(state: &str, held: bool, allowed: bool) -> Option<&'static str> {
    match state {
        "uncertain" => Some("reconcile"),
        "blocked" => Some("external"),
        "returned" => Some("revise"),
        "queued" if !held && !allowed => Some("dispatch"),
        _ => None,
    }
}

fn candidates(s: &Office, epoch: &str) -> Vec<Value> {
    let mut seen = std::collections::BTreeSet::new();
    let mut rows = Vec::new();
    for j in s
        .ordered_indices()
        .into_iter()
        .map(|i| &s.items[i])
        .filter(|j| j.state != "done" && seen.insert(j.group))
    {
        let gate = s.native.view(epoch, s.paused, Some(j.group));
        let held = s.paused
            || j.plan.held
            || j.plan.cancelled
            || s.native.pending().is_some()
            || gate["cooldown"].as_u64().is_some_and(|at| at > now());
        let Some(kind) = need_class(&j.state, held, s.native.ready_for(epoch, j.group)) else {
            continue;
        };
        let reason = match kind {
            "dispatch" => gate["reason"].as_str().unwrap_or("本目标尚无派发权限"),
            "reconcile" => "原操作待核，保留预扣和占用，禁止补派。",
            "external" => "执行受阻，核对原始错误，需平台授权时返回平台。",
            _ => "独验退回，补交反例或修订依据后按原号复核。",
        };
        let affected: Vec<_> = s
            .items
            .iter()
            .filter(|x| x.group == j.group && x.state != "done")
            .map(|x| x.id)
            .collect();
        let mut stamp = json!([
            PROJECT,
            epoch,
            j.id,
            j.group,
            j.run,
            j.attempt,
            j.phase,
            kind,
            gate["version"],
            affected,
            j.title,
            j.detail
        ]);
        if s.has_order() {
            stamp
                .as_array_mut()
                .expect("array")
                .push(json!([s.order_version(), j.plan.brief]));
        }
        if let Some(binding) = &j.workflow {
            stamp.as_array_mut().expect("array").push(json!(binding));
        }
        let key = format!("{:x}", Sha256::digest(stamp.to_string()));
        rows.push(json!({"key":key,"job":j.id,"group":j.group,"phase":j.phase,"kind":kind,"run":j.run,
            "title":j.title,"attempt":j.attempt,"reason":reason,"affected":affected,
            "version":gate["version"],"evidence":format!("#{} · {} · {} · {}",j.id,j.phase,j.run,j.state)}));
    }
    rows
}

pub(super) fn refresh(c: &mut Center, s: &Office, epoch: &str) -> bool {
    let rows = candidates(s, epoch);
    let mut changed = false;
    for saved in &mut c.requests {
        let active = rows.iter().any(|r| r["key"] == saved["key"]);
        if saved["active"] != active {
            saved["active"] = json!(active);
            changed = true;
        }
    }
    for mut row in rows {
        if c.requests.iter().any(|r| r["key"] == row["key"]) {
            continue;
        }
        row["id"] = json!(c.requests.len() + 1);
        row["created"] = json!(now());
        row["active"] = json!(true);
        c.requests.push(row);
        changed = true;
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn distinct_gaps_not_authorizations() {
        assert_eq!(need_class("uncertain", true, true), Some("reconcile"));
        assert_eq!(need_class("blocked", false, false), Some("external"));
        assert_eq!(need_class("returned", false, true), Some("revise"));
        for state in ["done", "acceptance", "running", "reviewing"] {
            assert_eq!(need_class(state, false, false), None);
        }
        assert_eq!(need_class("queued", true, false), None);
        assert_eq!(need_class("queued", false, true), None);
        assert_eq!(need_class("queued", false, false), Some("dispatch"));
    }
}
