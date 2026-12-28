//! S5c's public lab creates unrelated fixtures. Here the Git objects are the original
//! two submissions. No global Git configuration, credentials, remotes or hooks.
use super::*;
use std::{fs, path::Path, process::Command};
use workflow_application::domain::continuity::{
    ManifestRow, Mode, SourceItem, Treatment, Verification, check_manifest,
};

fn git(dir: &Path, args: &[&str]) -> Vec<u8> {
    let mut cmd = Command::new("git");
    cmd.current_dir(dir).env_clear();
    for name in ["PATH", "SystemRoot", "TEMP", "TMP", "ComSpec"] {
        if let Some(v) = std::env::var_os(name) {
            cmd.env(name, v);
        }
    }
    let output = cmd
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.parent().unwrap().join("no-config"))
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00+0000")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00+0000")
        .args([
            "-c",
            "core.autocrlf=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=drill",
            "-c",
            "user.email=drill@example.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{args:?} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

pub fn candidate(root: &Path, t: Ticket, revision: u64) -> Vec<u8> {
    let dir = root.join("source");
    if revision == 1 {
        fs::create_dir(&dir).unwrap();
        git(&dir, &["init", "--template=", "--initial-branch=main"]);
    }
    let candidate = format!(
        "goal={GOAL} task={} revision={revision}\n{}\n",
        t.task.0,
        if revision == 1 { "item" } else { "item\nEND" }
    );
    fs::write(dir.join("report"), candidate.as_bytes()).unwrap();
    git(&dir, &["add", "report"]);
    git(
        &dir,
        &[
            "commit",
            "-m",
            &format!("task {} revision {revision}", t.task.0),
        ],
    );
    let blob = git(&dir, &["show", "HEAD:report"]);
    assert_eq!(blob, candidate.as_bytes());
    blob
}

pub fn preview(root: &Path) {
    let src = root.join("source");
    git(&src, &["bundle", "create", "../transfer.bundle", "--all"]);
    // A bundle clone has independent objects, index and working directory.
    git(
        root,
        &[
            "clone",
            "--no-local",
            "--template=",
            "transfer.bundle",
            "target",
        ],
    );
    let dst = root.join("target");
    git(&dst, &["remote", "remove", "origin"]);
    assert_ne!(
        fs::canonicalize(src.join(".git")).unwrap(),
        fs::canonicalize(dst.join(".git")).unwrap()
    );
    assert!(git(&dst, &["remote"]).is_empty());
}

pub fn manifest(root: &Path, s: &Service<impl Ledger>, task: TaskId) -> Vec<u8> {
    let project = s.inspect().unwrap();
    let history = project.get(task).unwrap().history();
    assert_eq!(history.len(), 2);
    let src = root.join("source");
    let dst = root.join("target");
    for dir in [&src, &dst] {
        git(dir, &["fsck", "--full"]);
        assert!(git(dir, &["status", "--porcelain"]).is_empty());
        assert_eq!(
            fs::read(dir.join("report")).unwrap(),
            git(dir, &["show", "HEAD:report"])
        );
    }
    let ids = ["HEAD^", "HEAD"];
    let mut objects = vec![];
    let mut digests = vec![];
    for (i, id) in ids.iter().enumerate() {
        let commit = git(&src, &["rev-parse", id]);
        assert_eq!(commit, git(&dst, &["rev-parse", id]));
        let args = ["show", &format!("{id}:report")];
        let bytes = git(&src, &args);
        assert_eq!(bytes, git(&dst, &args));
        let digest: [u8; 32] = Sha256::digest(&bytes).into();
        assert_eq!(history[i].digest, digest);
        assert_eq!(s.verify_object(digest).unwrap(), bytes.len());
        digests.push(hex(digest));
        objects.push(
            json!({"source":id,"target":format!("target/{id}"),"revision":history[i].revision,
            "commit":String::from_utf8(commit).unwrap().trim(),"sha256":hex(digest)}),
        );
    }
    let inventory = ids.map(|id| SourceItem {
        id,
        required: true,
        restricted: false,
        depends: if id == "HEAD" { &["HEAD^"] } else { &[] },
    });
    let rows = [0usize, 1].map(|i| ManifestRow {
        id: ids[i],
        custodian: "drill-owner",
        treatment: Treatment::Include {
            mode: Mode::Copy,
            target_ref: objects[i]["target"].as_str().unwrap(),
            verification: Some(Verification {
                evidence_ref: ids[i],
                digest: Some(&digests[i]),
            }),
        },
    });
    assert!(check_manifest(&inventory, &rows[..1]).is_err());
    assert_eq!(check_manifest(&inventory, &rows).unwrap().verified, 2);
    serde_json::to_vec(&json!({"goal":GOAL,"task":task.0,"objects":objects})).unwrap()
}
