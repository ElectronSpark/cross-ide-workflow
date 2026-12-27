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

// Only an original, matching request with an actual process marker qualifies for a short watch.
fn marker(home: &Path, j: &Job) -> Option<u32> {
    let base = home.join("runs");
    let dir = base.join(j.run.to_string());
    regular_root(&base).ok()?;
    regular_root(&dir).ok()?;
    let expected = serde_json::to_vec(&make_request(j).ok()?).ok()?;
    if codex::read_regular(&dir.join("input.json"), expected.len() as u64)? != expected {
        return None;
    }
    let bytes = codex::read_regular(&dir.join("started"), 32)?;
    std::str::from_utf8(&bytes)
        .ok()?
        .trim()
        .parse()
        .ok()
        .filter(|n| *n > 0)
}

pub(super) fn receipt(home: &Path, j: &Job) -> Option<ResultFile> {
    regular_root(&home.join("runs")).ok()?;
    let path = result_path(home, j);
    regular_root(path.parent()?).ok()?;
    let f: ResultFile = serde_json::from_slice(&codex::read_regular(&path, 262144)?).ok()?;
    (f.run == j.run && complete(&f)).then_some(f)
}

fn complete(f: &ResultFile) -> bool {
    if !f.fault.is_empty() {
        // Workers clear the payload on failure, even after a partial response.
        return f.text.is_empty();
    }
    !f.text.trim().is_empty()
        && f.text.len() <= 32000
        && f.thread.len() == 36
        && f.thread.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

pub(super) fn on_time(home: &Path, j: &Job) -> Option<ResultFile> {
    marker(home, j)?;
    receipt(home, j)
}

fn valid(j: &Job, f: &ResultFile) -> bool {
    if !f.fault.is_empty() {
        return false;
    }
    match j.phase.as_str() {
        "work" => true,
        "check" => f.text == "CLEAN",
        "review" => {
            f.thread == j.reviewer
                && j.binding.is_some()
                && f.text.split_once('\n').is_some_and(|(v, n)| {
                    matches!(v.trim(), "PASS" | "RETURN") && !n.trim().is_empty()
                })
        }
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
        let mut j = s.items[idx].clone();
        let Some((_, pid)) = watch(tx, &s, &j, epoch)? else {
            return Ok(());
        };
        let file = receipt(home, &j);
        let matched = marker(home, &j) == Some(pid);
        if matched
            && file.is_none()
            && fs::symlink_metadata(result_path(home, &j))
                .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
        {
            return Ok(());
        }
        if let Some(f) = file
            && matched
            && valid(&j, &f)
            && recovery_action(
                !s.native.stale(epoch),
                seat::owns(tx, &s, j.run)?,
                "late_verified",
                false,
            ) == "collect"
        {
            s.log(format!("#{} · 原操作 {} 迟到回件核对通过", j.id, j.run));
            s.put(tx)?;
            return receive_classified(tx, idx, &f, case_label, Delivery::Late);
        }
        // A subsequent replacement is never auto-consumed.
        tx.put("schedule", &key(&j), b"[0,0]".to_vec())?;
        j.error = "迟到回件或原操作凭据不符。保留原件，需人工核查".into();
        persist(&mut s, idx, j, "停止自动收取");
        s.put(tx)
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
    let sealed = !present
        && codex::seal_unstarted(home, j.run)?
        && !result_path(home, j).try_exists().map_err(err)?;
    let pid = if !present && !sealed {
        marker(home, j)
    } else {
        None
    };
    db.transact(|tx| {
        let mut s = Office::get(tx)?;
        if &s.items[idx] != j {
            return Err(Error::StaleVersion);
        }
        let same = !s.native.stale(epoch);
        let owns = seat::owns(tx, &s, j.run)?;
        let mut old = j.clone();
        if sealed {
            let mut grant = s.native.clone();
            let allowed = !s.paused
                && !j.plan.held
                && !j.plan.cancelled
                && grant.retry_sealed(j.run, epoch, j.group)
                && super::super::resource_center::can_replace(tx, &s, idx, &grant, epoch)?;
            let retry = recovery_action(same, owns, "sealed_unstarted", allowed) == "retry_once";
            operation(
                tx,
                j,
                "sealed",
                json!({"same_epoch":same, "owns_ticket":owns, "retry":retry}),
            )?;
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
                run: j.run,
                thread: String::new(),
                text: String::new(),
                fault: format!(
                    "原操作 {} 已封存未启动，原进程不能再启动。请核查后重试",
                    j.run
                ),
            };
            receive_classified(tx, idx, &failed, case_label, Delivery::Sealed)?;
            return Ok(None);
        }
        if let Some(pid) = pid
            && recovery_action(same, owns, "missing", false) == "observe"
        {
            let entry = (now().saturating_add(120), pid);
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
        operation(
            tx,
            j,
            "uncertain",
            json!({
                "same_epoch":same, "owns_ticket":owns, "present":present, "marker":pid.is_some()
            }),
        )?;
        persist(&mut s, idx, old, "超时待核");
        s.put(tx)?;
        Ok(None)
    })
    .map_err(err)
}
