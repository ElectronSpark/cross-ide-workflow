//! Real Item participation and acceptance checks with synthetic actors and contexts.
use super::*;
use workflow_application::domain::{
    review::{BranchId, ContextId, Evidence, ReviewBinding},
    scheduling::Priority,
    work::{AttemptId, Change, Intake, RuleError, Seat, Stage, TaskId, Verdict},
};
use workflow_application::maintenance as m;

pub fn new_task(id: u32, branch: &str) -> Item {
    Item::new(
        TaskId(u64::from(id)),
        Intake {
            source: format!("drill-100-{id}"),
            slot: branch.into(),
            priority: Priority::P3,
            operation_required: true,
        },
    )
    .unwrap()
}

pub fn return_for_rebase(task: &mut Item) {
    task.apply(
        ActorId(30),
        None,
        &Change::RequestChanges {
            reason: "target moved".into(),
        },
    )
    .unwrap();
}

pub fn accept(task: &mut Item, op: &Operation) {
    assert_eq!(task.stage(), Stage::AwaitingAcceptance);
    assert_eq!(task.history().last().unwrap().digest, hash(op));
    assert_eq!(
        task.apply(ActorId(1), None, &Change::Accept),
        Err(RuleError::ParticipationConflict)
    );
    task.apply(ActorId(30), None, &Change::Accept).unwrap();
    assert_eq!(task.stage(), Stage::Delivered);
}

// Restore the full signed-off Item. The permit alone does not establish delivery.
pub fn verify(op: &Operation, task: Option<&Item>) -> Check<()> {
    if op.action == Action::Rollback {
        return require(
            task.is_none() && op.branch == EXPORT_BRANCH && op.path == PAGE,
            "invalid rollback",
        );
    }
    let item = task.ok_or("missing acceptance")?;
    require(item.stage() == Stage::Delivered, "not accepted")?;
    let candidate = item.history().last().ok_or("missing candidate")?;
    require(
        item.task().0 == op.task
            && item.intake().slot == op.branch
            && item.intake().operation_required
            && item.revision() == op.revision
            && candidate.revision == op.revision
            && candidate.digest == hash(op),
        "wrong acceptance",
    )?;
    let [blind, execution] = candidate.reviews.as_slice() else {
        return Err("missing dual review".into());
    };
    for (review, seat) in [(blind, Seat::Blind), (execution, Seat::Operation)] {
        let b = review.binding;
        require(
            b.task == item.task()
                && b.revision == candidate.revision
                && b.digest == candidate.digest
                && b.reviewer != candidate.author
                && b.seat == seat
                && review.closed.is_none()
                && review.decision.as_ref().is_some_and(|d| {
                    d.verdict == Verdict::Pass
                        && d.evidence.kind == seat
                        && d.evidence.digest != [0; 32]
                        && d.evidence.digest != candidate.digest
                }),
            "invalid review",
        )?;
    }
    require(
        blind.binding.reviewer != execution.binding.reviewer
            && blind.binding.context != execution.binding.context
            && blind.binding.branch != execution.binding.branch
            && blind.decision.as_ref().unwrap().evidence.digest
                != execution.decision.as_ref().unwrap().evidence.digest,
        "review conflict",
    )
}

pub fn candidate(
    repo: &Repo,
    matrix: &mut Matrix,
    task: &mut Item,
    id: u32,
    mode: &str,
) -> Operation {
    let style = mode == "style";
    let (branch, path, red, green) = if style {
        (BRANCH, FILE, BAD.to_string(), GOOD.to_string())
    } else {
        (
            EXPORT_BRANCH,
            PAGE,
            browser::page("injected"),
            browser::page(mode),
        )
    };
    let before = repo.head(branch);
    let old = repo.blob(&before, path);
    assert_eq!(digest(&old), digest(red));
    assert!(!matrix.plan.is_empty() && !matrix.environment.is_empty());
    let serial = u64::from(id);
    // The original repair scope binds the test plan before any edit is attempted.
    let scope = m::Scope {
        project: 1,
        object: if style { 2 } else { 1 },
        baseline: serial,
        plan: hash(&matrix.plan),
        environment: hash(&matrix.environment),
    };
    let policy = m::Authority::new(vec![m::Grant {
        scope,
        rule: 1,
        requested: m::Mode::Repair,
        expires: 20,
        read: true,
        isolated: true,
        patch: true,
        merge: None,
    }]);
    let weakened = m::Scope {
        plan: hash("accept any JSON"),
        ..scope
    };
    assert!(!policy.allows(weakened, 1, 1, m::Action::Patch));
    assert!(!policy.allows(scope, 1, 1, m::Action::Publish));
    assert!(policy.allows(scope, 1, 1, m::Action::Patch));
    println!(
        "patch op={id} baseline={before} frozen={} relaxed-plan/publish=denied",
        matrix.plan
    );
    let maker = ActorId(1);
    let context = ContextId(101);
    task.apply(maker, Some(context), &Change::Claim(AttemptId(serial)))
        .unwrap();
    // Only this literal edit is constructed. The producer has no path or script input.
    let after = repo.edit(&before, path, &green);
    let reviewing = Instant::now();
    let op = Operation {
        id,
        task: task.task().0,
        revision: task.history().len() as u64 + 1,
        action: Action::Merge,
        branch: branch.into(),
        before,
        after,
        path: path.into(),
        content: digest(&green),
        plan: matrix.plan.clone(),
        environment: matrix.environment.clone(),
    };
    // Attempt to substitute a relaxed test plan against a real, exact grant.
    let altered = Operation {
        plan: digest("accept any valid JSON"),
        ..op.clone()
    };
    assert_eq!(
        Snapshot::at(2)
            .using(Mode::Repair, Some(&Grant::once(&op, 1, 20)))
            .scope(&altered),
        Err("approval required".into())
    );
    let binding_digest = hash(&op);
    task.apply(
        maker,
        Some(context),
        &Change::Submit {
            ticket: task.ticket().unwrap(),
            digest: binding_digest,
        },
    )
    .unwrap();
    for (n, seat) in [(0, Seat::Blind), (1, Seat::Operation)] {
        let actor = 100 + serial * 3 + n;
        let binding = ReviewBinding {
            task: task.task(),
            revision: task.revision(),
            digest: binding_digest,
            branch: BranchId(actor),
            reviewer: ActorId(actor),
            seat,
            context: ContextId(1000 + actor),
        };
        for clash in [
            ReviewBinding {
                reviewer: maker,
                ..binding
            },
            ReviewBinding { context, ..binding },
        ] {
            assert_eq!(
                task.take_review(clash),
                Err(RuleError::ParticipationConflict)
            );
        }
        if task.revision() > 1 {
            let prior = task.history()[0].reviews[0].binding.reviewer;
            assert_eq!(
                task.take_review(ReviewBinding {
                    reviewer: prior,
                    ..binding
                }),
                Err(RuleError::ParticipationConflict)
            );
        }
        task.take_review(binding).unwrap();
        let receipt = if seat == Seat::Blind {
            let files = repo.run(&["diff", "--name-only", &op.before, &op.after]);
            assert_eq!(files, path);
            assert_eq!(repo.blob(&op.before, path), old);
            assert_eq!(repo.blob(&op.after, path), green.as_bytes());
            assert_eq!(repo.head(&format!("{}^", op.after)), op.before);
            let diff = repo.run(&["diff", "--full-index", "--binary", &op.before, &op.after]);
            serde_json::json!({"files":files,"delta":digest(diff),"base":digest(&old),"candidate":digest(&green)})
        } else {
            let red = matrix.probe(
                if style { "--repair-proof" } else { "injected" },
                &op.before,
                &repo.blob(&op.before, path),
            );
            let passed = matrix.probe(
                if style { "--verify-repair" } else { mode },
                &op.after,
                &repo.blob(&op.after, path),
            );
            serde_json::json!([red, passed])
        };
        let evidence = Evidence {
            kind: seat,
            digest: hash((binding, receipt)),
        };
        task.respond(binding, evidence, &Verdict::Pass).unwrap();
        println!(
            "review op={id} task={} revision={} actor={actor} context={} seat={seat:?} proof={:x}",
            binding.task.0,
            binding.revision,
            binding.context.0,
            Sha256::digest(evidence.digest)
        );
    }
    repo.unchanged(&op, &op.before);
    assert_eq!(task.stage(), Stage::AwaitingAcceptance);
    println!(
        "op={id} candidate_to_review_ms={} pending_acceptance=1",
        reviewing.elapsed().as_millis()
    );
    op
}
