//! Inventory of retired worktrees under the private Git fixture.
use super::{Check, Holder, Instant, Lab, Lease, Part, Repository, require};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs::{self, Metadata};
use std::io::Read;
use std::path::{Path, PathBuf};

pub(super) mod journal;
#[cfg(test)]
mod process;

type Hash = [u8; 32];

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Allocation {
    root: Hash,
    job: u64,
    owner: u64,
    generation: u64,
    fence: u64,
    branch: String,
    base: String,
    parts: u8,
    tree: usize,
    gitfile: Hash,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Artifacts {
    tree: DirectoryIdentity,
    admin: DirectoryIdentity,
    backlink: Hash,
    index: Hash,
}

#[cfg(unix)]
type DirectoryIdentity = (u64, u64);
#[cfg(not(unix))]
type DirectoryIdentity = std::time::SystemTime;

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Snapshot {
    allocation: Allocation,
    head: String,
    artifacts: Artifacts,
}

#[cfg_attr(test, derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(test, serde(deny_unknown_fields))]
pub(super) struct StopProof {
    allocation: Allocation,
    head: String,
    wrote: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) enum Finding {
    Retain,
    CleanStopped,
}

fn hash(bytes: impl AsRef<[u8]>) -> Hash {
    Sha256::digest(bytes).into()
}

fn physical(path: &Path, directory: bool) -> Check<Metadata> {
    let meta = fs::symlink_metadata(path).map_err(|_| "missing worktree evidence")?;
    let plain = !meta.file_type().is_symlink();
    #[cfg(unix)]
    let plain = {
        use std::os::unix::fs::MetadataExt;
        plain && (directory || meta.nlink() == 1)
    };
    #[cfg(windows)]
    let plain = {
        use std::os::windows::fs::MetadataExt;
        plain && meta.file_attributes() & 0x400 == 0
    };
    require(
        plain
            && if directory {
                meta.is_dir()
            } else {
                meta.is_file()
            },
        "unexpected worktree entry",
    )?;
    Ok(meta)
}

fn directory_identity(path: &Path) -> Check<DirectoryIdentity> {
    let meta = physical(path, true)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        meta.created()
            .map_err(|_| "unknown directory identity".into())
    }
}

fn regular_bytes(path: &Path, limit: u64) -> Check<Vec<u8>> {
    require(
        physical(path, false)?.len() <= limit,
        "oversized worktree evidence",
    )?;
    let mut bytes = Vec::new();
    fs::File::open(path)
        .map_err(|_| "missing worktree evidence")?
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "cannot read worktree evidence")?;
    require(bytes.len() as u64 <= limit, "oversized worktree evidence")?;
    Ok(bytes)
}

fn root(repo: &Repository) -> Check<PathBuf> {
    physical(repo.fixture_root(), true)?;
    repo.fixture_root()
        .canonicalize()
        .map_err(|_| "unknown fixture root".into())
}

fn allocation<'lab>(lab: &'lab Lab<'_>, holder: Holder) -> Check<(Allocation, &'lab Lease)> {
    let lease = lab.leases.rows.get(&holder.fence).ok_or("unknown lease")?;
    require(
        holder.generation == lab.leases.generation && holder.owner == lease.owner,
        "wrong lease holder",
    )?;
    let tree = lease
        .dir
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("tree-"))
        .and_then(|name| name.parse::<usize>().ok())
        .filter(|tree| *tree != 0)
        .ok_or("unknown worktree name")?;
    require(
        lease.dir == lab.repo.fixture_root().join(format!("tree-{tree}")),
        "unknown worktree identity",
    )?;
    Ok((
        Allocation {
            root: hash(root(lab.repo)?.as_os_str().as_encoded_bytes()),
            job: lease.job,
            owner: holder.owner,
            generation: holder.generation,
            fence: holder.fence,
            branch: lease.branch.clone(),
            base: lease.base.clone(),
            parts: u8::from(lease.parts.contains(&Part::Left))
                | (u8::from(lease.parts.contains(&Part::Right)) << 1),
            tree,
            gitfile: hash(&lease.identity),
        },
        lease,
    ))
}

fn artifacts(root: &Path, allocation: &Allocation) -> Check<(PathBuf, Artifacts)> {
    let name = format!("tree-{}", allocation.tree);
    let tree = root.join(&name);
    let tree_id = directory_identity(&tree)?;
    let source = root.join("source");
    let git = source.join(".git");
    let worktrees = git.join("worktrees");
    for dir in [&source, &git, &worktrees] {
        physical(dir, true)?;
    }
    let admin = worktrees.join(name);
    let admin_id = directory_identity(&admin)?;
    for entry in fs::read_dir(&admin).map_err(|_| "cannot inspect Git management directory")? {
        let entry = entry.map_err(|_| "cannot inspect Git management directory")?;
        let name = entry.file_name();
        match name.to_str() {
            Some("HEAD" | "commondir" | "gitdir" | "index") => {
                physical(&entry.path(), false)?;
            }
            Some("logs") => {
                physical(&entry.path(), true)?;
            }
            Some("ORIG_HEAD") => {
                let bytes = regular_bytes(&entry.path(), 128)?;
                require(
                    bytes.strip_suffix(b"\n").is_some_and(|oid| {
                        oid.len() == allocation.base.len()
                            && oid
                                .iter()
                                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
                            && oid.iter().any(|&b| b != b'0')
                    }),
                    "invalid previous worktree HEAD",
                )?;
            }
            _ => return Err("unfinished or unknown Git management state".into()),
        }
    }
    require(
        hash(regular_bytes(&tree.join(".git"), 4096)?) == allocation.gitfile
            && regular_bytes(&admin.join("commondir"), 64)? == b"../..\n"
            && regular_bytes(&admin.join("HEAD"), 128)?
                == format!("{}\n", allocation.base).as_bytes(),
        "worktree registration changed",
    )?;
    Ok((
        tree,
        Artifacts {
            tree: tree_id,
            admin: admin_id,
            backlink: hash(regular_bytes(&admin.join("gitdir"), 4096)?),
            index: hash(regular_bytes(&admin.join("index"), 1024 * 1024)?),
        },
    ))
}

fn unchanged(repo: &Repository, tree: &Path, snapshot: &Snapshot) -> Check<()> {
    require(
        repo.oid(&snapshot.allocation.branch)? == snapshot.allocation.base
            && hash(repo.lease_identity(tree)?) == snapshot.allocation.gitfile,
        "lease base or identity changed",
    )?;
    // The private fixture has a flat tree. Check the physical directory as well
    // as Git, including files that an ignore rule would hide.
    let names = repo.run(&["ls-tree", "-r", "--name-only", &snapshot.head])?;
    let mut expected = BTreeSet::from([".git"]);
    for name in names.lines() {
        require(
            matches!(name, "left" | "right" | "adjacent" | "later" | "label.css"),
            "unexpected tracked name",
        )?;
        require(
            physical(&tree.join(name), false)?.len()
                == repo.blob(&snapshot.head, name)?.len() as u64,
            "worktree bytes changed",
        )?;
        expected.insert(name);
    }
    for entry in fs::read_dir(tree).map_err(|_| "cannot inspect worktree")? {
        let name = entry.map_err(|_| "cannot inspect worktree")?.file_name();
        require(
            name.to_str().is_some_and(|name| expected.remove(name)),
            "extra worktree entry",
        )?;
    }
    require(expected.is_empty(), "missing worktree entry")?;
    repo.unchanged(tree, &snapshot.head)
}

pub(super) fn freeze(lab: &Lab<'_>, holder: Holder) -> Check<Snapshot> {
    let (allocation, lease) = allocation(lab, holder)?;
    require(
        !lab.leases.stopped
            && !lease.revoked
            && !lease.released
            && lease.until > Instant::now()
            && lease.writes.is_empty()
            && lease.head == lease.base,
        "freeze requires the first allocation",
    )?;
    let fixture = lab.repo.fixture_root();
    let (tree, evidence) = artifacts(fixture, &allocation)?;
    let snapshot = Snapshot {
        allocation,
        head: lease.head.clone(),
        artifacts: evidence,
    };
    unchanged(lab.repo, &tree, &snapshot)?;
    require(
        artifacts(fixture, &snapshot.allocation)?.1 == snapshot.artifacts,
        "worktree changed while freezing",
    )?;
    Ok(snapshot)
}

pub(super) fn stopped(lab: &Lab<'_>, holder: Holder) -> Check<StopProof> {
    let (allocation, lease) = allocation(lab, holder)?;
    require(
        lab.leases.stopped && (lease.revoked || lease.released),
        "lease writer is not stopped",
    )?;
    Ok(StopProof {
        allocation,
        head: lease.head.clone(),
        wrote: !lease.writes.is_empty(),
    })
}

fn checked(current: &Lab<'_>, snapshot: &Snapshot, stopped: &StopProof) -> Check<()> {
    let allocation = &snapshot.allocation;
    let root = root(current.repo)?;
    require(
        stopped.allocation == *allocation
            && stopped.head == snapshot.head
            && !stopped.wrote
            && allocation.generation < current.leases.generation
            && allocation.root == hash(root.as_os_str().as_encoded_bytes())
            && snapshot.head == allocation.base,
        "retired lease identity is unconfirmed",
    )?;
    let fixture = current.repo.fixture_root();
    let (tree, evidence) = artifacts(fixture, allocation)?;
    require(
        evidence == snapshot.artifacts
            && current
                .leases
                .rows
                .values()
                .filter(|row| !row.released)
                .all(|row| {
                    row.dir.file_name() != tree.file_name()
                        && hash(&row.identity) != allocation.gitfile
                }),
        "worktree changed or still has a live holder",
    )?;
    unchanged(current.repo, &tree, snapshot)?;
    require(
        artifacts(fixture, allocation)?.1 == evidence
            && current.repo.oid(&allocation.branch)? == allocation.base,
        "worktree changed while inspecting",
    )
}

pub(super) fn inspect(current: &Lab<'_>, snapshot: &Snapshot, stopped: &StopProof) -> Finding {
    if checked(current, snapshot, stopped).is_ok() {
        Finding::CleanStopped
    } else {
        Finding::Retain
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Claim, Duration, Edit};
    use super::*;

    #[test]
    fn inventories_separate_worktrees_without_refreshing_either_index() {
        let mut repo = Repository::new("refs/heads/main").unwrap();
        let base = repo.oid("refs/heads/main").unwrap();
        let other = "refs/heads/inspection";
        repo.run(&["update-ref", other, &base, ""]).unwrap();
        let mut old = Lab::new(&mut repo).unwrap();
        let claim = |job, owner, branch, part| Claim {
            job,
            owner,
            branch,
            base: &base,
            parts: [part].into(),
            until: Instant::now() + Duration::from_secs(120),
        };
        let first = old
            .claim(claim(1, 2, "refs/heads/main", Part::Left))
            .unwrap();
        let second = old.claim(claim(3, 4, other, Part::Right)).unwrap();
        let f = freeze(&old, first).unwrap();
        let s = freeze(&old, second).unwrap();
        assert!(stopped(&old, first).is_err());
        assert!(freeze(&old, Holder { owner: 8, ..first }).is_err());
        let original = old.repo.fixture_root().to_owned();
        let index = |tree| {
            original
                .join("source/.git/worktrees")
                .join(format!("tree-{tree}"))
                .join("index")
        };
        let first_index = index(f.allocation.tree);
        let second_index = index(s.allocation.tree);
        let original_first = fs::read(&first_index).unwrap();
        let original_second = fs::read(&second_index).unwrap();
        let dirty = old.leases.rows[&first.fence].dir.join("left");
        let clean = old.leases.rows[&second.fence].dir.join("right");
        fs::write(&dirty, b"7\n").unwrap();
        old.leases.stopped = true;
        old.revoke(first).unwrap();
        old.revoke(second).unwrap();
        let f_stop = stopped(&old, first).unwrap();
        let s_stop = stopped(&old, second).unwrap();
        assert_eq!(inspect(&old, &s, &s_stop), Finding::Retain);
        let current = Lab::new(old.repo).unwrap();
        assert_eq!(inspect(&current, &s, &f_stop), Finding::Retain);
        assert_eq!(inspect(&current, &f, &f_stop), Finding::Retain);
        assert_eq!(inspect(&current, &s, &s_stop), Finding::CleanStopped);
        assert_eq!(fs::read(&dirty).unwrap(), b"7\n");
        assert_eq!(fs::read(&clean).unwrap(), b"2\n");
        assert_eq!(fs::read(&first_index).unwrap(), original_first);
        assert_eq!(fs::read(&second_index).unwrap(), original_second);
        assert_eq!(current.repo.oid("refs/heads/main").unwrap(), base);
        assert_eq!(current.repo.oid(other).unwrap(), base);

        fs::write(&dirty, b"2\n").unwrap();
        let admin = first_index.parent().unwrap();
        let head = format!("{base}\n");
        fs::write(admin.join("ORIG_HEAD"), &head).unwrap();
        assert_eq!(inspect(&current, &f, &f_stop), Finding::CleanStopped);
        let merge_head = admin.join("MERGE_HEAD");
        let merge_message = admin.join("MERGE_MSG");
        fs::write(&merge_head, &head).unwrap();
        fs::write(&merge_message, b"unfinished fixture merge\n").unwrap();
        assert_eq!(inspect(&current, &f, &f_stop), Finding::Retain);
        assert_eq!(inspect(&current, &s, &s_stop), Finding::CleanStopped);
        assert_eq!(fs::read(&merge_head).unwrap(), head.as_bytes());
        assert_eq!(
            fs::read(&merge_message).unwrap(),
            b"unfinished fixture merge\n"
        );
        fs::remove_file(merge_head).unwrap();
        fs::remove_file(merge_message).unwrap();

        let sequencer = admin.join("sequencer");
        fs::create_dir(&sequencer).unwrap();
        let todo = sequencer.join("todo");
        fs::write(&todo, format!("pick {base} pending\n")).unwrap();
        let pending = fs::read(&todo).unwrap();
        assert_eq!(inspect(&current, &f, &f_stop), Finding::Retain);
        assert_eq!(inspect(&current, &s, &s_stop), Finding::CleanStopped);
        assert_eq!(fs::read(&todo).unwrap(), pending);
        assert_eq!(fs::read(admin.join("HEAD")).unwrap(), head.as_bytes());
        assert_eq!(fs::read(&dirty).unwrap(), b"2\n");
        assert_eq!(fs::read(&first_index).unwrap(), original_first);
        assert_eq!(fs::read(&second_index).unwrap(), original_second);

        let info = original.join("source/.git/info");
        fs::create_dir_all(&info).unwrap();
        fs::write(info.join("exclude"), b"parked.log\n").unwrap();
        let ignored = clean.with_file_name("parked.log");
        fs::write(&ignored, b"evidence").unwrap();
        assert_eq!(inspect(&current, &s, &s_stop), Finding::Retain);
        assert_eq!(fs::read(&ignored).unwrap(), b"evidence");
        assert_eq!(fs::read(&second_index).unwrap(), original_second);
    }

    #[test]
    fn a_recorded_write_remains_retained_after_apparent_restoration() {
        let branch = "refs/heads/main";
        let mut repo = Repository::new(branch).unwrap();
        let base = repo.oid(branch).unwrap();
        let mut old = Lab::new(&mut repo).unwrap();
        let holder = old
            .claim(Claim {
                job: 1,
                owner: 2,
                branch,
                base: &base,
                parts: [Part::Left].into(),
                until: Instant::now() + Duration::from_secs(120),
            })
            .unwrap();
        let snapshot = freeze(&old, holder).unwrap();
        let file = old.leases.rows[&holder.fence].dir.join("left");
        let admin = old
            .repo
            .fixture_root()
            .join("source/.git/worktrees")
            .join(format!("tree-{}", snapshot.allocation.tree));
        let orig_head = fs::read(admin.join("HEAD")).unwrap();
        let orig_index = fs::read(admin.join("index")).unwrap();
        let orig_file = fs::read(&file).unwrap();
        let head = old
            .write(
                holder,
                1,
                Edit {
                    part: Part::Left,
                    before: orig_file.clone(),
                    after: b"7\n".to_vec(),
                },
            )
            .unwrap();
        fs::write(admin.join("HEAD"), &orig_head).unwrap();
        fs::write(admin.join("index"), &orig_index).unwrap();
        fs::write(&file, &orig_file).unwrap();
        old.leases.stopped = true;
        old.revoke(holder).unwrap();
        let mut proof = stopped(&old, holder).unwrap();
        assert_eq!(proof.head, head);
        assert!(proof.wrote);
        let current = Lab::new(old.repo).unwrap();
        assert_eq!(inspect(&current, &snapshot, &proof), Finding::Retain);
        proof.head = snapshot.head.clone();
        assert_eq!(inspect(&current, &snapshot, &proof), Finding::Retain);
        proof.wrote = false;
        assert_eq!(inspect(&current, &snapshot, &proof), Finding::CleanStopped);
        assert_eq!(fs::read(admin.join("HEAD")).unwrap(), orig_head);
        assert_eq!(fs::read(admin.join("index")).unwrap(), orig_index);
        assert_eq!(fs::read(file).unwrap(), orig_file);
    }
}
