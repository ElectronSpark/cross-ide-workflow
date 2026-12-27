//! Fixed local test runner. No caller-provided command, source directory or browser profile.
use super::*;
use std::{
    fs,
    process::{Command, Stdio},
};

const SCRIPT: &str = "checks/gui_lab.cjs";
const FROZEN: &[u8] = include_bytes!("../../../../checks/gui_lab.cjs");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Run {
    Original,
    Verify,
    Observe,
    Recur,
}

#[derive(PartialEq, Eq, Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Proof {
    pub schema: String,
    pub assertion: String,
    pub baseline_digest: String,
    pub candidate_digest: String,
    pub test_plan_digest: String,
    pub environment_digest: String,
    pub red: [bool; 2],
    pub green: [bool; 2],
    pub adjacent: [bool; 2],
    pub controls: [bool; 2],
}

impl Proof {
    pub fn check(&self, run: Run, original: Option<&Self>) -> Check<()> {
        let hex = |s: &str| {
            s.len() == 64
                && s.bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                && s.bytes().any(|b| b != b'0')
        };
        require(
            self.schema == "workflow-repair-proof-v1" && self.assertion == "narrow-label-visible",
            "wrong assertion",
        )?;
        require(
            self.baseline_digest == digest(BAD)
                && self.candidate_digest == digest(GOOD)
                && hex(&self.environment_digest)
                && hex(&self.test_plan_digest),
            "unbound evidence",
        )?;
        require(
            self.red == [false; 2]
                && self.green == [run != Run::Recur; 2]
                && self.adjacent == [true; 2]
                && self.controls == [false; 2],
            "unstable counterexample or regression",
        )?;
        if run != Run::Original {
            let base = original.ok_or("no frozen plan")?;
            require(
                self.environment_digest == base.environment_digest
                    && self.test_plan_digest == base.test_plan_digest,
                "plan or environment drift",
            )?;
        }
        Ok(())
    }
}

fn parse(success: bool, bytes: &[u8]) -> Check<Proof> {
    require(success, "runner failed")?;
    require(
        bytes.len() <= 4096
            && std::str::from_utf8(bytes).is_ok_and(|text| text.lines().count() == 1),
        "invalid runner output",
    )?;
    serde_json::from_slice(bytes).map_err(|_| "invalid proof".into())
}

fn locked() -> Check<()> {
    require(
        fs::symlink_metadata(SCRIPT).is_ok_and(|m| m.is_file())
            && fs::read(SCRIPT).is_ok_and(|s| s == FROZEN),
        "test runner changed or not at workspace root",
    )
}

pub(super) fn browser(run: Run) -> Check<Proof> {
    locked()?;
    let mode = match run {
        Run::Original => "--repair-proof",
        Run::Verify => "--verify-repair",
        Run::Observe => "--review-proof",
        Run::Recur => "--recurrence-proof",
    };
    let mut cmd = Command::new("node");
    cmd.env_clear();
    for name in [
        "PATH",
        "SystemRoot",
        "ComSpec",
        "TEMP",
        "TMP",
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "NODE_PATH",
    ] {
        if let Some(value) = std::env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let result = cmd
        .args([SCRIPT, mode])
        .env("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", "1")
        .stdin(Stdio::null())
        .output()
        .map_err(|_| "cannot start local GUI runner")?;
    locked()?;
    parse(result.status.success(), &result.stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_and_mutated_evidence_cannot_be_used_as_a_red_or_green_test() {
        let p = super::super::fixture(Run::Original);
        let raw = serde_json::to_vec(&p).unwrap();
        assert!(parse(false, &raw).is_err());
        assert!(parse(true, b"{}").is_err());
        assert!(parse(true, &[raw.clone(), vec![10], raw].concat()).is_err());
        p.check(Run::Original, None).unwrap();
        for field in [
            "schema",
            "assertion",
            "baseline_digest",
            "candidate_digest",
            "environment_digest",
            "test_plan_digest",
        ] {
            let mut value = serde_json::to_value(&p).unwrap();
            value[field] = digest("different").into();
            let changed: Proof = serde_json::from_value(value).unwrap();
            assert!(changed.check(Run::Verify, Some(&p)).is_err());
        }
        for field in ["red", "green", "adjacent", "controls"] {
            let mut value = serde_json::to_value(&p).unwrap();
            value[field] = serde_json::json!([false, true]);
            let changed: Proof = serde_json::from_value(value).unwrap();
            assert!(changed.check(Run::Verify, Some(&p)).is_err());
        }
        assert!(p.check(Run::Recur, Some(&p)).is_err());
    }
}
