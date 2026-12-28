//! Read-only execution projection. No authority, prompts, provider session IDs or paths.
use super::*;
use std::collections::BTreeMap;
use std::sync::Mutex;

mod registry;

pub(super) fn write(db: &SqliteLedger, bytes: &[u8], epoch: &str, at: u64) -> R<Value> {
    registry::write(db, bytes, epoch, at)
}

// One server owns a loopback port. Only the thread waiting on our own Child holds this guard.
// Never infer liveness from a PID, a ledger reservation or a previous server process.
static CHILDREN: Mutex<BTreeSet<(u16, u64)>> = Mutex::new(BTreeSet::new());
pub(super) struct Watch(u16, u64);
pub(super) fn watch(port: u16, run: u64) -> Option<Watch> {
    CHILDREN
        .lock()
        .ok()?
        .insert((port, run))
        .then(|| Watch(port, run))
}
impl Drop for Watch {
    fn drop(&mut self) {
        if let Ok(mut children) = CHILDREN.lock() {
            children.remove(&(self.0, self.1));
        }
    }
}

const RECENT: usize = 128;
const STALL: u64 = 600;

fn total(meter: &Value) -> Option<u64> {
    let count = meter["input_tokens"]
        .as_u64()?
        .checked_add(meter["output_tokens"].as_u64()?)?;
    (count <= 9_007_199_254_740_991).then_some(count)
}

fn host(port: u16, run: u64, first: &Value, last: &Value, seat: &Value) -> Value {
    let pick = &first["facts"]["selection"];
    let executor = &first["facts"]["executor"];
    let facts = &last["facts"];
    let event = last["event"].as_str();
    let success = event == Some("receipt") && facts["valid"] == true;
    let (activity, liveness, runner) = match event {
        // A local release is terminal for the executor only. No receipt or meter is implied.
        Some("cost_pending") => ("ended", "ended", false),
        Some("receipt") if success => ("ended", "ended", false),
        Some("receipt" | "sealed" | "replacement") => ("failed", "ended", false),
        Some("launched" | "reserved") if seat["run"] == run && seat["state"] == "held" => {
            let running = CHILDREN
                .lock()
                .is_ok_and(|children| children.contains(&(port, run)));
            if running {
                ("running", "fresh", true)
            } else {
                ("waiting", "unknown", false)
            }
        }
        _ => ("uncertain", "unknown", false),
    };
    let role = match first["phase"].as_str() {
        Some("check") => "check",
        Some("review") => "reviewer",
        Some("work") => "worker",
        _ => "unknown",
    };
    let deep = executor == "deepseek-harness";
    let provider = if deep {
        "deepseek-harness"
    } else if executor == "codex" {
        "codex"
    } else {
        "other"
    };
    let model = if deep {
        Some(deepseek::MODEL)
    } else {
        pick["model"].as_str()
    };
    let usage = if event == Some("receipt") {
        total(if deep {
            &facts["provider"]
        } else {
            &facts["meter"]
        })
    } else {
        None
    };
    let receipt_state = (event == Some("receipt"))
        .then(|| facts["next_state"].as_str())
        .flatten()
        .filter(|s| matches!(*s, "blocked" | "returned" | "queued" | "acceptance"));
    json!({
        "id":format!("R{run}"),"job":first["job"],"run":run,"parent":null,
        "cost_pending":event == Some("cost_pending"),"receipt_state":receipt_state,
        "source":"host","role":role,"provider":provider,
        "activity":activity,"liveness":liveness,"runner":runner,"heartbeat":null,
        "updated":last["time"],"started":first["time"],"progress":if success{last["time"].as_u64()}else{None},
        "model":model,"effort":pick["effort"],"tier":pick["tier"],"usage":usage,
        "sprint":first["facts"]["sprint"]["id"],"branch":null,"worktree":null,
        "resource":first["facts"]["fence"].as_u64().map(|n|format!("office-codex · #{n}"))
    })
}
fn running_key(row: &Value) -> Option<(u64, &str)> {
    if row["activity"] != "running" || row["liveness"] != "fresh" {
        return None;
    }
    Some((row["job"].as_u64()?, row["role"].as_str()?))
}
fn alerts(rows: &mut [Value], at: u64) {
    let mut counts = BTreeMap::new();
    for (job, role) in rows.iter().filter_map(running_key) {
        *counts.entry((job, role.to_owned())).or_insert(0) += 1;
    }
    for row in rows {
        let mut flags = vec![];
        match row["activity"].as_str() {
            Some("failed") => flags.push("failed"),
            Some("uncertain") => flags.push("uncertain"),
            Some("blocked") => flags.push("blocked"),
            Some("running") => {
                let last = row["progress"].as_u64().or_else(|| row["started"].as_u64());
                if row["liveness"] == "fresh" && last.is_some_and(|t| at.saturating_sub(t) >= STALL)
                {
                    flags.push("stalled");
                }
                if let Some((job, role)) = running_key(row)
                    && counts[&(job, role.to_owned())] > 1
                {
                    flags.push("duplicate");
                }
            }
            _ => {}
        }
        if row["liveness"] == "stale" {
            flags.push("offline");
        }
        if row["cost_pending"] == true {
            flags.push("cost_pending");
        }
        match row["escalation"]["state"].as_str() {
            Some("open") => flags.push("decision_pending"),
            Some("planning" | "planned") => flags.push("escalation_followup"),
            _ => {}
        }
        row["alerts"] = json!(flags);
    }
}

pub(super) fn project(db: &SqliteLedger, status: &Value, port: u16, epoch: &str, at: u64) -> Value {
    let registry = registry::rows(db, epoch, at);
    let audit = &status["team"]["command_center"]["audit"];
    let mut ok = registry.is_ok() && audit["ok"] == true && audit["operations"].is_array();
    let mut rows = registry.unwrap_or_default();
    let sprints: BTreeMap<_, _> = status["team"]["sprint"]["mapping"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| Some((m["job"].as_u64()?, m["sprint"].as_u64()?)))
        .collect();
    for row in &mut rows {
        row["sprint"] = json!(row["job"].as_u64().and_then(|j| sprints.get(&j)));
    }
    let (total_host, valid) = append_hosts(&mut rows, status, port);
    ok &= valid;
    alerts(&mut rows, at);
    json!({"at":at,"ok":ok,"rows":rows,"total_host":total_host})
}

fn append_hosts(rows: &mut Vec<Value>, status: &Value, port: u16) -> (usize, bool) {
    let audit = &status["team"]["command_center"]["audit"];
    let cases = &status["team"]["escalations"]["cases"];
    let mut ok = cases.is_array();
    // The authenticated event stream is ordered. A later recovery receipt supersedes
    // uncertainty, never the converse by time sorting or guessed job state.
    let mut history: BTreeMap<u64, (&Value, &Value)> = BTreeMap::new();
    if audit["ok"] == true {
        for event in audit["operations"].as_array().into_iter().flatten() {
            // Signing off on a job does not change its last executor receipt.
            if event["event"] == "accepted" {
                continue;
            }
            let Some(run) = event["run"].as_u64() else {
                ok = false;
                continue;
            };
            if let Some((first, last)) = history.get_mut(&run) {
                if first["job"] != event["job"] || event["event"] == "reserved" {
                    ok = false;
                    continue;
                }
                *last = event;
            } else if event["event"] == "reserved" {
                history.insert(run, (event, event));
            } else {
                ok = false;
            }
        }
    }
    // Reopening the same cause moves case.run to the new report. Earlier reports
    // retain a link to the case but must never inherit its current action.
    let mut links = BTreeMap::new();
    for case in cases.as_array().into_iter().flatten() {
        let current = match case["state"].as_str() {
            Some(state @ ("open" | "planning" | "planned" | "closed")) => state,
            _ => {
                ok = false;
                continue;
            }
        };
        let reports = case["history"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|entry| entry["event"] == "report" && entry["run"] != case["run"]);
        for report in std::iter::once(case).chain(reports) {
            let (Some(run), Some(id)) = (report["run"].as_u64(), case["id"].as_u64()) else {
                ok = false;
                continue;
            };
            let Some(&(first, last)) = history.get(&run) else {
                ok = false;
                continue;
            };
            if id == 0
                || first["job"] != case["job"]
                || first["attempt"] != report["attempt"]
                || first["phase"] != report["phase"]
                || last["event"] != "receipt"
                || last["facts"]["valid"] != true
                || !matches!(
                    (
                        first["phase"].as_str(),
                        last["facts"]["next_state"].as_str()
                    ),
                    (Some("work"), Some("blocked")) | (Some("review"), Some("returned"))
                )
            {
                ok = false;
                continue;
            }
            let state = if case["run"] == run {
                current
            } else {
                "history"
            };
            links.insert(run, json!({"id":id,"state":state}));
        }
    }
    let seat = &status["executor_seat"];
    for (position, (&run, &(first, last))) in history.iter().rev().enumerate() {
        let link = links.remove(&run);
        let unresolved = last["event"] == "cost_pending"
            || link
                .as_ref()
                .is_some_and(|v| v["state"] != "closed" && v["state"] != "history");
        if position < RECENT || seat["run"] == run || unresolved {
            let mut row = host(port, run, first, last, seat);
            if let Some(link) = link {
                row["escalation"] = link;
            }
            rows.push(row);
        }
    }
    (history.len(), ok)
}

#[cfg(test)]
mod disposition_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_progress_from_presence_or_unrelated_registration() {
        let mut rows = vec![
            json!({"activity":"running","liveness":"fresh","job":7,"role":"worker","started":100,"heartbeat":700}),
            json!({"activity":"running","liveness":"fresh","job":7,"role":"worker","started":90,"progress":699}),
            json!({"activity":"running","liveness":"stale","job":7,"role":"worker","started":20}),
            json!({"activity":"waiting","liveness":"fresh","job":7,"role":"worker","started":70}),
            json!({"activity":"running","liveness":"fresh","job":7,"role":"reviewer","started":101}),
        ];
        alerts(&mut rows, 700);
        assert_eq!(rows[0]["alerts"], json!(["stalled", "duplicate"]));
        assert_eq!(rows[1]["alerts"], json!(["duplicate"]));
        assert_eq!(rows[2]["alerts"], json!(["offline"]));
        for row in &rows[3..] {
            assert_eq!(row["alerts"], json!([]));
        }
    }
    #[test]
    fn only_matching_child_proves_presence() {
        let first = json!({"run":7,"job":1,"phase":"work","time":1,"event":"reserved","facts":{"executor":"codex","selection":{"model":"test-model","effort":"low","tier":"standard"},"sprint":{"id":4}}});
        let seat = json!({"state":"held","run":7});
        let observe = || host(1, 7, &first, &first, &seat);
        let other = watch(2, 7);
        assert_eq!(observe()["liveness"], "unknown");
        let local = watch(1, 7);
        assert!(watch(1, 7).is_none());
        assert_eq!(observe()["liveness"], "fresh");
        drop(local);
        drop(other);
        assert_eq!(observe()["liveness"], "unknown");
        let receipt = json!({"event":"receipt","time":3,"facts":{"valid":true,"meter":{"input_tokens":9,"cached_input_tokens":6,"output_tokens":2},"digest":"private"}});
        let row = host(1, 7, &first, &receipt, &seat);
        assert_eq!(row["usage"], 11);
        assert_eq!(row["sprint"], 4);
        assert_eq!(row["activity"], "ended");
        assert_eq!(row["progress"], 3);
        assert!(!row.to_string().contains("private"));
    }
}
