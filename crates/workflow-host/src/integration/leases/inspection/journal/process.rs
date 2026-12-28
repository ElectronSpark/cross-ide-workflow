//! Crash a disposable coordinator and its separate writer before reviewing the original trees.
#![cfg(any(unix, windows))]

use super::super::super::{Claim, Edit, Part, blocked};
use super::super::{Check, StopProof, freeze, regular_bytes, stopped};
use super::{Anchor, Finding, Journal, Lab, Outcome, Repository, Ticket, require};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, TryLockError};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

mod claim;
mod replacement;

const MODE: &str = "WORKFLOW_S717B_FIXTURE_CHILD";
const CHALLENGE: &str = "lease-journal-test-challenge";
const RESUME_CHALLENGE: &str = "lease-journal-test-resume-challenge";
const RELEASE_LAUNCH: &str = "lease-journal-test-release-launch";
const READY: &str = "s717b-fixture-ready:";
const PROGRESS: &str = "s717b-fixture-progress:";
const INTENT_PERSISTED: &str = "intent-persisted";
const WAIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(10);

fn io_error(error: io::Error) -> String {
    format!("private fixture I/O: {error}")
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Begin {
    challenge: String,
    anchor: Anchor,
    ticket: Ticket,
    request: u64,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replace {
    begin: Begin,
    stopped: StopProof,
    point: String,
}

thread_local! {
    static REPLACEMENT_POINT: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
    static WAIT_FOR_LAUNCH_RELEASE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReplacementMode {
    Start,
    Resume,
    ObstructLaunch,
}

fn crash_point(point: &str) -> Check<&'static str> {
    match point {
        "intent" => Ok("intent"),
        "launch" => Ok("launch"),
        "tree" => Ok("tree"),
        "recorded" => Ok("recorded"),
        _ => Err("unknown replacement crash point".into()),
    }
}

pub(super) fn replacement_checkpoint(point: &str) {
    let Some(target) = REPLACEMENT_POINT.with(|selected| selected.get()) else {
        return;
    };
    if target != point {
        let _ = progress(point);
        return;
    }
    if announce(point).is_ok() {
        if WAIT_FOR_LAUNCH_RELEASE.with(|selected| selected.get()) {
            let deadline = Instant::now() + Duration::from_secs(45);
            while Instant::now() < deadline {
                if regular_bytes(Path::new(RELEASE_LAUNCH), 16).as_deref()
                    == Ok(b"release".as_slice())
                {
                    return;
                }
                thread::sleep(POLL);
            }
            std::process::exit(1);
        }
        thread::sleep(Duration::from_secs(45));
    }
    std::process::exit(1);
}

pub(super) fn claim_checkpoint(stage: &str, generation: u64) {
    claim::checkpoint(stage, generation);
}

fn replace_child(root: &Path, mode: ReplacementMode) -> Check<()> {
    let mut wire = Vec::new();
    io::stdin()
        .take(4097)
        .read_to_end(&mut wire)
        .map_err(io_error)?;
    require(wire.len() <= 4096, "fixture replacement packet oversized")?;
    let packet: Replace =
        serde_json::from_slice(&wire).map_err(|_| "invalid fixture replacement packet")?;
    let point = crash_point(&packet.point)?;
    let resume = mode != ReplacementMode::Start;
    let obstruct = mode == ReplacementMode::ObstructLaunch;
    require(
        !resume || point != "intent",
        "resume requires a later crash point",
    )?;
    require(
        !obstruct || point == "launch",
        "obstruction requires launch checkpoint",
    )?;
    let challenge_file = if resume { RESUME_CHALLENGE } else { CHALLENGE };
    let Begin {
        challenge,
        anchor,
        ticket,
        request,
    } = packet.begin;
    require(
        (16..=64).contains(&challenge.len())
            && regular_bytes(&root.join(challenge_file), 64)? == challenge.as_bytes(),
        "fixture parent challenge does not match",
    )?;
    require(
        ticket.tree == 1 && packet.stopped.allocation.tree == 1,
        "replacement child requires the first checkout",
    )?;
    let mut repo = Repository::borrow_child_checkout()?;
    progress("checkout-open")?;
    let journal = Journal::open(&repo, &anchor)?;
    progress("journal-open")?;
    let mut lab = Lab::new(&mut repo)?;
    let original = &packet.stopped.allocation;
    let parts = [(1, Part::Left), (2, Part::Right)]
        .into_iter()
        .filter_map(|(mask, part)| (original.parts & mask != 0).then_some(part))
        .collect();
    REPLACEMENT_POINT.with(|selected| selected.set(Some(point)));
    WAIT_FOR_LAUNCH_RELEASE.with(|selected| selected.set(obstruct));
    let claim = Claim {
        job: original.job,
        owner: 42,
        branch: &original.branch,
        base: &original.base,
        parts,
        until: Instant::now() + Duration::from_secs(120),
    };
    if resume {
        let result =
            journal.resume_prepared_replacement(&mut lab, &ticket, request, &packet.stopped, claim);
        if obstruct
            && matches!(
                result.as_ref().err().map(String::as_str),
                Some(
                    "unexpected child checkout fixture layout"
                        | "fixture checkout site is occupied or inaccessible"
                )
            )
        {
            // The parent closed the readiness pipe after the launch signal.
            // Report the confirmed checkout refusal using the process status.
            std::process::exit(0);
        }
        result?;
    } else {
        journal.replace_once(&mut lab, &ticket, request, &packet.stopped, claim)?;
    }
    Err("replacement child missed its selected crash point".into())
}

fn child_root() -> Check<PathBuf> {
    let root = std::env::current_dir()
        .map_err(io_error)?
        .canonicalize()
        .map_err(io_error)?;
    let temp = std::env::temp_dir().canonicalize().map_err(io_error)?;
    require(
        root.parent() == Some(temp.as_path())
            && root
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| {
                    name.strip_prefix("workflow-s5b-")
                        .is_some_and(|suffix| !suffix.is_empty())
                }),
        "child requires a direct temporary Git fixture",
    )?;
    Ok(root)
}

// Only disposable child fixtures may report completed stages. A progress
// message is never a crash signal, even at the requested checkpoint.
fn progress(stage: &str) -> Check<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "\n{PROGRESS}{stage}").map_err(io_error)?;
    stdout.flush().map_err(io_error)
}

fn await_signal(receiver: mpsc::Receiver<(bool, String)>) -> Check<String> {
    let start = Instant::now();
    let deadline = start + WAIT * 3;
    let stages = [
        "startup",
        "checkout-open",
        "journal-open",
        "intent",
        "launch",
        "tree",
        "leased",
    ];
    let mut last = 0;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        let (ready, value) = receiver.recv_timeout(remaining.min(WAIT)).map_err(|err| {
            format!(
                "fixture child after {} ({:?}): {err}",
                stages[last],
                start.elapsed()
            )
        })?;
        if ready {
            if start.elapsed() >= WAIT {
                eprintln!(
                    "fixture reached {value} after {:?} with progress through {}",
                    start.elapsed(),
                    stages[last]
                );
            }
            return Ok(value);
        }
        last = stages
            .iter()
            .position(|&s| s == value)
            .filter(|&i| i > last)
            .ok_or("unexpected or repeated fixture progress")?;
    }
}

#[test]
fn progress_is_not_readiness_or_a_keepalive() {
    for trace in [
        vec!["intent"],
        vec!["tree", "tree"],
        vec!["launch", "intent"],
        vec!["unknown"],
    ] {
        let (sender, receiver) = mpsc::channel();
        for stage in trace {
            sender.send((false, stage.to_owned())).unwrap();
        }
        drop(sender);
        assert!(await_signal(receiver).is_err());
    }
    let (sender, receiver) = mpsc::channel();
    sender.send((false, "launch".to_owned())).unwrap();
    sender.send((true, "recorded".to_owned())).unwrap();
    assert_eq!(await_signal(receiver).unwrap(), "recorded");
}

fn announce(value: impl std::fmt::Display) -> Check<()> {
    let mut stdout = io::stdout().lock();
    writeln!(stdout, "\n{READY}{value}").map_err(io_error)?;
    stdout.flush().map_err(io_error)
}

fn writer_handle() -> io::Result<File> {
    let stdin = io::stdin();
    #[cfg(unix)]
    let handle = {
        use std::os::fd::AsFd;
        stdin.as_fd().try_clone_to_owned()?
    };
    #[cfg(windows)]
    let handle = {
        use std::os::windows::io::AsHandle;
        stdin.as_handle().try_clone_to_owned()?
    };
    Ok(File::from(handle))
}

#[test]
#[ignore = "started by the private crash-recovery fixture"]
fn journal_child() -> Check<()> {
    let root = child_root()?;
    let limit = Duration::from_secs(45);
    match std::env::var(MODE).as_deref() {
        Ok("coordinator") => {
            let mut wire = Vec::new();
            io::stdin()
                .take(4097)
                .read_to_end(&mut wire)
                .map_err(io_error)?;
            require(wire.len() <= 4096, "fixture handover packet oversized")?;
            let input: Begin =
                serde_json::from_slice(&wire).map_err(|_| "invalid fixture handover packet")?;
            require(
                (16..=64).contains(&input.challenge.len())
                    && regular_bytes(&root.join(CHALLENGE), 64)? == input.challenge.as_bytes(),
                "fixture parent challenge does not match",
            )?;
            let journal = Journal::open_at(&root, &input.anchor)?;
            let _ = journal.begin(&input.ticket, input.request)?;
            // Signal the crash point without returning the operation result.
            announce(INTENT_PERSISTED)?;
            thread::sleep(limit);
            drop(journal);
        }
        Ok("replacement") => return replace_child(&root, ReplacementMode::Start),
        Ok("replacement-resume") => return replace_child(&root, ReplacementMode::Resume),
        Ok("replacement-obstruction") => {
            return replace_child(&root, ReplacementMode::ObstructLaunch);
        }
        Ok("claim") => return claim::run_child(&root),
        Ok("writer") => {
            // The writer knows no worktree or ledger path. The parent hands in an empty lock file.
            let file = writer_handle().map_err(io_error)?;
            let metadata = file.metadata().map_err(io_error)?;
            require(
                metadata.is_file() && metadata.len() == 0,
                "invalid writer handle",
            )?;
            file.try_lock()
                .map_err(|_| "fixture writer could not acquire its lock")?;
            announce("locked")?;
            thread::sleep(limit);
            drop(file);
        }
        _ => return Err("missing private fixture parent".into()),
    }
    Err("fixture parent did not interrupt the child".into())
}

struct FixtureChild(Child);

impl FixtureChild {
    fn spawn(root: &Path, role: &str, stdin: Stdio) -> Check<Self> {
        let (_, module) = module_path!()
            .split_once("::")
            .ok_or("missing fixture module")?;
        let helper = format!("{module}::journal_child");
        let mut command = Command::new(std::env::current_exe().map_err(io_error)?);
        command
            .env_clear()
            .env(MODE, role)
            .current_dir(root)
            .args([
                "--exact",
                &helper,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .stdin(stdin)
            .stdout(Stdio::piped());
        for key in ["SystemRoot", "USERPROFILE", "TEMP", "TMP", "TMPDIR"] {
            if let Some(value) = std::env::var_os(key) {
                command.env(key, value);
            }
        }
        if matches!(
            role,
            "replacement" | "replacement-resume" | "replacement-obstruction" | "claim"
        ) {
            for key in ["PATH", "ComSpec"] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
        }
        // Drop the command's copy of an inherited file before checking whether its lock clears.
        let child = command.spawn().map_err(io_error)?;
        drop(command);
        Ok(Self(child))
    }

    fn replace(
        root: &Path,
        anchor: &Anchor,
        ticket: &Ticket,
        request: u64,
        stopped: &StopProof,
        point: &str,
        mode: ReplacementMode,
    ) -> Check<Self> {
        crash_point(point)?;
        let resume = mode != ReplacementMode::Start;
        require(
            !resume || point != "intent",
            "resume requires a later crash point",
        )?;
        let (role, challenge_file) = match mode {
            ReplacementMode::Start => ("replacement", CHALLENGE),
            ReplacementMode::Resume => ("replacement-resume", RESUME_CHALLENGE),
            ReplacementMode::ObstructLaunch => ("replacement-obstruction", RESUME_CHALLENGE),
        };
        let challenge = parent_challenge_at(root, challenge_file)?;
        let mut child = Self::spawn(root, role, Stdio::piped())?;
        let mut stdin = child
            .0
            .stdin
            .take()
            .ok_or("missing replacement request pipe")?;
        serde_json::to_writer(&mut stdin, &serde_json::json!({
            "begin": {"challenge":challenge, "anchor":anchor, "ticket":ticket, "request":request},
            "stopped":stopped, "point":point,
        })).map_err(|_| "cannot pass fixture replacement packet")?;
        drop(stdin);
        Ok(child)
    }

    fn ready(&mut self) -> Check<String> {
        let pipe = self
            .0
            .stdout
            .take()
            .ok_or("missing fixture readiness pipe")?;
        let (sender, receiver) = mpsc::channel();
        let reader = thread::spawn(move || {
            for line in BufReader::new(pipe).lines().take(24).map_while(Result::ok) {
                if let Some(value) = line.strip_prefix(READY) {
                    let _ = sender.send((true, value.to_owned()));
                    break;
                }
                if let Some(stage) = line.strip_prefix(PROGRESS)
                    && sender.send((false, stage.to_owned())).is_err()
                {
                    break;
                }
            }
        });
        let message = await_signal(receiver)?;
        reader
            .join()
            .map_err(|_| "fixture readiness reader failed")?;
        Ok(message)
    }

    fn wait_for_exit(&mut self) -> Check<std::process::ExitStatus> {
        let deadline = Instant::now() + WAIT;
        loop {
            if self.0.try_wait().map_err(io_error)?.is_some() {
                return self.0.wait().map_err(io_error);
            }
            require(Instant::now() < deadline, "fixture child exit timed out")?;
            thread::sleep(POLL);
        }
    }

    fn interrupt(mut self) -> Check<()> {
        require(
            self.0.try_wait().map_err(io_error)?.is_none(),
            "fixture child already exited",
        )?;
        self.0.kill().map_err(io_error)?;
        require(
            !self.wait_for_exit()?.success(),
            "fixture child was not interrupted",
        )
    }
}

impl Drop for FixtureChild {
    fn drop(&mut self) {
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.wait_for_exit();
        }
    }
}

fn parent_challenge(root: &Path) -> Check<String> {
    parent_challenge_at(root, CHALLENGE)
}

fn parent_challenge_at(root: &Path, name: &str) -> Check<String> {
    let random = tempfile::Builder::new()
        .prefix("s717b-parent-challenge-")
        .rand_bytes(24)
        .tempfile_in(root)
        .map_err(io_error)?;
    let challenge = random
        .path()
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or("unknown fixture challenge")?
        .to_owned();
    let mut file = File::create_new(root.join(name)).map_err(io_error)?;
    file.write_all(challenge.as_bytes()).map_err(io_error)?;
    file.sync_all().map_err(io_error)?;
    Ok(challenge)
}

fn head(journal: &Journal) -> Check<workflow_store::Head> {
    journal
        .db
        .head()
        .map_err(|_| "cannot read the fixture journal watermark".into())
}

#[test]
fn interrupted_coordinator_reopens_one_intent_after_its_writer_stops() -> Check<()> {
    let clean_branch = "refs/heads/handoff-clean";
    let dirty_branch = "refs/heads/handoff-dirty";
    let mut repo = Repository::new(clean_branch)?;
    let base = repo.oid(clean_branch)?;
    repo.run(&["update-ref", dirty_branch, &base, ""])?;
    let root = repo.fixture_root().to_path_buf();
    let mut lab = Lab::new(&mut repo)?;
    let clean = lab.claim(Claim {
        job: 1,
        owner: 2,
        branch: clean_branch,
        base: &base,
        parts: [Part::Left].into(),
        until: Instant::now() + Duration::from_secs(120),
    })?;
    let dirty = lab.claim(Claim {
        job: 3,
        owner: 4,
        branch: dirty_branch,
        base: &base,
        parts: [Part::Right].into(),
        until: Instant::now() + Duration::from_secs(120),
    })?;
    let clean_tree = lab.leases.held(clean)?.dir.clone();
    let dirty_tree = lab.leases.held(dirty)?.dir.clone();
    let (journal, anchor) = Journal::create(lab.repo)?;
    let clean_ticket = journal.register(&freeze(&lab, clean)?)?;
    let dirty_ticket = journal.register(&freeze(&lab, dirty)?)?;
    let registered = head(&journal)?;
    drop(journal);

    let lock_path = root.join("lease-journal-test-writer.lock");
    let lock = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&lock_path)
        .map_err(io_error)?;
    let probe = File::options()
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(io_error)?;
    let mut writer = FixtureChild::spawn(&root, "writer", Stdio::from(lock))?;
    require(
        writer.ready()? == "locked",
        "unexpected fixture writer readiness",
    )?;
    require(
        matches!(probe.try_lock(), Err(TryLockError::WouldBlock)),
        "fixture writer lock not observed",
    )?;

    let request = 701;
    let kickoff = Begin {
        challenge: parent_challenge(&root)?,
        anchor: anchor.clone(),
        ticket: dirty_ticket.clone(),
        request,
    };
    let mut coordinator = FixtureChild::spawn(&root, "coordinator", Stdio::piped())?;
    let mut input = coordinator
        .0
        .stdin
        .take()
        .ok_or("missing fixture request pipe")?;
    serde_json::to_writer(&mut input, &kickoff)
        .map_err(|_| "cannot pass fixture handover packet")?;
    drop(input);
    drop(kickoff);
    require(
        coordinator.ready()? == INTENT_PERSISTED,
        "fixture did not reach the intent crash point",
    )?;
    blocked(
        Journal::open(lab.repo, &anchor),
        "cannot open the private lease journal",
    )?;
    coordinator.interrupt()?;

    let takeover = Journal::open(lab.repo, &anchor)?;
    let intent = head(&takeover)?;
    let generation = takeover.begin(&dirty_ticket, request)?;
    require(
        intent.revision == registered.revision + 1
            && generation > dirty.generation
            && head(&takeover)? == intent,
        "original intent was not recovered exactly once",
    )?;
    let mut missing = dirty_ticket.clone();
    missing.tree = 99;
    require(
        takeover.begin(&missing, request + 1).is_err()
            && takeover.begin(&clean_ticket, request).is_err()
            && head(&takeover)? == intent,
        "replay or conflicting intent changed the journal",
    )?;
    require(
        matches!(probe.try_lock(), Err(TryLockError::WouldBlock)) && stopped(&lab, dirty).is_err(),
        "coordinator exit falsely stopped the fixture writer",
    )?;

    let draft = dirty_tree.join("interrupted-draft");
    let bytes = b"original interrupted worktree material\n";
    File::create_new(&draft)
        .and_then(|mut file| file.write_all(bytes))
        .map_err(io_error)?;
    writer.interrupt()?;
    probe
        .try_lock()
        .map_err(|_| "fixture writer lock remained after exit")?;
    lab.leases.stopped = true;
    lab.revoke(clean)?;
    lab.revoke(dirty)?;
    let clean_stop = stopped(&lab, clean)?;
    let dirty_stop = stopped(&lab, dirty)?;
    let Lab { repo, leases } = lab;
    drop(leases);
    let independent_branch = "refs/heads/handoff-independent";
    repo.run(&["update-ref", independent_branch, &base, ""])?;
    let (replacement_generation, custody) = {
        let mut replacement = Lab::new(repo)?;
        let listing = [
            "--no-optional-locks",
            "worktree",
            "list",
            "--porcelain",
            "-z",
        ];
        let registered = replacement.repo.run(&listing)?;
        let next = replacement.repo.next_checkout_number()?;
        let next_tree = root.join(format!("tree-{next}"));
        for (job, branch) in [(1, independent_branch), (5, clean_branch)] {
            blocked(
                takeover.claim_new(
                    &mut replacement,
                    Claim {
                        job,
                        owner: clean.owner,
                        branch,
                        base: &base,
                        parts: [Part::Right].into(),
                        until: Instant::now() + Duration::from_secs(120),
                    },
                ),
                "lease journal record or credentials do not match",
            )?;
            require(
                head(&takeover)? == intent
                    && replacement.repo.run(&listing)? == registered
                    && replacement.repo.next_checkout_number()? == next
                    && !next_tree.try_exists().map_err(io_error)?
                    && replacement.leases.rows.is_empty()
                    && replacement.leases.next_fence == 0,
                "original job or branch rejection changed the journal or checkout",
            )?;
        }
        let active = takeover.claim_new(
            &mut replacement,
            Claim {
                job: 5,
                owner: clean.owner,
                branch: independent_branch,
                base: &base,
                parts: [Part::Left].into(),
                until: Instant::now() + Duration::from_secs(120),
            },
        )?;
        let custody = head(&takeover)?;
        require(
            custody.revision == intent.revision + 3,
            "claim did not record a prepared intent, a launch transition and a registration",
        )?;
        let lease = replacement.leases.held(active)?;
        require(
            lease.job == 5,
            "current generation did not claim the independent job",
        )?;
        let replacement_tree = lease.dir.clone();
        require(
            active.generation == replacement.leases.generation
                && active.generation > generation
                && active.fence == clean.fence
                && active.owner == clean.owner
                && replacement_tree == next_tree
                && replacement_tree != clean_tree
                && replacement_tree != dirty_tree,
            "replacement did not isolate the same holder and fence in a newer generation",
        )?;
        let replacement_bytes = b"independent replacement checkout\n";
        let before = replacement.repo.blob(&base, "left")?;
        let edit = || Edit {
            part: Part::Left,
            before: before.clone(),
            after: replacement_bytes.to_vec(),
        };
        blocked(replacement.write(clean, 1, edit()), "invalid holder")?;
        replacement.repo.unchanged(&replacement_tree, &base)?;
        let revised = replacement.write(active, 1, edit())?;
        require(
            replacement.repo.blob(&revised, "left")? == replacement_bytes
                && fs::read(replacement_tree.join("left")).map_err(io_error)? == replacement_bytes,
            "current generation could not write its own checkout",
        )?;
        require(
            head(&takeover)? == custody,
            "checkout write changed custody records",
        )?;
        (active.generation, custody)
    };

    // No explicit register was performed for job 5. A new Lab must recover
    // its reservation from the journal before returning any other holder.
    {
        let mut later = Lab::new(repo)?;
        let listing = ["worktree", "list", "--porcelain", "-z"];
        let registered = later.repo.run(&listing)?;
        let next = later.repo.next_checkout_number()?;
        for (job, branch) in [(5, "refs/heads/handoff-retry"), (6, independent_branch)] {
            if job == 5 {
                later.repo.run(&["update-ref", branch, &base, ""])?;
            }
            blocked(
                takeover.claim_new(
                    &mut later,
                    Claim {
                        job,
                        owner: clean.owner,
                        branch,
                        base: &base,
                        parts: [Part::Right].into(),
                        until: Instant::now() + Duration::from_secs(120),
                    },
                ),
                "lease journal record or credentials do not match",
            )?;
            require(
                head(&takeover)? == custody
                    && later.repo.run(&listing)? == registered
                    && later.repo.next_checkout_number()? == next
                    && later.leases.rows.is_empty()
                    && later.leases.next_fence == 0,
                "repeat job or branch changed custody or checkout",
            )?;
        }
    }

    require(
        takeover
            .review(repo, &dirty_ticket, request, &clean_stop)
            .is_err()
            && head(&takeover)? == custody,
        "unrelated stop proof wrote a receipt",
    )?;
    // Lose the first review reply and recover the conclusion only from the cold journal.
    let _ = takeover.review(repo, &dirty_ticket, request, &dirty_stop)?;
    let receipt = head(&takeover)?;
    require(
        receipt.revision == custody.revision + 1,
        "expected exactly one durable review receipt",
    )?;
    drop(takeover);

    let reopened = Journal::open(repo, &anchor)?;
    require(
        reopened.begin(&dirty_ticket, request)? == generation
            && reopened.review(repo, &dirty_ticket, request, &dirty_stop)?
                == (Outcome::Replay {
                    recorded: Finding::Retain,
                })
            && head(&reopened)? == receipt,
        "cold replay changed the recorded receipt",
    )?;
    require(
        reopened.begin(&clean_ticket, request + 1)? > replacement_generation
            && reopened.review(repo, &clean_ticket, request + 1, &clean_stop)?
                == Outcome::Recorded(Finding::CleanStopped),
        "the other tree did not review independently",
    )?;
    repo.unchanged(&clean_tree, &base)?;
    require(
        fs::read(&draft).map_err(io_error)? == bytes
            && repo.oid(clean_branch)? == base
            && repo.oid(dirty_branch)? == base
            && repo.oid(independent_branch)? == base,
        "review changed a fixture branch or interrupted draft",
    )?;
    probe.unlock().map_err(io_error)
}
