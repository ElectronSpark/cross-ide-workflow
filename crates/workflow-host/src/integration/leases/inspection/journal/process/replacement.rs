//! Parent witnesses for the three process exits during one replacement.
use super::super::ReplacementStatus;
use super::*;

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

fn worktrees(repo: &Repository) -> Check<String> {
    repo.run(&["worktree", "list", "--porcelain"])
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

fn crash_at(point: &str, has_tree: bool, recorded: bool) -> Check<()> {
    let mut repo = Repository::new(ORIGINAL)?;
    let base = repo.oid(ORIGINAL)?;
    repo.run(&["update-ref", OTHER, &base, ""])?;
    let root = repo.fixture_root().to_path_buf();
    let original = root.join("tree-1");
    let child_tree = root.join("tree-2");
    let independent = root.join("tree-3");
    let (journal, anchor) = Journal::create(&repo)?;
    let mut old = Lab::new(&mut repo)?;
    let holder = old.claim(claim(1, 2, ORIGINAL, &base, Part::Left))?;
    let snapshot = freeze(&old, holder)?;
    let ticket = journal.register(&snapshot)?;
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
    let before = head(&journal)?;
    let original_refs = refs(old.repo)?;
    let original_registration = worktrees(old.repo)?;
    let original_bytes = fs::read(original.join("left")).map_err(io_error)?;
    let original_index_bytes = original_index(&root, "tree-1")?;
    drop(old);
    drop(journal);

    repo.reserve_child_checkout()?;
    let mut child = FixtureChild::replace(&root, &anchor, &ticket, REQUEST, &stop, point)?;
    assert_eq!(child.ready()?, point);
    assert!(Journal::open(&repo, &anchor).is_err());
    child.interrupt()?;

    let journal = Journal::open(&repo, &anchor)?;
    let stable = head(&journal)?;
    assert_eq!(
        stable.revision,
        before.revision + if recorded { 2 } else { 1 }
    );
    let crash_status = journal.replacement_status(&ticket, REQUEST)?;
    if recorded {
        let ReplacementStatus::Recorded(new_ticket) = &crash_status else {
            panic!("replacement registration was not durable");
        };
        assert_eq!(new_ticket.tree, 2);
        assert_ne!(new_ticket, &ticket);
    } else {
        assert_eq!(crash_status, ReplacementStatus::Pending);
    }
    assert_eq!(child_tree.exists(), has_tree);
    assert_eq!(refs(&repo)?, original_refs);
    let crashed_registration = worktrees(&repo)?;
    assert_eq!(
        crashed_registration.matches("worktree ").count(),
        original_registration.matches("worktree ").count() + usize::from(u8::from(has_tree))
    );
    if has_tree {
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

    let other = current.claim(claim(8, 9, OTHER, &base, Part::Right))?;
    assert_eq!(current.leases.held(other)?.dir, independent);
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
    assert_eq!(head(&journal)?, stable);
    assert_eq!(refs(current.repo)?, original_refs);
    assert_eq!(
        worktrees(current.repo)?.matches("worktree ").count(),
        crashed_registration.matches("worktree ").count() + 1
    );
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
    } else {
        assert!(!child_tree.exists());
    }
    Ok(())
}

#[test]
fn replacement_intent_survives_process_exit_without_a_tree() -> Check<()> {
    crash_at("intent", false, false)
}

#[test]
fn replacement_tree_survives_process_exit_without_a_receipt() -> Check<()> {
    crash_at("tree", true, false)
}

#[test]
fn replacement_receipt_survives_process_exit_before_return() -> Check<()> {
    crash_at("recorded", true, true)
}
