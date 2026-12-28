//! Only a new private fixture can issue Git commands. No existing repository is accepted.
use super::{Check, Operation, leases::ResumedCheckout, require};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

pub(crate) struct Repository {
    root: TempDir,
    #[cfg(test)]
    borrowed_root: Option<PathBuf>,
    next: usize,
    pending: Option<Operation>,
}

fn io(error: std::io::Error) -> String {
    format!("S5b I/O: {error}")
}

fn private_temp(parent: &Path) -> Check<()> {
    let path = parent.canonicalize().map_err(io)?;
    let synced = ["OneDrive", "OneDriveCommercial", "OneDriveConsumer"]
        .into_iter()
        .filter_map(std::env::var_os)
        .filter_map(|s| PathBuf::from(s).canonicalize().ok())
        .any(|root| path.starts_with(root))
        || path.components().any(|part| {
            let name = part.as_os_str().to_string_lossy().to_ascii_lowercase();
            name.starts_with("onedrive") || name == "dropbox" || name == "google drive"
        });
    require(
        parent.is_absolute() && !synced,
        "unsafe temporary directory",
    )?;
    #[cfg(windows)]
    require(
        matches!(path.components().next(),Some(std::path::Component::Prefix(p)) if matches!(p.kind(),std::path::Prefix::VerbatimDisk(_)|std::path::Prefix::Disk(_))),
        "non-local temporary directory",
    )?;
    for ancestor in path.ancestors() {
        require(
            !ancestor.join(".git").try_exists().map_err(io)?,
            "temporary directory inside repository",
        )?;
    }
    Ok(())
}

fn linked(meta: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.file_type().is_symlink() || (meta.is_file() && meta.nlink() != 1)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(any(unix, windows)))]
    meta.file_type().is_symlink()
}

fn unlinked_file(path: &Path) -> Check<()> {
    let meta = fs::symlink_metadata(path).map_err(io)?;
    require(meta.is_file() && !linked(&meta), "workspace drift")
}

impl Repository {
    pub(crate) fn new(branch: &str) -> Check<Self> {
        let temp = std::env::temp_dir();
        private_temp(&temp)?;
        let root = tempfile::Builder::new()
            .prefix("workflow-s5b-")
            .tempdir_in(temp)
            .map_err(io)?;
        fs::File::create_new(root.path().join("no-config")).map_err(io)?;
        let repo = Self {
            root,
            #[cfg(test)]
            borrowed_root: None,
            next: 0,
            pending: None,
        };
        let source = repo.source();
        fs::create_dir(&source).map_err(io)?;
        repo.git(&source, &["init", "--template=", "-b", "scratch", "."])?;
        for name in ["left", "right"] {
            fs::write(source.join(name), "2\n").map_err(io)?;
        }
        repo.git(&source, &["add", "--", "left", "right"])?;
        repo.git(&source, &["commit", "-m", "base"])?;
        repo.run(&["update-ref", branch, "HEAD", ""])?;
        Ok(repo)
    }

    fn source(&self) -> PathBuf {
        self.fixture_root().join("source")
    }

    pub(super) fn fixture_root(&self) -> &Path {
        #[cfg(test)]
        if let Some(root) = &self.borrowed_root {
            return root;
        }
        self.root.path()
    }

    #[cfg(test)]
    fn check_child_checkout(root: &Path) -> Check<()> {
        let temp = std::env::temp_dir().canonicalize().map_err(io)?;
        require(
            root.parent() == Some(temp.as_path())
                && root
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("workflow-s5b-"))
                    .is_some_and(|suffix| !suffix.is_empty()),
            "child checkout requires a direct temporary Git fixture",
        )?;
        private_temp(root)?;
        unlinked_file(&root.join("no-config"))?;
        for path in [
            "tree-1",
            "source",
            "source/.git",
            "source/.git/worktrees",
            "source/.git/worktrees/tree-1",
        ] {
            let meta = fs::symlink_metadata(root.join(path)).map_err(io)?;
            require(
                meta.is_dir() && !linked(&meta),
                "unexpected child checkout fixture layout",
            )?;
        }
        let trees = fs::read_dir(root)
            .map_err(io)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io)?;
        let admin = fs::read_dir(root.join("source/.git/worktrees"))
            .map_err(io)?
            .collect::<Result<Vec<_>, _>>()
            .map_err(io)?;
        require(
            trees.iter().all(|entry| {
                !entry
                    .file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with("tree-")
                    || entry.file_name() == "tree-1"
            }) && admin.len() == 1
                && admin[0].file_name() == "tree-1",
            "unexpected child checkout fixture layout",
        )
    }

    #[cfg(test)]
    pub(super) fn borrow_child_checkout() -> Check<Self> {
        let root = std::env::current_dir().map_err(io)?;
        Self::check_child_checkout(&root.canonicalize().map_err(io)?)?;
        // The only owned directory is an empty placeholder. Drop cannot clean the borrowed fixture.
        let placeholder = tempfile::Builder::new()
            .prefix("workflow-s5b-child-empty-")
            .tempdir_in(&root)
            .map_err(io)?;
        Ok(Self {
            root: placeholder,
            borrowed_root: Some(root),
            next: 1,
            pending: None,
        })
    }

    #[cfg(test)]
    pub(super) fn borrow_empty_child_source() -> Check<Self> {
        fn check_entries(path: &Path) -> Check<()> {
            for entry in fs::read_dir(path).map_err(io)? {
                let entry = entry.map_err(io)?;
                let meta = fs::symlink_metadata(entry.path()).map_err(io)?;
                require(
                    !linked(&meta) && (meta.is_dir() || meta.is_file()),
                    "unexpected empty child source entry",
                )?;
                if meta.is_dir() {
                    check_entries(&entry.path())?;
                }
            }
            Ok(())
        }

        let root = std::env::current_dir().map_err(io)?;
        let physical = root.canonicalize().map_err(io)?;
        let temp = std::env::temp_dir().canonicalize().map_err(io)?;
        let meta = fs::symlink_metadata(&root).map_err(io)?;
        require(
            physical.parent() == Some(temp.as_path())
                && root.file_name() == physical.file_name()
                && physical
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("workflow-s5b-"))
                    .is_some_and(|suffix| !suffix.is_empty())
                && meta.is_dir()
                && !linked(&meta),
            "empty child source requires a direct temporary Git fixture",
        )?;
        private_temp(&physical)?;
        unlinked_file(&physical.join("no-config"))?;
        for path in ["source", "source/.git"] {
            let meta = fs::symlink_metadata(physical.join(path)).map_err(io)?;
            require(
                meta.is_dir() && !linked(&meta),
                "unexpected empty child source layout",
            )?;
        }
        for entry in fs::read_dir(&physical).map_err(io)? {
            let name = entry.map_err(io)?.file_name();
            require(
                !name
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .starts_with("tree-"),
                "empty child fixture contains a checkout",
            )?;
        }
        match fs::symlink_metadata(physical.join("source/.git/worktrees")) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(io(error)),
            Ok(_) => return Err("empty child fixture contains worktree administration".into()),
        }
        check_entries(&physical.join("source"))?;

        // The parent owns the source and all journal evidence. Keep the original
        // path for Git, which cannot read no-config via the Windows verbatim prefix.
        let placeholder = tempfile::Builder::new()
            .prefix("workflow-s5b-child-empty-")
            .tempdir_in(&root)
            .map_err(io)?;
        Ok(Self {
            root: placeholder,
            borrowed_root: Some(root),
            next: 0,
            pending: None,
        })
    }

    fn invoke(&self, cwd: &Path, args: &[&str], input: Option<&str>) -> Check<Output> {
        let mut cmd = Command::new("git");
        // Only use direct children of our private directory. Never inherit a user's Git settings.
        let root = self.fixture_root();
        require(
            cwd.canonicalize().map_err(io)?.parent()
                == Some(root.canonicalize().map_err(io)?.as_path()),
            "outside fixture",
        )?;
        cmd.env_clear();
        for key in ["PATH", "SystemRoot", "TEMP", "TMP", "ComSpec"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        cmd.current_dir(cwd)
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", self.fixture_root().join("no-config"))
            .env("GIT_CEILING_DIRECTORIES", self.fixture_root())
            .env("GIT_TERMINAL_PROMPT", "0")
            .args([
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "user.name=S5b",
                "-c",
                "user.email=fixture@example.invalid",
            ])
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().map_err(io)?;
        if let (Some(data), Some(mut stdin)) = (input, child.stdin.take()) {
            stdin.write_all(data.as_bytes()).map_err(io)?;
        }
        child.wait_with_output().map_err(io)
    }

    pub(super) fn git(&self, cwd: &Path, args: &[&str]) -> Check<String> {
        let out = self.invoke(cwd, args, None)?;
        Self::read(out, args[0])
    }

    fn read(out: Output, command: &str) -> Check<String> {
        if !out.status.success() {
            return Err(format!(
                "git {command}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        String::from_utf8(out.stdout)
            .map(|text| text.trim_end().to_owned())
            .map_err(|err| err.to_string())
    }

    pub(crate) fn run(&self, args: &[&str]) -> Check<String> {
        self.git(&self.source(), args)
    }

    pub(crate) fn oid(&self, name: &str) -> Check<String> {
        self.run(&["rev-parse", "--verify", name])
    }

    pub(crate) fn blob(&self, commit: &str, name: &str) -> Check<Vec<u8>> {
        let blob = self.invoke(
            &self.source(),
            &["cat-file", "blob", &format!("{commit}:{name}")],
            None,
        )?;
        require(blob.status.success(), "cannot read frozen blob")?;
        Ok(blob.stdout)
    }

    pub(super) fn next_checkout_number(&self) -> Check<usize> {
        self.next
            .checked_add(1)
            .ok_or_else(|| "fixture worktree sequence exhausted".into())
    }

    pub(super) fn checkout(&mut self, base: &str) -> Check<PathBuf> {
        super::leases::require_unjournaled(self)?;
        let number = self.next_checkout_number()?;
        self.checkout_number(base, number, false, None)
    }

    pub(super) fn checkout_at(&mut self, base: &str, number: usize) -> Check<PathBuf> {
        self.checkout_number(base, number, true, None)
    }

    pub(super) fn checkout_resumed(
        &mut self,
        base: &str,
        reservation: ResumedCheckout,
    ) -> Check<PathBuf> {
        let (number, first) = reservation.into_slot();
        self.checkout_number(base, number, true, Some(first))
    }

    fn checkout_number(
        &mut self,
        base: &str,
        number: usize,
        check_site: bool,
        resumed_first: Option<usize>,
    ) -> Check<PathBuf> {
        let first = self.next_checkout_number()?;
        require(
            resumed_first.map_or(number >= first, |expected| expected == first),
            "fixture checkout number is stale",
        )?;
        #[cfg(test)]
        if self.borrowed_root.is_some() {
            require(
                self.next == 1 && number == 2,
                "borrowed fixture permits one checkout",
            )?;
            Self::check_child_checkout(&self.fixture_root().canonicalize().map_err(io)?)?;
        }
        self.next = self.next.max(number);
        let name = format!("tree-{number}");
        if check_site {
            self.require_empty_checkout_site(&name)?;
        }
        let dir = format!("../{name}");
        self.run(&["worktree", "add", "--detach", &dir, base])?;
        Ok(self.fixture_root().join(name))
    }

    fn require_empty_checkout_site(&self, name: &str) -> Check<()> {
        fn absent(path: &Path) -> Check<()> {
            match fs::symlink_metadata(path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                _ => Err("fixture checkout site is occupied or inaccessible".into()),
            }
        }

        let root = self.fixture_root();
        let source = self.source();
        let git = source.join(".git");
        for path in [root, &source, &git] {
            let meta = fs::symlink_metadata(path).map_err(io)?;
            require(
                meta.is_dir() && !linked(&meta),
                "unknown Git management directory",
            )?;
        }
        absent(&root.join(name))?;
        let worktrees = git.join("worktrees");
        match fs::symlink_metadata(&worktrees) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Ok(meta) if meta.is_dir() && !linked(&meta) => {}
            _ => return Err("unknown Git worktree management directory".into()),
        }
        absent(&worktrees.join(name))?;

        let output = self.run(&["worktree", "list", "--porcelain", "-z"])?;
        let records = output
            .strip_suffix("\0\0")
            .ok_or("invalid Git worktree registration")?;
        let root = root.canonicalize().map_err(io)?;
        for record in records.split("\0\0") {
            let path = record
                .split('\0')
                .next()
                .and_then(|field| field.strip_prefix("worktree "))
                .map(Path::new)
                .filter(|path| path.is_absolute())
                .ok_or("invalid Git worktree registration")?;
            if path
                .file_name()
                .is_some_and(|leaf| leaf.to_string_lossy().eq_ignore_ascii_case(name))
            {
                let parent = path
                    .parent()
                    .ok_or("invalid Git worktree registration")?
                    .canonicalize()
                    .map_err(io)?;
                require(parent != root, "fixture checkout path already registered")?;
            }
        }
        Ok(())
    }

    pub(crate) fn edit(&mut self, base: &str, name: &str, text: &str) -> Check<(PathBuf, String)> {
        require(
            matches!(name, "left" | "right" | "adjacent" | "later" | "label.css"),
            "unexpected path",
        )?;
        let dir = self.checkout(base)?;
        fs::write(dir.join(name), text).map_err(io)?;
        self.git(&dir, &["add", "--", name])?;
        self.git(&dir, &["commit", "-m", name])?;
        let commit = self.git(&dir, &["rev-parse", "HEAD"])?;
        Ok((dir, commit))
    }

    pub(super) fn lease_identity(&self, dir: &Path) -> Check<Vec<u8>> {
        let meta = fs::symlink_metadata(dir).map_err(io)?;
        require(meta.is_dir() && !linked(&meta), "workspace drift")?;
        let gitfile = dir.join(".git");
        unlinked_file(&gitfile)?;
        let identity = fs::read(gitfile).map_err(io)?;
        self.lease_detached(dir)?;
        Ok(identity)
    }

    fn lease_detached(&self, dir: &Path) -> Check<()> {
        let head = self.invoke(dir, &["symbolic-ref", "-q", "HEAD"], None)?;
        require(head.status.code() == Some(1), "lease HEAD must be detached")
    }

    pub(super) fn commit_lease_edit(
        &self,
        dir: &Path,
        expected: &str,
        name: &str,
        bytes: &[u8],
    ) -> Check<String> {
        self.lease_detached(dir)?;
        require(matches!(name, "left" | "right"), "unexpected path")?;
        let path = dir.join(name);
        unlinked_file(&path)?;
        // Windows rejects reparse points above but does not inspect the hard-link
        // count. Replace the directory entry without writing through the old inode.
        let mut replacement = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
        replacement.write_all(bytes).map_err(io)?;
        replacement.persist(&path).map_err(|e| io(e.error))?;
        self.git(dir, &["add", "--", name])?;
        let tree = self.git(dir, &["write-tree"])?;
        let commit = self.git(
            dir,
            &[
                "commit-tree",
                &tree,
                "-p",
                expected,
                "-m",
                "leased fixture edit",
            ],
        )?;
        self.lease_detached(dir)?;
        self.git(
            dir,
            &["update-ref", "--no-deref", "HEAD", &commit, expected],
        )?;
        self.lease_detached(dir)?;
        require(
            self.git(dir, &["rev-list", "--parents", "-n", "1", &commit])?
                == format!("{commit} {expected}")
                && self.git(dir, &["diff", "--name-only", expected, &commit])? == name
                && self.blob(&commit, name)? == bytes,
            "lease commit mismatch",
        )?;
        Ok(commit)
    }

    pub(crate) fn unchanged(&self, dir: &Path, commit: &str) -> Check<()> {
        require(
            self.git(dir, &["rev-parse", "HEAD"])? == commit
                && self
                    .git(
                        dir,
                        &[
                            "--no-optional-locks",
                            "status",
                            "--porcelain=v1",
                            "--ignored",
                            "-uall",
                        ],
                    )?
                    .is_empty(),
            "workspace drift",
        )?;
        // Status can skip tracked files marked assume-unchanged. Compare raw bytes, including
        // trailing newlines, against the frozen commit and never follow a worktree link.
        for name in self.run(&["ls-tree", "-r", "--name-only", commit])?.lines() {
            require(
                matches!(name, "left" | "right" | "adjacent" | "later" | "label.css"),
                "unexpected path",
            )?;
            let path = dir.join(name);
            unlinked_file(&path)?;
            require(
                fs::read(path).map_err(io)? == self.blob(commit, name)?,
                "workspace drift",
            )?;
        }
        Ok(())
    }

    pub(super) fn sum(&self, commit: &str) -> Check<u32> {
        let read = |name| {
            self.run(&["show", &format!("{commit}:{name}")])?
                .parse::<u16>()
                .map(u32::from)
                .map_err(|_| "invalid quota".to_owned())
        };
        Ok(read("left")? + read("right")?)
    }

    pub(crate) fn reverse(&mut self, head: &str, integrated: &str) -> Check<String> {
        self.run(&["merge-base", "--is-ancestor", integrated, head])?;
        let dir = self.checkout(head)?;
        self.git(&dir, &["revert", "--no-edit", integrated])?;
        self.git(&dir, &["rev-parse", "HEAD"])
    }

    // The operation marker and branch move share one Git reference transaction.
    // A failed result is never retried here.
    pub(super) fn cas(&mut self, op: &Operation) -> Check<()> {
        require(self.pending.is_none(), "reconcile first")?;
        require(!self.marker_exists(op.id)?, "already issued")?;
        let record = serde_json::to_string(op).map_err(|e| e.to_string())?;
        self.pending = Some(op.clone());
        let out =
            self.update_with_receipt(op.goal.branch, &op.before, &op.after, op.id, &record)?;
        if out.status.success() {
            return Ok(());
        }
        if self.oid(op.goal.branch)? != op.before && !self.marker_exists(op.id)? {
            self.pending = None;
            return Err("target moved".into());
        }
        Err(format!(
            "ref transaction needs reconciliation: {}",
            String::from_utf8_lossy(&out.stderr)
        ))
    }

    pub(crate) fn update_with_receipt(
        &self,
        branch: &str,
        before: &str,
        after: &str,
        id: u32,
        record: &str,
    ) -> Check<Output> {
        require(
            branch.starts_with("refs/heads/")
                && branch
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_/".contains(&b))
                && [before, after].iter().all(|id| {
                    matches!(id.len(), 40 | 64) && id.bytes().all(|b| b.is_ascii_hexdigit())
                }),
            "invalid reference transaction",
        )?;
        let blob = Self::read(
            self.invoke(
                &self.source(),
                &["hash-object", "-w", "--stdin"],
                Some(record),
            )?,
            "hash-object",
        )?;
        let tx = format!(
            "start\nupdate {} {} {}\ncreate refs/workflow/receipts/{} {}\nprepare\ncommit\n",
            branch, after, before, id, blob
        );
        self.invoke(
            &self.source(),
            &["update-ref", "--stdin", "--no-deref"],
            Some(&tx),
        )
    }

    pub(crate) fn marker_exists(&self, id: u32) -> Check<bool> {
        let name = format!("refs/workflow/receipts/{id}");
        let result = self.invoke(
            &self.source(),
            &["show-ref", "--verify", "--quiet", &name],
            None,
        )?;
        match result.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err("cannot inspect receipt".into()),
        }
    }

    pub(super) fn observe(&self, op: &Operation) -> Check<()> {
        let marker = format!("refs/workflow/receipts/{}", op.id);
        let record = serde_json::to_string(op).map_err(|e| e.to_string())?;
        let actual = &op.after;
        require(
            self.run(&["cat-file", "blob", &marker])? == record
                && self.oid(&format!("{actual}^"))? == op.before
                && self.oid(&format!("{actual}^{{tree}}"))? == op.tree,
            "wrong receipt",
        )?;
        self.run(&["merge-base", "--is-ancestor", actual, op.goal.branch])?;
        require(self.sum(actual)? <= 10, "observation failed")
    }

    pub(super) fn reconcile(&mut self, op: &Operation) -> Check<()> {
        require(self.pending.as_ref() == Some(op), "wrong operation")?;
        self.observe(op)?;
        self.pending = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_can_miss_same_length_edits_but_frozen_blobs_do_not() {
        let mut repo = Repository::new("refs/heads/main").unwrap();
        let base = repo.oid("HEAD").unwrap();
        repo.run(&["config", "--local", "core.hooksPath", "untrusted"])
            .unwrap();
        assert_eq!(
            repo.run(&["config", "--get", "core.hooksPath"]).unwrap(),
            "/dev/null"
        );
        let (dir, commit) = repo.edit(&base, "left", "6\n").unwrap();
        repo.git(&dir, &["update-index", "--assume-unchanged", "left"])
            .unwrap();
        fs::write(dir.join("left"), "7\n").unwrap();
        assert_eq!(
            repo.git(&dir, &["status", "--porcelain=v1", "--ignored", "-uall"])
                .unwrap(),
            ""
        );
        assert_eq!(repo.unchanged(&dir, &commit), Err("workspace drift".into()));
        assert_eq!(fs::read(dir.join("left")).unwrap(), b"7\n");
        assert_eq!(repo.oid("refs/heads/main").unwrap(), base);
        assert_eq!(
            private_temp(&repo.source()),
            Err("temporary directory inside repository".into())
        );
        let synced = repo.fixture_root().join("OneDrive");
        fs::create_dir(&synced).unwrap();
        assert_eq!(
            private_temp(&synced),
            Err("unsafe temporary directory".into())
        );
    }
}
