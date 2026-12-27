//! Project-wide sightings survive retries, returns and cold opens. Keep the raw
//! identifier only in the original receipt/card, never in the public audit.
use super::*;

const KEY: &str = "review_sessions";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sighting {
    job: u64,
    attempt: u64,
    run: u64,
    session: String,
    admitted: bool,
}

pub(super) fn fingerprint(thread: &str) -> Option<String> {
    codex::canonical_session(thread).map(|s| format!("{:x}", Sha256::digest(s.as_bytes())))
}

pub(super) fn reviewer_id(run: u64) -> E<u64> {
    run.checked_add(1000).ok_or(Error::SequenceExhausted)
}

fn load(tx: &dyn Tx) -> E<Vec<Sighting>> {
    tx.get("office", KEY)?
        .map(|raw| serde_json::from_slice(&raw).map_err(|_| Error::InvalidData))
        .transpose()
        .map(Option::unwrap_or_default)
}

// Old signed cards predate the session register. Preserve them and exclude
// their authors and reviewers, including those from superseded revisions.
fn independent(s: &Office, j: &Job, thread: &str) -> bool {
    if codex::canonical_session(&j.author).is_none() {
        return false;
    }
    for p in &s.items {
        let current = p.id == j.id;
        if p.author.eq_ignore_ascii_case(thread)
            || (!(current && p.phase == "review") && p.reviewer.eq_ignore_ascii_case(thread))
        {
            return false;
        }
        for prior in &p.prior {
            for field in ["author", "reviewer"] {
                let id = prior[field].as_str().unwrap_or_default();
                if id.eq_ignore_ascii_case(thread)
                    || (current && codex::canonical_session(id).is_none())
                {
                    return false;
                }
            }
        }
    }
    true
}

// An old negative self-check may have only a payload digest. It proves
// neither who was rejected nor that the next identity is new on that job.
fn unaccounted(op: &Value, j: &Job) -> bool {
    op["event"] == "receipt"
        && op["phase"] == "check"
        && op["job"] == j.id
        && op["facts"]["transport_ok"] == true
        && op["facts"]["valid"] != true
        && !op["facts"]["session_sha256"].is_string()
}

pub(super) fn record(
    tx: &mut dyn Tx,
    s: &Office,
    j: &Job,
    f: &ResultFile,
    session: Option<&str>,
) -> E<bool> {
    let Some(session) = session else {
        return Ok(false);
    };
    let mut seen = load(tx)?;
    let admitted = j.phase == "check"
        && f.fault.is_empty()
        && f.text == "CLEAN"
        && independent(s, j, &f.thread)
        && !seen.iter().any(|v| v.session == session)
        && !command_center::recovery_operations(tx)?.iter().any(|op| {
            unaccounted(op, j)
                || op["event"] == "receipt" && op["facts"]["session_sha256"] == session
        });
    seen.push(Sighting {
        job: j.id,
        attempt: j.attempt,
        run: j.run,
        session: session.to_owned(),
        admitted,
    });
    tx.put(
        "office",
        KEY,
        serde_json::to_vec(&seen).map_err(|_| Error::InvalidData)?,
    )?;
    Ok(admitted)
}

// Called after S3 has checked the immutable candidate and branch, before any
// charge. A card alone cannot bind a different CLI identity to a clean branch.
pub(super) fn authorize(tx: &dyn Tx, s: &Office, j: &Job) -> E<()> {
    if j.phase == "check" {
        return Ok(());
    }
    let b = j.binding.ok_or(Error::MissingEvidence)?;
    let session = fingerprint(&j.reviewer).ok_or(Error::InvalidData)?;
    let seen = load(tx)?;
    let mut matches = seen.iter().filter(|v| v.session == session);
    let check = matches.next().ok_or(Error::MissingEvidence)?;
    if matches.next().is_some()
        || !check.admitted
        || check.job != j.id
        || check.attempt != j.attempt
        || check.run > j.run
        || reviewer_id(check.run)? != b.reviewer.0
        || b.context.0 != b.reviewer.0
        || !independent(s, j, &j.reviewer)
    {
        return Err(Error::StaleVersion);
    }
    let ops = command_center::recovery_operations(tx)?;
    // A receipt (including an execution failure without a thread) is not a
    // sealed, unstarted operation. It must never authorize another disclosure.
    if ops.iter().any(|op| {
        unaccounted(op, j)
            || (op["event"] == "receipt"
                && op["phase"] == "review"
                && op["job"] == j.id
                && op["attempt"] == j.attempt)
    }) || !ops.iter().any(|op| {
        op["event"] == "receipt"
            && op["phase"] == "check"
            && op["job"] == j.id
            && op["attempt"] == j.attempt
            && op["run"] == check.run
            && op["facts"]["valid"] == true
            && op["facts"]["session_sha256"] == session
            && op["facts"]["binding"] == json!(b)
    }) {
        return Err(Error::MissingEvidence);
    }
    Ok(())
}

// Keep an unprovable legacy binding on its own card. Returning an error from
// the automatic pump would continuously retry that card ahead of other work.
pub(super) fn hold_unproven(tx: &mut dyn Tx, idx: usize, j: &Job) -> E<bool> {
    let mut s = Office::get(tx)?;
    if s.items.get(idx) != Some(j) {
        return Err(Error::StaleVersion);
    }
    match authorize(tx, &s, j) {
        Ok(()) => Ok(false),
        Err(Error::MissingEvidence | Error::InvalidData | Error::StaleVersion) => {
            let mut held = j.clone();
            block(
                &mut held,
                "独验身份或原自检依据不符，保留原绑定，未发送材料",
            );
            persist(&mut s, idx, held, "独验身份待核");
            s.put(tx)?;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}
