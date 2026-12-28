//! Offline recovery. The inventory is a separately retained trust anchor, never
//! generated from an untrusted vault at inspection time. No configuration is exported.
use super::*;
use std::collections::{BTreeMap, BTreeSet};
use workflow_store::recovery::verify_chain;
mod drill;

pub fn coverage(
    required: bool,
    trusted: Option<u64>,
    verified: Option<u64>,
    intact: bool,
    readable: bool,
) -> &'static str {
    if !required {
        return "excluded";
    }
    if !intact {
        return "invalid";
    }
    if !readable {
        return "unavailable";
    }

    match (trusted, verified) {
        (Some(t), Some(v)) => match v.cmp(&t) {
            std::cmp::Ordering::Less => "behind",
            std::cmp::Ordering::Greater => "ahead",
            std::cmp::Ordering::Equal => "covered",
        },
        _ => "unknown",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Inventory {
    format: u32,
    build: String,
    head: Head,
    assets: Vec<Asset>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Asset {
    kind: String,
    file: String,
    bytes: u64,
    sha256: String,
    #[serde(default)]
    run: Option<u64>,
}

const CORE: [&str; 7] = [
    "ledger",
    "config",
    "program",
    "baseline",
    "lock",
    "worktree",
    "dependencies",
];
const ORIGINAL: [&str; 3] = ["input", "started", "result"];

fn ensure(value: bool) -> R<()> {
    value
        .then_some(())
        .ok_or_else(|| "invalid recovery set".into())
}

fn parents(path: &Path) -> R<()> {
    ensure(
        path.is_absolute()
            && !path
                .components()
                .any(|x| matches!(x, std::path::Component::ParentDir)),
    )?;
    for parent in path.ancestors().skip(1) {
        regular_root(parent)?;
    }
    Ok(())
}

fn verify_names(inv: &Inventory) -> R<()> {
    let mut names = BTreeSet::new();
    let mut ids = BTreeSet::new();
    ensure(inv.format == 1 && inv.build == BUILD && inv.head.revision > 0)?;
    for asset in &inv.assets {
        let name = &asset.file;
        let kind = asset.kind.as_str();
        ensure(
            !name.is_empty()
                && !name.starts_with('.')
                && !name.ends_with('.')
                && name.len() <= 128
                && name
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
                && names.insert(name.to_ascii_lowercase())
                && asset.bytes > 0
                && asset.sha256.len() == 64
                && asset
                    .sha256
                    .bytes()
                    .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        )?;
        match asset.run {
            None if kind == "increment" => (),
            None => ensure(CORE.contains(&kind) && ids.insert((kind, None)))?,
            Some(id) => ensure(id > 0 && ORIGINAL.contains(&kind) && ids.insert((kind, Some(id))))?,
        }
    }
    Ok(())
}

fn read_asset(vault: &Path, asset: &Asset) -> R<Vec<u8>> {
    let limit = match asset.kind.as_str() {
        "ledger" | "increment" => 2_147_483_648,
        "started" => 32,
        "config" | "input" | "result" => 1_048_576,
        _ => 536_870_912,
    };
    ensure(asset.bytes <= limit)?;
    let bytes = codex::read_regular(&vault.join(&asset.file), asset.bytes).ok_or("unavailable")?;
    ensure(
        bytes.len() as u64 == asset.bytes
            && format!("{:x}", Sha256::digest(&bytes)) == asset.sha256,
    )?;
    Ok(bytes)
}

fn handoff_blocker(
    fenced: bool,
    anchored: bool,
    pending: bool,
    compatible: bool,
    reconciled: bool,
) -> Option<&'static str> {
    if !fenced {
        return Some("writer");
    }
    if !anchored {
        return Some("head");
    }
    if pending {
        return Some("pending");
    }
    if !compatible {
        return Some("version");
    }
    if !reconciled {
        return Some("receipts");
    }
    None
}

fn report(inv: &Inventory, vault: &Path, action: Action<'_>) -> R<Value> {
    verify_names(inv)?;
    let mut files = BTreeMap::new();
    let mut segments = Vec::new();
    let mut rows = Vec::new();
    let mut missing = false;
    for a in &inv.assets {
        let kind = a.kind.as_str();
        let result = read_asset(vault, a);
        let status = coverage(
            true,
            Some(inv.head.revision),
            Some(inv.head.revision),
            !matches!(result.as_ref(),Err(e) if e!="unavailable"),
            result.is_ok(),
        );
        rows.push(json!({"kind":kind,"run":a.run,"status":status,"bytes":a.bytes,
          "class":match kind {"ledger"|"increment"=>"protected","config"|"input"|"started"|"result"=>"reference",_=>"retained"}}));
        let Ok(bytes) = result else {
            missing = true;
            continue;
        };
        match kind {
            "ledger" | "increment" => {
                ensure(segments.is_empty() == (kind == "ledger"))?;
                segments.push(bytes);
            }
            _ => {
                files.insert((kind, a.run), bytes);
            }
        }
    }
    for kind in CORE {
        if !inv.assets.iter().any(|a| a.kind == kind) {
            rows.push(json!({"kind":kind,"status":"unavailable"}));
            missing = true;
        }
    }
    for (kind, class) in [
        ("projection", "rebuild"),
        ("keys", "excluded"),
        ("session_logs", "excluded"),
    ] {
        rows.push(
            json!({"kind":kind,"class":class,"status":coverage(false,None,None,false,false)}),
        );
    }
    let mut summary = json!({"format":1,"build":BUILD,"head":inv.head.revision,"covered":false,
       "assets":rows,"transfer":false,"threshold":"PEND-OPS","authority":"none"});
    if missing {
        summary["blocker"] = json!("asset");
        return Ok(summary);
    }
    let db = verify_chain(
        PROJECT,
        inv.head,
        &segments.iter().map(Vec::as_slice).collect::<Vec<_>>(),
    )
    .map_err(|_| "chain")?;
    drop(segments);
    let cfg = &files[&("config", None)];
    let binding = Sha256::digest(cfg).to_vec();
    let config: Config = serde_json::from_slice(cfg).map_err(|_| "config")?;
    ensure(
        config.format == FORMAT
            && matches!(config.mode.as_str(), "pilot" | "selfhost")
            && config.access.len() == 64
            && config.baseline.len() >= 10
            && config.codex.is_absolute()
            && files[&("baseline", None)] == config.baseline.as_bytes(),
    )?;
    let operations = db
        .transact(|tx| {
            if tx.get("office", "binding")? != Some(binding) || !command_center::order_audit_ok(tx)?
            {
                return Err(Error::InvalidData);
            }
            command_center::recovery_operations(tx)
        })
        .map_err(|_| "binding")?;
    resource_center::preflight(&db)?;
    let s = Office::snapshot(&db)?;
    let seat = engine::executor_seat(&db)?;
    let mut receipts = BTreeMap::new();
    let mut required = BTreeSet::new();
    let mut unverified = BTreeSet::new();
    let mut sealed = BTreeSet::new();
    for op in &operations {
        let run = op["run"].as_u64().ok_or("run")?;
        if op["event"] == "reserved" {
            unverified.insert(run);
        }
        if op["event"] == "sealed"
            && op["facts"]["started_sha256"] == format!("{:x}", Sha256::digest(b"sealed"))
        {
            ensure(unverified.remove(&run) && sealed.insert(run))?;
        }
        if op["event"] == "receipt" {
            ensure(unverified.remove(&run) && required.insert(run))?;
            receipts.insert(run, op);
        }
    }
    for job in &s.items {
        if job.run != 0 && !required.contains(&job.run) && !sealed.contains(&job.run) {
            unverified.insert(job.run);
        }
    }
    ensure(files.keys().all(|(_, id)| {
        id.is_none_or(|n| required.contains(&n) || unverified.contains(&n) || sealed.contains(&n))
    }))?;
    for run in &sealed {
        if files
            .get(&("started", Some(*run)))
            .is_none_or(|v| v != b"sealed")
            || files.contains_key(&("result", Some(*run)))
        {
            summary["assets"]
                .as_array_mut()
                .ok_or("assets")?
                .push(json!({"kind":"sealed","run":run,"status":"invalid"}));
            missing = true;
        }
    }
    summary["sealed"] = json!(sealed);
    for run in &required {
        for kind in ORIGINAL {
            if !files.contains_key(&(kind, Some(*run))) {
                summary["assets"]
                    .as_array_mut()
                    .ok_or("assets")?
                    .push(json!({"kind":kind,"run":run,"status":"unavailable"}));
                missing = true;
            }
        }
        if missing {
            continue;
        }
        let req: codex::Request =
            serde_json::from_slice(&files[&("input", Some(*run))]).map_err(|_| "input")?;
        let rec: codex::ResultFile =
            serde_json::from_slice(&files[&("result", Some(*run))]).map_err(|_| "result")?;
        let marker =
            std::str::from_utf8(&files[&("started", Some(*run))]).map_err(|_| "started")?;
        ensure(
            req.run == *run && rec.run == *run && marker.trim().parse::<u32>().is_ok_and(|n| n > 0),
        )?;
        let proof = receipts[run];
        // Receipt hashes were added after legacy text digests. If any member
        // of the new evidence set is present, require the entire original set.
        let facts = &proof["facts"];
        if facts.get("input_sha256").is_some()
            || facts.get("result_sha256").is_some()
            || facts.get("started_sha256").is_some()
        {
            for (kind, field) in [
                ("input", "input_sha256"),
                ("started", "started_sha256"),
                ("result", "result_sha256"),
            ] {
                ensure(
                    facts[field] == format!("{:x}", Sha256::digest(&files[&(kind, Some(*run))])),
                )?;
            }
        }
        let payload = if rec.fault.is_empty() {
            &rec.text
        } else {
            &rec.fault
        };
        ensure(proof["facts"]["digest"] == format!("{:x}", Sha256::digest(payload.as_bytes())))?;
        let source = s
            .items
            .iter()
            .find(|j| proof["job"] == j.id && proof["group"] == j.group)
            .ok_or("unknown job")?;
        if proof["phase"] == "work"
            && proof["attempt"] == source.attempt
            && !source.candidate.is_empty()
            && rec.fault.is_empty()
        {
            ensure(
                source.candidate == rec.text && source.author.eq_ignore_ascii_case(&rec.thread),
            )?;
        }
        for job in s
            .items
            .iter()
            .filter(|j| j.run == *run && rec.fault.is_empty())
        {
            if proof["phase"] == "review" && !job.review.is_empty() {
                ensure(job.review == rec.text && job.reviewer.eq_ignore_ascii_case(&rec.thread))?;
            }
            if proof["phase"] == "work" && !job.candidate.is_empty() {
                ensure(job.candidate == rec.text && job.author.eq_ignore_ascii_case(&rec.thread))?;
            }
        }
    }
    let ready = !missing && unverified.is_empty() && seat["state"] == "free" && s.issue.is_empty();
    summary["paused"] = json!(s.paused);
    summary["jobs"] = json!(s.items.len());
    summary["receipts"] = json!(required.len());
    summary["uncertain"] = json!(unverified);
    summary["seat"] = seat["state"].clone();
    summary["covered"] = json!(ready);
    summary["blocker"] = json!(if ready { "writer_unproven" } else { "receipts" });
    match action {
        Action::Inspect => {}
        Action::Compare(home) => {
            parents(home)?;
            regular_root(home)?;
            let current =
                codex::read_regular(&home.join("config.json"), 1_048_576).ok_or("config")?;
            ensure(current == *cfg)?;
            let result = SqliteLedger::inspect_stopped(
                &home.join("ledger"),
                PROJECT,
                inv.head,
                ("office", "binding", Sha256::digest(cfg).as_slice()),
            );
            match result {
                Err(e) => {
                    summary["covered"] = json!(false);
                    summary["blocker"] = json!(if e == workflow_store::Fault::Busy {
                        "writer"
                    } else {
                        "ledger"
                    });
                }
                Ok((generation, local, pending)) => {
                    summary["generation"] = json!(generation);
                    summary["current"] = json!(local.revision);
                    summary["pending_commit"] = json!(pending);
                    summary["watermark"] = json!(coverage(
                        true,
                        Some(local.revision),
                        Some(inv.head.revision),
                        true,
                        true
                    ));
                    if local.revision > inv.head.revision {
                        summary["uncovered"] = json!([inv.head.revision + 1, local.revision]);
                    }
                    let reason = handoff_blocker(
                        true,
                        local == inv.head,
                        pending,
                        inv.build == BUILD,
                        ready,
                    );
                    summary["covered"] = json!(reason.is_none());
                    summary["blocker"] = json!(reason.unwrap_or("writer_unproven"));
                    summary["lock"] = json!("inspection_only");
                }
            }
        }
        Action::Rebuild(dest) => {
            parents(dest)?;
            ensure(
                !dest.try_exists().map_err(err)?
                    && !dest
                        .parent()
                        .ok_or("parent")?
                        .canonicalize()
                        .map_err(err)?
                        .starts_with(vault.canonicalize().map_err(err)?),
            )?;
            if ready && s.paused {
                db.rebuild(dest).map_err(|_| "output")?;
                summary["rebuilt"] = json!("recovered.sqlite");
                summary["read_only"] = json!(true);
            } else {
                summary["covered"] = json!(false);
                if !s.paused {
                    summary["blocker"] = json!("pause");
                }
            }
        }
    }
    Ok(summary)
}

enum Action<'a> {
    Inspect,
    Compare(&'a Path),
    Rebuild(&'a Path),
}

pub fn main_entry(args: &[String]) -> R<Value> {
    if let [op, path] = args
        && op == "drill"
    {
        return drill::review(Path::new(path));
    }
    let [op, index, vault, rest @ ..] = args else {
        return Err("usage".into());
    };
    let action = match (op.as_str(), rest) {
        ("inspect", []) => Action::Inspect,
        ("compare", [home]) => Action::Compare(Path::new(home)),
        ("rebuild", [dest]) => Action::Rebuild(Path::new(dest)),
        _ => return Err("usage".into()),
    };
    let (index, vault) = (Path::new(index), Path::new(vault));
    parents(index)?;
    parents(vault)?;
    regular_root(vault)?;
    ensure(
        !index
            .canonicalize()
            .map_err(err)?
            .starts_with(vault.canonicalize().map_err(err)?),
    )?;
    let bytes = codex::read_regular(index, 16 * 1024 * 1024).ok_or("manifest")?;
    let inv: Inventory = serde_json::from_slice(&bytes).map_err(|_| "manifest")?;
    let mut report = report(&inv, vault, action)?;
    report["action"] = json!(op);
    report["manifest_sha256"] = json!(format!("{:x}", Sha256::digest(bytes)));
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handoff_validation_is_ordered_and_separate_from_authority() {
        for (args, expected) in [
            ((false, false, true, false, false), Some("writer")),
            ((true, false, true, false, false), Some("head")),
            ((true, true, true, false, false), Some("pending")),
            ((true, true, false, false, false), Some("version")),
            ((true, true, false, true, false), Some("receipts")),
            ((true, true, false, true, true), None),
        ] {
            let (f, a, p, c, r) = args;
            assert_eq!(handoff_blocker(f, a, p, c, r), expected);
        }
    }
    #[test]
    fn coverage_is_conservative() {
        for (required, t, v, i, r, want) in [
            (false, None, None, false, false, "excluded"),
            (true, None, None, false, false, "invalid"),
            (true, None, None, true, false, "unavailable"),
            (true, None, Some(0), true, true, "unknown"),
            (true, Some(0), None, true, true, "unknown"),
            (true, Some(u64::MAX), Some(0), true, true, "behind"),
            (true, Some(0), Some(u64::MAX), true, true, "ahead"),
            (true, Some(0), Some(0), true, true, "covered"),
        ] {
            assert_eq!(coverage(required, t, v, i, r), want);
        }
    }
}
