//! Third-round local drill. No live installation, production identity or release adapter.
//! Roles, approvals and external occupancy are synthetic. Browsers, Git commits, atomic
//! markers, the writer's process interruption, file locks and read-only lookup are real.
#[path = "../src/remediation/admission.rs"]
mod admission;
#[path = "drill_export/browser.rs"]
mod browser;
#[path = "drill_export/git.rs"]
mod git;
#[path = "drill_export/queue.rs"]
mod queue;
#[path = "drill_export/review.rs"]
mod review;

use admission::{Grant, Mode, Snapshot};
use browser::Matrix;
use git::{Repo, invoke};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs;
use std::time::Instant;
use workflow_application::domain::{
    defects::{Change, Coverage, DefectId, Dossier, Finding, Fix, Signal, Status},
    work::{ActorId, Item},
};

const BRANCH: &str = "refs/heads/repair";
const FILE: &str = "label.css";
const BAD: &str = ".label{white-space:nowrap}";
const GOOD: &str = ".label{white-space:normal;overflow-wrap:anywhere}";
const EXPORT_BRANCH: &str = "refs/heads/export";
const PAGE: &str = "index.html";
type Check<T> = Result<T, String>;
fn require(ok: bool, message: &str) -> Check<()> {
    ok.then_some(()).ok_or_else(|| message.into())
}
fn digest(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn hash(data: impl Serialize) -> [u8; 32] {
    Sha256::digest(serde_json::to_vec(&data).unwrap()).into()
}

// The drill also binds the Item and revision to the S6c operation grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum Action {
    Merge,
    Rollback,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Operation {
    id: u32,
    task: u64,
    revision: u64,
    action: Action,
    branch: String,
    before: String,
    after: String,
    path: String,
    content: String,
    plan: String,
    environment: String,
}
impl Operation {
    fn record(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap()
    }
    fn marker(&self) -> String {
        format!("refs/workflow/receipts/{}", self.id)
    }
    fn permit(&self) -> Grant {
        if self.branch == BRANCH {
            Grant::style(self, 1, 20)
        } else {
            Grant::once(self, 1, 20)
        }
    }
    fn denied(&self, repo: &mut Repo, grant: Option<&Grant>, expected: &str) {
        let head = repo.head(&self.branch);
        let attempt = repo.issue(self, Snapshot::at(3).using(Mode::Autonomous, grant), None);
        assert_eq!(attempt, Err(expected.into()));
        repo.unchanged(self, &head);
    }
    fn reject_item(&self, repo: &mut Repo, item: Option<&Item>, reason: &str) {
        let grant = self.permit();
        let permit = Snapshot::at(3).using(Mode::Autonomous, Some(&grant));
        assert_eq!(repo.issue(self, permit, item), Err(reason.into()));
        repo.unchanged(self, &self.before);
        println!("op={} exact permit denied: {reason}", self.id);
    }
    fn apply(&self, repo: &mut Repo, grant: &Grant, accepted: Option<&Item>) {
        let mode = if self.branch == BRANCH {
            Mode::Autonomous
        } else {
            Mode::Repair
        };
        for (snapshot, error) in [
            (Snapshot::stopped(4), "stopped"),
            (Snapshot::at(20), "approval expired"),
        ] {
            assert_eq!(
                repo.issue(self, snapshot.using(mode, Some(grant)), accepted),
                Err(error.into())
            );
            repo.unchanged(self, &self.before);
        }
        let permit = Snapshot::at(5).using(mode, Some(grant));
        repo.issue(self, permit, accepted).unwrap();
        assert_eq!(
            repo.issue(self, permit, accepted),
            Err("already issued".into())
        );
        assert_eq!(repo.head(&self.branch), self.after);
        println!(
            "effect={} consent={} stopped/expired/reissue=denied",
            self.id,
            if self.branch == BRANCH {
                "style-scope"
            } else {
                "synthetic-once"
            }
        );
    }
}

fn rebase(repo: &mut Repo, matrix: &mut Matrix, style: bool) -> Operation {
    let (branch, id) = if style {
        (BRANCH, 11)
    } else {
        (EXPORT_BRANCH, 1)
    };
    let initial = repo.head(branch);
    let mut task = review::new_task(id, branch);
    let old = review::candidate(
        repo,
        matrix,
        &mut task,
        id,
        if style { "style" } else { "first" },
    );
    old.denied(repo, None, "approval required");
    old.reject_item(repo, None, "missing acceptance");
    old.reject_item(repo, Some(&task), "not accepted");
    let mut wrong_revision = task.clone();
    review::accept(&mut wrong_revision, &old);
    let old_grant = old.permit();
    if !style {
        old.denied(repo, Some(&Grant::style(&old, 1, 20)), "approval required");
    }
    repo.unchanged(&old, &initial);
    let moved = repo.advance(branch, &initial, "adjacent", "preserve\n");
    old.denied(repo, Some(&old_grant), "target moved");
    review::return_for_rebase(&mut task);
    let current = review::candidate(
        repo,
        matrix,
        &mut task,
        id + 1,
        if style { "style" } else { "first" },
    );
    assert_eq!(current.before, moved);
    current.denied(repo, Some(&old_grant), "approval required");
    current.reject_item(repo, Some(&wrong_revision), "wrong acceptance");
    review::accept(&mut task, &current);
    let mut incomplete = serde_json::to_value(&task).unwrap();
    incomplete["candidates"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["reviews"]
        .as_array_mut()
        .unwrap()
        .pop()
        .unwrap();
    current.reject_item(
        repo,
        Some(&serde_json::from_value(incomplete).unwrap()),
        "missing dual review",
    );
    if !style {
        current.denied(
            repo,
            Some(&Grant::style(&current, 1, 20)),
            "approval required",
        );
    }
    println!("branch={branch} pending={initial} drift={moved} old-grant/old-head=denied");
    current.apply(repo, &current.permit(), Some(&task));
    assert_eq!(repo.blob(&current.after, "adjacent"), b"preserve\n");
    current
}

fn finding(matrix: &Matrix, source: &str, build: &str, coverage: Coverage) -> Finding {
    Finding {
        source: source.into(),
        observed_at: source.into(),
        build: build.into(),
        environment: matrix.environment.clone(),
        signal: Signal {
            component: "design".into(),
            action: "export".into(),
            assertion: "feedback-topic-vote-note".into(),
            deviation: "two notes transposed".into(),
            code: None,
        },
        cause: Some("transposed mapping".into()),
        affected: [build.into()].into(),
        coverage,
        reproduced: true,
    }
}

fn observe(repo: &Repo, book: &mut Dossier, op: &Operation, matrix: &mut Matrix, mode: &str) {
    let fix = Fix {
        reference: op.after.clone(),
        build: op.after.clone(),
        guard: op.plan.clone(),
        cause: "transposed mapping".into(),
        description: format!("repair export {mode}"),
    };
    let at = book.at().version;
    book.apply(ActorId(1), hash(op), at + 1, Change::Proposed(fix.clone()))
        .unwrap();
    assert_eq!(repo.head(EXPORT_BRANCH), op.after);
    let result = matrix.observe(mode, &op.after, &repo.blob(&op.after, PAGE));
    assert_eq!(repo.head(EXPORT_BRANCH), op.after);
    book.apply(
        ActorId(90 + at),
        hash((&op.after, result)),
        at + 2,
        Change::Verified {
            reference: fix.reference,
            build: fix.build,
            guard: fix.guard,
        },
    )
    .unwrap();
    assert_eq!(book.status, Status::Closed);
}

fn recur(
    repo: &mut Repo,
    op: &Operation,
    matrix: &mut Matrix,
    book: &mut Dossier,
) -> (Operation, Instant) {
    let later = repo.advance(EXPORT_BRANCH, &op.after, "later", "other change\n");
    assert_eq!(repo.head(&format!("{later}^")), op.after);
    let regression = matrix.probe("recurrence", &later, &repo.blob(&later, PAGE));
    let event = finding(
        matrix,
        "runtime-recurrence",
        &later,
        Coverage::Contains(op.after.clone()),
    );
    let change = Change::Reopened {
        source: event.source.clone(),
    };
    book.apply(
        ActorId(42),
        hash((&later, &regression)),
        4,
        Change::Observed(event),
    )
    .unwrap();
    let proof = hash(("reopen", &later, &regression));
    assert!(book.apply(ActorId(1), proof, 5, change.clone()).is_err());
    book.apply(ActorId(43), proof, 5, change).unwrap();
    assert_eq!(
        (book.status, book.cycle, book.id),
        (Status::Open, 2, DefectId(100))
    );
    repo.run(&["checkout", "--detach", &later]);
    repo.run(&["revert", "--no-edit", &op.after]);
    let after = repo.head("HEAD");
    let delta = |a: &str, b: &str| repo.run(&["diff", "--full-index", "--binary", a, b]);
    assert_eq!(
        digest(delta(&op.before, &op.after)),
        digest(delta(&after, &later))
    );
    assert_eq!(
        repo.run(&["diff", "--name-only", &op.before, &after]),
        "later"
    );
    let rollback = Operation {
        id: 3,
        action: Action::Rollback,
        before: later,
        after,
        content: digest(browser::page("injected")),
        ..op.clone()
    };
    rollback.denied(repo, None, "approval required");
    rollback.denied(repo, Some(&op.permit()), "approval required");
    rollback.apply(repo, &rollback.permit(), None);
    let restored = Instant::now();
    let bytes = repo.blob(&rollback.after, PAGE);
    assert_eq!(bytes, repo.blob(&op.before, PAGE));
    assert_eq!(repo.blob(&rollback.after, "later"), b"other change\n");
    let red = matrix.probe("injected", &rollback.after, &bytes);
    book.apply(
        ActorId(44),
        hash((&rollback.after, red)),
        6,
        Change::Observed(finding(
            matrix,
            "reverted",
            &rollback.after,
            Coverage::Absent,
        )),
    )
    .unwrap();
    assert_eq!(book.status, Status::Open);
    println!(
        "reopened #100 cycle=2 rollback={} original still red; preserved={}",
        rollback.after, rollback.before
    );
    (rollback, restored)
}

#[test]
#[ignore = "requires local Chrome, Node, Playwright and Git"]
fn third_round() {
    browser::frozen();
    let mut repo = Repo::new();
    let mut matrix = Matrix::default();
    let original = repo.advance(EXPORT_BRANCH, "", PAGE, &browser::page("injected"));
    let blob = repo.blob(&original, PAGE);
    let mut queue = queue::start(&digest(&blob));
    let discovery = Instant::now();
    let red = matrix.probe("injected", &original, &blob);
    println!(
        "stage=export discovery_to_stable_ms={}",
        discovery.elapsed().as_millis()
    );
    let origin = finding(&matrix, "original", &original, Coverage::Absent);
    let mut book = Dossier::open(
        DefectId(100),
        "design-export".into(),
        origin,
        ActorId(1),
        hash((&original, red)),
        1,
    )
    .unwrap();
    let op = rebase(&mut repo, &mut matrix, false);
    observe(&repo, &mut book, &op, &mut matrix, "first");
    let mut style_matrix = Matrix::default();
    let initial_style = repo.advance(BRANCH, "", FILE, BAD);
    let discovery = Instant::now();
    style_matrix.probe(
        "--repair-proof",
        &initial_style,
        &repo.blob(&initial_style, FILE),
    );
    println!(
        "stage=style discovery_to_stable_ms={}",
        discovery.elapsed().as_millis()
    );
    let style = rebase(&mut repo, &mut style_matrix, true);
    style_matrix.probe(
        "--review-proof",
        &style.after,
        &repo.blob(&style.after, FILE),
    );
    let (rollback, restored) = recur(&mut repo, &op, &mut matrix, &mut book);
    queue.resumed(&matrix, &rollback.after);
    println!(
        "rollback_confirmed_to_business_ms={} unresolved=1",
        restored.elapsed().as_millis()
    );
    let mut follow: Item = review::new_task(4, EXPORT_BRANCH);
    let revised = review::candidate(&repo, &mut matrix, &mut follow, 4, "second");
    assert_eq!(revised.before, rollback.after);
    assert_ne!(revised.content, op.content);
    review::accept(&mut follow, &revised);
    revised.denied(&mut repo, Some(&op.permit()), "approval required");
    revised.denied(
        &mut repo,
        Some(&Grant::style(&revised, 1, 20)),
        "approval required",
    );
    revised.apply(&mut repo, &revised.permit(), Some(&follow));
    observe(&repo, &mut book, &revised, &mut matrix, "second");
    queue.observed(&matrix, &revised.after);
    assert_eq!(book.timeline().len(), 8);
    assert_eq!(repo.head(BRANCH), style.after);
    assert_eq!(repo.blob(&revised.after, "later"), b"other change\n");
    assert_eq!(repo.blob(&revised.after, "adjacent"), b"preserve\n");
    assert!(repo.run(&["remote"]).is_empty());
    browser::frozen();
    matrix.report("export");
    style_matrix.report("style");
    println!(
        "isolated #100 cycle={} status={:?} effects=first/style/rollback/second releases=0 reopened={} pending=0 unresolved=0 rollback_confirmed_to_final_ms={}",
        book.cycle,
        book.status,
        book.cycle - 1,
        restored.elapsed().as_millis()
    );
}
