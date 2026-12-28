//! Read-only evidence about a numbered position in a private replacement fixture.
use super::super::super::{Check, Repository, physical, regular_bytes, require, root};
use crate::batch::is_digest;
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::integration::leases) enum ReplacementSite {
    Unknown,
    Absent,
    RegisteredAtBase,
    Retain,
}

fn directory_present(path: &Path) -> Check<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            physical(path, true)?;
            Ok(true)
        }
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(_) => Err("cannot inspect replacement directory".into()),
    }
}

fn path_key(value: &str) -> Check<PathBuf> {
    require(!value.contains(['\0', '\r', '\n']), "invalid worktree path")?;
    #[cfg(windows)]
    let value = value.replace('\\', "/");
    #[cfg(windows)]
    let value = value.strip_prefix("//?/").unwrap_or(&value).to_lowercase();
    require(
        !value.ends_with('/')
            && !value.contains("//")
            && value.split('/').all(|part| !matches!(part, "." | "..")),
        "worktree path is not direct",
    )?;
    let path = PathBuf::from(value);
    require(
        path.is_absolute()
            && !path.components().any(|part| {
                matches!(
                    part,
                    std::path::Component::CurDir | std::path::Component::ParentDir
                )
            }),
        "worktree path is not absolute and direct",
    )?;
    Ok(path)
}

fn key(path: &Path) -> Check<PathBuf> {
    path_key(path.to_str().ok_or("worktree path is not UTF-8")?)
}

fn points_to(pointer: &Path, prefix: &str, target: &Path) -> Check<()> {
    let content = regular_bytes(pointer, 4096)?;
    let path = std::str::from_utf8(&content)
        .ok()
        .and_then(|text| text.strip_prefix(prefix)?.strip_suffix('\n'))
        .ok_or("invalid worktree pointer")?;
    require(path_key(path)? == key(target)?, "worktree pointer changed")?;
    let expected = target
        .canonicalize()
        .map_err(|_| "missing worktree pointer target")?;
    require(
        Path::new(path)
            .canonicalize()
            .is_ok_and(|actual| actual == expected),
        "worktree pointer resolves elsewhere",
    )
}

fn registered(
    repo: &Repository,
    fixture: &Path,
    target: &Path,
    base: &str,
    source_only: bool,
) -> Check<bool> {
    let fixture = key(fixture)?;
    let target = key(target)?;
    let output = repo.run(&[
        "--no-optional-locks",
        "worktree",
        "list",
        "--porcelain",
        "-z",
    ])?;
    let rows = output
        .strip_suffix("\0\0")
        .ok_or("incomplete Git worktree list")?;
    let base_field = format!("HEAD {base}");
    let mut seen = BTreeSet::new();
    for row in rows.split("\0\0") {
        let mut fields = row.split('\0');
        let path = path_key(
            fields
                .next()
                .and_then(|field| field.strip_prefix("worktree "))
                .ok_or("missing Git worktree registration path")?,
        )?;
        require(
            path.parent() == Some(fixture.as_path()),
            "unexpected Git worktree registration",
        )?;
        if path == target {
            require(
                fields.eq([base_field.as_str(), "detached"]),
                "replacement registration is not detached at the base",
            )?;
        }
        require(seen.insert(path), "duplicate Git worktree registration")?;
    }
    require(
        seen.contains(&fixture.join("source")) && (!source_only || seen.len() == 1),
        "missing source registration",
    )?;
    Ok(seen.contains(&target))
}

fn registration_files(tree: &Path, admin: &Path, base: &str) -> Check<()> {
    let gitfile = tree.join(".git");
    points_to(&gitfile, "gitdir: ", admin)?;
    points_to(&admin.join("gitdir"), "", &gitfile)?;
    require(
        regular_bytes(&admin.join("commondir"), 64)? == b"../..\n"
            && regular_bytes(&admin.join("HEAD"), 128)? == format!("{base}\n").as_bytes(),
        "replacement administration points elsewhere or HEAD moved",
    )?;
    for entry in fs::read_dir(admin).map_err(|_| "cannot inspect replacement administration")? {
        let entry = entry.map_err(|_| "cannot inspect replacement administration")?;
        match entry.file_name().to_str() {
            Some("HEAD" | "commondir" | "gitdir" | "index") => {}
            Some("logs") => {
                physical(&entry.path(), true)?;
            }
            Some("ORIG_HEAD") => {
                let bytes = regular_bytes(&entry.path(), 128)?;
                require(
                    std::str::from_utf8(&bytes)
                        .ok()
                        .and_then(|text| text.strip_suffix('\n'))
                        .is_some_and(|commit| is_digest(commit, base.len())),
                    "invalid previous replacement HEAD",
                )?;
            }
            _ => return Err("unknown replacement administration entry".into()),
        }
    }
    Ok(())
}

fn word(bytes: &[u8], offset: usize) -> Check<u32> {
    bytes
        .get(offset..offset + 4)
        .and_then(|bytes| bytes.try_into().ok())
        .map(u32::from_be_bytes)
        .ok_or_else(|| "truncated replacement index field".into())
}

fn hex_oid(oid: &[u8]) -> String {
    oid.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn cache_tree_oid(extension: &[u8], entries: usize, oid_bytes: usize) -> Check<String> {
    require(
        extension.starts_with(b"TREE"),
        "missing or unknown replacement index extension",
    )?;
    let size = word(extension, 4)? as usize;
    let body = &extension[8..];
    require(
        body.len() == size,
        "truncated or additional replacement index extension",
    )?;
    // With only flat files, the default cache tree has one root entry.
    let header = format!("\0{entries} 0\n");
    let oid = body
        .strip_prefix(header.as_bytes())
        .ok_or("invalid replacement cache tree")?;
    require(
        oid.len() == oid_bytes && oid.iter().any(|&byte| byte != 0),
        "invalid replacement cache tree",
    )?;
    Ok(hex_oid(oid))
}

fn index_projection(index: &[u8], oid_bytes: usize) -> Check<(String, String)> {
    require(
        index.len() >= 12 + oid_bytes && index.starts_with(b"DIRC") && word(index, 4)? == 2,
        "unsupported or incomplete replacement index",
    )?;
    let entries = word(index, 8)? as usize;
    // Reserve the format's checksum trailer. The entries and cache tree are
    // compared separately with the authoritative tree.
    let mut records = &index[12..index.len() - oid_bytes];
    let prefix_bytes = 42 + oid_bytes;
    require(
        entries <= records.len() / prefix_bytes,
        "truncated replacement index entries",
    )?;
    let mut projection = String::new();
    for _ in 0..entries {
        let prefix = records
            .get(..prefix_bytes)
            .ok_or("truncated replacement index entry")?;
        let mode = word(prefix, 24)?;
        let flags = u16::from_be_bytes([prefix[prefix_bytes - 2], prefix[prefix_bytes - 1]]);
        let length = usize::from(flags);
        require(
            matches!(mode, 0o100644 | 0o100755) && (1..0x0fff).contains(&length),
            "unsupported replacement index entry",
        )?;
        let name_end = prefix_bytes + length;
        let entry_end = (name_end + 1).next_multiple_of(8);
        let name = records
            .get(prefix_bytes..name_end)
            .ok_or("truncated replacement index name")?;
        let name = std::str::from_utf8(name).map_err(|_| "invalid replacement index name")?;
        require(
            !name.contains(['\0', '/', '\\', '\t', '\r', '\n'])
                && records
                    .get(name_end..entry_end)
                    .is_some_and(|padding| padding.iter().all(|&byte| byte == 0)),
            "invalid replacement index name or padding",
        )?;
        let oid = hex_oid(&prefix[40..40 + oid_bytes]);
        projection.push_str(&format!("{mode:06o} blob {oid}\t{name}\0"));
        records = &records[entry_end..];
    }
    Ok((projection, cache_tree_oid(records, entries, oid_bytes)?))
}

fn inspect(
    repo: &Repository,
    number: usize,
    base: &str,
    first_claim: bool,
) -> Check<ReplacementSite> {
    require(
        number > 0 && matches!(base.len(), 40 | 64) && is_digest(base, base.len()),
        "invalid replacement position or base",
    )?;
    let fixture = root(repo)?;
    let name = format!("tree-{number}");
    let tree = fixture.join(&name);
    let source = fixture.join("source");
    let git = source.join(".git");
    let worktrees = git.join("worktrees");
    let admin = worktrees.join(name);
    physical(&source, true)?;
    physical(&git, true)?;
    if first_claim && !directory_present(&worktrees)? {
        require(
            number == 1
                && !directory_present(&tree)?
                && !registered(repo, &fixture, &tree, base, true)?,
            "first claim absence does not match its Git site",
        )?;
        return Ok(ReplacementSite::Absent);
    }
    physical(&worktrees, true)?;
    let tree_present = directory_present(&tree)?;
    let admin_present = directory_present(&admin)?;
    require(
        tree_present == admin_present,
        "partial replacement registration",
    )?;
    let projection = if tree_present {
        registration_files(&tree, &admin, base)?;
        let index = regular_bytes(&admin.join("index"), 1024 * 1024)?;
        Some(index_projection(&index, base.len() / 2)?)
    } else {
        None
    };
    require(
        registered(repo, &fixture, &tree, base, false)? == tree_present,
        "replacement directories and Git registration disagree",
    )?;
    Ok(if let Some((projection, cache_tree)) = projection {
        require(
            cache_tree == repo.oid(&format!("{base}^{{tree}}"))?,
            "replacement cache tree differs from its base",
        )?;
        let expected = repo.run(&["--no-optional-locks", "ls-tree", "--full-tree", "-z", base])?;
        require(
            projection == expected,
            "replacement index differs from its base",
        )?;
        ReplacementSite::RegisteredAtBase
    } else {
        ReplacementSite::Absent
    })
}

pub(super) fn observe(repo: &Repository, number: usize, base: &str) -> ReplacementSite {
    inspect(repo, number, base, false).unwrap_or(ReplacementSite::Retain)
}

pub(super) fn observe_first_claim(repo: &Repository, base: &str) -> ReplacementSite {
    inspect(repo, 1, base, true).unwrap_or(ReplacementSite::Retain)
}
