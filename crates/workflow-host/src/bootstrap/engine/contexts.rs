//! S3 manages a single plan. Keep each new goal's plan, item scans and integration
//! together while using the same transaction, event sequence and command ledger.
use super::*;
use std::collections::BTreeSet;
use workflow_application::Row;
use workflow_application::domain::work::{Item, Stage};

const PREFIX: &str = "office-group/";

pub(super) struct Group<'a>(RefCell<View<'a>>);

struct View<'a> {
    tx: &'a mut dyn Tx,
    prefix: Option<String>,
}

impl Ledger for Group<'_> {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> E<T>) -> E<T> {
        op(&mut *self.0.borrow_mut())
    }
}

pub(super) fn for_job<'a>(tx: &'a mut dyn Tx, s: &Office, id: u64) -> E<App<'a>> {
    let job = s
        .items
        .iter()
        .find(|j| j.id == id)
        .ok_or(Error::UnknownTask)?;
    let group = job.group;
    let head = s
        .items
        .iter()
        .find(|j| j.id == group && j.group == group)
        .ok_or(Error::InvalidData)?;
    // The first lease commits the plan and head task atomically. A child may
    // already have a derived S3 task even while its own Web task is still zero.
    let prefix = format!("{PREFIX}{group}/");
    let private = tx.get(&format!("{prefix}flow"), "plan")?.is_some();
    let prefix = if head.task == 0 {
        if private || job.id != group || group == 0 {
            return Err(Error::InvalidData);
        }
        Some(prefix)
    } else {
        // An already-started legacy group stays on the original plan. Never
        // recreate a missing private plan over a previously assigned task.
        let key = format!("{:020}", head.task);
        let bucket = if private {
            format!("{prefix}items")
        } else {
            "items".into()
        };
        if tx.get(&bucket, &key)?.is_none() {
            return Err(Error::InvalidData);
        }
        private.then_some(prefix)
    };
    Ok(Service::new(Group(RefCell::new(View { tx, prefix }))))
}

fn object(tx: &dyn Tx, digest: [u8; 32]) -> E<Vec<u8>> {
    use std::fmt::Write;
    let mut key = String::with_capacity(64);
    for byte in digest {
        write!(key, "{byte:02x}").unwrap();
    }
    let raw = tx.get("objects", &key)?.ok_or(Error::MissingEvidence)?;
    if Sha256::digest(&raw)[..] != digest {
        return Err(Error::InvalidData);
    }
    Ok(raw)
}

// The operation on the Web card changes after preflight and on sealed retries.
// Use the original, immutable candidate envelope, never reseal the card's text.
fn frozen_candidate(tx: &dyn Tx, j: &Job, digest: [u8; 32]) -> E<()> {
    let raw = object(tx, digest)?;
    let (header, text) = std::str::from_utf8(&raw)
        .ok()
        .and_then(|v| v.split_once('\n'))
        .ok_or(Error::InvalidData)?;
    let run = header
        .strip_prefix(&format!("office/{}/", j.id))
        .and_then(|v| v.strip_suffix("/candidate"))
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or(Error::InvalidData)?;
    if run == 0 || run > j.run || text != j.candidate || text.trim().is_empty() {
        return Err(Error::StaleVersion);
    }
    Ok(())
}

pub(super) fn validate_work(tx: &mut dyn Tx, s: &Office, j: &Job) -> E<()> {
    if j.state != "queued"
        || j.task == 0
        || j.run > s.serial
        || j.author.is_empty()
        || s.items.iter().find(|p| p.id == j.id) != Some(j)
    {
        return Err(Error::StaleVersion);
    }
    let app = for_job(tx, s, j.id)?;
    let plan = app.progress(ADMIN)?;
    let task = TaskId(j.task);
    if !plan.rows.iter().map(|r| r.scope).eq(s
        .items
        .iter()
        .filter(|p| p.group == j.group)
        .map(|p| p.id))
        || !plan
            .rows
            .iter()
            .any(|r| r.scope == j.id && r.task == Some(task) && r.wait == Waiting::Review)
    {
        return Err(Error::StaleVersion);
    }
    let project = app.inspect()?;
    let item = project.get(task).ok_or(Error::UnknownTask)?;
    let c = item.history().last().ok_or(Error::MissingEvidence)?;
    if c.author != WORKER.actor || c.revision != item.revision() {
        return Err(Error::StaleVersion);
    }
    match (j.phase.as_str(), j.binding) {
        ("check", None) if j.reviewer.is_empty() && c.reviews.is_empty() => {}
        ("review", Some(b)) if !j.reviewer.is_empty() && j.reviewer != j.author => {
            if b.task != task
                || b.revision != c.revision
                || b.digest != c.digest
                || b.seat != Seat::Blind
                || app.packet(judge(b.reviewer), Some(b.context), task, b.branch)? != b
            {
                return Err(Error::StaleVersion);
            }
        }
        _ => return Err(Error::StaleVersion),
    }
    frozen_candidate(tx, j, c.digest)
}

fn fact<T: serde::de::DeserializeOwned>(tx: &dyn Tx, bucket: &str, key: &str) -> E<T> {
    let raw = tx.get(bucket, key)?.ok_or(Error::MissingEvidence)?;
    serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)
}

// A Web retry can reuse the original active S3 ticket, or await a fresh claim
// after a return. The execution seat and native reservation are separate facts.
fn verify_stage(tx: &dyn Tx, j: &Job, item: &Item) -> E<()> {
    let stage = item.stage();
    match (j.state.as_str(), j.phase.as_str(), stage) {
        ("queued", "work", Stage::Ready) if j.task == 0 => return Ok(()),
        ("queued" | "returned", "work", Stage::Returned) if j.task != 0 => return Ok(()),
        ("running" | "blocked" | "uncertain" | "queued", "work", Stage::Active(actor))
            if actor == WORKER.actor
                && j.task != 0
                && item
                    .ticket()
                    .is_some_and(|t| t.owner == actor && t.task == item.task()) =>
        {
            return Ok(());
        }
        (
            "queued" | "reviewing" | "blocked" | "uncertain",
            "check" | "review",
            Stage::Reviewing,
        )
        | ("acceptance", "review", Stage::AwaitingAcceptance)
        | ("done", "review", Stage::Delivered) => {}
        _ => return Err(Error::StaleVersion),
    }
    let c = item.history().last().ok_or(Error::MissingEvidence)?;
    if j.task == 0 || c.author != WORKER.actor || c.revision != item.revision() {
        return Err(Error::StaleVersion);
    }
    frozen_candidate(tx, j, c.digest)?;
    if j.phase == "check" && j.binding.is_none() && c.reviews.is_empty() {
        return Ok(());
    }
    let b = j.binding.ok_or(Error::MissingEvidence)?;
    let review = c
        .reviews
        .iter()
        .find(|r| r.binding == b && r.closed.is_none());
    if j.phase != "review"
        || b.task != item.task()
        || b.revision != c.revision
        || b.digest != c.digest
        || b.seat != Seat::Blind
        || !review.is_some_and(|r| {
            if stage == Stage::Reviewing {
                r.open()
            } else {
                r.decision
                    .as_ref()
                    .is_some_and(|d| d.verdict == Verdict::Pass)
            }
        })
    {
        return Err(Error::StaleVersion);
    }
    Ok(())
}

fn verify_integration(tx: &dyn Tx, prefix: &str, last: &Job, basis: &[(TaskId, u64)]) -> E<()> {
    let rows = tx.scan(&format!("{prefix}integrated"), None, 2)?;
    if last.state != "done" && rows.is_empty() {
        return Ok(());
    }
    let [(key, raw)] = rows.as_slice() else {
        return Err(Error::MissingEvidence);
    };
    let (saved, digest): (Vec<(TaskId, u64)>, [u8; 32]) =
        serde_json::from_slice(raw).map_err(|_| Error::InvalidData)?;
    if last.state != "done"
        || key != "00000000000000000001"
        || saved != basis
        || object(tx, digest)?
            != format!("office/{}/{}/joint\n{basis:?}", last.id, last.run).as_bytes()
        || fact::<Value>(tx, "proof_use", &format!("{digest:02x?}"))?
            != json!([1, basis, "integration"])
    {
        return Err(Error::InvalidData);
    }
    Ok(())
}

// A single implementation job has its own host plan. Its joint object only
// proves the host's acceptance transaction, never a working-tree integration.
pub(in crate::bootstrap) fn delivery_joint(tx: &dyn Tx, job: &Job) -> E<bool> {
    if job.state != "done" || job.id != job.group || job.task == 0 {
        return Ok(false);
    }
    let prefix = format!("{PREFIX}{}/", job.group);
    let check = || {
        let key = format!("{:020}", job.task);
        let item: Item = fact(tx, &format!("{prefix}items"), &key)?;
        if item.task() != TaskId(job.task)
            || fact::<Value>(tx, "scope", &key)? != json!([1, job.id, item.task()])
        {
            return Err(Error::StaleVersion);
        }
        verify_stage(tx, job, &item)?;
        verify_integration(tx, &prefix, job, &[(item.task(), item.version())])
    };
    match check() {
        Ok(()) => Ok(true),
        Err(Error::InvalidData | Error::MissingEvidence | Error::StaleVersion) => Ok(false),
        Err(e) => Err(e),
    }
}

fn verify_private(tx: &mut dyn Tx, s: &Office, jobs: &[Job]) -> E<()> {
    let head = &jobs[0];
    let group = head.group;
    if head.id != group || head.task == 0 || jobs.iter().any(|j| j.id == 0) {
        return Err(Error::InvalidData);
    }
    let prefix = format!("{PREFIX}{group}/");
    let plan: Value = fact(tx, &format!("{prefix}flow"), "plan")?;
    let edit: Value = fact(tx, "goal_edits", &format!("{group:020}"))?;
    let goal = Goal {
        id: group,
        scopes: jobs.iter().map(office_scope).collect(),
    };
    if plan["goal"] != json!(goal)
        || edit["goal"] != plan["goal"]
        || edit["expected"] != 0
        || edit["caller"] != json!(ADMIN)
        || edit["answer"] != json!(Revision::Committed(1))
    {
        return Err(Error::StaleVersion);
    }
    // progress reads the scoped plan, supervision and delivery projections.
    // Never call advance, which derives tasks and consumes delivery events.
    let report = for_job(tx, s, head.id)?.progress(ADMIN)?;
    if report.version != 1 || report.rows.len() != jobs.len() {
        return Err(Error::InvalidData);
    }
    let items = format!("{prefix}items");
    let mut basis = Vec::new();
    let mut assignments = serde_json::Map::new();
    let mut ready = true;
    for (j, row) in jobs.iter().zip(report.rows) {
        if row.scope != j.id || (row.task.is_some() != ready) {
            return Err(Error::InvalidData);
        }
        if j.task == 0 && (j.phase != "work" || j.state != "queued" || j.run != 0 || j.attempt != 0)
        {
            return Err(Error::InvalidData);
        }
        let Some(task) = row.task else {
            if j.task != 0 {
                return Err(Error::UnknownTask);
            }
            continue;
        };
        let key = format!("{:020}", task.0);
        let item: Item = fact(tx, &items, &key)?;
        if task.0 == 0
            || (j.task != 0 && (j.task != task.0 || row.last_progress.is_none()))
            || item.task() != task
            || item.intake().source != format!("flow/{group}/1/{}/0", j.id)
            || item.intake().slot != "office"
            || tx.get("items", &key)?.is_some()
            || fact::<Value>(tx, "scope", &key)? != json!([1, j.id, task])
        {
            return Err(Error::StaleVersion);
        }
        verify_stage(tx, j, &item)?;
        let inputs = &basis[basis.len().saturating_sub(1)..];
        assignments.insert(
            j.id.to_string(),
            json!({
                "origin": task, "task": task, "inputs": inputs, "cancelled": false, "replace": false
            }),
        );
        basis.push((task, item.version()));
        ready = j.state == "done";
    }
    if plan["jobs"] != Value::Object(assignments)
        || tx.scan(&items, None, jobs.len() + 1)?.len() != basis.len()
        || report.complete != ready
    {
        return Err(Error::InvalidData);
    }
    verify_integration(tx, &prefix, &jobs[jobs.len() - 1], &basis)
}

pub(in crate::bootstrap) fn verify_groups(tx: &mut dyn Tx, s: &Office) -> E<()> {
    let mut private = BTreeSet::new();
    for name in tx.buckets()? {
        if let Some(tail) = name.strip_prefix(PREFIX) {
            let (id, bucket) = tail.split_once('/').ok_or(Error::InvalidData)?;
            let group = id.parse::<u64>().map_err(|_| Error::InvalidData)?;
            if group == 0
                || id != group.to_string()
                || !matches!(bucket, "flow" | "items" | "integrated")
            {
                return Err(Error::InvalidData);
            }
            private.insert(group);
        }
    }
    for jobs in s.items.chunk_by(|a, b| a.group == b.group) {
        let head = &jobs[0];
        if private.remove(&head.group) {
            verify_private(tx, s, jobs)?;
        } else if head.task != 0
            && tx.get("items", &format!("{:020}", head.task))?.is_none()
            && let Some(raw) = tx.get("goal_edits", &format!("{:020}", head.group))?
            && let Ok(edit) = serde_json::from_slice::<Value>(&raw)
            && edit["expected"] == 0
            && edit["goal"]["id"] == head.group
            && edit["answer"] == json!(Revision::Committed(1))
        {
            // A lost private namespace cannot become a legacy plan. Old signed
            // groups may have been superseded on the shared plan long ago.
            return Err(Error::MissingEvidence);
        }
    }
    if !private.is_empty() {
        return Err(Error::UnknownTask);
    }
    Ok(())
}

fn local_flow_key(key: &str) -> bool {
    matches!(key, "plan" | "supervision")
}

impl View<'_> {
    fn local(&self, bucket: &str, key: &str) -> Option<String> {
        let prefix = self.prefix.as_ref()?;
        match bucket {
            "items" | "integrated" => Some(format!("{prefix}{bucket}")),
            "flow" if local_flow_key(key) => Some(format!("{prefix}flow")),
            _ => None,
        }
    }
}

impl Tx for View<'_> {
    fn lineage(&self) -> [u8; 16] {
        self.tx.lineage()
    }

    fn revision(&self) -> u64 {
        self.tx.revision()
    }

    fn get(&self, bucket: &str, key: &str) -> E<Option<Vec<u8>>> {
        let local = self.local(bucket, key);
        self.tx.get(local.as_deref().unwrap_or(bucket), key)
    }

    fn put(&mut self, bucket: &str, key: &str, value: Vec<u8>) -> E<()> {
        let local = self.local(bucket, key);
        self.tx.put(local.as_deref().unwrap_or(bucket), key, value)
    }

    fn scan(&self, bucket: &str, after: Option<&str>, limit: usize) -> E<Vec<Row>> {
        if bucket == "flow"
            && let Some(prefix) = &self.prefix
        {
            // The automatic command counter and project policy remain global.
            let mut rows = self.tx.scan(bucket, after, usize::MAX)?;
            rows.retain(|(key, _)| !local_flow_key(key));
            rows.extend(self.tx.scan(&format!("{prefix}flow"), after, limit)?);
            rows.sort_unstable();
            rows.truncate(limit);
            return Ok(rows);
        }
        let local = self.local(bucket, "");
        self.tx
            .scan(local.as_deref().unwrap_or(bucket), after, limit)
    }

    fn buckets(&self) -> E<Vec<String>> {
        let mut names = std::collections::BTreeSet::new();
        for name in self.tx.buckets()? {
            if let Some(prefix) = &self.prefix
                && let Some(local) = name.strip_prefix(prefix.as_str())
            {
                names.insert(local.to_owned());
            } else if !name.starts_with(PREFIX) && self.local(&name, "").is_none() {
                names.insert(name);
            }
        }
        Ok(names.into_iter().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use workflow_store::MemoryLedger;

    #[test]
    fn startup_checks_private_group_and_joint_proof_without_mutation() -> E<()> {
        let db = MemoryLedger::default();
        db.transact(|tx| {
            let mut s = Office::default();
            for detail in ["A\n- first\n- second", "waiting"] {
                enqueue(
                    &mut s,
                    &Input {
                        title: "test".into(),
                        detail: detail.into(),
                        ..Input::default()
                    },
                )?;
            }
            verify_groups(tx, &s)?;
            s.native
                .apply(
                    &json!({"op":"codex_budget","version":0,"limit":6,
                        "until":now()+600,"evidence":"fixture"}),
                    "test",
                    now(),
                    &[1],
                )
                .unwrap();
            s.put(tx)
        })?;
        for idx in 0..2 {
            for (text, role) in [("draft", 1), ("CLEAN", 2), ("PASS\nok", 2)] {
                db.transact(|tx| {
                    let req = dispatch_checked(tx, idx, Some("test"))?;
                    let started = Office::get(tx)?;
                    verify_groups(tx, &started)?;
                    receive(
                        tx,
                        idx,
                        &ResultFile {
                            meter: None,
                            run: req.run,
                            text: text.into(),
                            thread: format!("00000000-0000-4000-8000-{role}{idx:011}"),
                            fault: String::new(),
                        },
                    )?;
                    let received = Office::get(tx)?;
                    verify_groups(tx, &received)
                })?;
            }
            db.transact(|tx| {
                let mut s = Office::get(tx)?;
                let j = &s.items[idx];
                let input = Input {
                    op: "accept".into(),
                    id: j.id,
                    attempt: j.attempt,
                    run: j.run,
                    ..Input::default()
                };
                user_action(&for_job(tx, &s, j.id)?, &mut s, &input)?;
                // After acceptance S3 can have derived a ready child which
                // still has no Web operation or task assigned to it.
                assert_eq!(s.items[idx + 1].task, 0);
                verify_groups(tx, &s)?;
                s.put(tx)
            })?;
        }
        let before = db.snapshot()?;
        let s = db.transact(|tx| {
            let s = Office::get(tx)?;
            verify_groups(tx, &s)?;
            let mut wrong = s.clone();
            wrong.items[1].task = s.items[0].task;
            assert!(verify_groups(tx, &wrong).is_err());
            Ok(s)
        })?;
        let key = format!("{:020}", s.items[0].task);
        for (bucket, key) in [("office-group/1/flow", "plan"), ("scope", key.as_str())] {
            assert!(
                db.transact(|tx| {
                    tx.put(bucket, key, b"{}".to_vec())?;
                    verify_groups(tx, &s)
                })
                .is_err()
            );
        }
        assert!(
            db.transact(|tx| {
                let bucket = "office-group/1/integrated";
                let key = "00000000000000000001";
                let mut joint: Value = fact(tx, bucket, key)?;
                joint[1] = json!(vec![0u8; 32]);
                tx.put(bucket, key, serde_json::to_vec(&joint).unwrap())?;
                verify_groups(tx, &s)
            })
            .is_err()
        );
        assert_eq!(db.snapshot()?, before);
        Ok(())
    }

    #[test]
    fn precharge_rejects_mismatched_task_candidate_and_review_branch() -> E<()> {
        let db = MemoryLedger::default();
        db.transact(|tx| {
            let mut s = Office::default();
            enqueue(
                &mut s,
                &Input {
                    title: "A".into(),
                    detail: "A".into(),
                    ..Input::default()
                },
            )?;
            s.native
                .apply(
                    &json!({"op":"codex_budget","version":0,"limit":3,
                        "until":now()+600,"evidence":"fixture"}),
                    "test",
                    now(),
                    &[1],
                )
                .unwrap();
            s.put(tx)
        })?;
        for (text, role) in [("first\nsecond", 1), ("CLEAN", 2)] {
            let req = db.transact(|tx| dispatch_checked(tx, 0, Some("test")))?;
            db.transact(|tx| {
                receive(
                    tx,
                    0,
                    &ResultFile {
                        meter: None,
                        run: req.run,
                        text: text.into(),
                        thread: format!("00000000-0000-4000-8000-{role:012}"),
                        fault: String::new(),
                    },
                )
            })?;
            db.transact(|tx| {
                let original = Office::get(tx)?;
                validate_work(tx, &original, &original.items[0])?;
                let mut wrong = original.clone();
                wrong.items[0].task += 1;
                assert!(validate_work(tx, &wrong, &wrong.items[0]).is_err());
                let mut wrong = original.clone();
                wrong.items[0].candidate.push('!');
                assert!(validate_work(tx, &wrong, &wrong.items[0]).is_err());
                if text == "CLEAN" {
                    let mut wrong = original;
                    wrong.items[0].binding.as_mut().unwrap().branch.0 += 1;
                    assert!(validate_work(tx, &wrong, &wrong.items[0]).is_err());
                }
                Ok(())
            })?;
        }
        Ok(())
    }

    #[test]
    fn legacy_review_keeps_its_task_when_another_group_claims() -> E<()> {
        let db = MemoryLedger::default();
        let mut s = Office::default();
        for label in ["A", "B"] {
            enqueue(
                &mut s,
                &Input {
                    title: label.into(),
                    detail: label.into(),
                    ..Input::default()
                },
            )?;
        }
        // Simulate a pre-upgrade author submitting a candidate on the shared plan.
        db.transact(|tx| {
            let app = Service::new(Group(RefCell::new(View { tx, prefix: None })));
            let mut first = s.items[0].clone();
            lease(&app, &s, &mut first)?;
            first.run = next(&mut s).0;
            first.attempt = 1;
            first.author = "00000000-0000-4000-8000-000000000001".into();
            first.candidate = "A".into();
            let task = TaskId(first.task);
            let project = app.inspect()?;
            let item = project.get(task).ok_or(Error::UnknownTask)?;
            let digest = seal(&app, &first, "candidate", "A")?;
            app.issue_bound(
                WORKER,
                Some(ContextId(2)),
                next(&mut s),
                Action::Update {
                    task,
                    expected_version: item.version(),
                    change: Change::Submit {
                        ticket: item.ticket().ok_or(Error::NoReadyItem)?,
                        digest,
                    },
                },
            )?
            .result?;
            first.phase = "check".into();
            s.items[0] = first;
            Ok(())
        })?;
        db.transact(|tx| {
            let app = for_job(tx, &s, 2)?;
            let mut second = s.items[1].clone();
            lease(&app, &s, &mut second)?;
            assert!(second.task > s.items[0].task);
            assert!(app.inspect()?.get(TaskId(s.items[0].task)).is_none());
            s.items[1] = second;
            Ok(())
        })?;
        db.transact(|tx| {
            validate_work(tx, &s, &s.items[0])?;
            verify_groups(tx, &s)?;
            for (id, expected) in [(1, Waiting::Review), (2, Waiting::Active)] {
                let report = for_job(tx, &s, id)?.progress(ADMIN)?;
                assert_eq!(report.rows.len(), 1);
                assert_eq!(report.rows[0].scope, id);
                assert_eq!(report.rows[0].wait, expected);
            }
            Ok(())
        })
    }
}
