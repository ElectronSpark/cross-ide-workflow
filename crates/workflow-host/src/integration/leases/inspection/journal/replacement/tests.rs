//! Private Git and journal fixtures for clean, one-shot lease replacement.
use super::super::super::{Finding, Snapshot, StopProof, freeze, stopped};
use super::super::{Journal, Outcome, ReplacementSite, ReplacementStatus, Ticket};
use crate::integration::{
    git::Repository,
    leases::{Claim, Duration, Edit, Holder, Instant, Lab, Part},
};
use std::{fs, path::PathBuf};
use workflow_application::Ledger;

const MAIN: &str = "refs/heads/main";
const OTHER: &str = "refs/heads/second";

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

fn prepare(
    old: &mut Lab<'_>,
    journal: &Journal,
    claim: Claim<'_>,
) -> (Holder, Snapshot, Ticket, PathBuf) {
    let before = journal.db.head().unwrap();
    let holder = journal.claim_new(old, claim).unwrap();
    let recorded = journal.db.head().unwrap();
    assert_eq!(recorded.revision, before.revision + 3);
    let snapshot = freeze(old, holder).unwrap();
    let ticket = journal.register(&snapshot).unwrap();
    assert_eq!(journal.db.head().unwrap(), recorded);
    let tree = old.leases.rows[&holder.fence].dir.clone();
    (holder, snapshot, ticket, tree)
}

fn review(
    old: &mut Lab<'_>,
    journal: &Journal,
    holder: Holder,
    ticket: &Ticket,
    request: u64,
) -> StopProof {
    old.leases.stopped = true;
    old.revoke(holder).unwrap();
    let proof = stopped(old, holder).unwrap();
    journal.begin(ticket, request).unwrap();
    assert_eq!(
        journal.review(old.repo, ticket, request, &proof).unwrap(),
        Outcome::Recorded(Finding::CleanStopped),
    );
    assert_eq!(
        journal.replacement_status(ticket, request).unwrap(),
        ReplacementStatus::Unclaimed
    );
    proof
}

fn edit(part: Part, before: &[u8], after: &[u8]) -> Edit {
    Edit {
        part,
        before: before.to_vec(),
        after: after.to_vec(),
    }
}

fn registered(repo: &Repository) -> String {
    repo.run(&["worktree", "list", "--porcelain"]).unwrap()
}

#[test]
fn clean_original_reopens_once_and_two_disjoint_replacements_can_write() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (a, a_snapshot, a_ticket, a_tree) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let (b, b_snapshot, b_ticket, b_tree) =
        prepare(&mut old, &journal, claim(21, 22, OTHER, &base, Part::Right));
    let a_stop = review(&mut old, &journal, a, &a_ticket, 101);
    let b_stop = review(&mut old, &journal, b, &b_ticket, 102);
    assert!(journal.replacement_site(old.repo, &a_ticket, 101).is_err());
    let a_original = fs::read(a_tree.join("left")).unwrap();
    let b_original = fs::read(b_tree.join("right")).unwrap();
    drop(old);

    let mut current = Lab::new(&mut repo).unwrap();
    let next_a = journal
        .replace_once(
            &mut current,
            &a_ticket,
            101,
            &a_stop,
            claim(11, 30, MAIN, &base, Part::Left),
        )
        .unwrap();
    assert!(matches!(
        journal.replacement_status(&a_ticket, 101).unwrap(),
        ReplacementStatus::Recorded(_)
    ));
    assert_eq!(
        journal.replacement_status(&b_ticket, 102).unwrap(),
        ReplacementStatus::Unclaimed
    );
    assert_ne!(next_a.generation, a.generation);
    let a_new_dir = current.leases.rows[&next_a.fence].dir.clone();
    assert_ne!(a_new_dir, a_tree);
    assert!(
        current
            .write(a, 301, edit(Part::Left, &a_original, b"7\n"))
            .is_err()
    );
    current
        .write(next_a, 301, edit(Part::Left, &a_original, b"7\n"))
        .unwrap();
    assert_eq!(fs::read(a_new_dir.join("left")).unwrap(), b"7\n");
    let next_b = journal
        .replace_once(
            &mut current,
            &b_ticket,
            102,
            &b_stop,
            claim(21, 40, OTHER, &base, Part::Right),
        )
        .unwrap();
    assert!(matches!(
        journal.replacement_status(&b_ticket, 102).unwrap(),
        ReplacementStatus::Recorded(_)
    ));
    let b_new_dir = current.leases.rows[&next_b.fence].dir.clone();
    let site_watermark = journal.db.head().unwrap();
    assert_eq!(
        journal
            .replacement_site(current.repo, &b_ticket, 102)
            .unwrap(),
        ReplacementSite::RegisteredAtBase
    );

    let root = current.repo.fixture_root();
    let reverse = root
        .join("source/.git/worktrees")
        .join(b_new_dir.file_name().unwrap())
        .join("gitdir");
    let index = reverse.with_file_name("index");
    let saved_index = fs::read(&index).unwrap();
    let saved_reverse = fs::read(&reverse).unwrap();
    fs::write(&reverse, b"missing-fixture-gitdir\n").unwrap();
    let damaged = journal.replacement_site(current.repo, &b_ticket, 102);
    assert_eq!(fs::read(&reverse).unwrap(), b"missing-fixture-gitdir\n");
    fs::write(&reverse, saved_reverse).unwrap();
    assert_eq!(damaged.unwrap(), ReplacementSite::Retain);

    let moved = b_new_dir.with_file_name("retained-replacement");
    fs::rename(&b_new_dir, &moved).unwrap();
    let displaced = journal.replacement_site(current.repo, &b_ticket, 102);
    assert_eq!(fs::read(moved.join("right")).unwrap(), b_original);
    fs::rename(&moved, &b_new_dir).unwrap();
    assert_eq!(displaced.unwrap(), ReplacementSite::Retain);
    assert_eq!(fs::read(index).unwrap(), saved_index);
    assert_eq!(journal.db.head().unwrap(), site_watermark);
    assert_ne!(b_new_dir, b_tree);
    assert!(
        current
            .write(b, 401, edit(Part::Right, &b_original, b"5\n"))
            .is_err()
    );
    current
        .write(next_b, 401, edit(Part::Right, &b_original, b"5\n"))
        .unwrap();
    assert_eq!(fs::read(b_new_dir.join("right")).unwrap(), b"5\n");
    assert_eq!(
        journal
            .replacement_site(current.repo, &b_ticket, 102)
            .unwrap(),
        ReplacementSite::Retain
    );
    assert_eq!(fs::read(a_new_dir.join("left")).unwrap(), b"7\n");
    current.repo.unchanged(&a_tree, &base).unwrap();
    current.repo.unchanged(&b_tree, &base).unwrap();
    assert_eq!(current.repo.oid(MAIN).unwrap(), base);
    assert_eq!(current.repo.oid(OTHER).unwrap(), base);
    assert_eq!(journal.register(&a_snapshot).unwrap(), a_ticket);
    assert_eq!(journal.register(&b_snapshot).unwrap(), b_ticket);
    let done = journal.db.head().unwrap();
    let trees = registered(current.repo);
    assert!(
        journal
            .replace_once(
                &mut current,
                &a_ticket,
                101,
                &a_stop,
                claim(11, 30, MAIN, &base, Part::Left)
            )
            .is_err()
    );
    assert_eq!(journal.db.head().unwrap(), done);
    assert_eq!(registered(current.repo), trees);
    drop(current);
    drop(journal);

    let journal = Journal::open(&repo, &anchor).unwrap();
    let mut reopened = Lab::new(&mut repo).unwrap();
    assert!(matches!(
        journal.replacement_status(&a_ticket, 101).unwrap(),
        ReplacementStatus::Recorded(_)
    ));
    assert!(matches!(
        journal.replacement_status(&b_ticket, 102).unwrap(),
        ReplacementStatus::Recorded(_)
    ));
    assert!(
        journal
            .replace_once(
                &mut reopened,
                &a_ticket,
                101,
                &a_stop,
                claim(11, 31, MAIN, &base, Part::Left)
            )
            .is_err()
    );
    assert_eq!(journal.db.head().unwrap(), done);
    assert_eq!(registered(reopened.repo), trees);
}

#[test]
fn invalid_replacement_never_records_an_intent_or_overwrites_local_changes() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (a, _, a_ticket, a_tree) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let (b, _, b_ticket, _) = prepare(&mut old, &journal, claim(21, 22, OTHER, &base, Part::Right));
    let a_stop = review(&mut old, &journal, a, &a_ticket, 101);
    let b_stop = review(&mut old, &journal, b, &b_ticket, 102);
    drop(old);
    let mut current = Lab::new(&mut repo).unwrap();
    let clean_head = journal.db.head().unwrap();
    let trees = registered(current.repo);
    let good = || claim(11, 30, MAIN, &base, Part::Left);
    let wrong = Ticket {
        tree: a_ticket.tree + 100,
        ..a_ticket.clone()
    };
    assert!(journal.replacement_site(current.repo, &wrong, 101).is_err());
    let mut expanded = good();
    expanded.parts.insert(Part::Right);
    let mut expired = good();
    expired.until = Instant::now();
    for (ticket, request, stop, proposal) in [
        (&wrong, 101, &a_stop, good()),
        (&a_ticket, 999, &a_stop, good()),
        (&a_ticket, 101, &b_stop, good()),
        (
            &a_ticket,
            101,
            &a_stop,
            claim(99, 30, MAIN, &base, Part::Left),
        ),
        (
            &a_ticket,
            101,
            &a_stop,
            claim(11, 30, OTHER, &base, Part::Left),
        ),
        (&a_ticket, 101, &a_stop, expanded),
        (&a_ticket, 101, &a_stop, expired),
    ] {
        assert!(
            journal
                .replace_once(&mut current, ticket, request, stop, proposal)
                .is_err()
        );
        assert_eq!(
            journal.replacement_status(&a_ticket, 101).unwrap(),
            ReplacementStatus::Unclaimed
        );
        assert_eq!(journal.db.head().unwrap(), clean_head);
        assert_eq!(registered(current.repo), trees);
    }
    current.leases.stopped = true;
    assert!(
        journal
            .replace_once(&mut current, &a_ticket, 101, &a_stop, good())
            .is_err()
    );
    current.leases.stopped = false;
    assert_eq!(journal.db.head().unwrap(), clean_head);

    fs::write(a_tree.join("left"), b"local change\n").unwrap();
    assert!(
        journal
            .replace_once(&mut current, &a_ticket, 101, &a_stop, good())
            .is_err()
    );
    assert_eq!(fs::read(a_tree.join("left")).unwrap(), b"local change\n");
    assert_eq!(
        journal.replacement_status(&a_ticket, 101).unwrap(),
        ReplacementStatus::Unclaimed
    );
    assert_eq!(
        journal.replacement_status(&b_ticket, 102).unwrap(),
        ReplacementStatus::Unclaimed
    );
    assert_eq!(journal.db.head().unwrap(), clean_head);
    assert_eq!(registered(current.repo), trees);
    assert!(current.leases.rows.is_empty());

    // A's changed tree stays untouched while the disjoint original B can continue.
    let before_replacement = journal.db.head().unwrap();
    assert_eq!(journal.replacement_prepared(&b_ticket, 102).unwrap(), None);
    let replacement = journal
        .replace_once(
            &mut current,
            &b_ticket,
            102,
            &b_stop,
            claim(21, 40, OTHER, &base, Part::Right),
        )
        .unwrap();
    assert_eq!(
        journal.replacement_status(&a_ticket, 101).unwrap(),
        ReplacementStatus::Unclaimed
    );
    assert!(matches!(
        journal.replacement_status(&b_ticket, 102).unwrap(),
        ReplacementStatus::Recorded(_)
    ));
    assert_eq!(
        journal.db.head().unwrap().revision,
        before_replacement.revision + 3
    );
    assert_eq!(journal.replacement_prepared(&b_ticket, 102).unwrap(), None);
    assert_eq!(fs::read(a_tree.join("left")).unwrap(), b"local change\n");

    let right = current.repo.blob(&base, "right").unwrap();
    let new_tree = current.leases.rows[&replacement.fence].dir.clone();
    current
        .write(replacement, 501, edit(Part::Right, &right, b"8\n"))
        .unwrap();
    assert_eq!(fs::read(new_tree.join("right")).unwrap(), b"8\n");

    current.leases.stopped = true;
    current.revoke(replacement).unwrap();
    let new_stop = stopped(&current, replacement).unwrap();
    let completed = journal.db.head().unwrap();
    drop(current);
    drop(journal);
    let journal = Journal::open(&repo, &anchor).unwrap();
    let ReplacementStatus::Recorded(new_ticket) =
        journal.replacement_status(&b_ticket, 102).unwrap()
    else {
        panic!("replacement receipt did not identify the new tree");
    };
    assert_ne!(new_ticket, b_ticket);
    assert_eq!(journal.db.head().unwrap(), completed);
    journal.begin(&new_ticket, 103).unwrap();
    assert_eq!(
        journal
            .review(&mut repo, &new_ticket, 103, &new_stop)
            .unwrap(),
        Outcome::Recorded(Finding::Retain),
    );
    assert_eq!(fs::read(new_tree.join("right")).unwrap(), b"8\n");
    assert_eq!(fs::read(a_tree.join("left")).unwrap(), b"local change\n");

    let mut impossible = journal
        .transact(|_, state| Ok(state.replacements[&b_ticket.tree].clone()))
        .unwrap();
    assert!(impossible.completed.is_some() && !impossible.prepared);
    impossible.prepared = true;
    journal.db.transact(|tx| impossible.save(tx)).unwrap();
    let invalid = journal.db.head().unwrap();
    assert!(journal.replacement_prepared(&b_ticket, 102).is_err());
    assert!(journal.replacement_status(&b_ticket, 102).is_err());
    assert_eq!(journal.db.head().unwrap(), invalid);
    drop(journal);
    assert!(Journal::open(&repo, &anchor).is_err());
    assert_eq!(fs::read(new_tree.join("right")).unwrap(), b"8\n");
    assert_eq!(fs::read(a_tree.join("left")).unwrap(), b"local change\n");
}

#[test]
fn checkout_failure_leaves_one_intent_and_cannot_reissue_after_reopen() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (holder, _, ticket, original) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let stopped = review(&mut old, &journal, holder, &ticket, 101);
    drop(old);

    let obstruction = repo.fixture_root().join("tree-2");
    fs::create_dir(&obstruction).unwrap();
    fs::write(obstruction.join("keep"), b"fixture obstruction").unwrap();
    let mut current = Lab::new(&mut repo).unwrap();
    let before = journal.db.head().unwrap();
    let trees = registered(current.repo);
    let followup = || claim(11, 30, MAIN, &base, Part::Left);
    assert!(
        journal
            .replace_once(&mut current, &ticket, 101, &stopped, followup())
            .is_err()
    );
    assert_eq!(
        journal.replacement_status(&ticket, 101).unwrap(),
        ReplacementStatus::Pending
    );
    let pending = journal.db.head().unwrap();
    assert_eq!(
        journal
            .replacement_site(current.repo, &ticket, 101)
            .unwrap(),
        ReplacementSite::Retain
    );
    assert_eq!(journal.db.head().unwrap(), pending);
    assert_eq!(pending.revision, before.revision + 2);
    assert_eq!(
        journal.replacement_prepared(&ticket, 101).unwrap(),
        Some(false)
    );
    assert_eq!(registered(current.repo), trees);
    assert!(current.leases.rows.is_empty());
    current.repo.unchanged(&original, &base).unwrap();
    assert_eq!(
        fs::read(obstruction.join("keep")).unwrap(),
        b"fixture obstruction"
    );
    drop(current);
    drop(journal);

    let journal = Journal::open(&repo, &anchor).unwrap();
    let mut reopened = Lab::new(&mut repo).unwrap();
    assert_eq!(
        journal.replacement_status(&ticket, 101).unwrap(),
        ReplacementStatus::Pending
    );
    assert!(
        journal
            .replace_once(&mut reopened, &ticket, 101, &stopped, followup())
            .is_err()
    );
    assert_eq!(journal.db.head().unwrap(), pending);
    assert_eq!(registered(reopened.repo), trees);
    assert!(reopened.leases.rows.is_empty());
    drop(reopened);

    // Rewrite only this fixture using the historical wire format, then cold-open.
    let key = ticket.tree.to_string();
    let intent = journal
        .transact(|_, state| Ok(state.replacements[&ticket.tree].clone()))
        .unwrap();
    assert_eq!(intent.planned_tree, Some(2));
    let replace_fixture_record = |journal: &Journal, planned_tree, prepared| {
        let mut record = intent.clone();
        record.planned_tree = planned_tree;
        record.prepared = prepared;
        let bytes = super::encode(&record).unwrap();
        let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(json.get("planned_tree").is_some(), planned_tree.is_some());
        assert_eq!(
            json.get("prepared").and_then(serde_json::Value::as_bool),
            prepared.then_some(true)
        );
        assert_eq!(json.get("prepared").is_some(), prepared);
        journal
            .db
            .transact(|tx| tx.put(super::REPLACEMENTS, &key, bytes))
            .unwrap();
    };
    replace_fixture_record(&journal, Some(2), true);
    let prepared = journal.db.head().unwrap();
    assert_eq!(
        journal.replacement_prepared(&ticket, 101).unwrap(),
        Some(true)
    );
    assert_eq!(journal.db.head().unwrap(), prepared);
    replace_fixture_record(&journal, None, false);
    drop(journal);

    let journal = Journal::open(&repo, &anchor).unwrap();
    let legacy_head = journal.db.head().unwrap();
    assert_eq!(
        journal.replacement_prepared(&ticket, 101).unwrap(),
        Some(false)
    );
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let legacy_cursor = repo.next_checkout_number().unwrap();
    let mut legacy_lab = Lab::new(&mut repo).unwrap();
    assert!(
        journal
            .resume_prepared_replacement(&mut legacy_lab, &ticket, 101, &stopped, followup())
            .is_err()
    );
    assert!(
        journal
            .claim_new(&mut legacy_lab, claim(21, 22, OTHER, &base, Part::Right))
            .is_err()
    );
    assert!(legacy_lab.leases.rows.is_empty());
    assert_eq!(
        legacy_lab.repo.next_checkout_number().unwrap(),
        legacy_cursor
    );
    drop(legacy_lab);
    assert_eq!(
        journal.replacement_status(&ticket, 101).unwrap(),
        ReplacementStatus::Pending
    );
    assert_eq!(
        journal.replacement_site(&repo, &ticket, 101).unwrap(),
        ReplacementSite::Unknown
    );
    assert_eq!(journal.db.head().unwrap(), legacy_head);
    assert_eq!(registered(&repo), trees);
    assert_eq!(
        fs::read(obstruction.join("keep")).unwrap(),
        b"fixture obstruction"
    );

    // A new-format pending intent may not claim an already registered slot.
    replace_fixture_record(&journal, None, true);
    let contradictory = journal.db.head().unwrap();
    assert!(journal.replacement_prepared(&ticket, 101).is_err());
    assert!(journal.replacement_status(&ticket, 101).is_err());
    assert_eq!(journal.db.head().unwrap(), contradictory);
    replace_fixture_record(&journal, Some(ticket.tree), false);
    let corrupt_head = journal.db.head().unwrap();
    assert!(journal.replacement_status(&ticket, 101).is_err());
    assert!(journal.replacement_site(&repo, &ticket, 101).is_err());
    assert_eq!(journal.db.head().unwrap(), corrupt_head);
    drop(journal);
    assert!(Journal::open(&repo, &anchor).is_err());
    assert_eq!(registered(&repo), trees);
    assert_eq!(
        fs::read(obstruction.join("keep")).unwrap(),
        b"fixture obstruction"
    );
}

#[test]
fn replacement_resume_rejects_non_cold_inputs_and_changed_original() {
    use super::super::save_meta;

    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (journal, anchor) = Journal::create(old.repo).unwrap();
    let (holder, _, ticket, original) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let (other, _, other_ticket, _) =
        prepare(&mut old, &journal, claim(21, 22, OTHER, &base, Part::Right));
    let proof = review(&mut old, &journal, holder, &ticket, 101);
    let reviewed = journal.begin(&ticket, 101).unwrap();
    let _ = review(&mut old, &journal, other, &other_ticket, 102);
    let other_review = journal.begin(&other_ticket, 102).unwrap();
    assert!(other_review > reviewed);
    drop(old);
    let planned = repo.fixture_root().join("tree-3");
    let proposal = || claim(11, 30, MAIN, &base, Part::Left);

    // Seed the prepared record before any checkout attempt can consume tree 3.
    let generation = Lab::new(&mut repo).unwrap().leases.generation;
    assert!(generation > other_review);
    let record = super::Replacement {
        ticket: ticket.clone(),
        review_request: 101,
        job: 11,
        owner: 30,
        generation,
        planned_tree: Some(3),
        completed: None,
        prepared: true,
        resumed_from: None,
    };
    assert!(
        !serde_json::to_value(&record)
            .unwrap()
            .as_object()
            .unwrap()
            .contains_key("resumed_from")
    );
    journal
        .transact(|tx, mut state| {
            record.save(tx)?;
            state.meta.generation = generation;
            save_meta(tx, &state.meta)
        })
        .unwrap();

    let mut not_cold = Lab::new(&mut repo).unwrap();
    assert_eq!(not_cold.repo.next_checkout_number().unwrap(), 3);
    let prepared = journal.db.head().unwrap();
    assert_eq!(
        journal.replacement_prepared(&ticket, 101).unwrap(),
        Some(true)
    );
    assert!(
        journal
            .resume_prepared_replacement(&mut not_cold, &ticket, 101, &proof, proposal())
            .is_err()
    );
    assert_eq!(journal.db.head().unwrap(), prepared);
    assert!(!planned.exists());
    drop(not_cold);
    drop(journal);

    let journal = Journal::open(&repo, &anchor).unwrap();
    let mut cold = Lab::new(&mut repo).unwrap();
    assert_eq!(cold.repo.next_checkout_number().unwrap(), 3);
    let new_generation = cold.leases.generation;
    let trees = registered(cold.repo);
    let refs = cold.repo.run(&["for-each-ref"]).unwrap();
    let stable = journal.db.head().unwrap();
    let mut wrong_stop = serde_json::to_value(&proof).unwrap();
    wrong_stop["head"] = "0".repeat(base.len()).into();
    let wrong_stop: StopProof = serde_json::from_value(wrong_stop).unwrap();
    assert!(
        journal
            .resume_prepared_replacement(&mut cold, &ticket, 101, &wrong_stop, proposal())
            .is_err()
    );
    for changed in [
        claim(99, 30, MAIN, &base, Part::Left),
        claim(11, 31, MAIN, &base, Part::Left),
        claim(11, 30, OTHER, &base, Part::Left),
        claim(11, 30, MAIN, &base, Part::Right),
    ] {
        assert!(
            journal
                .resume_prepared_replacement(&mut cold, &ticket, 101, &proof, changed)
                .is_err()
        );
    }
    cold.leases.generation = record.generation;
    assert!(
        journal
            .resume_prepared_replacement(&mut cold, &ticket, 101, &proof, proposal())
            .is_err()
    );
    cold.leases.generation = new_generation;

    fs::write(original.join("left"), b"retained edit").unwrap();
    assert!(
        journal
            .resume_prepared_replacement(&mut cold, &ticket, 101, &proof, proposal())
            .is_err()
    );
    assert_eq!(fs::read(original.join("left")).unwrap(), b"retained edit");
    fs::write(original.join("left"), b"2\n").unwrap();
    fs::create_dir(&planned).unwrap();
    assert!(
        journal
            .resume_prepared_replacement(&mut cold, &ticket, 101, &proof, proposal())
            .is_err()
    );
    assert!(planned.is_dir() && fs::read_dir(&planned).unwrap().next().is_none());
    fs::remove_dir(&planned).unwrap();
    assert_eq!(journal.db.head().unwrap(), stable);

    let mut changed = record.clone();
    changed.owner += 1;
    journal.db.transact(|tx| changed.save(tx)).unwrap();
    let changed_head = journal.db.head().unwrap();
    assert!(
        journal
            .resume_prepared_replacement(
                &mut cold,
                &ticket,
                101,
                &proof,
                claim(11, changed.owner, MAIN, &base, Part::Left),
            )
            .is_err()
    );
    assert_eq!(journal.db.head().unwrap(), changed_head);
    assert_eq!(registered(cold.repo), trees);
    assert_eq!(cold.repo.run(&["for-each-ref"]).unwrap(), refs);
    assert_eq!(cold.repo.next_checkout_number().unwrap(), 3);
    assert!(cold.leases.rows.is_empty() && !planned.exists());
    cold.repo.unchanged(&original, &base).unwrap();

    let legacy = super::Replacement {
        ticket: other_ticket.clone(),
        review_request: 102,
        job: 21,
        owner: 32,
        generation: new_generation,
        planned_tree: None,
        completed: None,
        prepared: false,
        resumed_from: None,
    };
    journal
        .transact(|tx, mut state| {
            record.save(tx)?;
            legacy.save(tx)?;
            state.meta.generation = legacy.generation;
            save_meta(tx, &state.meta)
        })
        .unwrap();
    drop(cold);
    drop(journal);

    let journal = Journal::open(&repo, &anchor).unwrap();
    let mut cold = Lab::new(&mut repo).unwrap();
    assert_eq!(cold.repo.next_checkout_number().unwrap(), 3);
    assert_eq!(
        journal.replacement_prepared(&ticket, 101).unwrap(),
        Some(true)
    );
    assert_eq!(
        journal.replacement_status(&other_ticket, 102).unwrap(),
        ReplacementStatus::Pending
    );
    assert_eq!(
        journal.replacement_site(cold.repo, &ticket, 101).unwrap(),
        ReplacementSite::Absent
    );
    let pending = journal.db.head().unwrap();
    assert!(
        journal
            .resume_prepared_replacement(&mut cold, &ticket, 101, &proof, proposal())
            .is_err()
    );
    assert_eq!(journal.db.head().unwrap(), pending);
    assert_eq!(registered(cold.repo), trees);
    assert_eq!(cold.repo.next_checkout_number().unwrap(), 3);
    assert!(cold.leases.rows.is_empty() && !planned.exists());

    let mut resumed = record.clone();
    resumed.prepared = false;
    resumed.resumed_from = Some(record.generation);
    resumed.generation = cold.leases.generation;
    journal
        .transact(|tx, mut state| {
            resumed.save(tx)?;
            state.meta.generation = resumed.generation;
            save_meta(tx, &state.meta)
        })
        .unwrap();
    drop(cold);
    drop(journal);
    for inconsistent in [
        super::Replacement {
            resumed_from: Some(reviewed),
            ..resumed.clone()
        },
        super::Replacement {
            resumed_from: Some(other_review),
            ..resumed.clone()
        },
        super::Replacement {
            resumed_from: Some(resumed.generation),
            ..resumed.clone()
        },
        super::Replacement {
            planned_tree: None,
            ..resumed.clone()
        },
        super::Replacement {
            prepared: true,
            ..resumed.clone()
        },
    ] {
        let journal = Journal::open(&repo, &anchor).unwrap();
        assert_eq!(
            journal.replacement_status(&ticket, 101).unwrap(),
            ReplacementStatus::Pending
        );
        assert_eq!(
            journal.replacement_prepared(&ticket, 101).unwrap(),
            Some(false)
        );
        journal.db.transact(|tx| inconsistent.save(tx)).unwrap();
        let corrupt = journal.db.head().unwrap();
        assert!(journal.replacement_prepared(&ticket, 101).is_err());
        assert_eq!(journal.db.head().unwrap(), corrupt);
        drop(journal);
        assert!(Journal::open(&repo, &anchor).is_err());
        let ledger = workflow_store::SqliteLedger::open(
            &repo.fixture_root().join(super::super::DIRECTORY),
            super::super::PROJECT,
        )
        .unwrap();
        ledger.transact(|tx| resumed.save(tx)).unwrap();
    }
    // Restore the prepared original and give the legacy intent a known,
    // independent slot. The same original request can now resume.
    let journal = Journal::open(&repo, &anchor).unwrap();
    let known = super::Replacement {
        planned_tree: Some(4),
        ..legacy
    };
    journal
        .transact(|tx, mut state| {
            record.save(tx)?;
            known.save(tx)?;
            state.meta.generation = known.generation;
            save_meta(tx, &state.meta)
        })
        .unwrap();
    drop(journal);
    let journal = Journal::open(&repo, &anchor).unwrap();
    let mut cold = Lab::new(&mut repo).unwrap();
    assert_eq!(cold.repo.next_checkout_number().unwrap(), 3);
    assert_eq!(registered(cold.repo), trees);
    let ready = journal.db.head().unwrap();
    let successor = journal
        .resume_prepared_replacement(&mut cold, &ticket, 101, &proof, proposal())
        .unwrap();
    assert_eq!(cold.leases.rows[&successor.fence].dir, planned);
    assert_eq!(journal.db.head().unwrap().revision, ready.revision + 2);
    assert_eq!(
        journal.replacement_status(&other_ticket, 102).unwrap(),
        ReplacementStatus::Pending
    );
}

#[test]
fn existing_disjoint_registration_in_current_generation_allows_replacement() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, _) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (a, _, a_ticket, a_tree) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let a_stop = review(&mut old, &journal, a, &a_ticket, 101);
    drop(old);

    let mut current = Lab::new(&mut repo).unwrap();
    let (b, b_snapshot, b_ticket, b_tree) = prepare(
        &mut current,
        &journal,
        claim(21, 22, OTHER, &base, Part::Right),
    );
    let successor = journal
        .replace_once(
            &mut current,
            &a_ticket,
            101,
            &a_stop,
            claim(11, 30, MAIN, &base, Part::Left),
        )
        .unwrap();
    assert_eq!(successor.generation, b.generation);
    assert!(matches!(
        journal.replacement_status(&a_ticket, 101).unwrap(),
        ReplacementStatus::Recorded(_)
    ));
    assert_eq!(journal.register(&b_snapshot).unwrap(), b_ticket);
    assert_eq!(current.leases.rows[&b.fence].dir, b_tree);
    assert_ne!(current.leases.rows[&successor.fence].dir, a_tree);
    current.repo.unchanged(&a_tree, &base).unwrap();
    current.repo.unchanged(&b_tree, &base).unwrap();
}

#[test]
fn renamed_journal_keeps_fixture_closed_to_unjournaled_claims() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let watermark = journal.db.head().unwrap();
    let trees = registered(&repo);
    drop(journal);

    let root = repo.fixture_root().to_path_buf();
    let journal_path = root.join("lease-journal");
    let retained = root.join("lease-journal-retained");
    fs::rename(&journal_path, &retained).unwrap();
    assert!(!journal_path.exists());
    assert!(retained.is_dir());
    assert!(Journal::open(&repo, &anchor).is_err());
    let mut lab = Lab::new(&mut repo).unwrap();
    assert!(lab.claim(claim(11, 12, MAIN, &base, Part::Left)).is_err());
    assert!(lab.leases.rows.is_empty());
    assert_eq!(registered(lab.repo), trees);
    fs::rename(retained, journal_path).unwrap();
    let reopened = Journal::open(lab.repo, &anchor).unwrap();
    assert_eq!(reopened.db.head().unwrap(), watermark);
}

#[test]
fn claim_new_rejects_a_journal_from_another_fixture() {
    let repo = Repository::new(MAIN).unwrap();
    let (journal, _) = Journal::create(&repo).unwrap();
    let watermark = journal.db.head().unwrap();
    let mut foreign = Repository::new(MAIN).unwrap();
    let base = foreign.oid(MAIN).unwrap();
    let trees = registered(&foreign);
    let mut lab = Lab::new(&mut foreign).unwrap();
    assert!(
        journal
            .claim_new(&mut lab, claim(11, 12, MAIN, &base, Part::Left))
            .is_err()
    );
    assert!(lab.leases.rows.is_empty());
    assert_eq!(registered(lab.repo), trees);
    assert_eq!(journal.db.head().unwrap(), watermark);
}

fn exhausted_fence_preserves_pending_slot(replace_other: bool) {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (a, _, a_ticket, a_tree) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let b = replace_other.then(|| {
        let (holder, _, ticket, _) =
            prepare(&mut old, &journal, claim(21, 22, OTHER, &base, Part::Right));
        (holder, ticket)
    });
    let a_stop = review(&mut old, &journal, a, &a_ticket, 101);
    let b = b.map(|(holder, ticket)| {
        let proof = review(&mut old, &journal, holder, &ticket, 102);
        (ticket, proof)
    });
    drop(old);

    let mut failing = Lab::new(&mut repo).unwrap();
    failing.leases.next_fence = u64::MAX;
    let planned = failing.repo.next_checkout_number().unwrap();
    assert_eq!(planned, if replace_other { 3 } else { 2 });
    let absent = failing.repo.fixture_root().join(format!("tree-{planned}"));
    let trees = registered(failing.repo);
    let before = journal.db.head().unwrap();
    assert!(
        journal
            .replace_once(
                &mut failing,
                &a_ticket,
                101,
                &a_stop,
                claim(11, 30, MAIN, &base, Part::Left)
            )
            .is_err()
    );
    assert_eq!(failing.repo.next_checkout_number().unwrap(), planned);
    assert_eq!(journal.db.head().unwrap().revision, before.revision + 2);
    assert_eq!(registered(failing.repo), trees);
    assert!(!absent.exists());
    drop(failing);
    drop(journal);

    let journal = Journal::open(&repo, &anchor).unwrap();
    assert!(repo.edit(&base, "right", "9\n").is_err());
    assert_eq!(repo.next_checkout_number().unwrap(), planned);
    assert_eq!(registered(&repo), trees);
    assert!(!absent.exists());
    let mut current = Lab::new(&mut repo).unwrap();
    let next = if let Some((ticket, proof)) = b {
        journal
            .replace_once(
                &mut current,
                &ticket,
                102,
                &proof,
                claim(21, 40, OTHER, &base, Part::Right),
            )
            .unwrap()
    } else {
        journal
            .claim_new(&mut current, claim(21, 40, OTHER, &base, Part::Right))
            .unwrap()
    };
    let active = current.leases.rows[&next.fence].dir.clone();
    assert_eq!(
        active,
        current
            .repo
            .fixture_root()
            .join(format!("tree-{}", planned + 1))
    );
    assert_eq!(current.repo.next_checkout_number().unwrap(), planned + 2);
    let right = current.repo.blob(&base, "right").unwrap();
    current
        .write(next, 321, edit(Part::Right, &right, b"9\n"))
        .unwrap();
    assert_eq!(fs::read(active.join("right")).unwrap(), b"9\n");
    assert_eq!(
        journal.replacement_status(&a_ticket, 101).unwrap(),
        ReplacementStatus::Pending
    );
    assert_eq!(
        journal
            .replacement_site(current.repo, &a_ticket, 101)
            .unwrap(),
        ReplacementSite::Absent
    );
    assert!(!absent.exists());
    current.repo.unchanged(&a_tree, &base).unwrap();
}

#[test]
fn independent_claim_skips_a_pending_slot_after_fence_exhaustion() {
    exhausted_fence_preserves_pending_slot(false);
}

#[test]
fn independent_replacement_skips_a_pending_slot_after_fence_exhaustion() {
    exhausted_fence_preserves_pending_slot(true);
}

#[test]
fn empty_checkout_obstruction_is_retained_and_independent_claim_skips_it() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, _) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (holder, _, ticket, original) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let proof = review(&mut old, &journal, holder, &ticket, 101);
    drop(old);

    let empty = repo.fixture_root().join("tree-2");
    fs::create_dir(&empty).unwrap();
    let trees = registered(&repo);
    let mut current = Lab::new(&mut repo).unwrap();
    assert!(
        journal
            .replace_once(
                &mut current,
                &ticket,
                101,
                &proof,
                claim(11, 30, MAIN, &base, Part::Left)
            )
            .is_err()
    );
    assert_eq!(
        journal.replacement_status(&ticket, 101).unwrap(),
        ReplacementStatus::Pending
    );
    assert_eq!(
        journal
            .replacement_site(current.repo, &ticket, 101)
            .unwrap(),
        ReplacementSite::Retain
    );
    assert!(current.leases.rows.is_empty());
    assert_eq!(registered(current.repo), trees);
    assert!(empty.is_dir() && fs::read_dir(&empty).unwrap().next().is_none());

    let other = journal
        .claim_new(&mut current, claim(21, 22, OTHER, &base, Part::Right))
        .unwrap();
    assert_eq!(
        current.leases.rows[&other.fence].dir,
        current.repo.fixture_root().join("tree-3")
    );
    assert_eq!(
        journal.replacement_status(&ticket, 101).unwrap(),
        ReplacementStatus::Pending
    );
    assert!(empty.is_dir() && fs::read_dir(&empty).unwrap().next().is_none());
    current.repo.unchanged(&original, &base).unwrap();
}

fn registered_original_keeps_job_and_branch(requested: bool, finding: Option<Finding>) {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, _) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (holder, _, ticket, tree) =
        prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    if finding == Some(Finding::Retain) {
        fs::write(tree.join("left"), b"retained local edit").unwrap();
    }
    old.leases.stopped = true;
    old.revoke(holder).unwrap();
    let proof = stopped(&old, holder).unwrap();
    if requested {
        journal.begin(&ticket, 101).unwrap();
    }
    if let Some(expected) = finding {
        assert_eq!(
            journal.review(old.repo, &ticket, 101, &proof).unwrap(),
            Outcome::Recorded(expected)
        );
    }
    drop(old);

    let mut current = Lab::new(&mut repo).unwrap();
    assert!(current.leases.generation > holder.generation);
    let head = journal.db.head().unwrap();
    let trees = registered(current.repo);
    let next = current.repo.next_checkout_number().unwrap();
    let fence = current.leases.next_fence;
    for overlap in [
        claim(11, 30, OTHER, &base, Part::Right),
        claim(21, 30, MAIN, &base, Part::Right),
    ] {
        assert!(
            journal.claim_new(&mut current, overlap).is_err(),
            "ordinary claim bypassed the registered original"
        );
        assert_eq!(current.leases.next_fence, fence);
        assert!(current.leases.rows.is_empty());
        assert_eq!(current.repo.next_checkout_number().unwrap(), next);
        assert_eq!(registered(current.repo), trees);
        assert_eq!(journal.db.head().unwrap(), head);
    }

    let unrelated = journal
        .claim_new(&mut current, claim(21, 22, OTHER, &base, Part::Right))
        .unwrap();
    let after = journal.db.head().unwrap();
    assert_eq!(after.revision, head.revision + 3);
    let snapshot = freeze(&current, unrelated).unwrap();
    journal.register(&snapshot).unwrap();
    assert_eq!(journal.db.head().unwrap(), after);
    if finding == Some(Finding::CleanStopped) {
        let replacement = journal
            .replace_once(
                &mut current,
                &ticket,
                101,
                &proof,
                claim(11, 30, MAIN, &base, Part::Left),
            )
            .unwrap();
        assert_ne!(current.leases.rows[&replacement.fence].dir, tree);
    }
}

#[test]
fn newly_registered_original_blocks_ordinary_job_and_branch_reuse() {
    registered_original_keeps_job_and_branch(false, None);
}

#[test]
fn original_awaiting_review_blocks_ordinary_job_and_branch_reuse() {
    registered_original_keeps_job_and_branch(true, None);
}

#[test]
fn retained_original_blocks_ordinary_job_and_branch_reuse() {
    registered_original_keeps_job_and_branch(true, Some(Finding::Retain));
}

#[test]
fn clean_stopped_original_blocks_ordinary_reuse_but_can_be_replaced() {
    registered_original_keeps_job_and_branch(true, Some(Finding::CleanStopped));
}

#[test]
fn plain_claim_survives_lost_reply() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let initial = journal.db.head().unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let holder = journal
        .claim_new(&mut old, claim(11, 12, MAIN, &base, Part::Left))
        .unwrap();
    let tree = old.leases.rows[&holder.fence].dir.clone();
    let before = old.repo.blob(&base, "left").unwrap();
    let commit = old
        .write(
            holder,
            101,
            edit(Part::Left, &before, b"preserve my edit\n"),
        )
        .unwrap();
    let watermark = journal.db.head().unwrap();
    assert_eq!(watermark.revision, initial.revision + 3);
    let trees = registered(old.repo);
    // The caller loses the original reply and never asks to register the checkout.
    drop(old);
    drop(journal);

    let journal = Journal::open(&repo, &anchor).unwrap();
    let mut current = Lab::new(&mut repo).unwrap();
    for duplicate in [
        claim(11, 99, OTHER, &base, Part::Right),
        claim(21, 99, MAIN, &base, Part::Right),
    ] {
        assert!(journal.claim_new(&mut current, duplicate).is_err());
        assert_eq!(journal.db.head().unwrap(), watermark);
        assert_eq!(registered(current.repo), trees);
        assert!(current.leases.rows.is_empty());
        assert_eq!(fs::read(tree.join("left")).unwrap(), b"preserve my edit\n");
        assert_eq!(
            current.repo.blob(&commit, "left").unwrap(),
            b"preserve my edit\n"
        );
    }
    let unrelated = journal
        .claim_new(&mut current, claim(21, 22, OTHER, &base, Part::Right))
        .unwrap();
    assert_eq!(journal.db.head().unwrap().revision, watermark.revision + 3);
    assert_ne!(current.leases.rows[&unrelated.fence].dir, tree);
    assert_eq!(fs::read(tree.join("left")).unwrap(), b"preserve my edit\n");
}

#[test]
fn replacement_must_not_recycle_a_recorded_fence() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let mut old = Lab::new(&mut repo).unwrap();
    let (a, _, a_ticket, _) = prepare(&mut old, &journal, claim(11, 12, MAIN, &base, Part::Left));
    let (b, _, b_ticket, _) = prepare(&mut old, &journal, claim(21, 22, OTHER, &base, Part::Right));
    let a_stop = review(&mut old, &journal, a, &a_ticket, 101);
    let b_stop = review(&mut old, &journal, b, &b_ticket, 102);
    drop(old);

    let mut first = Lab::new(&mut repo).unwrap();
    let recorded = journal
        .replace_once(
            &mut first,
            &a_ticket,
            101,
            &a_stop,
            claim(11, 42, MAIN, &base, Part::Left),
        )
        .unwrap();
    assert_eq!(recorded.fence, 1);
    let head = journal.db.head().unwrap();
    let trees = registered(first.repo);
    let number = first.repo.next_checkout_number().unwrap();
    drop(first);
    drop(journal);

    // Reproduce a new process whose empty registry allocates its generation
    // before opening the journal and learning the durable generation floor.
    let mut cold = Lab::new(&mut repo).unwrap();
    cold.leases.generation = recorded.generation;
    assert_eq!(cold.leases.next_fence, 0);
    let journal = Journal::open(cold.repo, &anchor).unwrap();
    let next_b = || claim(21, recorded.owner, OTHER, &base, Part::Right);
    assert!(
        journal
            .replace_once(&mut cold, &b_ticket, 102, &b_stop, next_b())
            .is_err(),
        "cold replacement recycled a recorded generation, fence and owner",
    );
    assert_eq!(journal.db.head().unwrap(), head);
    assert_eq!(
        journal.replacement_status(&b_ticket, 102).unwrap(),
        ReplacementStatus::Unclaimed
    );
    assert_eq!(registered(cold.repo), trees);
    assert_eq!(cold.repo.next_checkout_number().unwrap(), number);
    assert!(cold.leases.rows.is_empty());
    drop(cold);

    let mut current = Lab::new(&mut repo).unwrap();
    let next = journal
        .replace_once(&mut current, &b_ticket, 102, &b_stop, next_b())
        .unwrap();
    assert!(next.generation > recorded.generation);
    assert_eq!(next.fence, recorded.fence);
    assert_eq!(next.owner, recorded.owner);
    let before = current.repo.blob(&base, "right").unwrap();
    assert!(
        current
            .write(recorded, 201, edit(Part::Right, &before, b"stale\n"))
            .is_err()
    );
    let new = current
        .write(next, 201, edit(Part::Right, &before, b"active\n"))
        .unwrap();
    assert_eq!(current.repo.blob(&new, "right").unwrap(), b"active\n");
}

#[test]
fn ordinary_checkout_obstruction_consumes_its_fence_and_keeps_running_unrelated_work() {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let (journal, _) = Journal::create(&repo).unwrap();
    let obstruction = repo.fixture_root().join("tree-1");
    fs::create_dir(&obstruction).unwrap();
    let mut lab = Lab::new(&mut repo).unwrap();
    let start = journal.db.head().unwrap();
    let trees = registered(lab.repo);
    let original = || claim(11, 12, MAIN, &base, Part::Left);
    assert!(journal.claim_new(&mut lab, original()).is_err());
    let reserved = journal.db.head().unwrap();
    assert_eq!(reserved.revision, start.revision + 2);
    assert_eq!(lab.leases.next_fence, 1);
    assert!(journal.claim_new(&mut lab, original()).is_err());
    assert_eq!(journal.db.head().unwrap(), reserved);
    assert_eq!(registered(lab.repo), trees);
    assert!(lab.leases.rows.is_empty());

    let other = journal
        .claim_new(&mut lab, claim(21, 22, OTHER, &base, Part::Right))
        .unwrap();
    assert_eq!(other.fence, 2);
    assert_eq!(
        lab.leases.rows[&other.fence].dir,
        lab.repo.fixture_root().join("tree-2")
    );
    assert_eq!(journal.db.head().unwrap().revision, reserved.revision + 3);
    assert!(obstruction.is_dir() && fs::read_dir(obstruction).unwrap().next().is_none());
}

#[test]
fn ordinary_pending_claim_blocks_late_registration_and_replacement() {
    let legacy = "refs/heads/legacy";
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    for branch in [OTHER, legacy] {
        repo.run(&["update-ref", branch, &base, ""]).unwrap();
    }
    let mut old = Lab::new(&mut repo).unwrap();
    let original = old.claim(claim(11, 12, MAIN, &base, Part::Left)).unwrap();
    let delayed = old
        .claim(claim(31, 32, legacy, &base, Part::Right))
        .unwrap();
    let original_snapshot = freeze(&old, original).unwrap();
    let delayed_snapshot = freeze(&old, delayed).unwrap();
    let (journal, _) = Journal::create(old.repo).unwrap();
    let ticket = journal.register(&original_snapshot).unwrap();
    let proof = review(&mut old, &journal, original, &ticket, 101);
    drop(old);

    let obstruction = repo.fixture_root().join("tree-3");
    fs::create_dir(&obstruction).unwrap();
    let mut lab = Lab::new(&mut repo).unwrap();
    let start = journal.db.head().unwrap();
    let mut pending = claim(21, 22, OTHER, &base, Part::Left);
    pending.parts.insert(Part::Right);
    assert!(journal.claim_new(&mut lab, pending).is_err());
    let reserved = journal.db.head().unwrap();
    assert_eq!(reserved.revision, start.revision + 2);
    let trees = registered(lab.repo);
    let pending_generation = lab.leases.generation;
    drop(lab);
    let mut lab = Lab::new(&mut repo).unwrap();
    assert!(lab.leases.generation > pending_generation);
    assert!(journal.register(&delayed_snapshot).is_err());
    assert!(
        journal
            .replace_once(
                &mut lab,
                &ticket,
                101,
                &proof,
                claim(11, 30, MAIN, &base, Part::Left),
            )
            .is_err()
    );
    assert_eq!(
        journal.replacement_status(&ticket, 101).unwrap(),
        ReplacementStatus::Unclaimed
    );
    assert_eq!(journal.db.head().unwrap(), reserved);
    assert_eq!(registered(lab.repo), trees);
    assert!(lab.leases.rows.is_empty());
    assert!(obstruction.is_dir() && fs::read_dir(obstruction).unwrap().next().is_none());
}

fn independent_snapshots() -> (Repository, Snapshot, Snapshot) {
    let mut repo = Repository::new(MAIN).unwrap();
    let base = repo.oid(MAIN).unwrap();
    repo.run(&["update-ref", OTHER, &base, ""]).unwrap();
    let mut lab = Lab::new(&mut repo).unwrap();
    let first = lab.claim(claim(11, 12, MAIN, &base, Part::Left)).unwrap();
    let second = lab.claim(claim(21, 22, OTHER, &base, Part::Right)).unwrap();
    let first = freeze(&lab, first).unwrap();
    let second = freeze(&lab, second).unwrap();
    assert_ne!(first.allocation.tree, second.allocation.tree);
    assert_ne!(first.allocation.job, second.allocation.job);
    assert_ne!(first.allocation.owner, second.allocation.owner);
    assert_eq!(first.allocation.generation, second.allocation.generation);
    assert_ne!(first.allocation.fence, second.allocation.fence);
    (repo, first, second)
}

#[test]
fn registration_rejects_a_second_tree_with_the_same_generation_and_fence() {
    let (repo, first, second) = independent_snapshots();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let first_ticket = journal.register(&first).unwrap();
    let head = journal.db.head().unwrap();
    let trees = registered(&repo);

    // Model a rebuilt allocator reusing a fence on the second checkout.
    // Both trees are real fixture checkouts. No concurrent writer is simulated.
    let mut conflicting = second.clone();
    conflicting.allocation.fence = first.allocation.fence;
    assert!(journal.register(&conflicting).is_err());
    assert_eq!(journal.register(&first).unwrap(), first_ticket);
    assert_eq!(journal.db.head().unwrap(), head);
    assert_eq!(registered(&repo), trees);

    let second_ticket = journal.register(&second).unwrap();
    assert_ne!(second_ticket, first_ticket);
    let after = journal.db.head().unwrap();
    assert_eq!(after.revision, head.revision + 1);
    drop(journal);
    let journal = Journal::open(&repo, &anchor).unwrap();
    assert_eq!(journal.register(&first).unwrap(), first_ticket);
    assert_eq!(journal.register(&second).unwrap(), second_ticket);
    assert_eq!(journal.db.head().unwrap(), after);
    assert_eq!(registered(&repo), trees);
}

#[test]
fn cold_open_rejects_individually_valid_tickets_that_share_a_fence() {
    use super::super::{Entry, make_ticket, save};

    let (repo, first, mut second) = independent_snapshots();
    let (journal, anchor) = Journal::create(&repo).unwrap();
    let original = journal.register(&first).unwrap();
    let normal = journal.register(&second).unwrap();
    drop(journal);
    let journal = Journal::open(&repo, &anchor).unwrap();
    assert_eq!(journal.register(&first).unwrap(), original);
    assert_eq!(journal.register(&second).unwrap(), normal);
    let before = journal.db.head().unwrap();
    let trees = registered(&repo);

    // Encode the second fixture snapshot and its matching ticket together.
    // The isolated ledger remains structurally valid apart from the shared fence.
    second.allocation.fence = first.allocation.fence;
    let ticket = make_ticket(&anchor, &second).unwrap();
    assert_eq!(ticket.tree, normal.tree);
    assert_ne!(ticket, normal);
    journal
        .db
        .transact(|tx| {
            save(
                tx,
                &Entry {
                    snapshot: second,
                    ticket,
                    intent: None,
                    finding: None,
                },
            )
        })
        .unwrap();
    assert_eq!(journal.db.head().unwrap().revision, before.revision + 1);
    drop(journal);
    assert!(Journal::open(&repo, &anchor).is_err());
    assert_eq!(registered(&repo), trees);
}
