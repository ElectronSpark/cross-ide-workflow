//! Recovery never starts a process. Normal dispatch must recheck all gates and take a fresh ticket.
use super::*;

fn recovery_action(
    same_epoch: bool,
    owns_ticket: bool,
    evidence: &str,
    can_retry: bool,
) -> &'static str {
    if !same_epoch || !owns_ticket {
        return "quarantine";
    }

    match evidence {
        "late_verified" => "collect",
        "sealed_unstarted" if can_retry => "retry_once",
        "sealed_unstarted" => "stop",
        "missing" => "observe",
        _ => "quarantine",
    }
}

fn key(j: &Job) -> String {
    format!("late-{}-{}-{}", j.id, j.attempt, j.run)
}

fn receipt_ready(
    input_matches: bool,
    run_matches: bool,
    started: Option<&[u8]>,
    expected: &[u8],
    sealed: bool,
) -> bool {
    input_matches
        && run_matches
        && !sealed
        && !expected.is_empty()
        && !expected.contains(&0)
        && started == Some(expected)
}

pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

struct Observation {
    file: Option<ResultFile>,
    marker: Option<u32>,
    can_seal: bool,
    first_arrival: bool,
    facts: Value,
}

fn absent(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
}

// Use the same bytes for the decision, the audit entry and the business result.
// The receipt includes the thread and transport status, not just the candidate text.
fn inspect(home: &Path, tx: &dyn Tx, s: &Office, j: &Job) -> E<Observation> {
    let fence = seat::owned_fence(tx, s, j.run)?;
    let operations = command_center::recovery_operations(tx)?;
    let rows: Vec<_> = operations.iter().filter(|o| o["run"] == j.run).collect();
    let event = |name: &str| {
        rows.iter()
            .find(|o| o["event"] == name)
            .map(|o| &o["facts"])
    };
    let reserved = event("reserved").unwrap_or(&Value::Null);
    // Match the prompt generation used at reservation, while retaining the original byte checks.
    let legacy = reserved.get("input_sha256").is_none();
    let protocol = match reserved.get("escalation_protocol") {
        None => Some(PromptProtocol::Unversioned),
        Some(v) if !legacy => match v.as_u64() {
            Some(1) => Some(PromptProtocol::Reports),
            Some(2) => Some(PromptProtocol::Scoped),
            _ => None,
        },
        _ => None,
    };
    // Unknown versions remain observable, but have no reconstructed request
    // and cannot authorize a receipt, reconnect, seal or replacement.
    let req = protocol.map(|p| make_request_version(j, p)).transpose()?;
    let expected = req
        .as_ref()
        .map(serde_json::to_vec)
        .transpose()
        .map_err(|_| Error::InvalidData)?
        .unwrap_or_default();
    let epoch = reserved["epoch"].as_str().unwrap_or_default();
    // Older reservations can only use a real ticket plus the exact reconstructed request.
    let owns = req.is_some()
        && fence.is_some()
        && reserved["fence"].as_u64() == fence
        && !epoch.is_empty()
        && s.native.same_epoch(epoch)
        && (legacy || reserved["input_sha256"] == digest(&expected))
        && rows.iter().all(|o| {
            o["job"] == j.id
                && o["group"] == j.group
                && o["attempt"] == j.attempt
                && o["phase"] == j.phase
                && !matches!(
                    o["event"].as_str(),
                    Some("receipt" | "sealed" | "replacement")
                )
        })
        && command_center::order_audit_ok(tx)?;

    let base = home.join("runs");
    let dir = base.join(j.run.to_string());
    let input = dir.join("input.json");
    let path = dir.join("result.json");
    let root_ok = regular_root(&base).is_ok();
    let readable = root_ok && regular_root(&dir).is_ok();
    let read = |path: &Path, limit| {
        if readable {
            codex::read_regular(path, limit)
        } else {
            None
        }
    };
    let bytes = read(&input, (expected.len() as u64).max(1_048_576));
    let started = read(&dir.join("started"), 32);
    let mut result = read(&path, 262144);
    let mut present = result.is_some() || !absent(&path);
    let input_matches = req.is_some() && bytes.as_deref() == Some(expected.as_slice());
    let pid = started
        .as_deref()
        .and_then(|b| std::str::from_utf8(b).ok())
        .and_then(|text| text.strip_suffix('\n'))
        .and_then(|text| text.parse::<u32>().ok())
        .filter(|n| *n != 0);
    let canonical = pid.map(|n| format!("{n}\n")).unwrap_or_default();
    let mut facts = json!({
        "actor":0,"epoch":epoch,"fence":fence,"owns_ticket":owns,"present":present,
        "legacy":legacy,
        "input_sha256":bytes.as_deref().map(digest),
        "started_sha256":started.as_deref().map(digest),
        "result_sha256":result.as_deref().map(digest),
        "input_matches":input_matches
    });
    // A replacement with the same run number is still a different original. Where a
    // previous observation already saw a file, an unreadable file cannot be upgraded.
    let launch = event("launched");
    let bound = launch.is_some_and(|v| {
        v["wrapper"] == true
            && ((legacy && v.get("started_sha256").is_none())
                || v["started_sha256"] == digest(canonical.as_bytes()))
    }) && (j.state != "uncertain" || event("uncertain").is_some())
        && ["uncertain", "quarantined"]
            .into_iter()
            .filter_map(event)
            .all(|prior| {
                prior["marker"] == true
                    && prior["input_sha256"] == facts["input_sha256"]
                    && prior["started_sha256"] == facts["started_sha256"]
                    && (prior["present"] == false
                        || (prior["result_sha256"].is_string()
                            && prior["result_sha256"] == facts["result_sha256"]))
            });
    let marker = pid.filter(|_| {
        owns && bound && input_matches && started.as_deref() == Some(canonical.as_bytes())
    });
    facts["marker"] = json!(marker.is_some());
    if !present
        && marker.is_some()
        && let Some(req) = &req
        && req.maker.is_some()
        && deepseek::reconnect(&dir, j, req).map_err(|_| Error::InvalidData)?
    {
        result = read(&path, 262144);
        present = result.is_some() || !absent(&path);
        facts["present"] = json!(present);
        facts["result_sha256"] = json!(result.as_deref().map(digest));
    }
    let file = result
        .as_deref()
        .and_then(|raw| serde_json::from_slice::<ResultFile>(raw).ok())
        .filter(|f| {
            receipt_ready(
                input_matches,
                owns && bound
                    && f.run == j.run
                    && (j.phase != "review" || !f.fault.is_empty() || f.thread == j.reviewer),
                started.as_deref(),
                canonical.as_bytes(),
                started.as_deref() == Some(b"sealed"),
            ) && complete(f)
        })
        .filter(|f| {
            let Some(req) = &req else { return false };
            let exhaustion = deepseek::read_exhaustion(&dir, req);
            if exhaustion.is_some() || f.fault == deepseek::ACCOUNT_EXHAUSTED {
                let Some(exhaustion) = exhaustion.filter(|proof| proof.matches_result(f)) else {
                    return false;
                };
                facts["provider"] = json!({"model":deepseek::MODEL,"provider":"deepseek-account",
                    "account_exhaustion":exhaustion});
                facts["reconnected"] = json!(
                    read(&dir.join("reconnected"), 64)
                        .is_some_and(|v| v == digest(f.fault.as_bytes()).as_bytes())
                );
                return true;
            }
            if req.maker.is_some()
                && !f.fault.is_empty()
                && let Some(note) = deepseek::diagnostic(&dir, req, Some(f))
            {
                facts["provider"] = json!({"maker_fault":note});
            }
            if req.maker.is_none() || !f.fault.is_empty() {
                return true;
            }
            let Some(usage) = deepseek::usage(&dir, req, f) else {
                return false;
            };
            facts["provider"] = usage;
            facts["reconnected"] = json!(
                read(&dir.join("reconnected"), 64)
                    .is_some_and(|v| v == digest(f.text.as_bytes()).as_bytes())
            );
            true
        });
    // Diagnostics only annotate an already-bound observation. They are never an outbox.
    if !present
        && marker.is_some()
        && let Some(req) = &req
        && req.maker.is_some()
        && let Some(note) = deepseek::diagnostic(&dir, req, None)
    {
        facts["maker_fault"] = note;
    }
    let can_seal = owns
        && launch.is_none()
        && !present
        && root_ok
        && (absent(&dir.join("started")) || started.as_deref() == Some(b"sealed"))
        && (input_matches || ((readable || absent(&dir)) && absent(&input)));
    let first_arrival = owns
        && present
        && event("uncertain").is_some_and(|v| v["present"] == false)
        && event("quarantined").is_none();
    Ok(Observation {
        file,
        marker,
        can_seal,
        first_arrival,
        facts,
    })
}

fn complete(f: &ResultFile) -> bool {
    if !f.fault.is_empty() {
        // Workers clear the payload on failure, even after a partial response.
        return f.text.is_empty();
    }
    !f.text.trim().is_empty()
        && f.text.len() <= 32000
        && codex::canonical_session(&f.thread).is_some()
}

fn quarantine(tx: &mut dyn Tx, s: &mut Office, idx: usize, facts: Value) -> E<()> {
    let mut j = s.items[idx].clone();
    operation(tx, &j, "quarantined", facts)?;
    tx.put("schedule", &key(&j), b"[0,0]".to_vec())?;
    j.error = "迟到回件或原操作凭据不符。保留原件，需人工核查".into();
    persist(s, idx, j, "停止自动收取");
    s.put(tx)
}

pub(super) fn manual(
    home: &Path,
    tx: &mut dyn Tx,
    s: &mut Office,
    idx: usize,
    d: &Input,
) -> E<bool> {
    let mut seen = inspect(home, tx, s, &s.items[idx])?;
    if let Some(f) = seen.file {
        receive_classified(tx, idx, &f, case_label, Delivery::Manual(d), &seen.facts)?;
        return Ok(true);
    }
    if !seen.first_arrival {
        return Err(Error::Pending);
    }
    // A coordinator can see a bad first arrival before the next scheduler poll.
    // Retain its raw digest, without recording a successful Web command.
    seen.facts["actor"] = json!(1);
    seen.facts["request"] = json!(d.request);
    seen.facts["reason_sha256"] = json!(digest(d.reason.as_bytes()));
    quarantine(tx, s, idx, seen.facts)?;
    Ok(false)
}

// The marker identifies the wrapper, whose direct child runs the paid adapter.
// An inaccessible process table, PID reuse or a surviving child fails closed.
#[cfg(windows)]
fn exited(pid: u32) -> bool {
    let Some(root) = std::env::var_os("SystemRoot") else {
        return false;
    };
    let mut cmd =
        Command::new(Path::new(&root).join(r"System32\WindowsPowerShell\v1.0\powershell.exe"));
    hidden(&mut cmd);
    cmd.args(["-NoLogo","-NonInteractive","-NoProfile","-Command"])
        .arg(format!("$ErrorActionPreference='Stop'; $p=@(Get-CimInstance -ClassName Win32_Process -Filter 'ProcessId={pid} OR ParentProcessId={pid}' -OperationTimeoutSec 5); if ($p.Count -eq 0) {{'absent'}}"))
        .stdin(std::process::Stdio::null())
        .output().is_ok_and(|o|o.status.success() && o.stderr.is_empty() && o.stdout.trim_ascii()==b"absent")
}

#[cfg(not(windows))]
fn exited(pid: u32) -> bool {
    // The production Harness is Windows-only. Other platforms can only run the Pilot.
    cfg!(target_os = "linux")
        && Path::new("/proc/self/status").is_file()
        && absent(&Path::new("/proc").join(pid.to_string()))
}

fn no_delivery(dir: &Path) -> bool {
    regular_root(dir).is_ok()
        && [
            "result.json",
            "handoff.json",
            "reconnected",
            deepseek::EXHAUSTION_OUTBOX,
        ]
        .iter()
        .all(|file| absent(&dir.join(file)))
}

// The scheduler polls every 500 ms. Do not spawn process-table probes at that rate
// on a machine with an unavailable CIM service. The detach check remains independent.
pub(super) fn probe_exit(pid: u32) -> bool {
    use std::{sync::Mutex, time::Instant};
    static LAST: Mutex<Option<(u32, Instant)>> = Mutex::new(None);
    let Ok(mut last) = LAST.lock() else {
        return false;
    };
    if last.is_some_and(|(id, at)| id == pid && at.elapsed().as_secs() < 15) {
        return false;
    }
    *last = Some((pid, Instant::now()));
    drop(last);
    exited(pid)
}

// This can only advance the start of observation. Keep the process check outside
// the writer transaction and re-read the original evidence before waking reconcile.
pub(super) fn terminated_maker(
    home: &Path,
    db: &SqliteLedger,
    epoch: &str,
    j: &Job,
    probe: impl FnOnce(u32) -> bool,
) -> bool {
    let base = home.join("runs");
    let dir = base.join(j.run.to_string());
    if j.state != "running"
        || j.phase != "work"
        || j.attempt != 1
        || !j.candidate.is_empty()
        || !j.maker.as_ref().is_some_and(|t| t.valid(j.id, j.run))
        || regular_root(&base).is_err()
        || regular_root(&dir).is_err()
    {
        return false;
    }
    let Ok(req) = make_request(j) else {
        return false;
    };
    let Some(hash) = deepseek::terminal_stream(&dir, &req) else {
        return false;
    };
    let check = || {
        if !no_delivery(&dir) {
            return None;
        }
        db.transact(|tx| {
            let s = Office::get(tx)?;
            if !s.native.same_epoch(epoch)
                || s.native.pending() != Some(j.run)
                || !s.items.contains(j)
                || !s.issue.is_empty()
            {
                return Ok(None);
            }
            let seen = inspect(home, tx, &s, j)?;
            Ok(seen.marker.filter(|_| {
                seen.facts["legacy"] == false
                    && seen.facts["present"] == false
                    && seen.facts["maker_fault"]["diagnostic_sha256"] == hash
                    && no_delivery(&dir)
            }))
        })
        .ok()
        .flatten()
    };
    check().is_some_and(|pid| probe(pid) && check() == Some(pid))
}

// Release the local execution fence, never the paid reservation. No receipt is synthesized.
// The deadline is read from the original schedule even after a cold epoch change.
pub(super) fn detach(home: &Path, tx: &mut dyn Tx, s: &mut Office, d: &Input) -> E<()> {
    let idx = s
        .items
        .iter()
        .position(|j| j.id == d.id && j.attempt == d.attempt && j.run == d.run)
        .ok_or(Error::StaleVersion)?;
    let mut j = s.items[idx].clone();
    let dir = home.join("runs").join(j.run.to_string());
    if j.state != "uncertain"
        || j.phase != "work"
        || j.attempt != 1
        || !j.candidate.is_empty()
        || !j.maker.as_ref().is_some_and(|t| t.valid(j.id, j.run))
        || s.native.pending() != Some(j.run)
        || !s.issue.is_empty()
        || regular_root(&home.join("runs")).is_err()
        || !no_delivery(&dir)
    {
        return Err(Error::Pending);
    }
    let raw = tx
        .get("schedule", &key(&j))?
        .ok_or(Error::MissingEvidence)?;
    let (until, pid): (u64, u32) = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
    if pid == 0 || until == 0 || now() < until {
        return Err(Error::Pending);
    }
    let ops = command_center::recovery_operations(tx)?;
    let rows: Vec<_> = ops.iter().filter(|o| o["run"] == j.run).collect();
    let [r, l, u] = rows.as_slice() else {
        return Err(Error::MissingEvidence);
    };
    if r["event"] != "reserved"
        || l["event"] != "launched"
        || u["event"] != "uncertain"
        || !r["permit"].is_u64()
        || r["permit"] != l["permit"]
        || r["permit"] != u["permit"]
        || r["facts"]["executor"] != "deepseek-harness"
        || u["facts"]["present"] != false
        || u["facts"]["owns_ticket"] != true
        || u["facts"]["same_epoch"] != true
        || !exited(pid)
        || !no_delivery(&dir)
    {
        return Err(Error::MissingEvidence);
    }
    let seen = inspect(home, tx, s, &j)?;
    let mut facts = seen.facts;
    if seen.marker != Some(pid)
        || seen.file.is_some()
        || facts["present"] != false
        || facts["legacy"] != false
        || !no_delivery(&dir)
        || ["epoch", "input_sha256", "started_sha256", "fence"]
            .iter()
            .any(|k| facts[*k] != u["facts"][*k])
    {
        return Err(Error::MissingEvidence);
    }
    facts["actor"] = json!(1);
    facts["request"] = json!(d.request);
    facts["reason_sha256"] = json!(digest(d.reason.as_bytes()));
    facts["process_exited"] = json!(true);
    facts["observed_until"] = json!(until);
    facts["provider"] =
        json!({"model":deepseek::MODEL,"provider":"deepseek-account","charge":"pending"});
    seat::release(tx, s, j.run, false)?;
    super::super::resource_center::release(tx, &j, "cost_pending")?;
    s.native.retire_charge(j.run, j.group)?;
    operation(tx, &j, "cost_pending", facts)?;
    tx.put("office", "cost_pending_v1", b"1".to_vec())?;
    block(
        &mut j,
        "执行席已释放，原费用待核，禁止重发付费操作。仅可另核 Codex 接续",
    );
    persist(
        s,
        idx,
        j,
        &format!("操作 {} · 执行终止，保留费用待核", d.run),
    );
    Ok(())
}

fn valid(j: &Job, f: &ResultFile) -> bool {
    if !f.fault.is_empty() {
        return false;
    }
    match j.phase.as_str() {
        "work" => parse_reply(&f.text).is_ok(),
        "check" => f.text == "CLEAN",
        "review" if f.thread == j.reviewer && j.binding.is_some() => match parse_reply(&f.text) {
            Ok(Some(_)) => true,
            Ok(None) => f.text.split_once('\n').is_some_and(|(v, n)| {
                matches!(v.trim(), "PASS" | "RETURN") && !n.trim().is_empty()
            }),
            Err(_) => false,
        },
        _ => false,
    }
}

fn watch(tx: &dyn Tx, s: &Office, j: &Job, epoch: &str) -> E<Option<(u64, u32)>> {
    if j.state != "uncertain" || s.native.stale(epoch) || !seat::owns(tx, s, j.run)? {
        return Ok(None);
    }
    let Some(raw) = tx.get("schedule", &key(j))? else {
        return Ok(None);
    };
    let entry: (u64, u32) = serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
    Ok((now() < entry.0).then_some(entry))
}

pub(in crate::bootstrap) fn watch_until(db: &SqliteLedger, epoch: &str) -> R<Option<u64>> {
    db.transact(|tx| {
        let s = Office::get(tx)?;
        let Some(j) = s.items.iter().find(|j| j.state == "uncertain") else {
            return Ok(None);
        };
        Ok(watch(tx, &s, j, epoch)?.map(|e| e.0))
    })
    .map_err(err)
}

pub(super) fn collect(home: &Path, db: &SqliteLedger, idx: usize, epoch: &str) -> R<()> {
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        let j = s.items[idx].clone();
        let Some((_, pid)) = watch(tx, &s, &j, epoch)? else {
            return Ok(());
        };
        let seen = inspect(home, tx, &s, &j)?;
        let matched = seen.marker == Some(pid);
        if matched && seen.facts["present"] == false {
            return Ok(());
        }
        if let Some(f) = seen.file
            && matched
            && (valid(&j, &f) || seen.facts["provider"]["account_exhaustion"].is_object())
            && recovery_action(
                !s.native.stale(epoch),
                seat::owns(tx, &s, j.run)?,
                "late_verified",
                false,
            ) == "collect"
        {
            s.log(format!("#{} · 原操作 {} 迟到回件核对通过", j.id, j.run));
            s.put(tx)?;
            return receive_classified(tx, idx, &f, case_label, Delivery::Late, &seen.facts);
        }
        // A subsequent replacement is never auto-consumed.
        quarantine(tx, &mut s, idx, seen.facts)
    })
    .map_err(err)
}

// The two create_new calls (worker and seal) are mutually exclusive. Never infer absence from a timeout.
pub(super) fn reconcile(
    home: &Path,
    db: &SqliteLedger,
    idx: usize,
    epoch: &str,
    j: &Job,
    present: bool,
) -> R<Option<Request>> {
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        if &s.items[idx] != j {
            return Err(Error::StaleVersion);
        }
        let same = !s.native.stale(epoch);
        let seen = inspect(home, tx, &s, j)?;
        let mut facts = seen.facts;
        let owns = facts["owns_ticket"] == true;
        facts["same_epoch"] = json!(same);
        if same && let Some(file) = seen.file {
            receive_classified(tx, idx, &file, case_label, Delivery::OnTime, &facts)?;
            return Ok(None);
        }
        // If a result disappeared since the outer check, do not seal or watch for
        // another file under that number.
        let present = present || facts["present"] == true;
        facts["present"] = json!(present);
        let mut old = j.clone();
        if !present
            && seen.can_seal
            && codex::seal_unstarted(home, j.run).map_err(|_| Error::InvalidData)?
            && absent(&result_path(home, j))
        {
            let mut grant = s.native.clone();
            let allowed = !s.paused
                && !j.plan.held
                && !j.plan.cancelled
                && grant.retry_sealed(j.run, epoch, j.group)
                && super::super::resource_center::can_replace(tx, &s, idx, &grant, epoch)?;
            let retry = recovery_action(same, owns, "sealed_unstarted", allowed) == "retry_once"
                && command_center::before_dispatch(tx, epoch)?;
            facts["retry"] = json!(retry);
            facts["started_sha256"] = json!(digest(b"sealed"));
            operation(tx, j, "sealed", facts)?;
            if retry {
                seat::release(tx, &s, j.run, false)?;
                super::super::resource_center::release(tx, j, "sealed")?;
                s.native = grant;
                old.state = "queued".into();
                old.owner = "等待重新核权".into();
                old.error.clear();
                let event = format!("原操作 {} 封存未启动 · 消耗一次恢复许可", j.run);
                persist(&mut s, idx, old, &event);
                s.put(tx)?;
                // No observable queued state between retirement and the replacement reservation.
                let new = dispatch_checked(tx, idx, Some(epoch))?;
                operation(tx, j, "replacement", json!({"replacement":new.run}))?;
                let record = json!({"id":j.id, "attempt":j.attempt, "group":j.group, "run":j.run,
                     "replacement":new.run, "time":now(), "phase":j.phase});
                tx.put(
                    "schedule",
                    &format!("sealed-retry-{}", j.run),
                    serde_json::to_vec(&record).map_err(|_| Error::InvalidData)?,
                )?;
                return Ok(Some(new));
            }
            let failed = ResultFile {
                meter: None,
                run: j.run,
                thread: String::new(),
                text: String::new(),
                fault: format!(
                    "原操作 {} 已封存未启动，原进程不能再启动。请核查后重试",
                    j.run
                ),
            };
            receive_classified(tx, idx, &failed, case_label, Delivery::Sealed, &Value::Null)?;
            return Ok(None);
        }
        if !present
            && let Some(pid) = seen.marker
            && recovery_action(same, owns, "missing", false) == "observe"
        {
            let drill = Config::load(home)
                .is_ok_and(|cfg| deepseek::missing_drill(home, &cfg, j.maker.as_ref()));
            let entry = (now().saturating_add(if drill { 5 } else { 120 }), pid);
            tx.put(
                "schedule",
                &key(j),
                serde_json::to_vec(&entry).map_err(|_| Error::InvalidData)?,
            )?;
        }
        old.state = "uncertain".into();
        old.error = if !same && present {
            "上代回件已隔离，须核实原操作后收取"
        } else {
            "操作回件缺失或损坏。只核对原操作，不自动补发"
        }
        .into();
        old.owner = "指挥者 · 核对".into();
        operation(tx, j, "uncertain", facts)?;
        persist(&mut s, idx, old, "超时待核");
        s.put(tx)?;
        Ok(None)
    })
    .map_err(err)
}
