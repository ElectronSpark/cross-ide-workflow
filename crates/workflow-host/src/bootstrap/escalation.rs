//! 升级上报沿原工单留存。上报和到期均不授予执行权。
use super::{Error, Job, Office, Tx, now, team};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use workflow_application::escalation::Report;
pub(super) mod decision;
pub(super) mod impact;
pub(super) mod parent;
pub(super) mod plan;

pub(super) const KEY: &str = "escalations_v1";
const WAIT_SECONDS: u64 = 3600;

#[derive(Default, Deserialize, Serialize)]
pub(super) struct Book {
    pub(super) version: u64,
    pub(super) cases: Vec<Case>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Case {
    pub(super) id: u64,
    pub(super) job: u64,
    pub(super) run: u64,
    pub(super) attempt: u64,
    pub(super) phase: String,
    pub(super) key: String,
    pub(super) report: Report,
    pub(super) level: u8,
    pub(super) deadline: u64,
    pub(super) state: String,
    pub(super) history: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    plan: Option<plan::Plan>,
}

impl Case {
    fn pending(&self) -> bool {
        matches!(self.state.as_str(), "open" | "planning" | "planned")
    }

    fn reported_by(&self, run: u64) -> bool {
        self.run == run
            || self
                .history
                .iter()
                .any(|row| row["event"] == "report" && row["run"].as_u64() == Some(run))
    }
}

pub(super) fn load(tx: &dyn Tx) -> Result<Book, Error> {
    tx.get("office", KEY)?
        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData))
        .transpose()
        .map(Option::unwrap_or_default)
}

// The enclosing host operation saves the Office and its reader marker in this transaction.
pub(super) fn save(tx: &mut dyn Tx, book: &mut Book) -> Result<(), Error> {
    book.version = book
        .version
        .checked_add(1)
        .ok_or(Error::SequenceExhausted)?;
    tx.put(
        "office",
        KEY,
        serde_json::to_vec(book).map_err(|_| Error::InvalidData)?,
    )
}

fn sensitive(text: &str) -> bool {
    text.chars().any(char::is_control) || team::filter::sensitive(text)
}

fn redact_report(report: &mut Report) {
    for text in [&mut report.evidence, &mut report.proposal] {
        if sensitive(text) {
            *text = "已脱敏，请由原操作持有人核对".into();
        }
    }
    if report.modules.iter().any(|name| sensitive(name)) {
        for (index, module) in report.modules.iter_mut().enumerate() {
            *module = format!("redacted-module-{}", index + 1);
        }
    }
}

pub(super) fn record(tx: &mut dyn Tx, job: &Job, mut report: Report) -> Result<(), Error> {
    if job.id == 0 || job.run == 0 || !matches!(job.phase.as_str(), "work" | "review") {
        return Err(Error::InvalidData);
    }
    report.validate().map_err(|_| Error::InvalidData)?;
    let key = report.key();
    let mut book = load(tx)?;
    let existing = book
        .cases
        .iter()
        .position(|case| case.job == job.id && case.key == key);
    if existing.is_some_and(|index| book.cases[index].reported_by(job.run)) {
        return Ok(());
    }
    redact_report(&mut report);
    let time = now();
    let deadline = time.saturating_add(WAIT_SECONDS);
    let entry = json!({
        "event": "report", "time": time, "run": job.run, "attempt": job.attempt,
        "phase": job.phase, "report": report,
    });
    if let Some(index) = existing {
        let case = &mut book.cases[index];
        if case.state == "closed" {
            case.deadline = deadline;
        }
        case.run = job.run;
        case.attempt = job.attempt;
        case.phase.clone_from(&job.phase);
        case.state = "open".into();
        case.history.push(entry);
    } else {
        let id = book
            .cases
            .iter()
            .map(|case| case.id)
            .max()
            .unwrap_or_default()
            .checked_add(1)
            .ok_or(Error::SequenceExhausted)?;
        book.cases.push(Case {
            id,
            job: job.id,
            run: job.run,
            attempt: job.attempt,
            phase: job.phase.clone(),
            key,
            level: report.level(),
            report,
            deadline,
            state: "open".into(),
            history: vec![entry],
            plan: None,
        });
    }
    save(tx, &mut book)
}

pub(super) fn pending(tx: &dyn Tx, id: u64) -> Result<bool, Error> {
    Ok(load(tx)?
        .cases
        .iter()
        .any(|case| case.job == id && case.pending()))
}

pub(super) struct AcceptanceGuard {
    pub(super) kind: &'static str,
    pub(super) reason: String,
    pub(super) action: &'static str,
}

pub(super) fn acceptance_guards<'a>(
    tx: &dyn Tx,
    s: &Office,
    jobs: impl Iterator<Item = &'a Job>,
) -> Result<BTreeMap<u64, AcceptanceGuard>, Error> {
    let mut jobs = jobs.peekable();
    let mut guards = BTreeMap::new();
    if jobs.peek().is_none() {
        return Ok(guards);
    }
    let book = load(tx)?;
    for job in jobs {
        let guard = if let Err(reason) = plan::check_acceptance(&book.cases, s, job) {
            AcceptanceGuard {
                kind: "design",
                reason,
                action: "沿原设计单退回修订并重新独验",
            }
        } else if let Err(block) = parent::check_acceptance(tx, &book.cases, s, job)? {
            AcceptanceGuard {
                kind: "parent",
                action: block.action(),
                reason: block.reason(),
            }
        } else {
            continue;
        };
        guards.insert(job.id, guard);
    }
    Ok(guards)
}

pub(super) fn model_context(tx: &dyn Tx, id: u64) -> Result<(bool, bool), Error> {
    let book = load(tx)?;
    let designer = book
        .cases
        .iter()
        .any(|case| case.plan.as_ref().is_some_and(|p| p.designer == id));
    let latest = book
        .cases
        .iter()
        .filter(|case| case.job == id)
        .max_by_key(|case| case.run)
        .filter(|case| case.state == "closed");
    let complex = latest
        .and_then(|case| {
            case.history
                .iter()
                .rev()
                .find(|event| event["event"] != "check_parent")
                .map(|event| (case, event))
        })
        .is_some_and(|(case, event)| match event["event"].as_str() {
            Some("decision") => {
                event["decision"] == "resume" && case.report.complexity == "complex"
            }
            Some("verify") => case.plan.as_ref().is_some_and(|plan| {
                event["digest"] == plan.digest
                    && event["designer"] == plan.designer
                    && event["parent_run"] == case.run
            }),
            _ => false,
        });
    Ok((designer, complex))
}

fn redact_projection(value: &mut Value) {
    match value {
        Value::String(text) if sensitive(text) => *value = Value::Null,
        Value::Array(values) => values.iter_mut().for_each(redact_projection),
        Value::Object(values) => values.values_mut().for_each(redact_projection),
        _ => {}
    }
}

pub(super) fn view(tx: &dyn Tx) -> Result<Value, Error> {
    let book = load(tx)?;
    let time = now();
    let mut rows = Vec::with_capacity(book.cases.len());
    for case in book.cases {
        let mut row = serde_json::to_value(&case).map_err(|_| Error::InvalidData)?;
        redact_projection(&mut row["report"]);
        redact_projection(&mut row["history"]);
        row["overdue"] = json!(case.pending() && time >= case.deadline);
        row["suggested_priority"] = json!(case.report.suggested_priority());
        for (i, record) in case.history.iter().enumerate() {
            if record["event"] == "check_parent" {
                row["history"][i]["binding_sha256"] = json!(parent::binding(record)?);
            }
        }
        if let Some(verification) = parent::projection(&case)? {
            row["parent_verification"] = verification;
        }
        rows.push(row);
    }
    Ok(json!({"version": book.version, "cases": rows}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bootstrap::Office;
    use workflow_application::{Ledger, escalation::Kind};
    use workflow_store::MemoryLedger;

    fn report() -> Report {
        Report {
            kind: Kind::Scope,
            severity: 1,
            complexity: "complex".into(),
            modules: vec!["scheduler".into(), "resources".into()],
            evidence: "两处写集交叠".into(),
            proposal: "核对持有者".into(),
        }
    }

    fn job() -> Job {
        Job {
            id: 42,
            run: 9,
            attempt: 1,
            phase: "work".into(),
            ..Job::default()
        }
    }

    #[test]
    fn model_context_binds_verified_plan_to_the_current_operation() {
        let db = MemoryLedger::default();
        db.transact(|tx| {
            let job = job();
            record(tx, &job, report())?;
            assert_eq!(model_context(tx, job.id)?, (false, false));
            let mut book = load(tx)?;
            let case = &mut book.cases[0];
            case.state = "closed".into();
            case.report.complexity = "simple".into();
            case.plan = Some(plan::Plan {
                designer: 43,
                digest: "a".repeat(64),
                children: vec![44],
                design: None,
            });
            case.history
                .push(json!({"event":"verify","designer":43,"digest":"a".repeat(64),"parent_run":job.run}));
            save(tx, &mut book)?;
            assert_eq!(model_context(tx, job.id)?, (false, true));
            assert_eq!(model_context(tx, 43)?, (true, false));
            assert_eq!(model_context(tx, 44)?, (false, false));
            book.cases[0].run += 1;
            save(tx, &mut book)?;
            assert_eq!(model_context(tx, job.id)?, (false, false));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn projected_acceptance_guards_reuse_the_original_gate_results() {
        MemoryLedger::default()
            .transact(|tx| {
                let mut original = job();
                original.state = "acceptance".into();
                let designer = Job {
                    id: 43,
                    state: "acceptance".into(),
                    ..Job::default()
                };
                let ordinary = Job {
                    id: 44,
                    state: "acceptance".into(),
                    ..Job::default()
                };
                record(tx, &original, report())?;
                let mut book = load(tx)?;
                let case = &mut book.cases[0];
                case.state = "planning".into();
                case.plan = Some(plan::Plan {
                    designer: designer.id,
                    digest: String::new(),
                    children: Vec::new(),
                    design: None,
                });
                case.history
                    .push(json!({"event":"check_parent","passed":false,"run":original.run}));
                save(tx, &mut book)?;
                let office = Office {
                    items: vec![original, designer, ordinary],
                    ..Office::default()
                };
                let guards = acceptance_guards(tx, &office, office.items.iter())?;

                assert_eq!(guards[&43].kind, "design");
                assert_eq!(
                    guards[&43].reason,
                    plan::before_accept(tx, &office, &office.items[1])?.unwrap_err()
                );
                assert_eq!(guards[&42].kind, "parent");
                assert_eq!(guards[&42].action, "沿原父单退回修订，并重新独验及复验");
                assert_eq!(
                    guards[&42].reason,
                    parent::before_accept(tx, &office, &office.items[0])?.unwrap_err()
                );
                assert!(!guards.contains_key(&44));
                assert_eq!(plan::before_accept(tx, &office, &office.items[2])?, Ok(()));
                assert_eq!(
                    parent::before_accept(tx, &office, &office.items[2])?,
                    Ok(())
                );
                assert_eq!(load(tx)?.version, book.version);
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn original_report_is_retained_and_new_run_reopens_once() {
        let db = MemoryLedger::default();
        db.transact(|tx| {
            let mut job = job();
            let original = report();
            record(tx, &job, original.clone())?;
            let mut book = load(tx)?;
            assert_eq!(book.version, 1);
            assert_eq!(
                book.cases[0].deadline,
                book.cases[0].history[0]["time"].as_u64().unwrap() + WAIT_SECONDS
            );
            assert!(pending(tx, job.id)?);
            assert!(!pending(tx, job.id + 1)?);
            book.cases[0].state = "closed".into();
            book.cases[0].deadline = 0;
            book.cases[0].history.push(json!({"event": "decision"}));
            save(tx, &mut book)?;
            assert!(!pending(tx, job.id)?);
            record(tx, &job, original.clone())?;
            assert_eq!(load(tx)?.version, 2);

            let first_job = job.clone();
            job.run += 1;
            job.attempt += 1;
            job.phase = "review".into();
            let mut repeat = original.clone();
            repeat.proposal = "补充意见".into();
            record(tx, &job, repeat.clone())?;
            record(tx, &job, repeat)?;
            record(tx, &first_job, original.clone())?;
            let book = load(tx)?;
            assert_eq!(book.version, 3);
            assert_eq!(book.cases.len(), 1);
            let case = &book.cases[0];
            assert_eq!(case.report, original);
            assert_eq!(
                (case.run, case.attempt, case.phase.as_str()),
                (10, 2, "review")
            );
            assert_eq!(case.state, "open");
            assert!(case.deadline > 0);
            assert_eq!(case.history.len(), 3);
            assert_eq!(case.history[1]["event"], "decision");
            assert_eq!(case.history[2]["report"]["proposal"], "补充意见");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn old_office_projects_empty_and_feature_follows_first_record() {
        MemoryLedger::default()
            .transact(|tx| {
                let mut office = Office::default();
                office.put(tx)?;
                assert_eq!(view(tx)?, json!({"version": 0, "cases": []}));
                assert!(tx.get("office", KEY)?.is_none());
                assert!(tx.get("office", "resource_schema")?.is_none());
                let mut invalid = job();
                invalid.phase = "check".into();
                assert_eq!(record(tx, &invalid, report()), Err(Error::InvalidData));
                invalid.phase = "work".into();
                invalid.run = 0;
                assert_eq!(record(tx, &invalid, report()), Err(Error::InvalidData));
                invalid.run = 9;
                invalid.id = 0;
                assert_eq!(record(tx, &invalid, report()), Err(Error::InvalidData));

                let mut confidential = report();
                confidential.evidence = "token=synthetic-fixture".into();
                record(tx, &job(), confidential)?;
                let mut book = load(tx)?;
                assert!(!book.cases[0].report.evidence.contains("synthetic-fixture"));
                book.cases[0].deadline = 0;
                book.cases[0].state = "planned".into();
                book.cases[0]
                    .history
                    .push(json!({"reason": "token=synthetic-fixture"}));
                save(tx, &mut book)?;
                let projected = view(tx)?;
                let row = &projected["cases"][0];
                assert_eq!(row["overdue"], true);
                assert_eq!(row["suggested_priority"], 1);
                assert!(row["history"][1]["reason"].is_null());
                assert!(pending(tx, job().id)?);
                assert!(Office::get(tx).is_err());
                office.put(tx)?;
                assert_eq!(Office::get(tx)?, office);
                assert_eq!(tx.get("office", "resource_schema")?, Some(b"1".to_vec()));
                Ok(())
            })
            .unwrap();
    }
}
