use super::*;

fn required(tx: &dyn Tx, j: &Job) -> bool {
    j.proposal.is_some() || (j.workflow.is_some() && !matches!(workflow::dynamic(tx, j), Ok(None)))
}

fn inspect(tx: &dyn Tx, j: &Job, checks: &[String]) -> R<String> {
    let ops = command_center::recovery_operations(tx).map_err(err)?;
    let rows = ops
        .iter()
        .filter(|r| r["job"] == j.id && r["group"] == j.group && r["attempt"] == j.attempt)
        .collect::<Vec<_>>();
    let mut proofs = vec![];
    for phase in ["work", "check", "review"] {
        let receipt = rows
            .iter()
            .rev()
            .find(|r| r["event"] == "receipt" && r["phase"] == phase && r["facts"]["valid"] == true)
            .ok_or(INVALID)?;
        let run = receipt["run"].as_u64().ok_or(INVALID)?;
        let reserved = rows
            .iter()
            .find(|r| r["event"] == "reserved" && r["phase"] == phase && r["run"] == run)
            .ok_or(INVALID)?;
        for check in checks {
            let valid = match check.as_str() {
                "identity" => {
                    let id = if phase == "work" {
                        &j.author
                    } else {
                        &j.reviewer
                    };
                    let session = codex::canonical_session(id).ok_or(INVALID)?;
                    !j.author.eq_ignore_ascii_case(&j.reviewer)
                        && receipt["facts"]["session_sha256"] == digest(session.as_bytes())
                        && (phase == "work" || receipt["facts"]["binding"] == json!(j.binding))
                }
                "approval" => {
                    reserved["facts"]["workflow"] == receipt["facts"]["workflow"]
                        && reserved["facts"]["workflow"]["instance"]
                            == j.workflow.as_ref().ok_or(INVALID)?.instance
                        && reserved["facts"]["workflow"]["approval"]
                            .as_u64()
                            .is_some_and(|n| n > 0)
                }
                "receipt" => {
                    rows.iter()
                        .any(|r| r["run"] == run && r["phase"] == phase && r["event"] == "launched")
                        && receipt["facts"]["transport_ok"] == true
                        && receipt["facts"]["input_sha256"] == reserved["facts"]["input_sha256"]
                        && receipt["facts"]["fence"] == reserved["facts"]["fence"]
                        && receipt["facts"]["result_sha256"]
                            .as_str()
                            .is_some_and(|h| hex(h, 64))
                }
                _ => false,
            };
            if !valid {
                return Err(INVALID.into());
            }
        }
        proofs.push(hash((phase, reserved, receipt))?);
    }
    hash((checks, proofs))
}

fn observation(tx: &dyn Tx, j: &Job, p: &Plan, id: u64) -> R<Value> {
    let evidence = inspect(tx, j, &p.checks)?;
    Ok(
        json!({"ticket":id,"job":j.id,"run":j.run,"attempt":j.attempt,"validation":j.validation,
        "plan":p.digest,"checks":p.checks,"evidence":evidence}),
    )
}

pub(in crate::bootstrap::validation) fn check(
    tx: &dyn Tx,
    s: &Office,
    j: &Job,
    t: Option<&Trust>,
    ticket: Option<u64>,
) -> R<()> {
    if !required(tx, j) {
        return Ok(());
    }
    let book = Book::load(tx).map_err(err)?;
    let p = book.latest(j.id).ok_or(INVALID)?;
    p.verify(tx, s, j, t)?;
    if let Some(id) = ticket {
        let expected = observation(tx, j, p, id)?;
        let mut rows = p.observations.iter().filter(|r| r["ticket"] == id);
        let mut seen = rows.next().cloned().ok_or(INVALID)?;
        if let Some(o) = seen.as_object_mut() {
            o.remove("at");
        }
        if rows.next().is_some() || seen != expected {
            return Err(INVALID.into());
        }
    }
    Ok(())
}

pub(in crate::bootstrap::validation) fn observe(
    tx: &mut dyn Tx,
    s: &Office,
    j: &Job,
    t: &Trust,
    id: u64,
) -> Result<bool, Error> {
    if !required(tx, j) {
        return Ok(true);
    }
    let mut book = Book::load(tx)?;
    let Some(p) = book.plans.iter_mut().rev().find(|p| p.job == j.id) else {
        return Ok(false);
    };
    if p.verify(tx, s, j, Some(t)).is_err() || p.observations.iter().any(|r| r["ticket"] == id) {
        return Ok(false);
    }
    let Ok(mut row) = observation(tx, j, p, id) else {
        return Ok(false);
    };
    row["at"] = json!(now());
    p.observations.push(row);
    book.save(tx)?;
    Ok(true)
}

// Queue projection and final synchronous reservation share this read-only gate.
// A failed source check stops only the affected job, never the whole project.
pub(in crate::bootstrap) fn admission(tx: &dyn Tx, s: &Office, j: &Job) -> bool {
    if !required(tx, j) {
        return true;
    }
    if check(tx, s, j, None, None).is_err() {
        return false;
    }
    let Ok(store) = Store::load(tx) else {
        return false;
    };
    let Some(a) = store.latest(j.id) else {
        return false;
    };
    let attempt = if j.phase == "work" && j.state == "queued" {
        j.attempt.saturating_add(1)
    } else {
        j.attempt
    };
    j.validation == Some(a.approval)
        && a.group == j.group
        && a.attempt == attempt
        && a.live(now())
        && scope(j).as_ref() == Ok(&a.scope)
        && a.run.is_none_or(|run| run == j.run)
}
