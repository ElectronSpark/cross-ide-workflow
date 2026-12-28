//! A private Git fixture. Only approved local ref updates can create effect markers.
//! Git's stdout/ack is discarded. A separate process re-reads the marker and target.
use super::*;
use admission::Automatic;
use std::{
    env,
    io::{BufRead, BufReader, Write},
    path::Path,
    process::{Command, Stdio},
};
use tempfile::TempDir;
use workflow_application::{maintenance as m, resources::Arbiter};

// The first Control tracks writer generations. For automatic merges, the second
// Control inside Automatic owns the real pending operation and its resource ticket.
#[derive(Deserialize)]
struct Pending(
    Operation,
    Vec<Operation>,
    m::Control,
    Option<Item>,
    Option<Automatic>,
);

fn pending(bytes: &[u8], id: u32) -> Check<Pending> {
    let mut state: Pending = serde_json::from_slice(bytes).map_err(|_| "invalid checkpoint")?;
    let Pending(op, _, _, item, automatic) = &mut state;
    require(op.id == id, "wrong operation")?;
    review::verify(op, item.as_ref())?;
    require(
        automatic.is_some() == (op.branch == BRANCH),
        "wrong automatic checkpoint",
    )?;
    if let Some(auto) = automatic {
        let (control, ticket) = auto.reservation();
        let job = u64::from(id);
        require(
            ticket.job == job
                && ticket.revision == job
                && control.status(job) == Some(m::Outcome::Pending),
            "wrong reservation",
        )?;
        // Compare the exact S6a change and lease to the independently pinned operation.
        let saved = serde_json::to_value(&*control).map_err(|_| "invalid control")?;
        let binding = &saved["binding"];
        require(
            binding[0] == serde_json::json!(ticket)
                && binding[3]["candidate"] == serde_json::json!(hash(&*op)),
            "wrong merge binding",
        )?;
    }
    Ok(state)
}

pub fn invoke(mut command: Command, input: &[u8]) -> Vec<u8> {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout
}

fn command(root: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env_clear();
    for key in ["PATH", "SystemRoot", "ComSpec", "TEMP", "TMP"] {
        if let Some(v) = env::var_os(key) {
            cmd.env(key, v);
        }
    }
    cmd.current_dir(root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", root.join(".empty"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap())
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.fsmonitor=false",
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=fixture@example.invalid",
        ]);
    cmd
}

fn git(root: &Path, args: &[&str], data: &[u8]) -> Vec<u8> {
    let mut c = command(root);
    c.args(args);
    invoke(c, data)
}

fn read(root: &Path, args: &[&str]) -> String {
    String::from_utf8(git(root, args, &[]))
        .unwrap()
        .trim_end()
        .to_owned()
}

fn verify(root: &Path, op: &Operation) {
    let record = git(root, &["cat-file", "blob", &op.marker()], &[]);
    assert_eq!(digest(record), digest(op.record()));
    assert_eq!(read(root, &["rev-parse", &op.branch]), op.after);
    assert_eq!(
        read(root, &["rev-list", "--parents", "-n", "1", &op.after]),
        format!("{} {}", op.after, op.before)
    );
    assert_eq!(
        read(root, &["diff", "--name-only", &op.before, &op.after]),
        op.path
    );
    assert_eq!(
        digest(git(
            root,
            &["cat-file", "blob", &format!("{}:{}", op.after, op.path)],
            &[]
        )),
        op.content
    );
}

pub struct Repo {
    dir: TempDir,
    confirmed: Vec<Operation>,
    control: m::Control,
}
impl Repo {
    pub fn new() -> Self {
        let temp = env::temp_dir().canonicalize().unwrap();
        assert!(temp.is_absolute() && !temp.ancestors().any(|p| p.join(".git").exists()));
        for p in temp.components() {
            let name = p.as_os_str().to_string_lossy().to_ascii_lowercase();
            assert!(!name.starts_with("onedrive") && name != "dropbox" && name != "google drive");
        }
        let dir = tempfile::Builder::new()
            .prefix("km-drill-export-")
            .tempdir()
            .unwrap();
        fs::File::create_new(dir.path().join(".empty")).unwrap();
        fs::File::create_new(dir.path().join(".writer-lock")).unwrap();
        let repo = Self {
            dir,
            confirmed: vec![],
            control: m::Control::new(Arbiter::default(), m::Authority::default(), 1, 2, 9).unwrap(),
        };
        repo.run(&["init", "--template=", "-b", "scratch", "."]);
        repo.run(&["commit", "--allow-empty", "-m", "synthetic"]);
        assert!(repo.run(&["remote"]).is_empty());
        repo
    }

    pub fn run(&self, args: &[&str]) -> String {
        read(self.dir.path(), args)
    }
    pub fn blob(&self, commit: &str, path: &str) -> Vec<u8> {
        git(
            self.dir.path(),
            &["cat-file", "blob", &format!("{commit}:{path}")],
            &[],
        )
    }
    pub fn head(&self, branch: &str) -> String {
        self.run(&["rev-parse", branch])
    }
    pub fn edit(&self, base: &str, path: &str, bytes: &str) -> String {
        assert!(matches!(path, FILE | PAGE | "adjacent" | "later"));
        self.run(&["checkout", "--detach", base]);
        fs::write(self.dir.path().join(path), bytes).unwrap();
        self.run(&["add", "--", path]);
        self.run(&["commit", "-m", path]);
        let after = self.head("HEAD");
        assert_eq!(self.run(&["diff", "--name-only", base, &after]), path);
        assert_eq!(digest(self.blob(&after, path)), digest(bytes));
        after
    }
    pub fn advance(&self, branch: &str, base: &str, path: &str, bytes: &str) -> String {
        let after = self.edit(if base.is_empty() { "scratch" } else { base }, path, bytes);
        self.run(&["update-ref", "--no-deref", branch, &after, base]);
        after
    }
    pub fn unchanged(&self, op: &Operation, expected: &str) {
        assert_eq!(self.head(&op.branch), expected);
        assert!(
            self.run(&["for-each-ref", "--format=%(refname)", &op.marker()])
                .is_empty()
        );
    }
    pub fn issue(
        &mut self,
        op: &Operation,
        admission: admission::Admission<'_>,
        accepted: Option<&Item>,
    ) -> Check<()> {
        admission.scope(op)?;
        require(
            !self.confirmed.iter().any(|c| c.id == op.id),
            "already issued",
        )?;
        require(self.head(&op.branch) == op.before, "target moved")?;
        review::verify(op, accepted)?;
        self.unchanged(op, &op.before);
        assert_eq!(self.head(&format!("{}^", op.after)), op.before);
        assert_eq!(
            self.run(&["diff", "--name-only", &op.before, &op.after]),
            op.path
        );
        assert_eq!(digest(self.blob(&op.after, &op.path)), op.content);
        browser::frozen();
        let automatic = admission.prepare(op)?;
        assert_eq!(automatic.is_some(), op.branch == BRANCH);
        let record = op.record();
        let digest_before = digest(&record);
        let (generation, _) = self.control.inspect(true)?;
        let checkpoint =
            serde_json::to_vec(&(op, &self.confirmed, &self.control, accepted, automatic)).unwrap();
        let pin = digest(&checkpoint);
        let mut writer = Command::new(env::current_exe().unwrap())
            .args(["--ignored", "--exact", "git::fixed_writer", "--nocapture"])
            .current_dir(self.dir.path())
            .env("DRILL_PENDING", op.id.to_string())
            .env("DRILL_DIGEST", &pin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut pipe = writer.stdin.take().unwrap();
        pipe.write_all(&checkpoint).unwrap();
        drop(checkpoint);
        pipe.write_all(b"\n").unwrap();
        let mut lines = BufReader::new(writer.stdout.take().unwrap()).lines();
        assert!(lines.any(|l| l.unwrap().contains(&format!("prepared {pin}"))));
        assert!(lock(self.dir.path()).try_lock().is_err());
        let marker = String::from_utf8(git(
            self.dir.path(),
            &["hash-object", "-w", "--stdin"],
            &record,
        ))
        .unwrap();
        let tx = format!(
            "start\nupdate {} {} {}\ncreate {} {}\nprepare\ncommit\n",
            op.branch,
            op.after,
            op.before,
            op.marker(),
            marker.trim()
        );
        let mut sender = command(self.dir.path())
            .args(["update-ref", "--stdin", "--no-deref"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        sender
            .stdin
            .take()
            .unwrap()
            .write_all(tx.as_bytes())
            .unwrap();
        // No status or receipt reaches the fixed writer. Recovery must prove success by ID.
        let _lost = sender.wait().unwrap();
        let start = Instant::now();
        assert!(writer.try_wait().unwrap().is_none());
        writer.kill().unwrap();
        assert!(!writer.wait().unwrap().success());
        drop(pipe);
        self.control.fail(m::Failure::Writer)?;
        assert!(self.control.inspect(false).is_err());
        // No in-memory receipt list is carried across the outage.
        let watermark = self.confirmed.len();
        self.confirmed.clear();
        let mut recovery = Command::new(env::current_exe().unwrap());
        recovery
            .args([
                "--ignored",
                "--exact",
                "git::independent_lookup",
                "--nocapture",
            ])
            .current_dir(self.dir.path())
            .env("DRILL_PENDING", op.id.to_string())
            .env("DRILL_DIGEST", &pin);
        let evidence = String::from_utf8(invoke(recovery, &[])).unwrap();
        let recovered = evidence
            .split_once(&format!("verified {digest_before} "))
            .unwrap()
            .1
            .lines()
            .next()
            .unwrap();
        (self.control, self.confirmed) = serde_json::from_str(recovered).unwrap();
        assert_eq!(self.control.inspect(false)?.0, generation + 1);
        assert_eq!(self.confirmed.len(), watermark + 1);
        assert_eq!(self.confirmed.last(), Some(op));
        verify(self.dir.path(), op);
        if op.branch == BRANCH {
            assert!(evidence.contains("pending lease recovered and released"));
            // Read back the child process's settled reservation, never the original object.
            let mut settled: Automatic = serde_json::from_slice(
                &fs::read(self.dir.path().join(format!("settled-{}", op.id))).unwrap(),
            )
            .unwrap();
            assert!(
                settled.reservation().0.status(u64::from(op.id))
                    == Some(m::Outcome::Confirmed(hash(op)))
            );
            assert!(settled.reconcile(op).is_err());
            println!(
                "op={} pending lease recovered and released; duplicate/wrong/missing denied",
                op.id
            );
        }
        let marks = self.run(&[
            "for-each-ref",
            "--format=%(refname)",
            "refs/workflow/receipts",
        ]);
        assert_eq!(marks.lines().count(), self.confirmed.len());
        println!(
            "confirmed {} receipt={} generation={}->{} watermark={}->{} effects={:?} missing=0 recovery_ms={}",
            String::from_utf8(record).unwrap(),
            digest_before,
            generation,
            generation + 1,
            self.confirmed.len() - 1,
            self.confirmed.len(),
            self.confirmed.iter().map(|o| o.id).collect::<Vec<_>>(),
            start.elapsed().as_millis()
        );
        Ok(())
    }
}

fn private_root() -> Option<(std::path::PathBuf, u32, String)> {
    let id = env::var_os("DRILL_PENDING")?;
    let id: u32 = id.to_str().unwrap().parse().unwrap();
    let root = env::current_dir().unwrap();
    assert_eq!(
        root.canonicalize().unwrap().parent(),
        Some(env::temp_dir().canonicalize().unwrap().as_path())
    );
    assert!(
        root.file_name()
            .unwrap()
            .to_str()
            .unwrap()
            .starts_with("km-drill-export-")
    );
    assert!(root.join(".empty").symlink_metadata().unwrap().is_file());
    assert!(root.join(".git").symlink_metadata().unwrap().is_dir());
    Some((root, id, env::var("DRILL_DIGEST").unwrap()))
}

fn lock(root: &Path) -> fs::File {
    let path = root.join(".writer-lock");
    assert!(path.symlink_metadata().unwrap().is_file());
    fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)
        .unwrap()
}

#[test]
#[ignore = "isolated child holds the exclusive fixture lock until terminated"]
fn fixed_writer() {
    let Some((root, id, pin)) = private_root() else {
        return;
    };
    let guard = lock(&root);
    guard.try_lock().unwrap();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    let checkpoint = line.trim_end().as_bytes();
    assert_eq!(digest(checkpoint), pin);
    let Pending(op, previous, control, _item, _lease) = pending(checkpoint, id).unwrap();
    assert_eq!(control.inspect(true).unwrap().0, previous.len() as u64 + 1);
    assert_eq!(op.id, id);
    let mut file = fs::File::create_new(root.join(format!("pending-{id}"))).unwrap();
    file.write_all(checkpoint).unwrap();
    file.sync_all().unwrap();
    println!("prepared {pin}");
    std::io::stdout().flush().unwrap();
    let mut ack = String::new();
    std::io::stdin().read_line(&mut ack).unwrap();
    panic!("writer must be interrupted before acknowledgement");
}

#[test]
#[ignore = "independent Git lookup and isolated reservation recovery"]
fn independent_lookup() {
    let Some((root, id, pin)) = private_root() else {
        return;
    };
    let guard = lock(&root);
    guard.try_lock().unwrap();
    let bytes = fs::read(root.join(format!("pending-{id}"))).unwrap();
    assert_eq!(digest(&bytes), pin);
    let Pending(op, mut previous, mut control, _item, automatic) = pending(&bytes, id).unwrap();
    assert!(pending(&bytes, id + 1).is_err());
    if op.action == Action::Merge {
        let mut omitted: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        omitted[3] = serde_json::Value::Null;
        assert!(pending(&serde_json::to_vec(&omitted).unwrap(), id).is_err());
    }
    if automatic.is_some() {
        let mut omitted: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        omitted[4] = serde_json::Value::Null;
        assert!(pending(&serde_json::to_vec(&omitted).unwrap(), id).is_err());
    }
    assert_eq!(op.id, id);
    assert!(matches!(op.branch.as_str(), BRANCH | EXPORT_BRANCH));
    assert!(matches!(op.path.as_str(), PAGE | FILE));
    assert!(
        [&op.before, &op.after]
            .iter()
            .all(|s| matches!(s.len(), 40 | 64) && s.bytes().all(|b| b.is_ascii_hexdigit()))
    );
    let (generation, _) = control.inspect(false).unwrap();
    assert_eq!(generation, previous.len() as u64 + 1);
    control.fail(m::Failure::Writer).unwrap();
    assert!(control.inspect(true).is_err() && control.inspect(false).is_err());
    let marks = read(
        &root,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/workflow/receipts",
        ],
    );
    assert_eq!(marks.lines().count(), previous.len() + 1);
    for confirmed in &previous {
        assert_ne!(op.id, confirmed.id);
        let record = git(&root, &["cat-file", "blob", &confirmed.marker()], &[]);
        assert_eq!(digest(&record), digest(confirmed.record()));
        assert_ne!(digest(record), digest(op.record()));
    }
    verify(&root, &op);
    if op.action == Action::Rollback {
        let merged = previous
            .iter()
            .find(|item| item.branch == op.branch && item.action == Action::Merge)
            .unwrap();
        let delta = |a: &str, b: &str| git(&root, &["diff", "--full-index", "--binary", a, b], &[]);
        assert_eq!(
            digest(delta(&merged.before, &merged.after)),
            digest(delta(&op.after, &op.before))
        );
        assert_eq!(
            read(&root, &["diff", "--name-only", &merged.before, &op.after]),
            "later"
        );
        assert_eq!(
            git(
                &root,
                &["cat-file", "blob", &format!("{}:later", op.after)],
                &[]
            ),
            b"other change\n"
        );
    }
    let proof = m::Recovery {
        actor: 9,
        generation,
        witnessed: control.fingerprint().unwrap(),
        writer_isolated: true,
        sole_lock: true,
        stops_checked: true,
        effects_checked: true,
        occupancy_checked: true,
    };
    assert!(control.recover(m::Recovery { actor: 1, ..proof }).is_err());
    assert!(
        control
            .recover(m::Recovery {
                witnessed: [0; 32],
                ..proof
            })
            .is_err()
    );
    assert!(
        control
            .recover(m::Recovery {
                occupancy_checked: false,
                ..proof
            })
            .is_err()
    );
    assert!(
        control
            .recover(m::Recovery {
                generation: generation + 1,
                ..proof
            })
            .is_err()
    );
    control.recover(proof).unwrap();
    assert!(control.recover(proof).is_err());
    if let Some(mut auto) = automatic {
        let settled = root.join(format!("settled-{id}"));
        assert!(!settled.try_exists().unwrap());
        let job = u64::from(id);
        let (actual, ticket) = auto.reservation();
        let generation = actual.inspect(false).unwrap().0;
        actual.fail(m::Failure::Writer).unwrap();
        assert!(actual.inspect(false).is_err());
        let proof = m::Recovery {
            generation,
            witnessed: actual.fingerprint().unwrap(),
            ..proof
        };
        assert!(actual.recover(m::Recovery { actor: 2, ..proof }).is_err());
        actual.recover(proof).unwrap();
        assert_eq!(actual.inspect(false).unwrap().0, generation + 1);
        assert!(!actual.prepare(job, 6).unwrap());
        assert!(actual.confirm_release(job, ticket).is_err());
        assert!(actual.reconcile(job + 1, hash(&op)).is_err());
        assert!(actual.status(job) == Some(m::Outcome::Pending));
        auto.reconcile(&op).unwrap();
        assert!(auto.reconcile(&op).is_err());
        let (actual, ticket) = auto.reservation();
        assert!(actual.status(job) == Some(m::Outcome::Confirmed(hash(&op))));
        assert!(actual.confirm_release(job, ticket).is_err());
        assert!(actual.reconcile(job, [7; 32]).is_err());
        assert!(serde_json::to_value(actual).unwrap()["binding"].is_null());
        let mut file = fs::File::create_new(&settled).unwrap();
        file.write_all(&serde_json::to_vec(&auto).unwrap()).unwrap();
        file.sync_all().unwrap();
        assert_eq!(
            fs::File::create_new(&settled).unwrap_err().kind(),
            std::io::ErrorKind::AlreadyExists
        );
        println!("pending lease recovered and released");
    }
    previous.push(op.clone());
    println!(
        "verified {} {}",
        digest(op.record()),
        serde_json::to_string(&(control, previous)).unwrap()
    );
}
