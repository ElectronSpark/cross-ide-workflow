//! Diagnostics are limited to the in-tree, build-pinned synthetic browser test.
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::process::Command;
use workflow_application::maintenance::{Action, Authority, Grant, Mode, Scope};

const DRIVER: &[u8] = include_bytes!("../../../../../checks/gui_lab.cjs");

fn verify(result: &Value) -> Result<Vec<String>, String> {
    if result["schema"] != "workflow-gui-lab-v1"
        || result["environment"]["offline"] != true
        || result["checks"].as_object().map(|m| m.len()) != Some(6)
    {
        return Err("unexpected or non-isolated GUI report".into());
    }
    let mut lines = vec![];
    for name in ["baseline_digest", "environment_digest", "test_plan_digest"] {
        let Some(digest) = result[name].as_str() else {
            return Err(format!("missing {name}"));
        };
        if digest.len() != 64
            || !digest.bytes().all(|b| b.is_ascii_hexdigit())
            || digest.bytes().all(|b| b == b'0')
        {
            return Err(format!("invalid {name}"));
        }
        lines.push(format!("{name} {digest}"));
    }
    for i in 1..=6 {
        let k = format!("K{i}");
        let proof = &result["evidence"][&k];
        if result["checks"][&k] != true
            || !(proof.as_array().is_some_and(|a| !a.is_empty())
                || proof.as_object().is_some_and(|o| !o.is_empty()))
        {
            return Err(format!("incomplete {k}"));
        }
    }
    lines.push("K1–K6: isolated GUI controls, regression fixtures and export checks passed".into());
    Ok(lines)
}

pub fn exercise() -> Result<Vec<String>, String> {
    let script = "checks/gui_lab.cjs";
    let bytes = std::fs::read(script).map_err(|_| "run from the trusted project root")?;
    if bytes != DRIVER {
        return Err("rebuild after reviewing changes to the GUI driver".into());
    }
    let scope = Scope {
        project: 1,
        object: 1,
        baseline: 1,
        environment: Sha256::digest(b"offline-synthetic").into(),
        plan: Sha256::digest(DRIVER).into(),
    };
    let grant = Grant {
        scope,
        rule: 1,
        requested: Mode::Diagnose,
        expires: 2,
        read: true,
        isolated: true,
        patch: false,
        merge: None,
    };
    let authority = Authority::new(vec![grant]);
    if !authority.allows(scope, 1, 1, Action::Reproduce)
        || authority.allows(scope, 1, 1, Action::Patch)
    {
        return Err("unexpected diagnostic permissions".into());
    }
    let output = Command::new("node")
        .arg(script)
        .env_remove("NODE_OPTIONS")
        .env("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", "1")
        .output()
        .map_err(|_| "Node is required")?;
    if !output.status.success() {
        let fault = serde_json::from_slice::<Value>(&output.stderr).ok();
        let stage = fault
            .as_ref()
            .and_then(|x| x["stage"].as_str())
            .filter(|s| matches!(*s, "K1" | "K2" | "K3" | "K4" | "K5" | "K6"))
            .unwrap_or("setup");
        return Err(format!(
            "GUI {stage} failed, check Node, Playwright and a sandboxed local browser"
        ));
    }
    let report = serde_json::from_slice(&output.stdout).map_err(|_| "invalid GUI evidence")?;
    verify(&report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn missing_evidence_and_unisolated_reports_are_rejected() {
        let mut v = serde_json::json!({"schema":"workflow-gui-lab-v1","environment":{"offline":true},"checks":{},"evidence":{}});
        for n in ["baseline_digest", "environment_digest", "test_plan_digest"] {
            v[n] = "a".repeat(64).into();
        }
        for i in 1..=6 {
            let k = format!("K{i}");
            v["checks"][&k] = true.into();
            v["evidence"][&k] = serde_json::json!([1]);
        }
        assert!(verify(&v).is_ok());
        v["environment"]["offline"] = false.into();
        assert!(verify(&v).is_err());
        v["environment"]["offline"] = true.into();
        v["evidence"]["K4"] = serde_json::json!([]);
        assert!(verify(&v).is_err());
    }
}
