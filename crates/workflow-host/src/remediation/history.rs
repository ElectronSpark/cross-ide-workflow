//! Keep retries on the same task/clause/counterexample across versions and operators.
use super::*;
use workflow_application::domain::{
    defects::{Change, Coverage, DefectId, Dossier, Finding, Fix, Signal, Status},
    supervision::{Failure, Step, Supervision, Thresholds},
    work::{ActorId, TaskId},
};

const ORIGIN: TaskId = TaskId(1);

#[derive(Default, Serialize, Deserialize)]
struct Attempts {
    budget: u64,
    watch: Supervision,
    rounds: BTreeMap<u64, (u64, String, Step)>,
    escalation: Option<Vec<String>>,
}

impl Attempts {
    fn reject(&mut self, n: u64, actor: u64, method: &str) -> Check<Step> {
        if let Some((prior, plan, step)) = self.rounds.get(&n) {
            require(
                (*prior, plan.as_str()) == (actor, method),
                "conflicting receipt",
            )?;
            return Ok(*step);
        }
        require(
            self.budget > 0 && !self.watch.status(ORIGIN).escalated,
            "attempts stopped",
        )?;
        require(!method.trim().is_empty() && actor != 0, "invalid failure")?;
        let failure = Failure {
            clause: 1,
            counterexample: 1,
            attempt: n,
            revision: n,
            evidence: Sha256::digest(format!("{n}/{actor}/{method}")).into(),
        };
        let response = self
            .watch
            .failure(ORIGIN, failure, Thresholds::default())
            .map_err(|_| "wrong failure evidence")?;
        self.budget -= 1;
        self.rounds
            .insert(n, (actor, method.to_owned(), response.step));
        if response.first && response.step == Step::Escalate {
            self.escalation = Some(
                self.rounds
                    .values()
                    .map(|(_, plan, _)| plan.clone())
                    .collect(),
            );
        }
        Ok(response.step)
    }
}

pub(super) fn limits() -> Check<String> {
    let mut attempts = Attempts {
        budget: 8,
        ..Default::default()
    };
    let rounds = [
        ("font", Step::Repair),
        ("width", Step::Change),
        ("ellipsis", Step::Diagnose),
        ("container", Step::Replan),
        ("breaks", Step::Escalate),
    ];
    for (i, (method, expected)) in rounds.iter().enumerate() {
        let n = i as u64 + 1;
        let actor = 10 + n;
        require(
            attempts.reject(n, actor, method)? == *expected,
            "wrong retry route",
        )?;
        let saved = serde_json::to_vec(&attempts).map_err(|_| "snapshot failed")?;
        attempts = serde_json::from_slice(&saved).map_err(|_| "restore failed")?;
        require(
            attempts.reject(n, actor, method)? == *expected && attempts.budget == 8 - n,
            "replay charged",
        )?;
    }
    denied(attempts.reject(5, 15, "replacement"), "conflicting receipt")?;
    denied(attempts.reject(6, 16, "retry"), "attempts stopped")?;
    let plans = attempts.escalation.ok_or("no escalation")?;
    require(
        plans.len() == 5 && attempts.rounds.len() == 5,
        "missing attempts",
    )?;
    let mut small = Attempts {
        budget: 1,
        ..Default::default()
    };
    small.reject(1, 1, "first")?;
    denied(small.reject(2, 2, "second"), "attempts stopped")?;
    Ok(format!(
        "L4　同因跨版退回 {} 次，已试 {}，重放不多扣，升级 1 次。预算耗尽另验停办。",
        plans.len(),
        plans.join("/")
    ))
}

fn finding(p: &Proof, build: &str, coverage: Coverage, source: &str) -> Finding {
    Finding {
        source: source.into(),
        observed_at: source.into(),
        build: build.into(),
        environment: p.environment_digest.clone(),
        signal: Signal {
            component: "label".into(),
            action: "render".into(),
            assertion: p.assertion.clone(),
            deviation: "clipped".into(),
            code: None,
        },
        cause: Some("nowrap".into()),
        affected: [build.into()].into(),
        coverage,
        reproduced: true,
    }
}

fn evidence(p: &Proof, build: &str, stage: &str) -> Check<[u8; 32]> {
    let bytes =
        serde_json::to_vec(&(p, build, stage)).map_err(|_| "evidence serialization failed")?;
    Ok(Sha256::digest(bytes).into())
}

pub(super) fn close(p: &Proof, op: &Operation, observation: &Proof) -> Check<Dossier> {
    observation.check(Run::Observe, Some(p))?;
    let mut book = Dossier::open(
        DefectId(1),
        "gui".into(),
        finding(p, &op.before, Coverage::Absent, "original"),
        ActorId(1),
        evidence(p, &op.before, "original")?,
        1,
    )
    .map_err(|_| "cannot register original")?;
    let fix = Fix {
        reference: op.after.clone(),
        build: op.after.clone(),
        guard: p.test_plan_digest.clone(),
        cause: "nowrap".into(),
        description: "wrap long labels".into(),
    };
    book.apply(
        ActorId(1),
        evidence(p, &op.after, "proposal")?,
        2,
        Change::Proposed(fix.clone()),
    )
    .map_err(|_| "proposal rejected")?;
    book.apply(
        ActorId(50),
        evidence(observation, &op.after, "observe")?,
        3,
        Change::Verified {
            reference: fix.reference,
            build: fix.build,
            guard: fix.guard,
        },
    )
    .map_err(|_| "observation rejected")?;
    require(book.status == Status::Closed, "observation missing")?;
    Ok(book)
}

pub(super) fn reopen(book: &mut Dossier, p: &Proof, build: &str, regression: &Proof) -> Check<()> {
    regression.check(Run::Recur, Some(p))?;
    let coverage = Coverage::Contains(book.last_fix().ok_or("no recorded fix")?.reference.clone());
    let event = finding(regression, build, coverage, "later-regression");
    let change = Change::Reopened {
        source: event.source.clone(),
    };
    book.apply(
        ActorId(51),
        evidence(regression, build, "recurrence")?,
        4,
        Change::Observed(event),
    )
    .map_err(|_| "observation mismatch")?;
    let proof = evidence(regression, build, "reopen")?;
    require(
        book.apply(ActorId(1), proof, 5, change.clone()).is_err(),
        "author reopened issue",
    )?;
    book.apply(ActorId(52), proof, 5, change)
        .map_err(|_| "reopen rejected")?;
    require(
        book.status == Status::Open && book.id == DefectId(1) && book.cycle == 2,
        "wrong cycle",
    )
}

pub(super) fn restored(book: &mut Dossier, p: &Proof, build: &str, recheck: &Proof) -> Check<()> {
    recheck.check(Run::Verify, Some(p))?;
    let remaining = finding(recheck, build, Coverage::Absent, "rollback-verification");
    book.apply(
        ActorId(53),
        evidence(recheck, build, "rollback")?,
        6,
        Change::Observed(remaining),
    )
    .map_err(|_| "restore evidence rejected")?;
    require(
        book.status == Status::Open && book.timeline().len() == 6,
        "original defect was closed",
    )
}

#[test]
fn one_escalation_across_five_revisions_and_independent_budget_stop() {
    limits().unwrap();
}
