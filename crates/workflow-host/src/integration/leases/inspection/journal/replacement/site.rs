//! Read-only evidence about a numbered position in a private replacement fixture.
use super::super::super::{Check, Repository, physical, regular_bytes, require, root};
use crate::batch::is_digest;
use std::collections::BTreeSet;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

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

fn registered(repo: &Repository, fixture: &Path, target: &Path, base: &str) -> Check<bool> {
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
        seen.contains(&fixture.join("source")),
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
    let index = regular_bytes(&admin.join("index"), 1024 * 1024)?;
    require(
        index.len() >= 12 + base.len() / 2
            && index.starts_with(b"DIRC")
            && matches!(&index[4..8], [0, 0, 0, 2..=4]),
        "incomplete replacement index",
    )
}

fn inspect(repo: &Repository, number: usize, base: &str) -> Check<ReplacementSite> {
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
    physical(&worktrees, true)?;
    let tree_present = directory_present(&tree)?;
    let admin_present = directory_present(&admin)?;
    require(
        tree_present == admin_present,
        "partial replacement registration",
    )?;
    if tree_present {
        registration_files(&tree, &admin, base)?;
    }
    require(
        registered(repo, &fixture, &tree, base)? == tree_present,
        "replacement directories and Git registration disagree",
    )?;
    Ok(if tree_present {
        ReplacementSite::RegisteredAtBase
    } else {
        ReplacementSite::Absent
    })
}

pub(super) fn observe(repo: &Repository, number: usize, base: &str) -> ReplacementSite {
    inspect(repo, number, base).unwrap_or(ReplacementSite::Retain)
}
