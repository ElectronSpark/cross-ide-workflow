//! Reconcile a synthetic drill report, without opening any runtime or driver.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Drill {
    format: u32,
    build: String,
    threshold: String,
    host_sha256: String,
    recover_sha256: String,
    fixture_sha256: String,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    level: u8,
    case: String,
    before: u64,
    recovered: Option<u64>,
    verified_ms: u64,
    start_ms: u64,
    readable_ms: Option<u64>,
    single_writer_ms: Option<u64>,
    progress_ms: Option<u64>,
    observed_ms: u64,
    refusals: Vec<String>,
    evidence: Value,
    rpo_ms: Option<u64>,
    rto_ms: Option<u64>,
    waited_ms: u64,
    outcome: String,
    lost: Option<Vec<u64>>,
    loss_commits: Option<u64>,
    unknown: Vec<u64>,
}
const EXPECTED: [(u8, &str, &str); 8] = [
    (1, "before_launch", "original_launch"),
    (1, "effect_before_receipt", "second_settlement"),
    (2, "workspace_damage", "missing_worktree"),
    (3, "before_commit", "conflicting_request"),
    (3, "after_commit", "conflicting_request"),
    (4, "ledger_gap", "missing_middle"),
    (5, "former_host_returns", "original_lock"),
    (5, "both_damaged", "both_damaged"),
];

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn reconcile(input: Drill) -> R<Value> {
    ensure(
        input.format == 1
            && input.build == BUILD
            && input.threshold == "PEND-OPS"
            && input.cases.len() == EXPECTED.len(),
    )?;
    for d in [
        &input.host_sha256,
        &input.recover_sha256,
        &input.fixture_sha256,
    ] {
        ensure(digest(d))?;
    }
    let mut out = Vec::new();
    for (level, name, check) in EXPECTED {
        let case = input
            .cases
            .iter()
            .find(|c| c.level == level && c.case == name)
            .ok_or("case")?;
        let ms = recovery_delays(
            case.start_ms,
            case.readable_ms,
            case.single_writer_ms,
            case.progress_ms,
        );
        ensure(
            case.start_ms >= case.verified_ms
                && case.observed_ms.checked_sub(case.start_ms) == Some(case.waited_ms)
                && case.rpo_ms.is_none()
                && case.before > 0
                && case.rto_ms == ms[2]
                && case.refusals.iter().any(|r| r == check)
                && case.evidence["tip_sha256"].as_str().is_some_and(digest)
                && case.evidence["transfer"] != true,
        )?;
        let blocked = name == "both_damaged";
        if blocked {
            ensure(
                case.outcome == "blocked"
                    && case.recovered.is_none()
                    && case.loss_commits.is_none()
                    && case.unknown == [1, case.before]
                    && case.lost.is_none()
                    && case.progress_ms.is_none()
                    && case.readable_ms.is_none()
                    && case.single_writer_ms.is_none()
                    && case.evidence["replacement_created"] == false
                    && case.evidence["started"] == false,
            )?;
        } else {
            ensure(
                case.outcome == "resumed"
                    && case.recovered == Some(case.before)
                    && case.loss_commits == Some(0)
                    && case.lost.as_deref() == Some(&[])
                    && case.unknown.is_empty()
                    && ms[2].is_some_and(|v| v <= case.waited_ms)
                    && case.evidence["stage"] == "acceptance"
                    && case.evidence["job"].as_u64().is_some_and(|i| i > 0)
                    && case.evidence["final_head"]
                        .as_u64()
                        .is_some_and(|h| h > case.before)
                    && case.refusals.iter().any(|r| r == "second_writer"),
            )?;
        }
        out.push(json!({"level":level,"case":name,"watermark":case.before,"recovered":case.recovered,
           "lost":case.loss_commits,"elapsed_ms":ms,"observed_ms":case.waited_ms,"outcome":case.outcome}));
    }
    Ok(
        json!({"covered":true,"transfer":false,"threshold":"PEND-OPS","rpo_ms":null,"cases":out,
        "host_sha256":input.host_sha256,"recover_sha256":input.recover_sha256,"fixture_sha256":input.fixture_sha256}),
    )
}

pub(super) fn review(path: &Path) -> R<Value> {
    parents(path)?;
    let raw = codex::read_regular(path, 1024 * 1024).ok_or("report")?;
    let mut result = reconcile(serde_json::from_slice(&raw).map_err(|_| "report")?)?;
    result["report_sha256"] = json!(format!("{:x}", Sha256::digest(raw)));
    Ok(result)
}

fn recovery_delays(
    start: u64,
    read: Option<u64>,
    writable: Option<u64>,
    progressed: Option<u64>,
) -> [Option<u64>; 3] {
    let mut previous = Some(start);
    [read, writable, progressed].map(|current| {
        previous = previous.and_then(|prev| current.filter(|&time| time >= prev));
        previous.and_then(|time| time.checked_sub(start))
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ordered_delays_only() {
        for (a, b, c, out) in [
            (Some(10), Some(10), Some(11), [Some(0), Some(0), Some(1)]),
            (None, Some(10), Some(12), [None, None, None]),
            (Some(9), Some(10), Some(12), [None, None, None]),
            (Some(12), Some(11), Some(13), [Some(2), None, None]),
            (Some(12), None, Some(13), [Some(2), None, None]),
            (Some(12), Some(13), None, [Some(2), Some(3), None]),
            (
                Some(12),
                Some(13),
                Some(u64::MAX),
                [Some(2), Some(3), Some(u64::MAX - 10)],
            ),
        ] {
            assert_eq!(recovery_delays(10, a, b, c), out);
        }
    }
}
