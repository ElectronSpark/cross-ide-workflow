//! Recover a registered claim when its write authority never reaches the parent.
use super::super::ReplacementSite;
use super::*;

const MAIN: &str = "refs/heads/main";
const INDEPENDENT: &str = "refs/heads/claim-child";
const LATER: &str = "refs/heads/claim-later";
const WRITTEN: &[u8] = b"retained child checkout\n";
const LIST: &[&str] = &["worktree", "list", "--porcelain", "-z"];
const REFS: &[&str] = &[
    "for-each-ref",
    "--format=%(refname) %(objectname) %(symref)",
];

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Packet {
    challenge: String,
    anchor: Anchor,
    stage: String,
}

thread_local! {
    static STAGE: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

pub(super) fn checkpoint(stage: &str, _generation: u64) {
    let Some(target) = STAGE.with(|selected| selected.get()) else {
        return;
    };
    if target != stage {
        let _ = progress(if stage == "checkout" { "tree" } else { stage });
        return;
    }
    if announce(stage).is_ok() {
        thread::sleep(Duration::from_secs(45));
    }
    std::process::exit(1);
}

fn independent(base: &str) -> Claim<'_> {
    Claim {
        job: 5,
        owner: 6,
        branch: INDEPENDENT,
        base,
        parts: [Part::Right].into(),
        until: Instant::now() + Duration::from_secs(120),
    }
}

fn cold_proposal(base: &str, part: Part) -> Claim<'_> {
    match part {
        Part::Left => Claim {
            job: 1,
            owner: 2,
            branch: MAIN,
            base,
            parts: [Part::Left].into(),
            until: Instant::now() + Duration::from_secs(120),
        },
        Part::Right => independent(base),
    }
}

pub(super) fn run_child(root: &Path) -> Check<()> {
    let mut wire = Vec::new();
    io::stdin()
        .take(4097)
        .read_to_end(&mut wire)
        .map_err(io_error)?;
    require(wire.len() <= 4096, "fixture claim packet oversized")?;
    let packet: Packet =
        serde_json::from_slice(&wire).map_err(|_| "invalid fixture claim packet")?;
    require(
        (16..=64).contains(&packet.challenge.len())
            && regular_bytes(&root.join(CHALLENGE), 64)? == packet.challenge.as_bytes(),
        "fixture parent challenge does not match",
    )?;
    let cold_stage = match packet.stage.as_str() {
        "empty-left" => Some((Part::Left, "intent")),
        "empty-right" => Some((Part::Right, "intent")),
        "empty-left-launch" => Some((Part::Left, "launch")),
        "empty-right-launch" => Some((Part::Right, "launch")),
        _ => None,
    };
    if let Some((part, stage)) = cold_stage {
        let mut repo = Repository::borrow_empty_child_source()?;
        let journal = Journal::open(&repo, &packet.anchor)?;
        let base = repo.oid(MAIN)?;
        let mut lab = Lab::new(&mut repo)?;
        STAGE.with(|selected| selected.set(Some(stage)));
        journal.claim_new(&mut lab, cold_proposal(&base, part))?;
        return Err("fixture missed the empty-source claim checkpoint".into());
    }
    let mut repo = Repository::borrow_child_checkout()?;
    progress("checkout-open")?;
    let journal = Journal::open(&repo, &packet.anchor)?;
    progress("journal-open")?;
    let base = repo.oid(INDEPENDENT)?;
    let mut lab = Lab::new(&mut repo)?;
    let stage = match packet.stage.as_str() {
        "intent" => Some("intent"),
        "launch" => Some("launch"),
        "checkout" => Some("checkout"),
        "written" => Some("written"),
        _ => return Err("unknown claim crash stage".into()),
    };
    STAGE.with(|selected| selected.set(stage));
    let holder = journal.claim_new(&mut lab, independent(&base))?;
    require(
        stage == Some("written"),
        "claim missed its selected crash point",
    )?;
    progress("leased")?;
    let before = lab.repo.blob(&base, "right")?;
    let commit = lab.write(
        holder,
        1,
        Edit {
            part: Part::Right,
            before,
            after: WRITTEN.to_vec(),
        },
    )?;
    assert_eq!(lab.repo.blob(&commit, "right")?, WRITTEN);
    announce("written")?;
    thread::sleep(Duration::from_secs(45));
    drop(journal);
    Err("fixture parent did not interrupt the claim child".into())
}

fn index(root: &Path, tree: &str) -> Check<Vec<u8>> {
    fs::read(root.join("source/.git/worktrees").join(tree).join("index")).map_err(io_error)
}

#[test]
fn interrupted_claim_recovers_a_review_ticket_without_write_authority() -> Check<()> {
    claim_crash("written")
}

fn interrupt_claim(
    repo: &Repository,
    root: &Path,
    anchor: &Anchor,
    challenge: &str,
    stage: &str,
) -> Check<()> {
    let packet = Packet {
        challenge: challenge.to_owned(),
        anchor: anchor.clone(),
        stage: stage.into(),
    };
    let mut child = FixtureChild::spawn(root, "claim", Stdio::piped())?;
    let mut input = child.0.stdin.take().ok_or("missing fixture claim pipe")?;
    serde_json::to_writer(&mut input, &packet).map_err(|_| "cannot send fixture claim packet")?;
    drop(input);
    let expected = match stage {
        "empty-left" | "empty-right" => "intent",
        "empty-left-launch" | "empty-right-launch" => "launch",
        _ => stage,
    };
    assert_eq!(child.ready()?, expected);
    assert!(Journal::open(repo, anchor).is_err());
    child.interrupt()?;

    Ok(())
}

fn claim_crash(stage: &str) -> Check<()> {
    claim_crash_case(stage, false)
}

#[test]
fn two_cold_children_stop_before_git_and_each_original_can_settle() -> Check<()> {
    for order in [[Part::Left, Part::Right], [Part::Right, Part::Left]] {
        let mut repo = Repository::new(MAIN)?;
        let base = repo.oid(MAIN)?;
        repo.run(&["update-ref", INDEPENDENT, &base, ""])?;
        let root = repo.fixture_root().to_path_buf();
        let challenge = parent_challenge(&root)?;
        let initial_refs = repo.run(REFS)?;
        let initial_registration = repo.run(LIST)?;
        let source_index = fs::read(root.join("source/.git/index")).map_err(io_error)?;
        let (journal, anchor) = Journal::create(&repo)?;
        let initial = head(&journal)?;
        drop(journal);

        let check_empty = |repo: &Repository| -> Check<()> {
            assert!(!root.join("tree-1").try_exists().map_err(io_error)?);
            assert!(!root.join("tree-2").try_exists().map_err(io_error)?);
            assert!(
                !root
                    .join("source/.git/worktrees")
                    .try_exists()
                    .map_err(io_error)?
            );
            assert_eq!(repo.next_checkout_number()?, 1);
            assert_eq!(repo.run(LIST)?, initial_registration);
            assert_eq!(repo.run(REFS)?, initial_refs);
            assert_eq!(
                fs::read(root.join("source/.git/index")).map_err(io_error)?,
                source_index
            );
            Ok(())
        };
        for stage in ["empty-left", "empty-right"] {
            interrupt_claim(&repo, &root, &anchor, &challenge, stage)?;
            check_empty(&repo)?;
        }

        let journal = Journal::open(&repo, &anchor)?;
        let prepared = head(&journal)?;
        assert_eq!(prepared.revision, initial.revision + 2);
        let [first, second] = order.map(|part| cold_proposal(&base, part));
        let first_generation = journal
            .claim_generation(&first)?
            .ok_or("first prepared claim missing")?;
        let second_generation = journal
            .claim_generation(&second)?
            .ok_or("second prepared claim missing")?;
        assert_ne!(first_generation, second_generation);
        for (generation, proposal) in [(first_generation, &first), (second_generation, &second)] {
            assert_eq!(journal.claim_prepared(generation, proposal)?, Some(true));
            assert_eq!(
                journal.claim_site(&repo, generation, proposal)?,
                Some(ReplacementSite::Absent)
            );
            assert!(journal.registered_ticket(generation, proposal).is_err());
        }
        assert_eq!(head(&journal)?, prepared);
        assert!(journal.settle_unstarted(&repo, first_generation, &first)?);
        assert_eq!(head(&journal)?.revision, prepared.revision + 1);
        assert_eq!(
            journal.claim_prepared(second_generation, &second)?,
            Some(true)
        );
        assert_eq!(
            journal.claim_site(&repo, second_generation, &second)?,
            Some(ReplacementSite::Absent)
        );
        check_empty(&repo)?;
        assert!(journal.settle_unstarted(&repo, second_generation, &second)?);
        let settled = head(&journal)?;
        assert_eq!(settled.revision, prepared.revision + 2);
        check_empty(&repo)?;
        drop(journal);

        let journal = Journal::open(&repo, &anchor)?;
        assert!(!journal.settle_unstarted(&repo, first_generation, &first)?);
        assert!(!journal.settle_unstarted(&repo, second_generation, &second)?);
        assert_eq!(head(&journal)?, settled);
        let mut lab = Lab::new(&mut repo)?;
        for (index, (part, old)) in order
            .into_iter()
            .zip([first_generation, second_generation])
            .enumerate()
        {
            let proposal = cold_proposal(&base, part);
            assert_eq!(journal.claim_generation_after(old, &proposal)?, None);
            let handle = journal.claim_new(&mut lab, cold_proposal(&base, part))?;
            assert!(handle.generation > old);
            let tree = index + 1;
            assert_eq!(
                lab.leases.held(handle)?.dir,
                root.join(format!("tree-{tree}"))
            );
            assert_eq!(
                journal
                    .registered_ticket(handle.generation, &proposal)?
                    .ok_or("new ticket missing")?
                    .tree,
                tree
            );
            assert_eq!(
                journal.claim_generation_after(old, &proposal)?,
                Some(handle.generation)
            );
            assert!(!journal.settle_unstarted(lab.repo, old, &proposal)?);
            assert!(journal.claim_generation(&proposal).is_err());
            assert_eq!(head(&journal)?.revision, settled.revision + 3 * tree as u64);
            lab.repo
                .unchanged(&root.join(format!("tree-{tree}")), &base)?;
        }
        assert_eq!(lab.repo.run(REFS)?, initial_refs);
        assert_eq!(
            fs::read(root.join("source/.git/index")).map_err(io_error)?,
            source_index
        );
    }
    Ok(())
}

#[test]
fn mixed_cold_children_only_allow_prepared_original_to_settle() -> Check<()> {
    for (stages, prepared_part, prepared_tree, unknown_part, unknown_tree) in [
        (
            ["empty-left", "empty-right-launch"],
            Part::Left,
            1,
            Part::Right,
            2,
        ),
        (
            ["empty-left-launch", "empty-right"],
            Part::Right,
            2,
            Part::Left,
            1,
        ),
    ] {
        let mut repo = Repository::new(MAIN)?;
        let base = repo.oid(MAIN)?;
        repo.run(&["update-ref", INDEPENDENT, &base, ""])?;
        let root = repo.fixture_root().to_path_buf();
        let challenge = parent_challenge(&root)?;
        let refs = repo.run(REFS)?;
        let worktrees = repo.run(LIST)?;
        let source_index = fs::read(root.join("source/.git/index")).map_err(io_error)?;
        let admin = root.join("source/.git/worktrees");
        let unknown_dir = root.join(format!("tree-{unknown_tree}"));
        let unknown_admin = admin.join(format!("tree-{unknown_tree}"));
        let (journal, anchor) = Journal::create(&repo)?;
        let initial = head(&journal)?;
        drop(journal);

        for stage in stages {
            interrupt_claim(&repo, &root, &anchor, &challenge, stage)?;
            assert!(!admin.try_exists().map_err(io_error)?);
            assert!(!root.join("tree-1").try_exists().map_err(io_error)?);
            assert!(!root.join("tree-2").try_exists().map_err(io_error)?);
            assert_eq!(repo.run(LIST)?, worktrees);
        }

        let journal = Journal::open(&repo, &anchor)?;
        let before = head(&journal)?;
        assert_eq!(before.revision, initial.revision + 3);
        let prepared = cold_proposal(&base, prepared_part);
        let unknown = cold_proposal(&base, unknown_part);
        let prepared_generation = journal
            .claim_generation(&prepared)?
            .ok_or("prepared intent missing")?;
        let unknown_generation = journal
            .claim_generation(&unknown)?
            .ok_or("launched intent missing")?;
        assert_ne!(prepared_generation, unknown_generation);
        assert_eq!(
            journal.claim_prepared(prepared_generation, &prepared)?,
            Some(true)
        );
        assert_eq!(
            journal.claim_prepared(unknown_generation, &unknown)?,
            Some(false)
        );
        assert_eq!(
            journal.claim_site(&repo, unknown_generation, &unknown)?,
            Some(ReplacementSite::Retain)
        );
        assert!(
            journal
                .settle_unstarted(&repo, unknown_generation, &unknown)
                .is_err()
        );
        assert!(
            journal
                .registered_ticket(unknown_generation, &unknown)
                .is_err()
        );
        assert_eq!(head(&journal)?, before);
        assert_eq!(
            journal.claim_site(&repo, prepared_generation, &prepared)?,
            Some(ReplacementSite::Absent)
        );
        assert!(journal.settle_unstarted(&repo, prepared_generation, &prepared)?);
        let settled = head(&journal)?;
        assert_eq!(settled.revision, before.revision + 1);
        assert_eq!(repo.run(LIST)?, worktrees);
        assert_eq!(repo.next_checkout_number()?, 1);
        assert!(!admin.try_exists().map_err(io_error)?);
        drop(journal);

        let journal = Journal::open(&repo, &anchor)?;
        assert!(!journal.settle_unstarted(&repo, prepared_generation, &prepared)?);
        assert!(
            journal
                .settle_unstarted(&repo, unknown_generation, &unknown)
                .is_err()
        );
        assert_eq!(
            journal.claim_generation_after(prepared_generation, &prepared)?,
            None
        );
        let mut lab = Lab::new(&mut repo)?;
        assert!(
            journal
                .claim_new(&mut lab, cold_proposal(&base, unknown_part))
                .is_err()
        );
        assert_eq!(head(&journal)?, settled);

        let fresh = journal.claim_new(&mut lab, cold_proposal(&base, prepared_part))?;
        assert!(fresh.generation > prepared_generation);
        assert_eq!(
            journal.claim_generation_after(prepared_generation, &prepared)?,
            Some(fresh.generation)
        );
        assert_eq!(
            journal
                .registered_ticket(fresh.generation, &prepared)?
                .ok_or("new ticket missing")?
                .tree,
            prepared_tree
        );
        let fresh_dir = root.join(format!("tree-{prepared_tree}"));
        assert_eq!(lab.leases.held(fresh)?.dir, fresh_dir);
        lab.repo.unchanged(&fresh_dir, &base)?;
        assert!(!unknown_dir.try_exists().map_err(io_error)?);
        assert!(!unknown_admin.try_exists().map_err(io_error)?);
        assert_eq!(
            journal.claim_prepared(unknown_generation, &unknown)?,
            Some(false)
        );
        assert!(
            journal
                .settle_unstarted(lab.repo, unknown_generation, &unknown)
                .is_err()
        );
        assert!(!journal.settle_unstarted(lab.repo, prepared_generation, &prepared)?);
        assert_eq!(
            journal.registered_ticket(prepared_generation, &prepared)?,
            None
        );
        assert_eq!(head(&journal)?.revision, settled.revision + 3);
        assert_eq!(lab.repo.run(REFS)?, refs);
        assert_eq!(
            fs::read(root.join("source/.git/index")).map_err(io_error)?,
            source_index
        );
    }
    Ok(())
}

#[test]
fn prepared_claim_can_be_settled_after_interruption() -> Check<()> {
    claim_crash_case("intent", true)
}

fn claim_crash_case(stage: &str, settle: bool) -> Check<()> {
    let mut repo = Repository::new(MAIN)?;
    let root = repo.fixture_root().to_path_buf();
    let base = repo.oid(MAIN)?;
    repo.run(&["update-ref", INDEPENDENT, &base, ""])?;
    repo.run(&["update-ref", LATER, &base, ""])?;
    let (journal, anchor) = Journal::create(&repo)?;
    let mut lab = Lab::new(&mut repo)?;
    let initial = journal.claim_new(
        &mut lab,
        Claim {
            job: 1,
            owner: 2,
            branch: MAIN,
            base: &base,
            parts: [Part::Left].into(),
            until: Instant::now() + Duration::from_secs(120),
        },
    )?;
    let first_index = index(&root, "tree-1")?;
    let first_bytes = fs::read(root.join("tree-1/left")).map_err(io_error)?;
    let original_refs = lab.repo.run(REFS)?;
    let waterline = head(&journal)?;
    let cursor = lab.repo.next_checkout_number()?;
    drop(lab);
    drop(journal);

    let challenge = parent_challenge(&root)?;
    interrupt_claim(&repo, &root, &anchor, &challenge, stage)?;

    let journal = Journal::open(&repo, &anchor)?;
    let stable = head(&journal)?;
    let (advances, prepared) = match stage {
        "intent" => (1, Some(true)),
        "launch" | "checkout" => (2, Some(false)),
        "written" => (3, None),
        _ => return Err("unknown claim crash stage".into()),
    };
    assert_eq!(stable.revision, waterline.revision + advances);
    let proposal = independent(&base);
    let generation = journal
        .claim_generation(&proposal)?
        .ok_or("claim generation was lost")?;
    assert!(generation > initial.generation);
    assert_eq!(journal.claim_prepared(generation, &proposal)?, prepared);
    let mut wrong = independent(&base);
    wrong.owner += 1;
    assert!(journal.claim_generation(&wrong).is_err());
    assert!(journal.claim_prepared(generation, &wrong).is_err());
    let mut wrong_part = independent(&base);
    wrong_part.parts = [Part::Left].into();
    assert!(journal.claim_generation(&wrong_part).is_err());
    let mut wrong_job = independent(&base);
    wrong_job.job = 7;
    assert!(journal.claim_generation(&wrong_job).is_err());
    let mut wrong_branch = independent(&base);
    wrong_branch.branch = LATER;
    assert!(journal.claim_generation(&wrong_branch).is_err());
    let mut absent = independent(&base);
    absent.job = 7;
    absent.branch = LATER;
    assert_eq!(journal.claim_generation(&absent)?, None);
    assert_eq!(journal.claim_prepared(generation, &absent)?, None);
    assert!(journal.registered_ticket(0, &proposal).is_err());
    assert!(journal.claim_site(&repo, 0, &proposal).is_err());
    assert_eq!(head(&journal)?, stable);

    assert!(journal.settle_unstarted(&repo, generation, &wrong).is_err());
    assert!(
        journal
            .settle_unstarted(&repo, initial.generation, &proposal)
            .is_err()
    );
    assert!(
        journal
            .settle_unstarted(&repo, generation, &absent)
            .is_err()
    );
    if stage != "intent" {
        assert!(
            journal
                .settle_unstarted(&repo, generation, &proposal)
                .is_err()
        );
    }
    assert_eq!(head(&journal)?, stable);

    if settle {
        let child_tree = root.join("tree-2");
        let registration = repo.run(LIST)?;
        fs::create_dir(&child_tree).map_err(io_error)?;
        assert!(
            journal
                .settle_unstarted(&repo, generation, &proposal)
                .is_err()
        );
        assert!(child_tree.is_dir());
        assert!(
            fs::read_dir(&child_tree)
                .map_err(io_error)?
                .next()
                .is_none()
        );
        assert_eq!(head(&journal)?, stable);
        assert_eq!(journal.claim_prepared(generation, &proposal)?, Some(true));
        fs::remove_dir(&child_tree).map_err(io_error)?;

        assert!(journal.settle_unstarted(&repo, generation, &proposal)?);
        let settled = head(&journal)?;
        assert_eq!(settled.revision, stable.revision + 1);
        assert!(!journal.settle_unstarted(&repo, generation, &proposal)?);
        assert_eq!(head(&journal)?, settled);
        assert!(!child_tree.try_exists().map_err(io_error)?);
        assert_eq!(repo.next_checkout_number()?, cursor);
        assert_eq!(repo.run(LIST)?, registration);
        assert_eq!(repo.run(REFS)?, original_refs);
        assert_eq!(index(&root, "tree-1")?, first_index);
        assert_eq!(
            fs::read(root.join("tree-1/left")).map_err(io_error)?,
            first_bytes
        );
        drop(journal);

        let journal = Journal::open(&repo, &anchor)?;
        assert!(!journal.settle_unstarted(&repo, generation, &proposal)?);
        assert_eq!(head(&journal)?, settled);
        assert_eq!(journal.claim_generation_after(generation, &proposal)?, None);
        assert!(journal.claim_generation_after(generation, &wrong).is_err());
        assert!(
            journal
                .claim_generation_after(initial.generation, &proposal)
                .is_err()
        );
        assert_eq!(head(&journal)?, settled);
        drop(journal);

        interrupt_claim(&repo, &root, &anchor, &challenge, "intent")?;
        let journal = Journal::open(&repo, &anchor)?;
        let interrupted = head(&journal)?;
        assert_eq!(interrupted.revision, settled.revision + 1);
        assert!(journal.claim_generation(&proposal).is_err());
        let successor = journal
            .claim_generation_after(generation, &proposal)?
            .ok_or("successor intent generation was lost")?;
        assert!(successor > generation);
        assert_eq!(journal.claim_prepared(successor, &proposal)?, Some(true));
        assert_eq!(
            journal.claim_site(&repo, successor, &proposal)?,
            Some(ReplacementSite::Absent)
        );
        assert!(
            journal
                .claim_generation_after(successor, &proposal)
                .is_err()
        );
        assert_eq!(head(&journal)?, interrupted);
        assert!(journal.settle_unstarted(&repo, successor, &proposal)?);
        let settled_again = head(&journal)?;
        assert_eq!(settled_again.revision, interrupted.revision + 1);
        assert!(!journal.settle_unstarted(&repo, successor, &proposal)?);
        assert_eq!(journal.claim_generation_after(successor, &proposal)?, None);
        assert_eq!(head(&journal)?, settled_again);
        assert_eq!(repo.run(LIST)?, registration);
        assert_eq!(repo.next_checkout_number()?, cursor);

        let mut next_lab = Lab::new(&mut repo)?;
        let next = journal.claim_new(&mut next_lab, independent(&base))?;
        assert!(next.generation > successor);
        assert_eq!(next_lab.leases.held(next)?.dir, child_tree);
        let next_ticket = journal
            .registered_ticket(next.generation, &proposal)?
            .ok_or("new claim ticket was not registered")?;
        let claimed = head(&journal)?;
        assert_eq!(claimed.revision, settled_again.revision + 3);
        assert!(!journal.settle_unstarted(next_lab.repo, successor, &proposal)?);
        assert_eq!(
            journal.claim_generation_after(successor, &proposal)?,
            Some(next.generation)
        );
        assert!(
            journal
                .claim_generation_after(generation, &proposal)
                .is_err()
        );
        assert!(!journal.settle_unstarted(next_lab.repo, generation, &proposal)?);
        assert!(
            journal
                .settle_unstarted(next_lab.repo, next.generation, &proposal)
                .is_err()
        );
        assert!(!matches!(
            journal.registered_ticket(generation, &proposal),
            Ok(Some(_))
        ));
        assert!(journal.claim_generation(&proposal).is_err());
        assert_eq!(
            journal.registered_ticket(next.generation, &proposal)?,
            Some(next_ticket)
        );
        assert_eq!(head(&journal)?, claimed);
        assert_eq!(next_lab.repo.run(REFS)?, original_refs);
        assert_eq!(index(&root, "tree-1")?, first_index);
        assert_eq!(
            fs::read(root.join("tree-1/left")).map_err(io_error)?,
            first_bytes
        );
        next_lab.repo.unchanged(&root.join("tree-1"), &base)?;
        return Ok(());
    }

    if stage != "written" {
        let child_tree = root.join("tree-2");
        let has_tree = stage == "checkout";
        assert_eq!(child_tree.try_exists().map_err(io_error)?, has_tree);
        let registration = repo.run(LIST)?;
        let checkout = has_tree.then(|| index(&root, "tree-2")).transpose()?;
        if has_tree {
            repo.unchanged(&child_tree, &base)?;
        }
        assert!(journal.registered_ticket(generation, &proposal).is_err());
        assert_eq!(
            journal.claim_site(&repo, generation, &proposal)?,
            Some(if has_tree {
                ReplacementSite::RegisteredAtBase
            } else {
                ReplacementSite::Absent
            })
        );
        let mut wrong = independent(&base);
        wrong.owner += 1;
        assert!(journal.claim_site(&repo, generation, &wrong).is_err());
        assert_eq!(
            journal.claim_site(&repo, initial.generation, &proposal)?,
            None
        );
        if has_tree {
            let backlink = root.join("source/.git/worktrees/tree-2/gitdir");
            let original = fs::read(&backlink).map_err(io_error)?;
            fs::write(&backlink, b"retained invalid pointer\n").map_err(io_error)?;
            assert_eq!(
                journal.claim_site(&repo, generation, &proposal)?,
                Some(ReplacementSite::Retain)
            );
            assert_eq!(
                fs::read(&backlink).map_err(io_error)?,
                b"retained invalid pointer\n"
            );
            assert_eq!(head(&journal)?, stable);
            assert!(journal.registered_ticket(generation, &proposal).is_err());
            fs::write(backlink, original).map_err(io_error)?;
        }
        let mut later = Lab::new(&mut repo)?;
        for (job, branch) in [(5, LATER), (7, INDEPENDENT)] {
            let mut duplicate = independent(&base);
            duplicate.job = job;
            duplicate.branch = branch;
            assert!(journal.claim_new(&mut later, duplicate).is_err());
        }
        assert!(later.leases.rows.is_empty());
        assert_eq!(later.repo.next_checkout_number()?, cursor);
        assert_eq!(head(&journal)?, stable);
        assert_eq!(later.repo.run(LIST)?, registration);
        assert_eq!(later.repo.run(REFS)?, original_refs);
        assert_eq!(index(&root, "tree-1")?, first_index);
        assert_eq!(
            fs::read(root.join("tree-1/left")).map_err(io_error)?,
            first_bytes
        );
        if let Some(saved) = checkout {
            assert_eq!(index(&root, "tree-2")?, saved);
            later.repo.unchanged(&child_tree, &base)?;
        } else {
            assert!(!child_tree.try_exists().map_err(io_error)?);
        }
        let mut disjoint = independent(&base);
        disjoint.job = 7;
        disjoint.branch = LATER;
        disjoint.parts = [Part::Left].into();
        let unrelated = journal.claim_new(&mut later, disjoint)?;
        assert_eq!(later.leases.held(unrelated)?.dir, root.join("tree-3"));
        assert_eq!(head(&journal)?.revision, stable.revision + 3);
        assert_eq!(child_tree.try_exists().map_err(io_error)?, has_tree);
        assert!(journal.registered_ticket(generation, &proposal).is_err());
        return Ok(());
    }
    let child_tree = root.join("tree-2");
    let child_index = index(&root, "tree-2")?;
    let registration = repo.run(LIST)?;
    let child_head = repo.git(&child_tree, &["rev-parse", "HEAD"])?;
    assert_ne!(child_head, base);
    assert_eq!(repo.blob(&child_head, "right")?, WRITTEN);
    assert_eq!(
        fs::read(child_tree.join("right")).map_err(io_error)?,
        WRITTEN
    );

    assert_eq!(
        journal.claim_site(&repo, generation, &proposal)?,
        Some(ReplacementSite::Retain)
    );
    let ticket = journal
        .registered_ticket(generation, &proposal)?
        .ok_or("claim ticket was lost")?;
    assert_eq!(ticket.tree, 2);
    assert_eq!(
        journal.registered_ticket(generation, &proposal)?,
        Some(ticket.clone())
    );
    let mut wrong = independent(&base);
    wrong.owner += 1;
    assert!(journal.registered_ticket(generation, &wrong).is_err());
    assert_eq!(
        journal.registered_ticket(initial.generation, &proposal)?,
        None
    );
    let mut later = Lab::new(&mut repo)?;
    assert!(journal.claim_new(&mut later, independent(&base)).is_err());
    assert!(later.leases.rows.is_empty());
    assert_eq!(later.repo.next_checkout_number()?, cursor);
    assert_eq!(head(&journal)?, stable);
    assert_eq!(later.repo.run(LIST)?, registration);
    assert_eq!(later.repo.run(REFS)?, original_refs);
    assert_eq!(
        later.repo.git(&child_tree, &["rev-parse", "HEAD"])?,
        child_head
    );
    assert_eq!(index(&root, "tree-2")?, child_index);
    assert_eq!(
        fs::read(child_tree.join("right")).map_err(io_error)?,
        WRITTEN
    );
    assert_eq!(index(&root, "tree-1")?, first_index);
    assert_eq!(
        fs::read(root.join("tree-1/left")).map_err(io_error)?,
        first_bytes
    );
    later.repo.unchanged(&root.join("tree-1"), &base)?;

    let request = 721;
    let review_generation = journal.begin(&ticket, request)?;
    assert!(review_generation > generation);
    let begun = head(&journal)?;
    assert_eq!(begun.revision, stable.revision + 1);
    assert_eq!(journal.begin(&ticket, request)?, review_generation);
    assert!(journal.claim_new(&mut later, independent(&base)).is_err());
    assert!(later.leases.rows.is_empty());
    assert_eq!(later.repo.next_checkout_number()?, cursor);
    assert_eq!(head(&journal)?, begun);
    legacy_generation_ambiguity()
}

fn legacy_generation_ambiguity() -> Check<()> {
    let mut repo = Repository::new(INDEPENDENT)?;
    let base = repo.oid(INDEPENDENT)?;
    let mut first = Lab::new(&mut repo)?;
    let first_holder = first.claim(independent(&base))?;
    let first_snapshot = freeze(&first, first_holder)?;
    drop(first);
    let mut second = Lab::new(&mut repo)?;
    let second_holder = second.claim(independent(&base))?;
    let second_snapshot = freeze(&second, second_holder)?;
    assert_ne!(first_holder.generation, second_holder.generation);
    let (journal, _) = Journal::create(second.repo)?;
    let first_ticket = journal.register(&first_snapshot)?;
    let second_ticket = journal.register(&second_snapshot)?;
    let stable = head(&journal)?;
    let proposal = independent(&base);
    assert!(journal.claim_generation(&proposal).is_err());
    assert_eq!(
        journal.registered_ticket(first_holder.generation, &proposal)?,
        Some(first_ticket)
    );
    assert_eq!(
        journal.registered_ticket(second_holder.generation, &proposal)?,
        Some(second_ticket)
    );
    assert_eq!(head(&journal)?, stable);
    Ok(())
}

#[test]
fn pending_claim_survives_interruption_before_checkout() -> Check<()> {
    claim_crash("intent")
}

#[test]
fn launched_claim_survives_interruption_before_checkout() -> Check<()> {
    claim_crash("launch")
}

#[test]
fn pending_claim_preserves_checkout_after_interruption() -> Check<()> {
    claim_crash("checkout")
}
