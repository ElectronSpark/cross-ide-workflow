//! Recover a registered claim when its write authority never reaches the parent.
use super::*;

const MAIN: &str = "refs/heads/main";
const INDEPENDENT: &str = "refs/heads/claim-child";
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
    let mut repo = Repository::borrow_child_checkout()?;
    let journal = Journal::open(&repo, &packet.anchor)?;
    let base = repo.oid(INDEPENDENT)?;
    let mut lab = Lab::new(&mut repo)?;
    let holder = journal.claim_new(&mut lab, independent(&base))?;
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
    // Only the generation crosses the process boundary, never a Holder or Ticket.
    announce(holder.generation)?;
    thread::sleep(Duration::from_secs(45));
    drop(journal);
    Err("fixture parent did not interrupt the claim child".into())
}

fn index(root: &Path, tree: &str) -> Check<Vec<u8>> {
    fs::read(root.join("source/.git/worktrees").join(tree).join("index")).map_err(io_error)
}

#[test]
fn interrupted_claim_recovers_a_review_ticket_without_write_authority() -> Check<()> {
    let mut repo = Repository::new(MAIN)?;
    let root = repo.fixture_root().to_path_buf();
    let base = repo.oid(MAIN)?;
    repo.run(&["update-ref", INDEPENDENT, &base, ""])?;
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

    let packet = Packet {
        challenge: parent_challenge(&root)?,
        anchor: anchor.clone(),
    };
    let mut child = FixtureChild::spawn(&root, "claim", Stdio::piped())?;
    let mut input = child.0.stdin.take().ok_or("missing fixture claim pipe")?;
    serde_json::to_writer(&mut input, &packet).map_err(|_| "cannot send fixture claim packet")?;
    drop(input);
    let generation: u64 = child
        .ready()?
        .parse()
        .map_err(|_| "invalid claim generation")?;
    assert!(generation > initial.generation);
    assert!(Journal::open(&repo, &anchor).is_err());
    child.interrupt()?;

    let journal = Journal::open(&repo, &anchor)?;
    let stable = head(&journal)?;
    assert_eq!(stable.revision, waterline.revision + 1);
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

    let proposal = independent(&base);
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
    Ok(())
}
