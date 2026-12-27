//! S3 manages a single plan. Keep each new goal's plan, item scans and integration
//! together while using the same transaction, event sequence and command ledger.
use super::*;
use workflow_application::Row;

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

// The operation on the Web card changes after preflight and on sealed retries.
// Use the original, immutable candidate envelope, never reseal the card's text.
fn frozen_candidate(tx: &dyn Tx, j: &Job, digest: [u8; 32]) -> E<()> {
    use std::fmt::Write;
    let mut key = String::with_capacity(64);
    for byte in digest {
        write!(key, "{byte:02x}").unwrap();
    }
    let raw = tx.get("objects", &key)?.ok_or(Error::MissingEvidence)?;
    if Sha256::digest(&raw)[..] != digest {
        return Err(Error::InvalidData);
    }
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
        for (text, thread) in [("first\nsecond", "author"), ("CLEAN", "reviewer")] {
            let req = db.transact(|tx| dispatch_checked(tx, 0, Some("test")))?;
            db.transact(|tx| {
                receive(
                    tx,
                    0,
                    &ResultFile {
                        run: req.run,
                        text: text.into(),
                        thread: thread.into(),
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
            first.author = "author".into();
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
