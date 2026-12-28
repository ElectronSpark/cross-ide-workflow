use super::*;
use std::time::SystemTime;

fn fixture() -> Check<(Repository, String, PathBuf, PathBuf)> {
    let branch = "refs/heads/main";
    let mut repo = Repository::new(branch)?;
    let base = repo.oid(branch)?;
    let tree = repo.checkout(&base)?;
    let index = repo
        .fixture_root()
        .join("source/.git/worktrees/tree-1/index");
    Ok((repo, base, tree, index))
}

fn io(error: std::io::Error) -> String {
    format!("private replacement fixture: {error}")
}

fn index_stamp(index: &Path) -> Check<(Vec<u8>, SystemTime)> {
    Ok((
        fs::read(index).map_err(io)?,
        fs::metadata(index)
            .and_then(|meta| meta.modified())
            .map_err(io)?,
    ))
}

fn tree_extension(index: &[u8], oid_bytes: usize) -> Check<usize> {
    index
        .windows(4)
        .enumerate()
        .find_map(|(offset, signature)| {
            if signature != b"TREE" {
                return None;
            }
            let size = word(index, offset + 4).ok()? as usize;
            (offset + 8 + size + oid_bytes == index.len()).then_some(offset)
        })
        .ok_or_else(|| "private fixture did not produce a default TREE extension".into())
}

#[test]
fn truncated_index_is_retained_and_restored_index_is_read_only() -> Check<()> {
    let (repo, base, _, index) = fixture()?;
    let intact = index_stamp(&index)?;
    assert_eq!(observe(&repo, 1, &base), ReplacementSite::RegisteredAtBase);
    assert_eq!(index_stamp(&index)?, intact);

    // Keep precisely enough bytes to pass the old header-and-length test.
    let oid_bytes = base.len() / 2;
    let end = 12 + oid_bytes;
    let entries_only = tree_extension(&intact.0, oid_bytes)? + oid_bytes;
    assert!(intact.0.len() > entries_only && entries_only > end);
    for length in [end, entries_only, intact.0.len() - 1] {
        fs::write(&index, &intact.0[..length]).map_err(io)?;
        let truncated = index_stamp(&index)?;
        assert_eq!(observe(&repo, 1, &base), ReplacementSite::Retain);
        assert_eq!(index_stamp(&index)?, truncated);
    }

    fs::write(&index, intact.0).map_err(io)?;
    let restored = index_stamp(&index)?;
    assert_eq!(observe(&repo, 1, &base), ReplacementSite::RegisteredAtBase);
    assert_eq!(index_stamp(&index)?, restored);
    Ok(())
}

#[test]
fn retains_cache_tree_oid_mismatches_with_complete_base_entries() -> Check<()> {
    let (repo, base, _, index) = fixture()?;
    let mut bytes = index_stamp(&index)?.0;
    let width = base.len() / 2;
    let oid_start = bytes.len() - 2 * width;
    assert!(oid_start > tree_extension(&bytes, width)?);
    assert_eq!(
        hex_oid(&bytes[oid_start..oid_start + width]),
        repo.oid(&format!("{base}^{{tree}}"))?
    );
    bytes[oid_start] ^= 1;
    fs::write(&index, bytes).map_err(io)?;
    let mismatched = index_stamp(&index)?;
    assert_eq!(observe(&repo, 1, &base), ReplacementSite::Retain);
    assert_eq!(index_stamp(&index)?, mismatched);
    Ok(())
}

#[test]
fn moved_administration_root_keeps_present_and_absent_slots_unresolved() -> Check<()> {
    let (repo, base, _, index) = fixture()?;
    let original = index_stamp(&index)?;
    let admin = repo.fixture_root().join("source/.git");
    let worktrees = admin.join("worktrees");
    let moved = admin.join("held-worktrees");
    assert_eq!(observe(&repo, 2, &base), ReplacementSite::Absent);
    fs::rename(&worktrees, &moved).map_err(io)?;
    assert_eq!(observe(&repo, 1, &base), ReplacementSite::Retain);
    assert_eq!(observe(&repo, 2, &base), ReplacementSite::Retain);
    assert_eq!(index_stamp(&moved.join("tree-1/index"))?, original);

    fs::rename(&moved, &worktrees).map_err(io)?;
    assert_eq!(observe(&repo, 1, &base), ReplacementSite::RegisteredAtBase);
    assert_eq!(observe(&repo, 2, &base), ReplacementSite::Absent);
    assert_eq!(index_stamp(&index)?, original);
    Ok(())
}

#[test]
fn preserves_drafts_and_retains_an_index_different_from_the_base() -> Check<()> {
    let (repo, base, tree, index) = fixture()?;
    let intact = index_stamp(&index)?;
    let draft = b"private draft\n";
    fs::write(tree.join("left"), draft).map_err(io)?;
    assert_eq!(observe(&repo, 1, &base), ReplacementSite::RegisteredAtBase);
    assert_eq!(index_stamp(&index)?, intact);

    repo.git(&tree, &["add", "--", "left"])?;
    let staged = index_stamp(&index)?;
    assert_ne!(staged.0, intact.0);
    assert_eq!(observe(&repo, 1, &base), ReplacementSite::Retain);
    assert_eq!(index_stamp(&index)?, staged);
    assert_eq!(fs::read(tree.join("left")).map_err(io)?, draft);
    Ok(())
}
