#[path = "coord/client.rs"]
mod client;
#[path = "coord/coverage.rs"]
mod coverage;
#[path = "coord/execution.rs"]
mod execution;
#[path = "coord/plan.rs"]
mod plan;
#[path = "coord/resident.rs"]
mod resident;
#[path = "coord/routine.rs"]
mod routine;
#[path = "coord/supply.rs"]
mod supply;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fs::{self, File},
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

fn sha(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn read(path: &Path, pin: &str) -> Result<Value, String> {
    let meta = fs::symlink_metadata(path).map_err(|_| "missing manifest")?;
    if !meta.is_file() || meta.len() > 2_000_000 {
        return Err("invalid manifest".into());
    }
    let bytes = fs::read(path).map_err(|_| "read manifest")?;
    if sha(&bytes) != pin {
        return Err("manifest digest changed".into());
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid JSON".into())
}

fn item(s: &Value, id: u64) -> Result<&Value, String> {
    s["items"]
        .as_array()
        .and_then(|v| v.iter().find(|j| j["id"] == id))
        .ok_or_else(|| "original missing".into())
}

fn scope(s: &Value, p: &mut Value, dir: &Path) -> Result<(), String> {
    if p["schema"] != 1
        || p["mode"] != s["mode"]
        || p["root"] != s["root"]
        || p["build"] != s["build"]
        || p["epoch"] != s["team"]["gateway"]["epoch"]
        || p["baseline"] != s["baseline"]
        || p["epoch"].as_str().is_none_or(str::is_empty)
        || s["paused"] != false
        || s["team"]["command_center"]["audit"]["ok"] != true
        || !(s["issue"].is_null() || s["issue"] == "")
    {
        return Err("project, epoch, health or stop gate changed".into());
    }
    for rule in p["jobs"].as_array().ok_or("missing jobs")? {
        let j = item(s, rule["id"].as_u64().ok_or("invalid id")?)?;
        if supply::key(j).is_some() || !routine::permitted(s, p, dir, j) {
            return Err("supply original or registration receipt changed".into());
        }
    }
    routine::derive(s, p, dir)?;
    validate_jobs(s, p, dir)
}
fn validate_jobs(s: &Value, p: &mut Value, dir: &Path) -> Result<(), String> {
    for r in p["jobs"].as_array_mut().ok_or("missing jobs")? {
        let id = r["id"].as_u64().ok_or("invalid id")?;
        let j = item(s, id)?;
        let fp = sha(format!(
            "{}\n{}",
            j["title"].as_str().ok_or("title")?,
            j["detail"].as_str().ok_or("detail")?
        ));
        let brief = r["brief"].as_str().ok_or("brief")?;
        if r["fingerprint"] != fp
            || j["group"] != r["group"]
            || j["plan"]["cancelled"] != false
            || j["plan"]["held"] != false
            || brief.trim() != brief
            || brief.contains('\0')
            || brief.chars().count() > 2200
            || j["plan"]["brief"]
                .as_str()
                .is_some_and(|v| !v.is_empty() && v != brief)
            || r["required"].as_array().is_none_or(Vec::is_empty)
        {
            return Err(format!("scope, hold or original changed: #{id}"));
        }
        r["evidence_ready"] = json!(false);
        match r["accept"].as_str() {
            Some("text" | "manual") if r["text_only"] == true => {}
            Some("evidence") => {
                let proof = read(
                    &dir.join(format!("proof-{id}.json")),
                    r["proof_sha256"].as_str().ok_or("proof pin")?,
                )?;
                if proof["job"] != id
                    || proof["fingerprint"] != fp
                    || proof["build"] != s["build"]
                    || proof["passed"] != true
                    || proof["suite"] != r["suite"]
                    || proof["suite"].as_str().is_none_or(str::is_empty)
                    || proof["log_sha256"]
                        .as_str()
                        .is_none_or(|v| v.len() != 64 || !v.bytes().all(|b| b.is_ascii_hexdigit()))
                {
                    return Err(format!("proof mismatch: #{id}"));
                }
                let path = dir.join(format!("proof-{id}.log"));
                if !fs::symlink_metadata(&path)
                    .is_ok_and(|m| m.is_file() && m.len() > 0 && m.len() <= 32 * 1024 * 1024)
                    || sha(fs::read(path).map_err(|_| "missing test log")?) != proof["log_sha256"]
                {
                    return Err("test log mismatch".into());
                }
                r["evidence_ready"] = json!(true);
            }
            _ => return Err("unknown acceptance boundary".into()),
        }
    }
    Ok(())
}

fn clear(dir: &Path) -> Result<(), String> {
    for name in ["STOP", "pending"] {
        match fs::symlink_metadata(dir.join(name)) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(format!("blocked by {name}")),
        }
    }
    Ok(())
}

// A return archived in the backlog is still unresolved. Once removed from
// the execution scope it must not abort observation of another active job.
fn parked(s: &Value, p: &Value, j: &Value) -> bool {
    j["state"] == "returned"
        && p["jobs"]
            .as_array()
            .is_some_and(|jobs| jobs.iter().all(|r| r["id"] != j["id"]))
        && s["team"]["sprint"]["mapping"]
            .as_array()
            .is_some_and(|rows| {
                rows.iter().any(|m| {
                    m["job"] == j["id"]
                        && m["line"] == "backlog"
                        && m["sprint"].is_null()
                        && m["renew"] == true
                })
            })
}

fn unused(s: &Value) -> bool {
    let g = &s["team"]["gateway"]["codex"];
    g["enabled"] == false
        && g.get("pending") == Some(&Value::Null)
        && (g["remaining"] == 0
            || (g.get("remaining") == Some(&Value::Null)
                && g["used"] == 0
                && s["team"]["planning"]["blocked"] == ""))
}
fn choose(s: &Value, p: &Value) -> Result<Value, String> {
    let a = plan::plan(s, p)?;
    let targets = if a["area"] == "sprint" && a["body"]["op"] == "draft" {
        a["body"]["jobs"]
            .as_array()
            .ok_or("missing targets")?
            .to_vec()
    } else if a["phase"] == "dispatch" {
        vec![a["job"].clone()]
    } else {
        vec![]
    };
    for target in targets {
        let id = target.as_u64().ok_or("target")?;
        let r = p["jobs"]
            .as_array()
            .ok_or("scope")?
            .iter()
            .find(|r| r["id"] == id)
            .ok_or("unapproved target")?;
        let j = item(s, id)?;
        if r["brief"] != "" && j["plan"]["brief"].as_str().unwrap_or_default().is_empty() {
            if j["attempt"] != 0
                || j["run"] != 0
                || j["state"] != "queued"
                || s["team"]["planning"]["version"] == 0
                || !unused(s)
            {
                return Err("brief requires pristine ordered job".into());
            }
            return Ok(
                json!({"api":"team","area":"board","body":{"op":"move","id":id,"version":j["plan"]["version"],"column":"hold"}}),
            );
        }
    }
    if let Some(id) = a["job"].as_u64() {
        return execute_step(s, p, id);
    }
    Ok(a)
}

fn idle_supply(s: &Value, p: &Value, coverage: &Value, action: &Value) -> bool {
    action["idle"] == true
        && p["routine"]["enabled"] == true
        && p["supply"]["enabled"] == true
        && coverage["unresolved"].as_array().is_some_and(Vec::is_empty)
        && unused(s)
        && s["team"]["planning"]["blocked"] == ""
        && s["team"]["version"].is_u64()
        && s["revision"] == s["team"]["version"]
        && s["items"].as_array().is_some_and(|items| {
            p["routine"]["after"]
                .as_u64()
                .is_some_and(|floor| floor <= items.len() as u64)
        })
}

// Called only after the ordinary planner has applied its stop, lease, Sprint
// and original-operation gates. Never convert an execution wait into new work.
fn choose_idle(s: &Value, p: &Value, dir: &Path, coverage: &Value) -> Result<Value, String> {
    let action = choose(s, p)?;
    if idle_supply(s, p, coverage, &action)
        && let Some(new) = supply::next(s, p, dir, coverage)?
    {
        return Ok(new);
    }
    Ok(action)
}

fn execute_step(s: &Value, p: &Value, id: u64) -> Result<Value, String> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| "clock")?
        .as_secs();
    execution::step(s, p, id, now)
}

// Never infer ownership of a held card on restart. Only finish this process's
// acknowledged first move against its exact successor revision.
fn bind(c: &client::Client, dir: &Path, s: &Value, p: &Value, id: u64) -> Result<(), String> {
    let next = c.status()?;
    let j = item(&next, id)?;
    let old = item(s, id)?;
    let brief = &p["jobs"]
        .as_array()
        .ok_or("scope")?
        .iter()
        .find(|r| r["id"] == id)
        .ok_or("binding")?["brief"];
    // The host may also advance its scheduler cursor after a board move.
    // The card itself must have exactly one new version and the same owner scope.
    let prior = s["team"]["version"].as_u64().ok_or("version")?;
    if !next["team"]["version"]
        .as_u64()
        .is_some_and(|n| n > prior && n - prior <= 2)
        || next["team"]["planning"]["version"] != s["team"]["planning"]["version"]
        || next["team"]["gateway"]["codex"]["version"] != s["team"]["gateway"]["codex"]["version"]
        || j["plan"]["moves"]
            .as_array()
            .and_then(|m| m.last())
            .is_none_or(|v| v["op"] != "move" || v["version"] != j["plan"]["version"])
        || j["plan"]["version"] != old["plan"]["version"].as_u64().ok_or("row")? + 1
        || next["runtime"] != s["runtime"]
        || next["team"]["gateway"]["epoch"] != p["epoch"]
        || j["plan"]["held"] != true
        || j["state"] != "queued"
        || j["title"] != old["title"]
        || j["detail"] != old["detail"]
        || !unused(&next)
    {
        return Err(format!(
            "brief interleaving, preserve hold: versions {} -> {}, card {} -> {}, unused {}",
            prior,
            next["team"]["version"],
            old["plan"]["version"],
            j["plan"]["version"],
            unused(&next)
        ));
    }
    clear(dir)?;
    c.submit(dir,&next,&json!({"api":"team","area":"board","body":{"op":"move","id":id,"version":j["plan"]["version"],"column":"todo","brief":brief}}), false, None).map(|_| ())
}

fn consuming(s: &Value, p: &Value) -> bool {
    let gateway = &s["team"]["gateway"]["codex"];
    gateway["enabled"] == true
        && gateway["remaining"].as_u64().is_some_and(|n| n > 0)
        && s["items"].as_array().is_some_and(|js| {
            js.iter().all(|j| {
                j["state"] != "acceptance"
                    || (s["scheduler"]["item"] != j["id"]
                        && p["local_wait"]
                            .as_array()
                            .is_some_and(|ids| ids.contains(&j["id"])))
            })
        })
}

fn run() -> Result<(), String> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [mode, home, root, port, state, manifest, pin, verb] = &args[..] else {
        return Err(
            "MODE HOME ROOT PORT STATE POLICY SHA256 inventory|preview|once|run|watch|supervise"
                .into(),
        );
    };
    if !matches!(
        verb.as_str(),
        "inventory" | "preview" | "once" | "run" | "watch" | "supervise"
    ) {
        return Err("invalid mode".into());
    }
    let dir = Path::new(state);
    if !fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        return Err("invalid state directory".into());
    }
    let c = client::open(
        Path::new(home),
        Path::new(root),
        mode,
        port.parse().map_err(|_| "port")?,
    )?;
    if verb == "inventory" {
        let mut p = read(Path::new(manifest), pin)?;
        let s = c.status()?;
        scope(&s, &mut p, dir)?;
        let mut report = coverage::inspect(&s, &p)?;
        report["supply"] = supply::inspect(&s, &p, dir, &report)?;
        if let Some(checks) = p.get("proof_checks") {
            report["proof_checks"] = checks.clone()
        }
        println!("{report}");
        return Ok(());
    }
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(Path::new(home).join("coordinator.lock"))
        .map_err(|_| "lock")?;
    lock.try_lock()
        .map_err(|_| "project coordinator already running")?;
    if mode == "selfhost"
        && Path::new(home)
            .parent()
            .map(|p| p.join("coordinate-v1"))
            .as_deref()
            != Some(dir)
    {
        return Err("selfhost requires its original journal directory".into());
    }
    let resident = verb == "watch";
    if verb == "supervise" {
        drop(lock);
        return resident::supervise(dir, &args);
    }
    let mut monitor = resident::Monitor::default();
    let mut contention = resident::Contention::restore(dir)?;
    let mut waiting = Instant::now();
    let mut last = None;
    let mut prev = String::new();
    let mut changes = 0;
    loop {
        if resident && fs::symlink_metadata(dir.join("STOP")).is_ok() {
            return Ok(());
        }
        if !resident {
            clear(dir)?;
        }
        let mut p = read(Path::new(manifest), pin)?;
        if resident && p["routine"]["enabled"] != true {
            return Err("project authority disabled".into());
        }
        let s = match c.status() {
            Ok(s) => s,
            Err(_) if resident => {
                monitor.sleep(dir, mode == "pilot", "host-offline", &Value::Null);
                continue;
            }
            Err(e) => return Err(e),
        };
        if resident
            && (s["paused"] != false
                || s["team"]["command_center"]["audit"]["ok"] != true
                || s["issue"] != "")
        {
            monitor.sleep(dir, mode == "pilot", "paused-or-audit", &s);
            continue;
        }
        scope(&s, &mut p, dir)?;
        if resident && fs::symlink_metadata(dir.join("pending")).is_ok() {
            if c.reconcile(dir) != Ok(true) {
                monitor.sleep(dir, mode == "pilot", "receipt-required", &s);
            }
            continue;
        }
        let coverage = coverage::inspect(&s, &p)?;
        let unresolved = coverage["unresolved"].as_array().ok_or("coverage")?;
        let busy = s["busy"] == true
            || !s["team"]["gateway"]["codex"]["pending"].is_null()
            || s["executor_seat"]["state"] != "free";
        let a = if !unresolved.is_empty() {
            let action = if let [row] = unresolved.as_slice()
                && let Some(id) = row["job"].as_u64()
                && p["jobs"]
                    .as_array()
                    .is_some_and(|jobs| jobs.iter().any(|job| job["id"] == id))
            {
                execute_step(&s, &p, id)?
            } else {
                Value::Null
            };
            if action["observe"] != true && action["body"]["op"] != "detach_charge" {
                if resident {
                    monitor.sleep(dir, mode == "pilot", "reconcile-original", &s);
                    continue;
                }
                println!("{coverage}");
                return Err("unresolved operation: check original receipt, do not resend".into());
            }
            action
        } else if busy {
            json!({"wait":"in flight"})
        } else {
            choose_idle(&s, &p, dir, &coverage)?
        };
        let mut status = json!({"area":a["area"],"op":a["body"]["op"],"id":a["body"]["id"],
            "wait":a["wait"],"selected":s["scheduler"]["item"],"run":s["scheduler"]["run"]});
        if let Some(gates) = a.get("gates") {
            status["gates"] = gates.clone();
        }
        if a["body"]["op"] == "task" {
            status["parent"] = a["parent"].clone();
            status["key"] = a["key"].clone();
        }
        let tag = status.to_string();
        if prev != tag {
            status["revision"] = s["revision"].clone();
            println!("{status}");
            prev = tag;
            waiting = Instant::now()
        }
        if verb == "preview" {
            return Ok(());
        }
        if !a["wait"].is_null() {
            if resident {
                let state = if busy {
                    "busy"
                } else if a["observe"] == true {
                    "observe"
                } else {
                    "waiting"
                };
                monitor.sleep(dir, mode == "pilot", state, &s);
                continue;
            }
            if !busy && s["team"]["gateway"]["codex"]["enabled"] == false {
                println!("{coverage}");
            }
            if a["observe"] != true
                && s["items"].as_array().is_some_and(|js| {
                    js.iter().any(|j| {
                        matches!(
                            j["state"].as_str(),
                            Some("blocked" | "returned" | "uncertain")
                        ) && !parked(&s, &p, j)
                    })
                })
            {
                return Err("job needs reconciliation".into());
            }
            if verb != "run" || !(busy || consuming(&s, &p)) {
                return Ok(());
            }
            if waiting.elapsed() > Duration::from_secs(1800) {
                return Err("no observed progress".into());
            }
            std::thread::sleep(Duration::from_millis(if mode == "pilot" {
                180
            } else {
                5000
            }));
            continue;
        }
        let version = s["team"]["version"].as_u64().ok_or("no revision")?;
        if let Some(reason) = contention.hold(&a, version) {
            if !resident {
                return Err(format!("{reason}: 关期版本争用，请核对原拒绝回执"));
            }
            monitor.sleep(dir, mode == "pilot", reason, &s);
            continue;
        }
        if last.is_some_and(|v| version <= v)
            || changes >= 16 * s["items"].as_array().ok_or("items")?.len() + 8
        {
            return Err("no progress or action bound reached".into());
        }
        clear(dir)?;
        if read(Path::new(manifest), pin).is_err() {
            return Err("authorization changed".into());
        }
        // A stopped supply Sprint may still close after policy withdrawal.
        // Recheck the bound task receipt even in this close-only case.
        let policy = (p["supply"]["enabled"] == true
            || (a["body"]["op"] == "close"
                && p["jobs"]
                    .as_array()
                    .is_some_and(|jobs| jobs.iter().any(|r| r["supply_close"] == true))))
        .then_some((Path::new(manifest), pin.as_str(), &p));
        match c.submit(dir, &s, &a, resident, policy) {
            Ok(client::Submission::Confirmed) => contention.confirmed(&a),
            Ok(client::Submission::RejectedSupply) => {
                eprintln!("登记版本冲突，已核实拒绝，保留原键等待新决定");
                if !resident {
                    return Err("supply registration rejected".into());
                }
                continue;
            }
            Ok(client::Submission::ChangedBeforeSend) => {
                contention.raced(None);
                monitor.sleep(dir, mode == "pilot", "changed-before-send", &s);
                continue;
            }
            Ok(client::Submission::StaleClose) => {
                // The original rejection is already proven and archived.
                // Re-enter the regular read loop even if the host goes offline.
                contention.raced(Some(&a));
                monitor.sleep(dir, mode == "pilot", "changed", &s);
                continue;
            }
            Err(error) => {
                if resident && fs::symlink_metadata(dir.join("pending")).is_ok() {
                    continue;
                }
                return Err(error);
            }
        }
        if a["area"] == "board" {
            bind(&c, dir, &s, &p, a["body"]["id"].as_u64().ok_or("job")?)?
        }
        if verb == "once" {
            return Ok(());
        }
        changes += 1;
        last = Some(version);
    }
}

fn main() {
    if let Err(e) = run() {
        eprintln!("{e}");
        std::process::exit(if env::args().next_back().as_deref() == Some("watch") {
            78
        } else {
            1
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manual_acceptance_does_not_end_an_independent_active_run() {
        let p = json!({"local_wait":[110]});
        let mut s = json!({"team":{"gateway":{"codex":{"enabled":true,"remaining":2}}},
            "items":[{"id":110,"state":"acceptance"},{"id":116,"state":"queued"}],
            "scheduler":{"item":116}});
        assert!(consuming(&s, &p));
        assert!(!consuming(&s, &json!({})));
        s["scheduler"]["item"] = json!(110);
        assert!(!consuming(&s, &p));
        s["scheduler"]["item"] = json!(116);
        s["team"]["gateway"]["codex"]["remaining"] = json!(0);
        assert!(!consuming(&s, &p));
    }
}
