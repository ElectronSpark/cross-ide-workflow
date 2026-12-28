//! Process-local leases for worktrees created under the private Git fixture.
//! An external editor can still change files. These checks confer no OS permissions.
use super::{Check, Part, blocked, git::Repository, require};
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

mod inspection;
pub(super) use inspection::journal::{ResumedCheckout, require_unjournaled};

#[derive(Clone, Copy)]
struct Holder {
    owner: u64,
    generation: u64,
    fence: u64,
}

struct Claim<'a> {
    job: u64,
    owner: u64,
    branch: &'a str,
    base: &'a str,
    parts: BTreeSet<Part>,
    until: Instant,
}

struct Lease {
    job: u64,
    owner: u64,
    branch: String,
    base: String,
    parts: BTreeSet<Part>,
    until: Instant,
    dir: PathBuf,
    identity: Vec<u8>,
    head: String,
    revoked: bool,
    released: bool,
    writes: BTreeMap<u64, Receipt>,
}

#[derive(PartialEq, Eq)]
struct Edit {
    part: Part,
    before: Vec<u8>,
    after: Vec<u8>,
}

struct Receipt {
    edit: Edit,
    head: String,
}

static GENERATION: AtomicU64 = AtomicU64::new(0);

fn allocate_generation(floor: u64) -> Option<u64> {
    GENERATION
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.max(floor).checked_add(1)
        })
        .ok()
        .map(|previous| previous.max(floor) + 1)
}

struct Leases {
    generation: u64,
    next_fence: u64,
    stopped: bool,
    rows: BTreeMap<u64, Lease>,
}

impl Leases {
    fn held(&mut self, holder: Holder) -> Check<&mut Lease> {
        require(holder.generation == self.generation, "invalid holder")?;
        let lease = self.rows.get_mut(&holder.fence).ok_or("invalid holder")?;
        require(
            lease.owner == holder.owner && !lease.released,
            "invalid holder",
        )?;
        Ok(lease)
    }
}

// The single mutable borrow serializes the conflict check and checkout. The
// registry is bound to one newly-created repo for its entire lifetime.
struct Lab<'a> {
    repo: &'a mut Repository,
    leases: Leases,
}

impl<'a> Lab<'a> {
    fn new(repo: &'a mut Repository) -> Check<Self> {
        let generation = allocate_generation(0).ok_or("generation exhausted")?;
        Ok(Self {
            repo,
            leases: Leases {
                generation,
                next_fence: 0,
                stopped: false,
                rows: BTreeMap::new(),
            },
        })
    }

    fn claim(&mut self, claim: Claim<'_>) -> Check<Holder> {
        require_unjournaled(self.repo)?;
        self.claim_checked(claim, None)
    }

    fn preflight_claim(&self, claim: &Claim<'_>) -> Check<u64> {
        require(
            claim.job != 0
                && claim.owner != 0
                && !claim.parts.is_empty()
                && !self.leases.stopped
                && claim.until > Instant::now(),
            "invalid lease",
        )?;
        require(
            claim
                .branch
                .strip_prefix("refs/heads/")
                .is_some_and(|name| {
                    name.split('/').all(|part| {
                        !part.is_empty()
                            && part
                                .bytes()
                                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
                    })
                }),
            "invalid branch",
        )?;
        self.repo.run(&["check-ref-format", claim.branch])?;
        require(self.repo.oid(claim.branch)? == claim.base, "base moved")?;
        require(
            self.leases
                .rows
                .values()
                .filter(|lease| !lease.released)
                .all(|lease| lease.branch != claim.branch && lease.parts.is_disjoint(&claim.parts)),
            "lease overlap",
        )?;
        self.leases
            .next_fence
            .checked_add(1)
            .ok_or("fence exhausted".into())
    }

    fn claim_checked(&mut self, claim: Claim<'_>, tree: Option<usize>) -> Check<Holder> {
        self.claim_with_checkout(claim, |repo, base| {
            let tree = match tree {
                Some(tree) => tree,
                None => repo.next_checkout_number()?,
            };
            repo.checkout_at(base, tree)
        })
    }

    fn claim_resumed(&mut self, claim: Claim<'_>, reservation: ResumedCheckout) -> Check<Holder> {
        self.claim_with_checkout(claim, |repo, base| repo.checkout_resumed(base, reservation))
    }

    fn claim_with_checkout(
        &mut self,
        claim: Claim<'_>,
        checkout: impl FnOnce(&mut Repository, &str) -> Check<PathBuf>,
    ) -> Check<Holder> {
        let fence = self.preflight_claim(&claim)?;
        let dir = checkout(self.repo, claim.base)?;
        let identity = self.repo.lease_identity(&dir)?;
        self.repo.unchanged(&dir, claim.base)?;
        self.leases.rows.insert(
            fence,
            Lease {
                job: claim.job,
                owner: claim.owner,
                branch: claim.branch.into(),
                base: claim.base.into(),
                parts: claim.parts,
                until: claim.until,
                dir,
                identity,
                head: claim.base.into(),
                revoked: false,
                released: false,
                writes: BTreeMap::new(),
            },
        );
        self.leases.next_fence = fence;
        Ok(Holder {
            owner: claim.owner,
            generation: self.leases.generation,
            fence,
        })
    }

    fn write(&mut self, holder: Holder, request: u64, edit: Edit) -> Check<String> {
        require(
            !self.leases.stopped && request != 0,
            "writes stopped or invalid request",
        )?;
        let lease = self.leases.held(holder)?;
        require(
            !lease.revoked && Instant::now() < lease.until,
            "lease not writable",
        )?;
        require(lease.parts.contains(&edit.part), "outside write set")?;
        match self.repo.oid(&lease.branch) {
            Ok(current) if current == lease.base => {}
            Ok(_) => {
                lease.revoked = true;
                return Err("base moved".into());
            }
            Err(error) => {
                lease.revoked = true;
                return Err(error);
            }
        }
        require(
            self.repo.lease_identity(&lease.dir)? == lease.identity,
            "workspace drift",
        )?;
        self.repo.unchanged(&lease.dir, &lease.head)?;
        if let Some(receipt) = lease.writes.get(&request) {
            require(receipt.edit == edit, "request conflict")?;
            return Ok(receipt.head.clone());
        }
        let name = edit.part.name();
        require(
            self.repo.blob(&lease.head, name)? == edit.before,
            "original bytes changed",
        )?;
        require(edit.before != edit.after, "empty edit")?;
        require(Instant::now() < lease.until, "lease not writable")?;
        // Any I/O or Git error after starting leaves the checkout held and fenced.
        lease.revoked = true;
        let committed = self
            .repo
            .commit_lease_edit(&lease.dir, &lease.head, name, &edit.after)?;
        require(
            self.repo.lease_identity(&lease.dir)? == lease.identity,
            "workspace drift",
        )?;
        require(self.repo.oid(&lease.branch)? == lease.base, "base moved")?;
        self.repo.unchanged(&lease.dir, &committed)?;
        lease.head = committed.clone();
        lease.writes.insert(
            request,
            Receipt {
                edit,
                head: committed.clone(),
            },
        );
        lease.revoked = false;
        Ok(committed)
    }

    fn revoke(&mut self, holder: Holder) -> Check<()> {
        self.leases.held(holder)?.revoked = true;
        Ok(())
    }

    fn release(&mut self, holder: Holder, job: u64, stopped: bool) -> Check<()> {
        let lease = self.leases.held(holder)?;
        require(lease.job == job, "invalid holder")?;
        require(stopped, "writer not stopped")?;
        require(
            self.repo.lease_identity(&lease.dir)? == lease.identity,
            "workspace drift",
        )?;
        self.repo.unchanged(&lease.dir, &lease.head)?;
        lease.released = true;
        Ok(())
    }
}

pub(super) fn exercise(repo: &mut Repository, branch: &str) -> Check<()> {
    let base = repo.oid(branch)?;
    let other = "refs/heads/lease-exercise";
    repo.run(&["update-ref", other, &base, ""])?;
    let mut lab = Lab::new(repo)?;
    let claim = |branch, part| Claim {
        job: 1,
        owner: 2,
        branch,
        base: &base,
        parts: [part].into(),
        until: Instant::now() + Duration::from_secs(120),
    };
    let edit = |before: &[u8], after: &[u8]| Edit {
        part: Part::Left,
        before: before.to_vec(),
        after: after.to_vec(),
    };
    let first = lab.claim(claim(branch, Part::Left))?;
    blocked(
        lab.claim(claim("refs/heads/MAIN", Part::Right)),
        "invalid branch",
    )?;
    blocked(
        lab.claim(claim("refs/heads/main.lock", Part::Right)),
        "invalid branch",
    )?;
    blocked(lab.claim(claim(branch, Part::Right)), "lease overlap")?;
    blocked(lab.claim(claim(other, Part::Left)), "lease overlap")?;
    let second = lab.claim(Claim {
        job: 3,
        owner: 4,
        ..claim(other, Part::Right)
    })?;
    let first_snapshot = inspection::freeze(&lab, first)?;
    let second_snapshot = inspection::freeze(&lab, second)?;
    let right_edit = |before: &[u8], after: &[u8]| Edit {
        part: Part::Right,
        before: before.to_vec(),
        after: after.to_vec(),
    };
    let right_before = lab.repo.blob(&base, "right")?;
    blocked(
        lab.write(first, 1, right_edit(&right_before, b"5\n")),
        "outside write set",
    )?;
    blocked(
        lab.write(Holder { owner: 8, ..first }, 1, edit(b"6\n", b"7\n")),
        "invalid holder",
    )?;
    let before = lab.repo.blob(&base, "left")?;
    let dir = lab.leases.held(first)?.dir.clone();
    lab.repo.git(&dir, &["symbolic-ref", "HEAD", branch])?;
    blocked(
        lab.write(first, 1, edit(&before, b"7\n")),
        "lease HEAD must be detached",
    )?;
    blocked(lab.release(first, 1, true), "lease HEAD must be detached")?;
    require(
        lab.repo.oid(branch)? == base
            && std::fs::read(dir.join("left")).map_err(|e| e.to_string())? == before,
        "attached rejection changed branch or file",
    )?;
    lab.repo
        .git(&dir, &["update-ref", "--no-deref", "HEAD", &base])?;
    blocked(
        lab.write(first, 1, edit(b"wrong", b"7\n")),
        "original bytes changed",
    )?;
    lab.leases.stopped = true;
    blocked(
        lab.write(first, 1, edit(&before, b"7\n")),
        "writes stopped or invalid request",
    )?;
    lab.leases.stopped = false;
    #[cfg(any(unix, windows))]
    let alias = {
        let file = lab.leases.held(first)?.dir.join("left");
        let alias = lab.leases.held(second)?.dir.join("hardlink-evidence");
        std::fs::hard_link(&file, &alias).map_err(|e| e.to_string())?;
        alias
    };
    #[cfg(unix)]
    {
        blocked(
            lab.write(first, 1, edit(&before, b"7\n")),
            "workspace drift",
        )?;
        require(
            std::fs::read(&alias).map_err(|e| e.to_string())? == before,
            "link changed",
        )?;
        std::fs::remove_file(alias).map_err(|e| e.to_string())?;
    }
    let head = lab.write(first, 1, edit(&before, b"7\n"))?;
    #[cfg(windows)]
    {
        require(
            std::fs::read(&alias).map_err(|e| e.to_string())? == before,
            "link changed",
        )?;
        std::fs::remove_file(alias).map_err(|e| e.to_string())?;
    }
    let second_head = lab.write(second, 1, right_edit(&right_before, b"5\n"))?;
    require(
        lab.write(first, 1, edit(&before, b"7\n"))? == head
            && lab.repo.blob(&second_head, "right")? == b"5\n"
            && lab.repo.blob(&second_head, "left")? == before
            && lab.repo.blob(&head, "right")? == right_before
            && lab.repo.blob(&head, "left")? == b"7\n"
            && lab.repo.oid(branch)? == base
            && lab.repo.oid(other)? == base,
        "lease write escaped checkout",
    )?;
    blocked(
        lab.write(first, 1, edit(&before, b"8\n")),
        "request conflict",
    )?;
    lab.repo.run(&["update-ref", branch, &head, &base])?;
    blocked(lab.write(first, 2, edit(b"7\n", b"8\n")), "base moved")?;
    lab.repo.run(&["update-ref", branch, &base, &head])?;
    blocked(
        lab.write(first, 2, edit(b"7\n", b"8\n")),
        "lease not writable",
    )?;
    blocked(lab.claim(claim(branch, Part::Left)), "lease overlap")?;
    lab.revoke(first)?;
    blocked(
        lab.write(first, 2, edit(b"7\n", b"8\n")),
        "lease not writable",
    )?;
    blocked(lab.release(first, 1, false), "writer not stopped")?;
    let untracked = lab.leases.held(first)?.dir.join("external");
    std::fs::write(&untracked, b"draft").map_err(|e| e.to_string())?;
    blocked(lab.release(first, 1, true), "workspace drift")?;
    require(
        std::fs::read(&untracked).map_err(|e| e.to_string())? == b"draft",
        "external edit lost",
    )?;
    std::fs::remove_file(untracked).map_err(|e| e.to_string())?;
    blocked(lab.claim(claim(branch, Part::Left)), "lease overlap")?;
    lab.release(first, 1, true)?;
    lab.leases.held(second)?.until = Instant::now();
    blocked(
        lab.write(second, 2, right_edit(b"5\n", b"6\n")),
        "lease not writable",
    )?;
    blocked(lab.claim(claim(other, Part::Right)), "lease overlap")?;
    let renewed = lab.claim(claim(branch, Part::Left))?;
    let renewed_snapshot = inspection::freeze(&lab, renewed)?;
    let (journal, anchor) = inspection::journal::Journal::create(lab.repo)?;
    let ticket = journal.register(&renewed_snapshot)?;
    let review_generation = journal.begin(&ticket, 1)?;
    drop(journal);
    require(renewed.fence > second.fence, "stale fence reused")?;
    blocked(lab.write(first, 2, edit(&before, b"8\n")), "invalid holder")?;
    lab.release(renewed, 1, true)?;
    lab.release(second, 3, true)?;
    require(
        lab.leases.rows[&first.fence].writes[&1].head == head,
        "receipt lost",
    )?;
    // The new registry reuses the fence sequence, owner and job.
    lab.leases.stopped = true;
    let first_stopped = inspection::stopped(&lab, first)?;
    let second_stopped = inspection::stopped(&lab, second)?;
    let renewed_stopped = inspection::stopped(&lab, renewed)?;
    let journal = inspection::journal::Journal::open(lab.repo, &anchor)?;
    require(
        journal.begin(&ticket, 1)? == review_generation
            && journal.review(lab.repo, &ticket, 1, &renewed_stopped)?
                == inspection::journal::Outcome::Recorded(inspection::Finding::CleanStopped)
            && journal.review(lab.repo, &ticket, 1, &renewed_stopped)?
                == (inspection::journal::Outcome::Replay {
                    recorded: inspection::Finding::CleanStopped,
                }),
        "lease journal did not retain the original inspection",
    )?;
    let mut next_lab = Lab::new(lab.repo)?;
    let replacement = || claim(branch, Part::Left);
    require(
        journal.claim_generation(&replacement())? == Some(renewed.generation)
            && journal
                .claim_prepared(renewed.generation, &replacement())?
                .is_none(),
        "original lease generation could not be recovered",
    )?;
    require(
        journal
            .settle_unstarted(next_lab.repo, renewed.generation, &replacement())
            .is_err(),
        "registered lease could be settled as unstarted",
    )?;
    require(
        journal
            .claim_generation_after(renewed.generation, &replacement())
            .is_err(),
        "registered lease was accepted as a settled lookup anchor",
    )?;
    require(
        journal.replacement_prepared(&ticket, 1)?.is_none(),
        "unclaimed replacement exposed a pending phase",
    )?;
    require(
        journal
            .resume_prepared_replacement(&mut next_lab, &ticket, 1, &renewed_stopped, replacement())
            .is_err(),
        "unclaimed replacement was allowed to resume",
    )?;
    let next = journal.replace_once(&mut next_lab, &ticket, 1, &renewed_stopped, replacement())?;
    require(
        journal
            .resume_prepared_replacement(&mut next_lab, &ticket, 1, &renewed_stopped, replacement())
            .is_err(),
        "recorded replacement was allowed to resume",
    )?;
    require(
        journal.replacement_prepared(&ticket, 1)?.is_none(),
        "recorded replacement exposed a pending phase",
    )?;
    let inspection::journal::ReplacementStatus::Recorded(next_ticket) =
        journal.replacement_status(&ticket, 1)?
    else {
        return Err("replacement receipt missing".into());
    };
    require(
        journal
            .registered_ticket(renewed.generation, &replacement())?
            .as_ref()
            == Some(&ticket)
            && journal
                .registered_ticket(next.generation, &replacement())?
                .as_ref()
                == Some(&next_ticket)
            && ticket != next_ticket,
        "original and replacement inspection tickets did not match their generations",
    )?;
    require(
        journal
            .replace_once(&mut next_lab, &ticket, 1, &renewed_stopped, replacement())
            .is_err(),
        "replacement was not recorded exactly once",
    )?;
    require(
        next.fence == first.fence && next.owner == first.owner,
        "wrong generation fixture",
    )?;
    require(
        inspection::inspect(&next_lab, &first_snapshot, &first_stopped)
            == inspection::Finding::Retain
            && inspection::inspect(&next_lab, &second_snapshot, &second_stopped)
                == inspection::Finding::Retain
            && inspection::inspect(&next_lab, &renewed_snapshot, &renewed_stopped)
                == inspection::Finding::CleanStopped,
        "lease inventory did not preserve changed checkouts",
    )?;
    blocked(
        next_lab.write(first, 1, edit(&before, b"8\n")),
        "invalid holder",
    )?;
    blocked(next_lab.revoke(first), "invalid holder")?;
    blocked(next_lab.release(first, 1, true), "invalid holder")?;
    require(
        journal.replacement_site(next_lab.repo, &ticket, 1)?
            == inspection::journal::ReplacementSite::RegisteredAtBase,
        "replacement checkout was not observed at its planned base",
    )?;
    require(
        journal.claim_site(next_lab.repo, next.generation, &replacement())?
            == Some(inspection::journal::ReplacementSite::RegisteredAtBase),
        "registered lease site was not observed at its base",
    )?;
    next_lab.write(next, 1, edit(&before, b"8\n"))?;
    require(
        journal.replacement_site(next_lab.repo, &ticket, 1)?
            == inspection::journal::ReplacementSite::Retain,
        "replacement checkout changes were not preserved",
    )?;
    next_lab.release(next, 1, true)?;
    let registration = next_lab.repo.run(&["worktree", "list", "--porcelain"])?;
    let Lab { repo, .. } = next_lab;
    let mut empty = Lab::new(repo)?;
    require(
        journal.claim_new(&mut empty, replacement()).is_err()
            && empty.leases.rows.is_empty()
            && empty.repo.run(&["worktree", "list", "--porcelain"])? == registration,
        "journal allowed the completed replacement to be claimed again",
    )?;
    Ok(())
}
