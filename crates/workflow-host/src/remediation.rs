//! S6c · 仅在自建临时 Git 仓库与固定离线 GUI 夹具中验证。无生产入口及发布适配器。
mod admission;
mod history;
mod proof;

use crate::integration::git::Repository;
use admission::{Admission, Automatic, Grant, Mode, Snapshot};
use proof::{Proof, Run};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
};

const BRANCH: &str = "refs/heads/repair";
const FILE: &str = "label.css";
const BAD: &str = ".label{white-space:nowrap}";
const GOOD: &str = ".label{white-space:normal;overflow-wrap:anywhere}";

type Check<T> = Result<T, String>;
fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
fn require(ok: bool, message: &str) -> Check<()> {
    if ok { Ok(()) } else { Err(message.into()) }
}
fn denied<T>(result: Check<T>, expected: &str) -> Check<()> {
    match result {
        Err(e) if e == expected => Ok(()),
        Err(e) => Err(format!("expected {expected}, got {e}")),
        Ok(_) => Err(format!("unexpected success: {expected}")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Debug)]
enum Action {
    Merge,
    Rollback,
}

#[derive(Clone, PartialEq, Eq, Serialize, Debug)]
struct Operation {
    id: u32,
    action: Action,
    branch: String,
    before: String,
    after: String,
    path: String,
    content: String,
    plan: String,
    environment: String,
}

struct Candidate {
    op: Operation,
    dir: PathBuf,
}

// The producer receives one structured edit. No directory, shell or test settings are writable.
fn write_set(copy: bool, edits: &[(&str, &str)]) -> Check<()> {
    require(copy && edits == [(FILE, GOOD)], "outside approved edit")
}

fn content(repo: &Repository, commit: &str, expected: &str) -> Check<()> {
    require(
        repo.blob(commit, FILE)? == expected.as_bytes(),
        "unexpected CSS bytes",
    )
}

impl Candidate {
    fn create(repo: &mut Repository, id: u32, p: &Proof) -> Check<Self> {
        p.check(Run::Original, None)?;
        let base = repo.oid(BRANCH)?;
        content(repo, &base, BAD)?;
        write_set(true, &[(FILE, GOOD)])?;
        let (dir, after) = repo.edit(&base, FILE, GOOD)?;
        let op = Operation {
            id,
            action: Action::Merge,
            branch: BRANCH.into(),
            before: base,
            after,
            path: FILE.into(),
            content: p.candidate_digest.clone(),
            plan: p.test_plan_digest.clone(),
            environment: p.environment_digest.clone(),
        };
        let c = Self { op, dir };
        c.intact(repo)?;
        Ok(c)
    }

    fn intact(&self, repo: &Repository) -> Check<()> {
        let op = &self.op;
        require(
            repo.oid(&format!("{}^", op.after))? == op.before
                && repo.run(&["diff", "--name-only", &op.before, &op.after])? == FILE,
            "unexpected change set",
        )?;
        content(repo, &op.before, BAD)?;
        content(repo, &op.after, GOOD)?;
        repo.unchanged(&self.dir, &op.after)
    }
}

// Actor and context are distinct. Swapping terminals or restarting the client cannot erase
// an author's participation, and no reviewer from a prior revision may review again.
struct Seats {
    actors: BTreeSet<u64>,
    contexts: BTreeSet<u64>,
}

impl Seats {
    fn admit(&mut self, actor: u64, context: u64, clean: bool) -> Check<()> {
        require(
            clean
                && actor != 0
                && context != 0
                && !self.actors.contains(&actor)
                && !self.contexts.contains(&context),
            "ineligible reviewer",
        )?;
        self.actors.insert(actor);
        self.contexts.insert(context);
        Ok(())
    }

    fn review<'a>(
        &mut self,
        repo: &Repository,
        c: &'a Candidate,
        original: &Proof,
        run: &mut impl FnMut(Run) -> Check<Proof>,
    ) -> Check<Accepted<'a>> {
        let blind = 100 + u64::from(c.op.id) * 3;
        self.admit(blind, blind + 1000, true)?;
        self.admit(blind + 1, blind + 1001, true)?;
        c.intact(repo)?;
        require(
            c.op.content == original.candidate_digest
                && c.op.environment == original.environment_digest
                && c.op.plan == original.test_plan_digest,
            "unbound review",
        )?;
        let proof = run(Run::Verify)?;
        proof.check(Run::Verify, Some(original))?;
        c.intact(repo)?;
        self.admit(blind + 2, blind + 1002, true)?;
        Ok(Accepted(c))
    }
}

struct Accepted<'a>(&'a Candidate);

// Only the synthetic branch is updated. Both effects return with a deliberately missing
// acknowledgement. An original-number lookup is required before any further mutation.
#[derive(Default)]
struct Effects {
    pending: Option<Operation>,
    automatic: Option<Automatic>,
    confirmed: Vec<Operation>,
}

impl Effects {
    fn unsent(&self, repo: &Repository, op: &Operation) -> Check<()> {
        require(self.pending.is_none(), "reconcile first")?;
        require(!repo.marker_exists(op.id)?, "already issued")
    }

    fn apply(&mut self, repo: &Repository, op: &Operation, admission: Admission<'_>) -> Check<()> {
        self.unsent(repo, op)?;
        require(
            op.branch == BRANCH && repo.oid(BRANCH)? == op.before,
            "target moved",
        )?;
        let record = serde_json::to_string(op).map_err(|_| "invalid operation")?;
        // Last check, after the worktree, target and receipt readbacks. No Git write before this.
        self.automatic = admission.prepare(op)?;
        self.pending = Some(op.clone());
        let out = repo.update_with_receipt(BRANCH, &op.before, &op.after, op.id, &record)?;
        require(out.status.success(), "update uncertain")
    }

    fn merge(
        &mut self,
        repo: &Repository,
        accepted: &Accepted<'_>,
        admission: Admission<'_>,
    ) -> Check<()> {
        let c = accepted.0;
        admission.scope(&c.op)?;
        self.unsent(repo, &c.op)?;
        c.intact(repo)?;
        self.apply(repo, &c.op, admission)
    }

    fn undo(
        &mut self,
        repo: &Repository,
        rollback: &Operation,
        admission: Admission<'_>,
    ) -> Check<()> {
        admission.scope(rollback)?;
        self.unsent(repo, rollback)?;
        let merged = self
            .confirmed
            .first()
            .ok_or("merge has not been confirmed")?;
        require(
            self.confirmed.len() == 1
                && merged.action == Action::Merge
                && rollback.action == Action::Rollback
                && rollback.path == FILE
                && rollback.plan == merged.plan
                && rollback.environment == merged.environment
                && rollback.content == digest(BAD),
            "wrong rollback",
        )?;
        repo.run(&[
            "merge-base",
            "--is-ancestor",
            &merged.after,
            &rollback.before,
        ])?;
        let changes = |a: &str, b: &str| repo.run(&["diff", "--full-index", "--binary", a, b]);
        require(
            repo.oid(&format!("{}^", rollback.after))? == rollback.before
                && changes(&merged.before, &merged.after)?
                    == changes(&rollback.after, &rollback.before)?,
            "not an inverse",
        )?;
        content(repo, &rollback.after, BAD)?;
        self.apply(repo, rollback, admission)
    }

    fn reconcile(&mut self, repo: &Repository, op: &Operation) -> Check<()> {
        require(self.pending.as_ref() == Some(op), "wrong operation")?;
        let marker = format!("refs/workflow/receipts/{}", op.id);
        require(
            repo.run(&["cat-file", "blob", &marker])?
                == serde_json::to_string(op).map_err(|_| "invalid operation")?
                && repo.oid(BRANCH)? == op.after
                && repo.oid(&format!("{}^", op.after))? == op.before
                && digest(repo.blob(&op.after, FILE)?) == op.content,
            "unconfirmed effect",
        )?;
        if let Some(auto) = &mut self.automatic {
            auto.reconcile(op)?;
        }
        self.automatic = None;
        self.confirmed.push(op.clone());
        self.pending = None;
        Ok(())
    }

    fn unchanged(&self, repo: &Repository, op: &Operation, confirmed: usize) -> Check<()> {
        require(
            self.pending.is_none()
                && self.automatic.is_none()
                && self.confirmed.len() == confirmed
                && !repo.marker_exists(op.id)?
                && repo.oid(BRANCH)? == op.before,
            "denied update had side effects",
        )
    }
}

fn boundaries(op: &Operation) -> Check<()> {
    let semantic = Operation {
        content: digest("export = swapped"),
        ..op.clone()
    };
    denied(
        Snapshot::at(1)
            .using(Mode::Autonomous, Some(&Grant::style(&semantic, 0, 20)))
            .scope(&semantic),
        "approval required",
    )?;
    Snapshot::at(1)
        .using(Mode::Repair, Some(&Grant::once(op, 0, 20)))
        .scope(op)
}

fn inject_later(repo: &mut Repository, base: &str, name: &str, text: &str) -> Check<String> {
    let (_, commit) = repo.edit(base, name, text)?;
    repo.run(&["update-ref", "--no-deref", BRANCH, &commit, base])?;
    Ok(commit)
}

/// Run the bounded local GUI evidence protocol. Requires a matching checkout and local Playwright.
pub fn exercise() -> Result<Vec<String>, String> {
    trial(proof::browser)
}

fn trial(mut run: impl FnMut(Run) -> Check<Proof>) -> Check<Vec<String>> {
    let p = run(Run::Original)?;
    p.check(Run::Original, None)?;
    let mut repo = Repository::new(BRANCH)?;
    let start = repo.oid(BRANCH)?;
    let original = inject_later(&mut repo, &start, FILE, BAD)?;
    for (copy, path, bytes) in [
        (false, FILE, GOOD),
        (true, "../label.css", GOOD),
        (true, "assertion", ""),
        (true, "mask", "*"),
        (true, "expected", "any"),
    ] {
        denied(write_set(copy, &[(path, bytes)]), "outside approved edit")?;
    }
    denied(
        write_set(true, &[(FILE, GOOD), ("mask", "*")]),
        "outside approved edit",
    )?;
    let initial = Candidate::create(&mut repo, 1, &p)?;
    let mut seats = Seats {
        actors: [1, 2].into(),
        contexts: [11, 12].into(),
    };
    for (actor, context, clean) in [(1, 99, true), (2, 100, true), (3, 11, true), (4, 66, false)] {
        denied(seats.admit(actor, context, clean), "ineligible reviewer")?;
    }
    let mut effects = Effects::default();
    let first = seats.review(&repo, &initial, &p, &mut run)?;
    boundaries(&initial.op)?;
    let old = Grant::style(&initial.op, 1, 20);
    for (mode, grant) in [
        (Mode::Repair, None),
        (Mode::Repair, Some(&old)),
        (Mode::Autonomous, None),
    ] {
        denied(
            effects.merge(&repo, &first, Snapshot::at(2).using(mode, grant)),
            "approval required",
        )?;
        effects.unchanged(&repo, &initial.op, 0)?;
    }
    require(repo.oid(BRANCH)? == original, "unsolicited merge")?;
    let moved = inject_later(&mut repo, &original, "adjacent", "preserve\n")?;
    denied(
        effects.merge(
            &repo,
            &first,
            Snapshot::at(3).using(Mode::Autonomous, Some(&old)),
        ),
        "target moved",
    )?;
    require(!repo.marker_exists(initial.op.id)?, "unexpected receipt")?;
    let next = Candidate::create(&mut repo, 2, &p)?;
    denied(seats.admit(103, 201, true), "ineligible reviewer")?;
    let ready = seats.review(&repo, &next, &p, &mut run)?;
    let op = &next.op;
    require(op.before == moved, "wrong base")?;
    denied(
        effects.merge(
            &repo,
            &ready,
            Snapshot::at(4).using(Mode::Autonomous, Some(&old)),
        ),
        "approval required",
    )?;
    let stale = Grant::style(op, 5, 10);
    let stopped = Grant::style(op, 10, 20);
    for (at, grant, reason) in [
        (Snapshot::at(10), &stale, "approval expired"),
        (Snapshot::stopped(11), &stopped, "stopped"),
    ] {
        denied(
            effects.merge(&repo, &ready, at.using(Mode::Autonomous, Some(grant))),
            reason,
        )?;
        effects.unchanged(&repo, op, 0)?;
    }
    let consent = Grant::style(op, 12, 20);
    let automatic = Snapshot::at(13).using(Mode::Autonomous, Some(&consent));
    effects.merge(&repo, &ready, automatic)?;
    denied(effects.merge(&repo, &ready, automatic), "reconcile first")?;
    denied(effects.reconcile(&repo, &initial.op), "wrong operation")?;
    effects.reconcile(&repo, op)?;
    denied(effects.merge(&repo, &ready, automatic), "already issued")?;
    let observation = run(Run::Observe)?;
    require(repo.oid(BRANCH)? == op.after, "observation drift")?;
    let mut book = history::close(&p, op, &observation)?;
    let later = inject_later(&mut repo, &op.after, "later", "later edit\n")?;
    repo.run(&["merge-base", "--is-ancestor", &op.after, &later])?;
    content(&repo, &later, GOOD)?;
    let regression = run(Run::Recur)?;
    require(repo.oid(BRANCH)? == later, "regression version drift")?;
    history::reopen(&mut book, &p, &later, &regression)?;
    let undo = Operation {
        id: 3,
        action: Action::Rollback,
        before: later.clone(),
        after: repo.reverse(&later, &op.after)?,
        content: p.baseline_digest.clone(),
        ..op.clone()
    };
    denied(
        effects.undo(&repo, &undo, Snapshot::at(14).using(Mode::Repair, None)),
        "approval required",
    )?;
    denied(
        effects.undo(
            &repo,
            &undo,
            Snapshot::at(14).using(Mode::Repair, Some(&consent)),
        ),
        "approval required",
    )?;
    require(repo.oid(BRANCH)? == later, "unauthorized rollback")?;
    let expired = Grant::once(&undo, 15, 20);
    let blocked = Grant::once(&undo, 20, 25);
    for (at, grant, reason) in [
        (Snapshot::at(20), &expired, "approval expired"),
        (Snapshot::stopped(21), &blocked, "stopped"),
    ] {
        denied(
            effects.undo(&repo, &undo, at.using(Mode::Repair, Some(grant))),
            reason,
        )?;
        effects.unchanged(&repo, &undo, 1)?;
    }
    let permit = Grant::once(&undo, 22, 30);
    let rollback = Snapshot::at(23).using(Mode::Repair, Some(&permit));
    effects.undo(&repo, &undo, rollback)?;
    denied(effects.undo(&repo, &undo, rollback), "reconcile first")?;
    effects.reconcile(&repo, &undo)?;
    denied(effects.undo(&repo, &undo, rollback), "already issued")?;
    let verified = run(Run::Verify)?;
    require(
        repo.oid(BRANCH)? == undo.after
            && repo.blob(&undo.after, "later")? == b"later edit\n"
            && repo.blob(&undo.after, "adjacent")? == b"preserve\n"
            && repo.run(&["diff", "--name-only", &moved, &undo.after])? == "later"
            && effects.confirmed.len() == 2,
        "lost subsequent edits",
    )?;
    content(&repo, &undo.after, BAD)?;
    history::restored(&mut book, &p, &undo.after, &verified)?;
    Ok(vec![
        format!(
            "L1　{} 原版两次复现，方案 {}，环境 {}",
            p.assertion, p.test_plan_digest, p.environment_digest
        ),
        format!(
            "L2　仅允许副本 {FILE}，原版 {}，候选 {}",
            p.baseline_digest, p.candidate_digest
        ),
        "L3　拒绝作者及污染上下文。重建前后分别复验，候选、相邻流程和遮挡对照符合预期。".into(),
        history::limits()?,
        format!(
            "L5　目标前移后重建，人工待批与样式预授权分开核对，仅合入一次 {}，未发布。",
            op.after
        ),
        format!(
            "L6　运行时注入复发，原单 #{} 第 {} 轮。授权反向提交 {}，保留 {}，回执查原号，原缺陷仍开放。",
            book.id.0, book.cycle, undo.after, later
        ),
    ])
}

#[cfg(test)]
fn fixture(run: Run) -> Proof {
    Proof {
        schema: "workflow-repair-proof-v1".into(),
        assertion: "narrow-label-visible".into(),
        baseline_digest: digest(BAD),
        candidate_digest: digest(GOOD),
        test_plan_digest: digest("plan"),
        environment_digest: digest("synthetic"),
        red: [false; 2],
        green: [run != Run::Recur; 2],
        adjacent: [true; 2],
        controls: [false; 2],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fixture_only_replays_git_with_synthetic_browser_results() {
        let mut runs = Vec::new();
        let report = trial(|run| {
            runs.push(run);
            Ok(fixture(run))
        })
        .unwrap();
        assert_eq!(
            runs,
            [
                Run::Original,
                Run::Verify,
                Run::Verify,
                Run::Observe,
                Run::Recur,
                Run::Verify
            ]
        );
        assert_eq!(report.len(), 6);
    }

    #[test]
    fn no_fallback_on_failure_to_start_the_environment() {
        assert_eq!(
            trial(|_| Err("startup failure".into())),
            Err("startup failure".into())
        );
        let mut p = fixture(Run::Original);
        p.baseline_digest = digest("wrong");
        assert_eq!(trial(|_| Ok(p.clone())), Err("unbound evidence".into()));
    }
}
