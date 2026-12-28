//! Use an owned subprocess to demonstrate the cooperative lock before inspection.
#![cfg(any(unix, windows))]

use super::super::{Check, Claim, Holder, Lab, Part, Repository, blocked, require};
use super::{Finding, StopProof, freeze, inspect, regular_bytes, root, stopped};
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

const MODE: &str = "WORKFLOW_S717_PRIVATE_LOCK_HELPER";
const SYNCED: &str = "S717A: fixture draft synced";
const CHILD_DRAFT: &[u8] = b"interrupted child edit\n";
const WAIT: Duration = Duration::from_secs(10);
const STEP: Duration = Duration::from_millis(10);

fn io_error(error: io::Error) -> String {
    format!("fixture writer I/O: {error}")
}

#[cfg(unix)]
fn inherited_file(stream: &impl std::os::fd::AsFd) -> io::Result<File> {
    stream.as_fd().try_clone_to_owned().map(File::from)
}

#[cfg(windows)]
fn inherited_file(stream: &impl std::os::windows::io::AsHandle) -> io::Result<File> {
    stream.as_handle().try_clone_to_owned().map(File::from)
}

fn require_empty_file(file: &File) -> Check<()> {
    let metadata = file.metadata().map_err(io_error)?;
    require(
        metadata.is_file() && metadata.len() == 0,
        "unexpected fixture handle",
    )
}

#[test]
#[ignore = "spawned with an inherited isolated fixture lock by the parent tests"]
fn hold_private_writer_lock() -> Check<()> {
    let dirty = match std::env::var(MODE).as_deref() {
        Ok("clean") => false,
        Ok("dirty") => true,
        _ => return Err("missing fixture parent".into()),
    };
    // The helper receives no paths. The lock and draft use separate handles.
    let file = inherited_file(&io::stdin()).map_err(io_error)?;
    require_empty_file(&file)?;
    let acquire_by = Instant::now() + WAIT;
    loop {
        match file.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {
                require(
                    Instant::now() < acquire_by,
                    "fixture lock acquisition timed out",
                )?;
                thread::sleep(STEP);
            }
            Err(TryLockError::Error(error)) => return Err(io_error(error)),
        }
    }
    if dirty {
        let mut draft = inherited_file(&io::stderr()).map_err(io_error)?;
        require_empty_file(&draft)?;
        draft.write_all(CHILD_DRAFT).map_err(io_error)?;
        draft.sync_all().map_err(io_error)?;
        let mut stdout = io::stdout().lock();
        writeln!(stdout, "\n{SYNCED}").map_err(io_error)?;
        stdout.flush().map_err(io_error)?;
    }
    // An abandoned helper also exits by itself. The parent always kills and waits.
    thread::sleep(Duration::from_secs(45));
    drop(file);
    Err("fixture parent did not interrupt the helper".into())
}

struct WriterProcess(Child);

impl WriterProcess {
    fn spawn(directory: &Path, lock: File, probe: &File, draft: Option<File>) -> Check<Self> {
        let (_, module) = module_path!()
            .split_once("::")
            .ok_or("missing fixture module")?;
        let helper = format!("{module}::hold_private_writer_lock");
        let mut command = Command::new(std::env::current_exe().map_err(io_error)?);
        command
            .env_clear()
            .current_dir(directory)
            .args(["--exact", &helper, "--ignored", "--test-threads=1"])
            .stdin(Stdio::from(lock));
        if let Some(draft) = draft {
            command
                .env(MODE, "dirty")
                .stderr(Stdio::from(draft))
                .stdout(Stdio::piped());
        } else {
            command.env(MODE, "clean").stdout(Stdio::null());
        }
        if let Some(system_root) = std::env::var_os("SystemRoot") {
            command.env("SystemRoot", system_root);
        }
        let mut writer = Self(command.spawn().map_err(io_error)?);
        // On Unix a retained copy of the inherited open file could keep its flock alive.
        drop(command);
        let deadline = Instant::now() + WAIT;
        loop {
            require(
                writer.0.try_wait().map_err(io_error)?.is_none(),
                "fixture writer exited before holding its lock",
            )?;
            match probe.try_lock() {
                Err(TryLockError::WouldBlock) => return Ok(writer),
                Ok(()) => probe.unlock().map_err(io_error)?,
                Err(TryLockError::Error(error)) => return Err(io_error(error)),
            }
            require(
                Instant::now() < deadline,
                "fixture writer did not hold its lock",
            )?;
            thread::sleep(STEP);
        }
    }

    fn wait_for_sync(&mut self) -> Check<()> {
        let pipe = self.0.stdout.take().ok_or("missing fixture sync signal")?;
        let (sender, receiver) = mpsc::channel();
        // The harness may also print on stdout. A complete line from the helper
        // acknowledges sync_all, which a read of the draft alone cannot prove.
        let reader = thread::spawn(move || {
            let synced = BufReader::new(pipe)
                .lines()
                .take(16)
                .any(|line| line.is_ok_and(|line| line == SYNCED));
            let _ = sender.send(synced);
        });
        let synced = receiver
            .recv_timeout(WAIT)
            .map_err(|_| "fixture draft sync timed out")?;
        reader.join().map_err(|_| "fixture sync reader failed")?;
        require(synced, "fixture writer exited without syncing the draft")
    }

    fn bounded_wait(&mut self) -> Check<ExitStatus> {
        let deadline = Instant::now() + WAIT;
        loop {
            if self.0.try_wait().map_err(io_error)?.is_some() {
                return self.0.wait().map_err(io_error);
            }
            require(Instant::now() < deadline, "fixture writer exit timed out")?;
            thread::sleep(STEP);
        }
    }

    fn interrupt_and_wait(mut self) -> Check<()> {
        require(
            self.0.try_wait().map_err(io_error)?.is_none(),
            "fixture writer was no longer running",
        )?;
        self.0.kill().map_err(io_error)?;
        require(
            !self.bounded_wait()?.success(),
            "fixture writer was not interrupted",
        )
    }
}

fn create_draft(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.write(true).create_new(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // FILE_SHARE_READ allows parent inspection while denying other writes.
        options.share_mode(1);
    }
    options.open(path)
}

impl Drop for WriterProcess {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.bounded_wait();
        }
    }
}

fn prove_stopped(lab: &mut Lab<'_>, holder: Holder, probe: &File) -> Check<StopProof> {
    match probe.try_lock() {
        Ok(()) => {}
        Err(TryLockError::WouldBlock) => return Err("fixture writer still holds its lock".into()),
        Err(TryLockError::Error(error)) => return Err(io_error(error)),
    }
    lab.leases.stopped = true;
    lab.revoke(holder)?;
    stopped(lab, holder)
}

fn interrupted_checkout(dirty: bool) -> Check<()> {
    let branch = "refs/heads/lease-process";
    let mut repo = Repository::new(branch)?;
    let base = repo.oid(branch)?;
    let mut lab = Lab::new(&mut repo)?;
    let holder = lab.claim(Claim {
        job: 1,
        owner: 2,
        branch,
        base: &base,
        parts: [Part::Left].into(),
        until: Instant::now() + Duration::from_secs(120),
    })?;
    let snapshot = freeze(&lab, holder)?;
    let tree = lab.leases.held(holder)?.dir.clone();
    let index = root(lab.repo)?
        .join("source/.git/worktrees")
        .join(format!("tree-{}", snapshot.allocation.tree))
        .join("index");
    let control = tempfile::Builder::new()
        .prefix("workflow-s717-writer-")
        .tempdir()
        .map_err(io_error)?;
    let path = control.path().join("writer.lock");
    let child_file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)
        .map_err(io_error)?;
    let probe = File::options()
        .read(true)
        .write(true)
        .open(&path)
        .map_err(io_error)?;
    let draft_path = tree.join("draft");
    let draft = dirty
        .then(|| create_draft(&draft_path))
        .transpose()
        .map_err(io_error)?;
    let mut writer = WriterProcess::spawn(control.path(), child_file, &probe, draft)?;
    blocked(
        prove_stopped(&mut lab, holder, &probe),
        "fixture writer still holds its lock",
    )?;
    require(
        !lab.leases.stopped && stopped(&lab, holder).is_err(),
        "live writer was accepted as stopped",
    )?;

    let staged_edit = b"interrupted staged edit\n";
    if dirty {
        writer.wait_for_sync()?;
        require(
            fs::read(&draft_path).map_err(io_error)? == CHILD_DRAFT,
            "synced fixture draft differs",
        )?;
        fs::write(tree.join("left"), staged_edit).map_err(io_error)?;
        lab.repo.git(&tree, &["add", "--", "left"])?;
    }
    let status_args = ["--no-optional-locks", "status", "--porcelain=v1", "-uall"];
    let status = lab.repo.git(&tree, &status_args)?;
    if dirty {
        require(
            status.lines().any(|line| line == "M  left")
                && status.lines().any(|line| line == "?? draft"),
            "fixture changes were not staged and untracked as expected",
        )?;
    }
    let index_before = regular_bytes(&index, 1024 * 1024)?;
    require(
        matches!(probe.try_lock(), Err(TryLockError::WouldBlock)),
        "fixture writer released its lock before interruption",
    )?;

    writer.interrupt_and_wait()?;
    // Keep the probe locked during inspection, after confirming exit of this child.
    let stop = prove_stopped(&mut lab, holder, &probe)?;
    require(
        matches!(inspect(&lab, &snapshot, &stop), Finding::Retain),
        "original lease generation was reused",
    )?;
    let mut current = Lab::new(lab.repo)?;
    blocked(current.revoke(holder), "invalid holder")?;
    let finding = inspect(&current, &snapshot, &stop);
    if dirty {
        require(
            matches!(finding, Finding::Retain),
            "dirty checkout was accepted",
        )?;
        require(
            fs::read(tree.join("left")).map_err(io_error)? == staged_edit
                && fs::read(&draft_path).map_err(io_error)? == CHILD_DRAFT,
            "interrupted evidence changed",
        )?;
    } else {
        require(
            matches!(finding, Finding::CleanStopped),
            "clean stopped checkout was not eligible for review",
        )?;
        current.repo.unchanged(&tree, &base)?;
    }
    require(
        current.repo.oid(branch)? == base
            && current.repo.git(&tree, &["rev-parse", "HEAD"])? == base
            && current.repo.git(&tree, &status_args)? == status
            && regular_bytes(&index, 1024 * 1024)? == index_before,
        "inspection changed fixture refs, index or worktree state",
    )?;
    probe.unlock().map_err(io_error)
}

#[test]
fn interrupted_writer_can_leave_a_clean_checkout_for_further_review() -> Check<()> {
    interrupted_checkout(false)
}

#[test]
fn interrupted_writer_leaves_dirty_checkout_evidence_untouched() -> Check<()> {
    interrupted_checkout(true)
}
