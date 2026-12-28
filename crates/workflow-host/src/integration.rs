//! S5b exercise. All input, approvals and worktrees belong to a disposable fixture.
pub(crate) mod git;
mod leases;
mod release;
use git::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::PathBuf;

type Check<T> = Result<T, String>;

fn require(ok: bool, reason: &str) -> Check<()> {
    if ok { Ok(()) } else { Err(reason.into()) }
}

fn blocked<T>(result: Check<T>, expected: &str) -> Check<()> {
    match result {
        Err(reason) if reason == expected => Ok(()),
        Err(other) => Err(format!("expected {expected}, got {other}")),
        Ok(_) => Err(format!("missing rejection: {expected}")),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
struct Goal {
    branch: &'static str,
    revision: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize)]
enum Action {
    Merge,
    Revert,
    Publish,
    Rollback,
}

#[derive(Clone, PartialEq, Eq, Debug, serde::Serialize)]
struct Operation {
    id: u32,
    action: Action,
    goal: Goal,
    before: String,
    after: String,
    tree: String,
}

// Fixture approvals are exact snapshots. An approval for one effect cannot
// authorize a different action, operation number, revision or commit.
struct Approval(Operation);

impl Operation {
    fn authorize(&self, goal: Goal, grant: Option<&Approval>) -> Check<()> {
        require(self.goal == goal, "goal changed")?;
        require(grant.is_some_and(|g| g.0 == *self), "approval required")
    }
}

// The fixture permits exactly two canonical files within one repository.
// Paths to the linked checkouts are deliberately absent from the key.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Left,
    Right,
}

impl Part {
    fn name(self) -> &'static str {
        match self {
            Part::Left => "left",
            Part::Right => "right",
        }
    }
}

#[derive(Default)]
struct Claims {
    serial: u32,
    active: BTreeMap<Part, u32>,
    paused: BTreeSet<u32>,
}

struct Line {
    part: Part,
    ticket: u32,
    dir: PathBuf,
    commit: String,
}

impl Claims {
    fn prepare(
        &mut self,
        repo: &mut Repository,
        base: &str,
        part: Part,
        text: &str,
    ) -> Check<Line> {
        require(!self.active.contains_key(&part), "overlap")?;
        self.serial += 1;
        self.active.insert(part, self.serial);
        let (dir, commit) = repo.edit(base, part.name(), text)?;
        Ok(Line {
            part,
            ticket: self.serial,
            dir,
            commit,
        })
    }

    fn owner(&self, line: &Line) -> Check<()> {
        require(
            self.active.get(&line.part) == Some(&line.ticket),
            "expired ticket",
        )
    }

    fn check(&self, line: &Line) -> Check<()> {
        self.owner(line)?;
        require(!self.paused.contains(&line.ticket), "rebuild required")
    }

    fn retire(&mut self, line: &Line, stopped: bool) -> Check<()> {
        self.owner(line)?;
        require(stopped, "writer not stopped")?;
        self.paused.remove(&line.ticket);
        self.active.remove(&line.part);
        Ok(())
    }
}

struct Candidate<'a> {
    op: Operation,
    lines: [&'a Line; 2],
}

struct Review(String);
struct Accepted<'a>(&'a Candidate<'a>);

impl<'a> Candidate<'a> {
    fn combine(
        repo: &Repository,
        claims: &Claims,
        id: u32,
        goal: Goal,
        lines: [&'a Line; 2],
    ) -> Check<Self> {
        let base = repo.oid(goal.branch)?;
        require(lines[0].part != lines[1].part, "duplicate line")?;
        for line in lines {
            claims.check(line)?;
            let source = &line.commit;
            require(repo.oid(&format!("{source}^"))? == base, "base mismatch")?;
            require(
                repo.run(&["diff", "--name-only", &base, source])? == line.part.name(),
                "write outside claim",
            )?;
            repo.unchanged(&line.dir, source)?;
            require(repo.sum(source)? <= 10, "line regression")?;
        }
        let [a, b] = lines;
        let tree = repo.run(&["merge-tree", "--write-tree", &a.commit, &b.commit])?;
        // Squash into a single-parent commit, so a later revert has one unambiguous delta.
        let message = format!(
            "integration {id} {} v{}\n{}:{}\n{}:{}",
            goal.branch, goal.revision, a.ticket, a.commit, b.ticket, b.commit
        );
        let after = repo.run(&["commit-tree", &tree, "-p", &base, "-m", &message])?;
        let op = Operation {
            id,
            action: Action::Merge,
            goal,
            before: base,
            after,
            tree,
        };
        Ok(Self { op, lines })
    }

    fn accept(&'a self, repo: &Repository, review: Option<&Review>) -> Check<Accepted<'a>> {
        require(repo.sum(&self.op.after)? <= 10, "combined regression")?;
        require(
            review.is_some_and(|r| r.0 == self.op.after),
            "review required",
        )?;
        Ok(Accepted(self))
    }
}

impl Accepted<'_> {
    fn merge(
        &self,
        repo: &mut Repository,
        claims: &mut Claims,
        goal: Goal,
        grant: Option<&Approval>,
    ) -> Check<()> {
        let op = &self.0.op;
        op.authorize(goal, grant)?;
        for line in self.0.lines {
            claims.check(line)?;
            repo.unchanged(&line.dir, &line.commit).inspect_err(|_| {
                claims.paused.extend(self.0.lines.map(|item| item.ticket));
            })?;
        }
        repo.cas(op)
    }
}

fn revert(
    repo: &mut Repository,
    merged: &Operation,
    op: &Operation,
    grant: Option<&Approval>,
) -> Check<()> {
    op.authorize(merged.goal, grant)?;
    require(
        op.action == Action::Revert && merged.action == Action::Merge,
        "wrong action",
    )?;
    repo.observe(merged)?;
    require(
        repo.oid(&format!("{}^", op.after))? == op.before
            && repo.oid(&format!("{}^{{tree}}", op.after))? == op.tree,
        "invalid reverse commit",
    )?;
    // Verify the exact inverse diff. A later edit to either file must block automatic revert.
    let changes = |a: &str, b: &str| repo.run(&["diff", "--binary", "--full-index", a, b]);
    require(
        changes(&merged.before, &merged.after)? == changes(&op.after, &op.before)?,
        "not an exact inverse",
    )?;
    repo.cas(op)
}

/// Run H3–H6 with a new local Git fixture. No remotes, repository paths or real grants.
pub fn exercise() -> Result<Vec<String>, String> {
    let goal = Goal {
        branch: "refs/heads/main",
        revision: 1,
    };
    let mut repo = Repository::new(goal.branch)?;
    let mut claims = Claims::default();
    let base = repo.oid(goal.branch)?;
    let left = claims.prepare(&mut repo, &base, Part::Left, "6\n")?;
    blocked(
        claims.prepare(&mut repo, &base, Part::Left, "4\n"),
        "overlap",
    )?;
    let first = claims.prepare(&mut repo, &base, Part::Right, "6\n")?;
    let bad = Candidate::combine(&repo, &claims, 1, goal, [&left, &first])?;
    let stale = Review(bad.op.after.clone());
    blocked(bad.accept(&repo, Some(&stale)), "combined regression")?;
    require(repo.oid(goal.branch)? == base, "regression reached branch")?;
    claims.retire(&first, true)?;
    let corrected = claims.prepare(&mut repo, &base, Part::Right, "4\n")?;
    let fixed = Candidate::combine(&repo, &claims, 2, goal, [&left, &corrected])?;
    blocked(fixed.accept(&repo, None), "review required")?;
    blocked(fixed.accept(&repo, Some(&stale)), "review required")?;
    let review = Review(fixed.op.after.clone());
    let accepted = fixed.accept(&repo, Some(&review))?;
    let grant = Approval(fixed.op.clone());
    let next = Goal {
        revision: 2,
        ..goal
    };
    let other = Goal {
        branch: "refs/heads/other",
        ..goal
    };
    repo.run(&["update-ref", other.branch, &base, ""])?;
    blocked(
        accepted.merge(&mut repo, &mut claims, next, Some(&grant)),
        "goal changed",
    )?;
    blocked(
        accepted.merge(&mut repo, &mut claims, other, Some(&grant)),
        "goal changed",
    )?;
    require(repo.oid(other.branch)? == base, "wrong branch changed")?;
    let (_, moved) = repo.edit(&base, "adjacent", "prior\n")?;
    repo.run(&["update-ref", goal.branch, &moved, &base])?;
    blocked(
        accepted.merge(&mut repo, &mut claims, goal, Some(&grant)),
        "target moved",
    )?;
    require(
        !repo.marker_exists(fixed.op.id)? && repo.oid(goal.branch)? == moved,
        "partial CAS",
    )?;
    claims.retire(&left, true)?;
    let new_left = claims.prepare(&mut repo, &moved, Part::Left, "6\n")?;
    blocked(
        Candidate::combine(&repo, &claims, 3, next, [&new_left, &corrected]),
        "base mismatch",
    )?;
    claims.retire(&corrected, true)?;
    let new_right = claims.prepare(&mut repo, &moved, Part::Right, "4\n")?;
    let frozen = Candidate::combine(&repo, &claims, 4, next, [&new_left, &new_right])?;
    blocked(frozen.accept(&repo, Some(&review)), "review required")?;
    let checked = frozen.accept(&repo, Some(&Review(frozen.op.after.clone())))?;
    let grant = Approval(frozen.op.clone());
    let external = new_left.dir.join("left");
    fs::write(&external, "editor\n").map_err(|e| e.to_string())?;
    blocked(
        checked.merge(&mut repo, &mut claims, next, Some(&grant)),
        "workspace drift",
    )?;
    blocked(
        checked.merge(&mut repo, &mut claims, next, Some(&grant)),
        "rebuild required",
    )?;
    let untracked = new_right.dir.join("notes");
    fs::write(&untracked, "draft").map_err(|e| e.to_string())?;
    blocked(
        repo.unchanged(&new_right.dir, &new_right.commit),
        "workspace drift",
    )?;
    blocked(claims.retire(&new_left, false), "writer not stopped")?;
    claims.retire(&new_left, true)?;
    claims.retire(&new_right, true)?;
    blocked(
        checked.merge(&mut repo, &mut claims, next, Some(&grant)),
        "expired ticket",
    )?;
    require(repo.oid(next.branch)? == moved, "drift overwritten")?;
    let a = claims.prepare(&mut repo, &moved, Part::Left, "6\n")?;
    let b = claims.prepare(&mut repo, &moved, Part::Right, "4\n")?;
    let final_pair = Candidate::combine(&repo, &claims, 5, next, [&a, &b])?;
    let op = &final_pair.op;
    let ready = final_pair.accept(&repo, Some(&Review(op.after.clone())))?;
    blocked(
        ready.merge(&mut repo, &mut claims, next, None),
        "approval required",
    )?;
    blocked(
        ready.merge(&mut repo, &mut claims, next, Some(&grant)),
        "approval required",
    )?;
    blocked(
        release::VerifiedMerge::reconcile(&mut repo, op, next),
        "release tip changed",
    )?;
    ready.merge(&mut repo, &mut claims, next, Some(&Approval(op.clone())))?;
    // Drop the response. The observer must reconstruct the effect from the original ID.
    let wrong = Operation {
        action: Action::Revert,
        ..op.clone()
    };
    blocked(repo.cas(op), "reconcile first")?;
    blocked(repo.reconcile(&wrong), "wrong operation")?;
    blocked(repo.observe(&wrong), "wrong receipt")?;
    let mut releases = release::Endpoint::new(&op.before);
    {
        let verified = release::VerifiedMerge::reconcile(&mut repo, op, next)?;
        releases.exercise(&verified)?;
    }
    blocked(repo.cas(op), "already issued")?;
    require(
        repo.oid(next.branch)? == op.after && repo.sum(&op.after)? == 10,
        "merge not observed",
    )?;
    require(
        fs::read_to_string(external).map_err(|e| e.to_string())? == "editor\n"
            && fs::read_to_string(untracked).map_err(|e| e.to_string())? == "draft"
            && repo.run(&["show", &format!("{}:left", new_left.commit)])? == "6",
        "lost edits",
    )?;
    let (_, later) = repo.edit(&op.after, "later", "keep me\n")?;
    repo.run(&["update-ref", next.branch, &later, &op.after])?;
    let reverse = repo.reverse(&later, &op.after)?;
    let undo = Operation {
        action: Action::Revert,
        id: 8,
        before: later.clone(),
        tree: repo.oid(&format!("{reverse}^{{tree}}"))?,
        after: reverse.clone(),
        goal: next,
    };
    blocked(revert(&mut repo, op, &undo, None), "approval required")?;
    blocked(
        revert(&mut repo, op, &undo, Some(&Approval(op.clone()))),
        "approval required",
    )?;
    require(repo.oid(next.branch)? == later, "unauthorized revert")?;
    revert(&mut repo, op, &undo, Some(&Approval(undo.clone())))?;
    blocked(repo.cas(&undo), "reconcile first")?;
    repo.reconcile(&undo)?;
    repo.observe(op)?;
    require(
        repo.oid(next.branch)? == reverse
            && repo.sum(&reverse)? == repo.sum(&moved)?
            && repo.oid(&format!("{reverse}^{{tree}}"))? == undo.tree
            && repo.run(&["diff", "--name-only", &moved, &reverse])? == "later"
            && repo.run(&["show", &format!("{reverse}:later")])? == "keep me"
            && releases.counts() == (1, 1),
        "later change or release history lost",
    )?;
    leases::exercise(&mut repo, next.branch)?;
    Ok(vec![
        format!("H3 blocked base/goal/branch drift and stale CAS, rebuilt from {moved}"),
        format!(
            "H4 rejected 12/10 ({} + {}), rechecked 10/10 tree {}",
            left.commit, first.commit, op.tree
        ),
        format!(
            "H5 observed merge #5 {}, revert #8 {reverse}, preserved {later}, simulated publish/rollback 1/1",
            op.after
        ),
        "H6 blocked duplicate claim and external edits, preserved both worktrees".into(),
    ])
}

#[cfg(test)]
mod tests {
    #[test]
    fn git_exercise_checks_all_four_boundaries() {
        let report = super::exercise().unwrap();
        for code in ["H3 ", "H4 ", "H5 ", "H6 "] {
            assert_eq!(report.iter().filter(|s| s.starts_with(code)).count(), 1);
        }
    }
}
