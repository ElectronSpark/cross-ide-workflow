//! Parent witnesses for process exits during replacement.
use super::super::{ReplacementSite, ReplacementStatus};
use super::*;
use std::collections::BTreeMap;

const ORIGINAL: &str = "refs/heads/main";
const OTHER: &str = "refs/heads/independent";
const REQUEST: u64 = 721;

fn claim<'a>(job: u64, owner: u64, branch: &'a str, base: &'a str, part: Part) -> Claim<'a> {
    Claim {
        job,
        owner,
        branch,
        base,
        parts: [part].into(),
        until: Instant::now() + Duration::from_secs(120),
    }
}

type Worktrees = BTreeMap<PathBuf, Vec<String>>;

fn worktrees(repo: &Repository) -> Check<Worktrees> {
    let output = repo.run(&["worktree", "list", "--porcelain", "-z"])?;
    let records = output
        .strip_suffix("\0\0")
        .ok_or("incomplete worktree registration")?;
    let mut worktrees = BTreeMap::new();
    for record in records.split("\0\0") {
        let fields: Vec<_> = record.split('\0').map(str::to_owned).collect();
        let path = Path::new(
            fields[0]
                .strip_prefix("worktree ")
                .ok_or("missing worktree registration path")?,
        );
        require(path.is_absolute(), "relative worktree registration path")?;
        let path = path.canonicalize().map_err(io_error)?;
        require(
            worktrees.insert(path, fields).is_none(),
            "duplicate worktree registration",
        )?;
    }
    Ok(worktrees)
}

fn added_worktree(
    previous: &Worktrees,
    mut current: Worktrees,
    tree: &Path,
    commit: &str,
) -> Check<()> {
    let path = tree.canonicalize().map_err(io_error)?;
    let fields = current
        .remove(&path)
        .ok_or("expected worktree registration")?;
    assert_eq!(
        fields[1..],
        [format!("HEAD {commit}"), "detached".to_owned()]
    );
    assert_eq!(&current, previous);
    Ok(())
}

fn refs(repo: &Repository) -> Check<String> {
    repo.run(&[
        "for-each-ref",
        "--format=%(refname) %(objectname) %(symref)",
    ])
}

fn original_index(root: &Path, tree: &str) -> Check<Vec<u8>> {
    fs::read(
        root.join("source")
            .join(".git")
            .join("worktrees")
            .join(tree)
            .join("index"),
    )
    .map_err(io_error)
}

fn persisted_replacement(journal: &Journal, ticket: &Ticket) -> Check<serde_json::Value> {
    use workflow_application::Error;
    journal.transact(|tx, _| {
        let bytes = tx
            .get("lease-replacements", &ticket.tree.to_string())?
            .ok_or(Error::InvalidData)?;
        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)
    })
}

#[derive(Clone, Copy)]
enum Scenario {
    Direct,
    ResumeInParent,
    ResumeInChild,
    ResumeAfterIndependentWrite,
    ObstructResumedLaunch,
}

fn crash_at(point: &str, scenario: Scenario) -> Check<()> {
    let (has_tree, recorded, revision_delta, prepared) = match point {
        "intent" => (false, false, 1, Some(true)),
        "launch" => (false, false, 2, Some(false)),
        "tree" => (true, false, 2, Some(false)),
        "recorded" => (true, true, 3, None),
        _ => return Err("unknown replacement crash point".into()),
    };
    let mut repo = Repository::new(ORIGINAL)?;
    let base = repo.oid(ORIGINAL)?;
    repo.run(&["update-ref", OTHER, &base, ""])?;
    let root = repo.fixture_root().to_path_buf();
    let original = root.join("tree-1");
    let child_tree = root.join("tree-2");
    let independent = root.join("tree-3");
    let (journal, anchor) = Journal::create(&repo)?;
    let mut old = Lab::new(&mut repo)?;
    let before_claim = head(&journal)?;
    let holder = journal.claim_new(&mut old, claim(1, 2, ORIGINAL, &base, Part::Left))?;
    let claimed = head(&journal)?;
    assert_eq!(claimed.revision, before_claim.revision + 3);
    let snapshot = freeze(&old, holder)?;
    let ticket = journal.register(&snapshot)?;
    assert_eq!(head(&journal)?, claimed);
    old.leases.stopped = true;
    old.revoke(holder)?;
    let stop = stopped(&old, holder)?;
    let reviewed_generation = journal.begin(&ticket, REQUEST)?;
    assert_eq!(
        journal.review(old.repo, &ticket, REQUEST, &stop)?,
        Outcome::Recorded(Finding::CleanStopped)
    );
    assert_eq!(
        journal.replacement_status(&ticket, REQUEST)?,
        ReplacementStatus::Unclaimed
    );
    assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, None);
    let before = head(&journal)?;
    let original_refs = refs(old.repo)?;
    let original_registration = worktrees(old.repo)?;
    let original_bytes = fs::read(original.join("left")).map_err(io_error)?;
    let original_index_bytes = original_index(&root, "tree-1")?;
    drop(old);
    drop(journal);

    let obstruct_launch = matches!(scenario, Scenario::ObstructResumedLaunch);
    let resume_in_child = matches!(scenario, Scenario::ResumeInChild) || obstruct_launch;
    let obstruction = child_tree.join("outside-original");
    let obstruction_bytes = b"outside worktree data retained after launch\n";
    let initial_point = if resume_in_child { "intent" } else { point };
    let mut child = FixtureChild::replace(
        &root,
        &anchor,
        &ticket,
        REQUEST,
        &stop,
        initial_point,
        ReplacementMode::Start,
    )?;
    assert_eq!(child.ready()?, initial_point);
    assert!(Journal::open(&repo, &anchor).is_err());
    child.interrupt()?;

    let first_attempt = if resume_in_child {
        let journal = Journal::open(&repo, &anchor)?;
        let prepared_head = head(&journal)?;
        assert_eq!(prepared_head.revision, before.revision + 1);
        assert_eq!(
            journal.replacement_status(&ticket, REQUEST)?,
            ReplacementStatus::Pending
        );
        assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, Some(true));
        assert_eq!(
            journal.replacement_site(&repo, &ticket, REQUEST)?,
            ReplacementSite::Absent
        );
        assert_eq!(refs(&repo)?, original_refs);
        assert_eq!(worktrees(&repo)?, original_registration);
        assert!(!child_tree.exists());
        assert_eq!(head(&journal)?, prepared_head);
        let intent = persisted_replacement(&journal, &ticket)?;
        let first_generation = intent["generation"]
            .as_u64()
            .ok_or("invalid intent generation")?;
        assert!(first_generation > reviewed_generation);
        assert_eq!(intent["prepared"].as_bool(), Some(true));
        assert!(intent.get("resumed_from").is_none());
        assert_eq!(head(&journal)?, prepared_head);
        drop(journal);

        let mode = if obstruct_launch {
            ReplacementMode::ObstructLaunch
        } else {
            ReplacementMode::Resume
        };
        let mut resumed =
            FixtureChild::replace(&root, &anchor, &ticket, REQUEST, &stop, point, mode)?;
        assert_eq!(resumed.ready()?, point);
        assert!(Journal::open(&repo, &anchor).is_err());
        if obstruct_launch {
            fs::create_dir(&child_tree).map_err(io_error)?;
            let mut outside = File::create_new(&obstruction).map_err(io_error)?;
            outside.write_all(obstruction_bytes).map_err(io_error)?;
            outside.sync_all().map_err(io_error)?;
            drop(outside);
            let mut release = File::create_new(root.join(RELEASE_LAUNCH)).map_err(io_error)?;
            release.write_all(b"release").map_err(io_error)?;
            release.sync_all().map_err(io_error)?;
            drop(release);
            assert!(
                resumed.wait_for_exit()?.success(),
                "checkout must reject the obstruction"
            );
            assert_eq!(fs::read(&obstruction).map_err(io_error)?, obstruction_bytes);
        } else {
            resumed.interrupt()?;
        }
        Some(first_generation)
    } else {
        None
    };

    let journal = Journal::open(&repo, &anchor)?;
    let stable = head(&journal)?;
    assert_eq!(stable.revision, before.revision + revision_delta);
    let stored = persisted_replacement(&journal, &ticket)?;
    let generation = stored["generation"]
        .as_u64()
        .ok_or("invalid replacement generation")?;
    assert!(generation > reviewed_generation);
    if let Some(first_generation) = first_attempt {
        assert!(generation > first_generation);
        assert_eq!(stored["resumed_from"].as_u64(), Some(first_generation));
    } else {
        assert!(stored.get("resumed_from").is_none());
    }
    let crash_status = journal.replacement_status(&ticket, REQUEST)?;
    assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, prepared);
    let original_claim = claim(1, 2, ORIGINAL, &base, Part::Left);
    let other_claim = || claim(8, 9, OTHER, &base, Part::Right);
    assert!(journal.claim_generation(&original_claim).is_err());
    assert_eq!(
        journal.registered_ticket(holder.generation, &original_claim)?,
        Some(ticket.clone())
    );
    assert_eq!(journal.claim_generation(&other_claim())?, None);
    if recorded {
        let ReplacementStatus::Recorded(new_ticket) = &crash_status else {
            panic!("replacement registration was not durable");
        };
        assert_eq!(new_ticket.tree, 2);
        assert_ne!(new_ticket, &ticket);
    } else {
        assert_eq!(crash_status, ReplacementStatus::Pending);
    }
    assert_eq!(child_tree.exists(), has_tree || obstruct_launch);
    assert_eq!(refs(&repo)?, original_refs);
    let crashed_registration = worktrees(&repo)?;
    if has_tree {
        added_worktree(
            &original_registration,
            crashed_registration.clone(),
            &child_tree,
            &base,
        )?;
        repo.unchanged(&child_tree, &base)?;
    } else {
        assert_eq!(crashed_registration, original_registration);
    }
    let child_index = if has_tree {
        Some(original_index(&root, "tree-2")?)
    } else {
        None
    };
    let child_file = if has_tree {
        Some(fs::read(child_tree.join("left")).map_err(io_error)?)
    } else {
        None
    };
    let draft = child_tree.join("interrupted-draft");
    if point == "tree" {
        let mut file = File::create_new(&draft).map_err(io_error)?;
        file.write_all(b"retain original interrupted draft\n")
            .map_err(io_error)?;
        file.sync_all().map_err(io_error)?;
    }

    let child_status = if has_tree {
        Some(repo.git(
            &child_tree,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v1",
                "--ignored",
            ],
        )?)
    } else {
        None
    };
    let expected = if obstruct_launch {
        ReplacementSite::Retain
    } else if has_tree {
        ReplacementSite::RegisteredAtBase
    } else {
        ReplacementSite::Absent
    };
    assert_eq!(journal.replacement_site(&repo, &ticket, REQUEST)?, expected);
    assert!(
        journal
            .replacement_site(&repo, &ticket, REQUEST + 1)
            .is_err()
    );
    assert_eq!(head(&journal)?, stable);
    assert_eq!(worktrees(&repo)?, crashed_registration);
    assert_eq!(journal.register(&snapshot)?, ticket);
    assert_eq!(journal.begin(&ticket, REQUEST)?, reviewed_generation);
    assert_eq!(
        journal.review(&mut repo, &ticket, REQUEST, &stop)?,
        Outcome::Replay {
            recorded: Finding::CleanStopped
        }
    );
    assert_eq!(head(&journal)?, stable);
    drop(journal);

    let journal = Journal::open(&repo, &anchor)?;
    assert_eq!(journal.replacement_status(&ticket, REQUEST)?, crash_status);
    assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, prepared);
    let mut current = Lab::new(&mut repo)?;
    assert!(
        journal
            .replace_once(
                &mut current,
                &ticket,
                REQUEST,
                &stop,
                claim(1, 3, ORIGINAL, &base, Part::Left)
            )
            .is_err()
    );
    assert_eq!(head(&journal)?, stable);
    assert_eq!(worktrees(current.repo)?, crashed_registration);
    assert!(current.leases.rows.is_empty());

    let lease_before = (
        current.leases.generation,
        current.leases.next_fence,
        current.leases.stopped,
    );
    let successor = || claim(1, 42, ORIGINAL, &base, Part::Left);
    if point != "intent" {
        assert!(
            journal
                .resume_prepared_replacement(&mut current, &ticket, REQUEST, &stop, successor())
                .is_err()
        );
    }
    if resume_in_child {
        assert!(journal.claim_new(&mut current, successor()).is_err());
    }
    assert!(
        current
            .claim(claim(1, 3, ORIGINAL, &base, Part::Left))
            .is_err()
    );
    let mut partial = claim(8, 9, OTHER, &base, Part::Right);
    partial.parts.insert(Part::Left);
    assert!(journal.claim_new(&mut current, partial).is_err());
    for overlapping in [
        claim(1, 3, ORIGINAL, &base, Part::Left),
        claim(1, 3, OTHER, &base, Part::Right),
        claim(8, 9, ORIGINAL, &base, Part::Right),
        claim(8, 9, OTHER, &base, Part::Left),
    ] {
        assert!(journal.claim_new(&mut current, overlapping).is_err());
    }
    assert!(
        current
            .claim(claim(8, 9, OTHER, &base, Part::Right))
            .is_err()
    );
    assert_eq!(head(&journal)?, stable);
    assert_eq!(journal.replacement_status(&ticket, REQUEST)?, crash_status);
    assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, prepared);
    assert_eq!(worktrees(current.repo)?, crashed_registration);
    assert_eq!(
        (
            current.leases.generation,
            current.leases.next_fence,
            current.leases.stopped
        ),
        lease_before
    );
    assert!(current.leases.rows.is_empty());

    if matches!(scenario, Scenario::ResumeInParent) {
        assert_eq!(prepared, Some(true));
        let unchanged = |lab: &Lab<'_>| -> Check<()> {
            assert_eq!(head(&journal)?, stable);
            assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, Some(true));
            assert_eq!(worktrees(lab.repo)?, crashed_registration);
            assert_eq!(refs(lab.repo)?, original_refs);
            assert_eq!(lab.leases.next_fence, lease_before.1);
            assert!(lab.leases.rows.is_empty());
            Ok(())
        };
        for (request, candidate) in [
            (REQUEST + 1, successor()),
            (REQUEST, claim(1, 43, ORIGINAL, &base, Part::Left)),
            (
                REQUEST,
                Claim {
                    until: Instant::now(),
                    ..successor()
                },
            ),
        ] {
            assert!(
                journal
                    .resume_prepared_replacement(&mut current, &ticket, request, &stop, candidate)
                    .is_err()
            );
            unchanged(&current)?;
            assert!(!child_tree.exists());
        }
        current.leases.stopped = true;
        assert!(
            journal
                .resume_prepared_replacement(&mut current, &ticket, REQUEST, &stop, successor())
                .is_err()
        );
        unchanged(&current)?;
        assert!(current.leases.stopped && !child_tree.exists());
        current.leases.stopped = false;

        fs::write(&child_tree, b"retain slot obstruction").map_err(io_error)?;
        assert!(
            journal
                .resume_prepared_replacement(&mut current, &ticket, REQUEST, &stop, successor())
                .is_err()
        );
        unchanged(&current)?;
        assert_eq!(
            fs::read(&child_tree).map_err(io_error)?,
            b"retain slot obstruction"
        );
        fs::remove_file(&child_tree).map_err(io_error)?;

        let draft = original.join("resume-draft");
        fs::write(&draft, b"retain changed original").map_err(io_error)?;
        assert!(
            journal
                .resume_prepared_replacement(&mut current, &ticket, REQUEST, &stop, successor())
                .is_err()
        );
        unchanged(&current)?;
        assert_eq!(
            fs::read(&draft).map_err(io_error)?,
            b"retain changed original"
        );
        assert!(!child_tree.exists());
        fs::remove_file(&draft).map_err(io_error)?;

        assert_eq!(current.repo.next_checkout_number()?, 2);
        let active = journal.resume_prepared_replacement(
            &mut current,
            &ticket,
            REQUEST,
            &stop,
            successor(),
        )?;
        let completed = head(&journal)?;
        assert_eq!(completed.revision, stable.revision + 2);
        let ReplacementStatus::Recorded(receipt) = journal.replacement_status(&ticket, REQUEST)?
        else {
            panic!("resumed replacement has no durable receipt");
        };
        assert_eq!(receipt.tree, 2);
        assert_ne!(receipt, ticket);
        assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, None);
        assert_eq!(journal.register(&freeze(&current, active)?)?, receipt);
        assert_eq!(journal.register(&snapshot)?, ticket);
        assert_eq!(current.leases.held(active)?.dir, child_tree);
        assert_eq!(current.repo.next_checkout_number()?, 3);
        let edit = || Edit {
            part: Part::Left,
            before: original_bytes.clone(),
            after: b"9\n".to_vec(),
        };
        assert!(current.write(holder, 1, edit()).is_err());
        let new_head = current.write(active, 1, edit())?;
        assert_eq!(current.repo.blob(&new_head, "left")?, b"9\n");
        added_worktree(
            &original_registration,
            worktrees(current.repo)?,
            &child_tree,
            &new_head,
        )?;
        current.repo.unchanged(&original, &base)?;
        assert_eq!(original_index(&root, "tree-1")?, original_index_bytes);
        assert_eq!(refs(current.repo)?, original_refs);
        assert_eq!(head(&journal)?, completed);
        let trees = worktrees(current.repo)?;
        drop(current);
        drop(journal);

        let journal = Journal::open(&repo, &anchor)?;
        let mut cold = Lab::new(&mut repo)?;
        assert_eq!(
            journal.replacement_status(&ticket, REQUEST)?,
            ReplacementStatus::Recorded(receipt)
        );
        assert!(
            journal
                .resume_prepared_replacement(&mut cold, &ticket, REQUEST, &stop, successor())
                .is_err()
        );
        assert!(journal.claim_new(&mut cold, successor()).is_err());
        assert!(cold.write(active, 1, edit()).is_err());
        assert!(cold.leases.rows.is_empty());
        assert_eq!(head(&journal)?, completed);
        assert_eq!(worktrees(cold.repo)?, trees);
        return Ok(());
    }

    assert_eq!(current.repo.next_checkout_number()?, 2);
    let other = journal.claim_new(&mut current, other_claim())?;
    let custody = head(&journal)?;
    assert_eq!(custody.revision, stable.revision + 3);
    let other_snapshot = freeze(&current, other)?;
    let other_ticket = journal.register(&other_snapshot)?;
    assert_eq!(other_ticket.tree, 3);
    assert_eq!(
        journal.claim_generation(&other_claim())?,
        Some(other.generation)
    );
    assert!(journal.claim_generation(&original_claim).is_err());
    assert_eq!(head(&journal)?, custody);
    assert_eq!(current.repo.next_checkout_number()?, 4);
    assert_eq!(current.leases.held(other)?.dir, independent);
    added_worktree(
        &crashed_registration,
        worktrees(current.repo)?,
        &independent,
        &base,
    )?;
    let before = current.repo.blob(&base, "right")?;
    let commit = current.write(
        other,
        1,
        Edit {
            part: Part::Right,
            before,
            after: b"9\n".to_vec(),
        },
    )?;
    assert_eq!(current.repo.blob(&commit, "right")?, b"9\n");
    assert_eq!(
        fs::read(independent.join("right")).map_err(io_error)?,
        b"9\n"
    );
    assert_eq!(head(&journal)?, custody);
    assert_eq!(refs(current.repo)?, original_refs);
    added_worktree(
        &crashed_registration,
        worktrees(current.repo)?,
        &independent,
        &commit,
    )?;
    current.repo.unchanged(&original, &base)?;
    assert_eq!(
        fs::read(original.join("left")).map_err(io_error)?,
        original_bytes
    );
    assert_eq!(original_index(&root, "tree-1")?, original_index_bytes);
    if let (Some(index), Some(bytes)) = (child_index, child_file) {
        assert_eq!(original_index(&root, "tree-2")?, index);
        assert_eq!(fs::read(child_tree.join("left")).map_err(io_error)?, bytes);
        assert_eq!(
            Some(current.repo.git(
                &child_tree,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain=v1",
                    "--ignored"
                ]
            )?),
            child_status
        );
        if point == "tree" {
            assert_eq!(
                fs::read(draft).map_err(io_error)?,
                b"retain original interrupted draft\n"
            );
        } else {
            current.repo.unchanged(&child_tree, &base)?;
        }
    } else if obstruct_launch {
        assert_eq!(fs::read(&obstruction).map_err(io_error)?, obstruction_bytes);
        assert_eq!(fs::read_dir(&child_tree).map_err(io_error)?.count(), 1);
    } else {
        assert!(!child_tree.exists());
    }
    if matches!(scenario, Scenario::ResumeAfterIndependentWrite) {
        current.leases.stopped = true;
        current.revoke(other)?;
        let _ = stopped(&current, other)?;
        assert_eq!(head(&journal)?, custody);
    }
    drop(current);
    drop(journal);
    let journal = Journal::open(&repo, &anchor)?;
    assert_eq!(journal.replacement_status(&ticket, REQUEST)?, crash_status);
    assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, prepared);
    assert_eq!(journal.replacement_site(&repo, &ticket, REQUEST)?, expected);
    assert_eq!(head(&journal)?, custody);
    if matches!(scenario, Scenario::ResumeAfterIndependentWrite) {
        assert_eq!(prepared, Some(true));
        let mut cold = Lab::new(&mut repo)?;
        let trees = worktrees(cold.repo)?;
        let independent_index = original_index(&root, "tree-3")?;
        assert_eq!(cold.repo.next_checkout_number()?, 4);
        assert!(cold.repo.checkout_at(&base, 2).is_err());
        assert!(
            journal
                .resume_prepared_replacement(
                    &mut cold,
                    &ticket,
                    REQUEST,
                    &stop,
                    claim(1, 43, ORIGINAL, &base, Part::Left),
                )
                .is_err()
        );
        assert!(!child_tree.exists());
        fs::write(&child_tree, b"retain reserved-slot obstruction").map_err(io_error)?;
        assert!(
            journal
                .resume_prepared_replacement(&mut cold, &ticket, REQUEST, &stop, successor())
                .is_err()
        );
        assert_eq!(
            fs::read(&child_tree).map_err(io_error)?,
            b"retain reserved-slot obstruction"
        );
        fs::remove_file(&child_tree).map_err(io_error)?;
        assert_eq!(head(&journal)?, custody);
        assert_eq!(worktrees(cold.repo)?, trees);
        assert_eq!(cold.repo.next_checkout_number()?, 4);
        assert!(cold.leases.rows.is_empty());
        assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, Some(true));

        let resumed =
            journal.resume_prepared_replacement(&mut cold, &ticket, REQUEST, &stop, successor())?;
        let completed = head(&journal)?;
        assert_eq!(completed.revision, custody.revision + 2);
        let resumed_record = persisted_replacement(&journal, &ticket)?;
        assert_eq!(resumed_record["resumed_from"].as_u64(), Some(generation));
        assert!(
            resumed_record["generation"]
                .as_u64()
                .is_some_and(|next| next > generation)
        );
        let ReplacementStatus::Recorded(receipt) = journal.replacement_status(&ticket, REQUEST)?
        else {
            panic!("late use of the reserved slot has no durable receipt");
        };
        assert_eq!(receipt.tree, 2);
        assert_eq!(cold.leases.held(resumed)?.dir, child_tree);
        assert_eq!(cold.repo.next_checkout_number()?, 4);
        assert!(!root.join("tree-4").exists());
        added_worktree(&trees, worktrees(cold.repo)?, &child_tree, &base)?;
        cold.repo.unchanged(&child_tree, &base)?;
        cold.repo.unchanged(&original, &base)?;
        cold.repo.unchanged(&independent, &commit)?;
        assert_eq!(
            fs::read(original.join("left")).map_err(io_error)?,
            original_bytes
        );
        assert_eq!(
            fs::read(independent.join("right")).map_err(io_error)?,
            b"9\n"
        );
        assert_eq!(original_index(&root, "tree-1")?, original_index_bytes);
        assert_eq!(original_index(&root, "tree-3")?, independent_index);
        assert_eq!(refs(cold.repo)?, original_refs);
        assert_eq!(journal.register(&snapshot)?, ticket);
        assert_eq!(
            journal.registered_ticket(other.generation, &other_claim())?,
            Some(other_ticket)
        );
        let completed_trees = worktrees(cold.repo)?;
        drop(cold);
        drop(journal);

        let journal = Journal::open(&repo, &anchor)?;
        let mut cold = Lab::new(&mut repo)?;
        assert_eq!(
            journal.replacement_status(&ticket, REQUEST)?,
            ReplacementStatus::Recorded(receipt)
        );
        assert_eq!(persisted_replacement(&journal, &ticket)?, resumed_record);
        assert_eq!(journal.replacement_prepared(&ticket, REQUEST)?, None);
        assert_eq!(
            journal.replacement_site(cold.repo, &ticket, REQUEST)?,
            ReplacementSite::RegisteredAtBase
        );
        assert!(
            journal
                .resume_prepared_replacement(&mut cold, &ticket, REQUEST, &stop, successor())
                .is_err()
        );
        assert!(journal.claim_new(&mut cold, successor()).is_err());
        assert_eq!(head(&journal)?, completed);
        assert_eq!(worktrees(cold.repo)?, completed_trees);
        assert_eq!(cold.repo.next_checkout_number()?, 4);
        assert!(cold.leases.rows.is_empty());
    }
    Ok(())
}

#[test]
fn replacement_intent_survives_process_exit_without_a_tree() -> Check<()> {
    crash_at("intent", Scenario::Direct)
}

#[test]
fn cold_prepared_replacement_resumes_once_on_the_original_reserved_slot() -> Check<()> {
    crash_at("intent", Scenario::ResumeInParent)
}

#[test]
fn cold_prepared_replacement_retains_its_slot_after_an_independent_commit() -> Check<()> {
    crash_at("intent", Scenario::ResumeAfterIndependentWrite)
}

#[test]
fn replacement_launch_survives_process_exit_before_creating_a_tree() -> Check<()> {
    crash_at("launch", Scenario::Direct)
}

#[test]
fn replacement_tree_survives_process_exit_without_a_receipt() -> Check<()> {
    crash_at("tree", Scenario::Direct)
}

#[test]
fn replacement_receipt_survives_process_exit_before_return() -> Check<()> {
    crash_at("recorded", Scenario::Direct)
}

#[test]
fn resumed_replacement_launch_exit_cannot_be_resumed_again() -> Check<()> {
    crash_at("launch", Scenario::ResumeInChild)
}

#[test]
fn resumed_replacement_launch_rejects_a_new_obstruction_and_retains_it() -> Check<()> {
    crash_at("launch", Scenario::ObstructResumedLaunch)
}

#[test]
fn resumed_replacement_tree_exit_cannot_be_resumed_again() -> Check<()> {
    crash_at("tree", Scenario::ResumeInChild)
}

#[test]
fn resumed_replacement_receipt_exit_cannot_be_resumed_again() -> Check<()> {
    crash_at("recorded", Scenario::ResumeInChild)
}
