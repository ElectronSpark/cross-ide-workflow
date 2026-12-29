//! Pinned observations can account for individual receipts. Only an explicit,
//! independent implementation contract may propose a fresh R1 registration.
//! No parent mutation, evidence transfer, grant or model call occurs here.
use super::sha;
use serde_json::{Value, json};
use std::{fs, io::Read, path::Path};

fn rows(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn unique<'a>(list: &'a Value, field: &str, id: u64) -> Option<&'a Value> {
    let mut matches = rows(list).iter().filter(|x| x[field] == id);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn bound(j: &Value, rule: &Value) -> bool {
    let (Some(title), Some(detail)) = (j["title"].as_str(), j["detail"].as_str()) else {
        return false;
    };
    rule["fingerprint"] == sha(format!("{title}\n{detail}"))
}

// Resolve one bounded repository file. In particular, a relative path cannot
// select a drive, alternate stream, parent directory or a junction.
fn file_hash(root: &Path, name: &str) -> Option<String> {
    const MAX: u64 = 2 * 1024 * 1024;
    if !root.is_absolute()
        || !["docs/", "checks/", "crates/"]
            .iter()
            .any(|p| name.starts_with(p))
        || !matches!(
            name.rsplit_once('.')?.1,
            "md" | "rs" | "py" | "cjs" | "html" | "js" | "toml"
        )
    {
        return None;
    }
    let base = root.canonicalize().ok()?;
    let mut path = base.clone();
    for segment in name.split('/') {
        if segment.is_empty()
            || segment.starts_with('.')
            || segment.ends_with('.')
            || !segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        {
            return None;
        }
        path.push(segment);
        let meta = fs::symlink_metadata(&path).ok()?;
        #[cfg(windows)]
        if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
            return None;
        }
        if meta.is_symlink() || !(meta.is_dir() || meta.is_file()) {
            return None;
        }
    }
    if !path.canonicalize().ok()?.starts_with(base) {
        return None;
    }
    let f = fs::File::open(path).ok()?;
    let meta = f.metadata().ok()?;
    if !meta.is_file() || !(1..=MAX).contains(&meta.len()) {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(MAX + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() as u64 == meta.len()).then(|| sha(bytes))
}

fn accepted(s: &Value, e: &Value, id: u64) -> bool {
    let Some(j) = unique(&s["items"], "id", id) else {
        return false;
    };
    if id == 0 || j["state"] != "done" || j["plan"]["cancelled"] != false || !bound(j, e) {
        return false;
    }
    let historical = e.get("operation").is_some();
    if historical {
        if e.get("run").is_some()
            || e["event"] != "receipt"
            || !matches!(e["phase"].as_str(), Some("work" | "check" | "review"))
            || !matches!(
                e["next_state"].as_str(),
                Some("returned" | "queued" | "acceptance" | "blocked")
            )
        {
            return false;
        }
    } else if ["phase", "event", "next_state"]
        .iter()
        .any(|k| e.get(k).is_some())
    {
        return false;
    } else if e.get("run").is_none() {
        return true;
    }
    let Some(run) = e[if historical { "operation" } else { "run" }]
        .as_u64()
        .filter(|n| *n > 0)
    else {
        return false;
    };
    let audit = &s["team"]["command_center"]["audit"];
    let mut receipts = rows(&audit["operations"])
        .iter()
        .filter(|x| x["run"] == run && x["event"] == "receipt");
    audit["ok"] == true
        && (historical || j["run"] == run)
        && receipts.next().is_some_and(|op| {
            let f = &op["facts"];
            op["job"] == id
                && op["group"] == j["group"]
                && (if historical {
                    op["phase"] == e["phase"] && f["next_state"] == e["next_state"]
                } else {
                    op["phase"] == "review" && f["next_state"] == "acceptance"
                })
                && f["valid"] == true
                && f["transport_ok"] == true
                && f["result_sha256"]
                    .as_str()
                    .is_some_and(|h| h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()))
        })
        && receipts.next().is_none()
}

fn evidence(s: &Value, p: &Value, rule: &Value) -> Vec<Value> {
    rows(&rule["evidence"])
        .iter()
        .map(|e| {
            let (kind, matched) = match (e.get("job"), e.get("file")) {
                (Some(job), None) => {
                    let kind = if e.get("operation").is_some() {
                        "operation_receipt"
                    } else if e.get("run").is_some() {
                        "review_receipt"
                    } else {
                        "accepted_job"
                    };
                    (kind, job.as_u64().is_some_and(|id| accepted(s, e, id)))
                }
                (None, Some(name))
                    if ["run", "operation", "phase", "event", "next_state"]
                        .iter()
                        .all(|k| e.get(k).is_none())
                        && p["root"] == s["root"] =>
                {
                    let hash = s["root"]
                        .as_str()
                        .zip(name.as_str())
                        .and_then(|(root, name)| file_hash(Path::new(root), name));
                    ("file_digest", hash.is_some_and(|h| e["sha256"] == h))
                }
                _ => ("invalid", false),
            };
            let verified = matched && matches!(e["scope"].as_str(), Some("isolated" | "real"));
            json!({"type":kind,"scope":e["scope"],"actual_mode":s["mode"],"job":e["job"],"run":e["run"],
            "file":e["file"],"operation":e["operation"],"phase":e["phase"],"event":e["event"],
            "next_state":e["next_state"],"verified":verified})
        })
        .collect()
}

fn available(s: &Value, p: &Value, id: u64, j: &Value) -> bool {
    let Some(mapping) = unique(&s["team"]["sprint"]["mapping"], "job", id) else {
        return false;
    };
    let rc = &s["team"]["resource_center"];
    let center = &s["team"]["command_center"];
    let Some(q) = unique(&rc["queue"], "job", id) else {
        return false;
    };
    id != 0
        && s["team"]["sprint"]["rows"]
            .as_array()
            .is_some_and(|sprints| {
                sprints.iter().all(|row| {
                    row["state"] != "draft"
                        || row["jobs"]
                            .as_array()
                            .is_some_and(|jobs| !jobs.contains(&json!(id)))
                })
            })
        && center["answers"]
            .as_array()
            .is_some_and(|answers| answers.iter().all(|a| a["group"] != id && a["job"] != id))
        && center["permits"].as_array().is_some_and(|permits| {
            permits
                .iter()
                .all(|p| !rows(&p["groups"]).contains(&json!(id)))
        })
        && center["audit"]["operations"]
            .as_array()
            .is_some_and(|ops| ops.iter().all(|o| o["job"] != id && o["group"] != id))
        && center["turns"].is_array()
        && j["group"] == id
        && rows(&s["items"])
            .iter()
            .filter(|x| x["group"] == id)
            .count()
            == 1
        && j["state"] == "queued"
        && j["phase"] == "work"
        && j["attempt"] == 0
        && j["run"] == 0
        && j["task"] == 0
        && j["split"] == false
        && j["plan"]["held"] == false
        && j["plan"]["cancelled"] == false
        && j["candidate"].as_str().is_none_or(str::is_empty)
        && rows(&j["prior"]).is_empty()
        && j["proposal"].is_null()
        && j["workflow"].is_null()
        && !rows(&p["deferred"]).contains(&json!(id))
        && !rows(&p["jobs"]).iter().any(|r| r["id"] == id)
        && !rows(&p["routine"]["verification"])
            .iter()
            .any(|r| r["id"] == id)
        && mapping.get("sprint") == Some(&Value::Null)
        && mapping["renew"] == false
        && matches!(mapping["line"].as_str(), Some("unmapped" | "backlog"))
        && q["scope_conflict"].is_null()
        && q["after"].as_array().is_some_and(Vec::is_empty)
        && rc["dependencies"]["current"]
            .as_array()
            .is_some_and(|deps| deps.iter().all(|d| d["job"] != id || d["ready"] == true))
}

pub(super) fn key(j: &Value) -> Option<&str> {
    let (key, _) = j["title"].as_str()?.strip_prefix('[')?.split_once("] ")?;
    (key.starts_with("KM-SUP-")
        && (8..=48).contains(&key.len())
        && key
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'-'))
    .then_some(key)
}

fn contract(c: &Value, id: u64, j: &Value) -> bool {
    let (Some(k), Some(t), Some(d)) = (key(c), c["title"].as_str(), c["detail"].as_str()) else {
        return false;
    };
    c["authority"] == "routine-v1"
        && c["independent"] == true
        && c["enabled"] == true
        && c["key"] == k
        && k.strip_prefix(&format!("KM-SUP-{id}-"))
            .is_some_and(|tail| !tail.is_empty())
        && t.trim() == t
        && !t.contains(['\r', '\n', '\0'])
        && t.chars().count() <= 120
        && d.trim() == d
        && !d.contains(['\r', '\0'])
        && (40..=1000).contains(&d.chars().count())
        && d.contains("验收")
        && d.match_indices(&format!("#{id}"))
            .any(|(i, m)| !d[i + m.len()..].starts_with(|x: char| x.is_ascii_digit()))
        && !d.lines().any(|l| l.trim().starts_with("- "))
        && !d.contains(j["detail"].as_str().unwrap_or_default())
}

fn same(c: &Value, j: &Value) -> bool {
    let title = j["title"].as_str().unwrap_or_default().trim();
    let suffix = c["title"]
        .as_str()
        .and_then(|t| t.split_once("] "))
        .map(|(_, s)| s.trim());
    title.contains(&format!("[{}]", c["key"].as_str().unwrap_or_default()))
        || suffix == Some(title)
        || suffix.is_some_and(|s| title.split_once("] ").is_some_and(|(_, n)| n.trim() == s))
        || c["detail"] == j["detail"]
}

fn enabled(p: &Value) -> bool {
    p["supply"]["version"] == 1
        && p["supply"]["enabled"] == true
        && p["routine"]["version"] == 1
        && p["routine"]["enabled"] == true
}

fn classify(s: &Value, p: &Value, id: u64) -> Value {
    let rules = &p["supply"]["rules"];
    let Some(r) = unique(rules, "id", id) else {
        return json!({"job":id,"state":"unmapped"});
    };
    let Some(j) = unique(&s["items"], "id", id) else {
        return json!({"job":id,"state":"missing"});
    };
    let c = &r["child"];
    let mut row = json!({"job":id,"kind":r["kind"],"gap":r["gap"],"key":c["key"],"state":"drift"});
    // Preserve historical linkage even after a source change invalidates
    // today's contract. Existing registrations never become new work.
    let valid_key = key(c).is_some();
    let mut history = rows(&s["items"]).iter().filter(|x| valid_key && same(c, x));
    let previous = history.next().map(|existing| {
        if history.next().is_none()
            && existing["title"] == c["title"]
            && existing["detail"] == c["detail"]
            && linked(s, id, existing).is_some()
        {
            row["existing"] = existing["id"].clone();
            row["existing_state"] = existing["state"].clone();
            row["existing_run"] = existing["run"].clone();
            "existing"
        } else {
            row["collision"] = existing["id"].clone();
            "conflict"
        }
    });
    if r["group"] != j["group"]
        || !bound(j, r)
        || !unique(&p["observations"], "id", id)
            .is_some_and(|o| o["auto"] != true && o["group"] == j["group"] && bound(j, o))
    {
        return row;
    }
    let proofs = evidence(s, p, r);
    let verified = !proofs.is_empty() && proofs.iter().all(|e| e["verified"] == true);
    row["evidence"] = Value::Array(proofs);
    let state = if r["gap"]
        .as_str()
        .is_none_or(|g| g.trim().is_empty() || g.chars().count() > 300)
    {
        "missing_gap"
    } else if !verified {
        "missing_evidence"
    } else if r["kind"] == "evidence" {
        "references_matched"
    } else if r["kind"] != "implementation"
        || !enabled(p)
        || !contract(c, id, j)
        || !rows(&r["evidence"]).iter().any(|e| {
            e["file"].as_str().is_some_and(|f| {
                (f.starts_with("checks/") || f.starts_with("crates/"))
                    && c["detail"].as_str().is_some_and(|d| d.contains(f))
            })
        })
    {
        "no_contract"
    } else if r.get("protected").is_some_and(|v| v != false) || !available(s, p, id, j) {
        "parent_wait"
    } else if (previous.is_none()
        && rows(&s["team"]["command_center"]["turns"])
            .iter()
            .any(|t| t["kind"] == "task" && t["text"] == c["detail"]))
        || rows(rules).iter().any(|other| {
            other["id"] != id && (other["child"]["key"] == c["key"] || same(c, &other["child"]))
        })
    {
        "conflict"
    } else {
        previous.unwrap_or("ready")
    };
    row["state"] = json!(state);
    row
}

// Only the task event carries the parent identity. The title is bound to
// the immutable child, and independently checked against the client receipt.
pub(super) fn linked(s: &Value, parent: u64, j: &Value) -> Option<u64> {
    let id = j["id"].as_u64()?;
    if parent == 0
        || parent >= id
        || j["origin"] != format!("Web · 目标 {id}")
        || j["group"] != id
        || j["split"] != false
        || !key(j)?.starts_with(&format!("KM-SUP-{parent}-"))
        || unique(&s["items"], "id", id)? != j
        || unique(&s["items"], "id", parent)?["group"] != parent
    {
        return None;
    }
    let history = &s["team"]["command_center"]["turns"];
    let mut turns = rows(history)
        .iter()
        .filter(|t| t["linked"] == id || (t["kind"] == "task" && t["text"] == j["detail"]));
    let turn = turns.next()?;
    let turn_id = turn["id"].as_u64().filter(|id| *id > 0)?;
    if turns.next().is_some()
        || unique(history, "id", turn_id)? != turn
        || turn["kind"] != "task"
        || turn["job"] != parent
        || turn["linked"] != id
        || turn["text"] != j["detail"]
        || turn.get("source_note").is_some()
    {
        return None;
    }
    // converse stores the pre-write office revision; Office::put advances it.
    let expected = turn["office_version"].as_u64()?;
    (expected < s["revision"].as_u64()?).then_some(expected)
}

// The caller separately requires its durable registration receipt. Text alone
// cannot make a reserved title eligible, including after policy withdrawal.
pub(super) fn allows(s: &Value, p: &Value, j: &Value) -> bool {
    if !j["title"]
        .as_str()
        .is_some_and(|t| t.trim_start().starts_with("[KM-SUP-"))
    {
        return true;
    }
    let (Some(k), Some(id)) = (key(j), j["id"].as_u64()) else {
        return false;
    };
    if j["group"] != id
        || j["split"] != false
        || j["plan"]["held"] != false
        || j["plan"]["cancelled"] != false
    {
        return false;
    }
    rows(&p["supply"]["rules"]).iter().any(|r| {
        r["child"]["key"] == k
            && r["id"].as_u64().is_some_and(|parent| {
                let row = classify(s, p, parent);
                row["state"] == "existing"
                    && row["existing"] == id
                    && linked(s, parent, j).is_some()
                    && j["title"] == r["child"]["title"]
                    && j["detail"] == r["child"]["detail"]
            })
    })
}

pub(super) fn inspect(s: &Value, p: &Value, dir: &Path, coverage: &Value) -> Result<Value, String> {
    if p.get("supply").is_none() {
        return Ok(json!({"enabled":false,"rows":[],"ready":0,"counts":{}}));
    }
    if coverage["revision"] != s["revision"] || !s["revision"].is_u64() {
        return Err("stale supply inventory".into());
    }
    let mut report: Vec<_> = coverage["open"]
        .as_array()
        .ok_or("missing inventory")?
        .iter()
        .filter(|r| r["scope"] == "awaiting_evidence")
        .filter_map(|r| r["job"].as_u64())
        .map(|id| classify(s, p, id))
        .collect();
    let mut counts = std::collections::BTreeMap::new();
    for row in &mut report {
        if row["state"] == "ready"
            && let Some(key) = row["key"].as_str()
            && super::client::supply_rejected(s, dir, key)
        {
            row["state"] = json!("registration_rejected");
        }
        let class = match (row["state"].as_str(), row["existing_state"].as_str()) {
            (Some("registration_rejected"), _) => "登记版本冲突，等待新决定",
            (Some("conflict"), _) => "历史或规则冲突",
            (_, Some("done")) => "独立子单已签收，原单仍待核验",
            (_, Some("acceptance")) => "独立子单待签收",
            (_, Some(_)) => "已有登记，按原号核对",
            (Some("references_matched"), _) => "参考凭据匹配，原单仍待核验",
            (Some("ready"), _) => "待独立登记",
            (Some("missing_evidence"), _) => "待补证",
            (Some("parent_wait"), _) => "原单受限",
            _ => "待核对分类或契约",
        };
        row["classification"] = json!(class);
        *counts.entry(class).or_insert(0usize) += 1;
    }
    let ready = report.iter().filter(|r| r["state"] == "ready").count();
    Ok(json!({"enabled":enabled(p),"rows":report,"ready":ready,"counts":counts}))
}

pub(super) fn next(
    s: &Value,
    p: &Value,
    dir: &Path,
    coverage: &Value,
) -> Result<Option<Value>, String> {
    if !enabled(p) || s["paused"] != false || s["team"]["command_center"]["audit"]["ok"] != true {
        return Ok(None);
    }
    let report = inspect(s, p, dir, coverage)?;
    for row in rows(&report["rows"]) {
        if row["state"] != "ready" {
            continue;
        }
        let id = row["job"].as_u64().ok_or("missing parent")?;
        let c = &unique(&p["supply"]["rules"], "id", id).ok_or("missing rule")?["child"];
        return Ok(Some(
            json!({"api":"team","area":"command_center","parent":id,"key":c["key"],"revision":s["revision"],
            "body":{"op":"task","job":id,"title":c["title"],"text":c["detail"]}}),
        ));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn fixture() -> (TempDir, Value, Value, Value) {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join("checks")).unwrap();
        fs::write(dir.path().join("checks/t.py"), "fixture").unwrap();
        let s = json!({"revision":3,"root":dir.path(),"paused":false,"items":[
            {"id":1,"group":1,"state":"queued","phase":"work","title":"parent","detail":"confidential",
            "attempt":0,"run":0,"task":0,"split":false,"plan":{"held":false,"cancelled":false}},
            {"id":2,"group":2,"state":"done","run":7,"title":"prior","detail":"accepted","plan":{"cancelled":false}}],
            "team":{"command_center":{"turns":[],"answers":[],"permits":[],"audit":{"ok":true,"operations":[
                {"run":5,"event":"receipt","phase":"review","job":2,"group":2,
                "facts":{"valid":true,"transport_ok":true,"next_state":"returned","result_sha256":sha("result")}},
                {"run":7,"event":"receipt","phase":"review","job":2,"group":2,
                "facts":{"valid":true,"transport_ok":true,"next_state":"acceptance","result_sha256":sha("fixed")}}
            ]}},"sprint":{"rows":[],"mapping":[{"job":1,"line":"backlog","renew":false,"sprint":null}]},
            "resource_center":{"queue":[{"job":1,"after":[]}],"dependencies":{"current":[]}}}});
        let p = json!({"root":dir.path(),"routine":{"version":1,"enabled":true},
        "observations":[{"id":1,"group":1,"fingerprint":sha("parent\nconfidential"),"needs":"proof"}],
        "supply":{"version":1,"enabled":true,"rules":[
            {"kind":"implementation","gap":"missing regression","id":1,"group":1,"fingerprint":sha("parent\nconfidential"),
            "evidence":[{"scope":"isolated","file":"checks/t.py","sha256":sha("fixture")},
            {"scope":"real","job":2,"fingerprint":sha("prior\naccepted"),"operation":5,"phase":"review","event":"receipt","next_state":"returned"},
            {"scope":"real","job":2,"fingerprint":sha("prior\naccepted"),"run":7}],
            "child":{"enabled":true,"independent":true,"authority":"routine-v1","key":"KM-SUP-1-REG",
            "title":"[KM-SUP-1-REG] regression",
            "detail":"关联 #1 的独立小项，在 checks/t.py 增加一条离线验证。验收要求保留旧断言，禁止外发。"}}
        ]}});
        let cov = crate::coverage::inspect(&s, &p).unwrap();
        (dir, s, p, cov)
    }

    #[test]
    fn registers_only_one_new_contract_and_rechecks_authority() {
        let (d, mut s, mut p, cov) = fixture();
        let action = next(&s, &p, d.path(), &cov).unwrap().unwrap();
        assert_eq!(action["area"], "command_center");
        assert_eq!(action["body"]["op"], "task");
        assert_eq!(action["body"]["job"], 1);
        assert_eq!(action["body"].as_object().unwrap().len(), 4);
        assert!(!action.to_string().contains("confidential"));
        let mut child = json!({"id":3,"group":3,"origin":"Web · 目标 3","split":false,
            "plan":{"held":false,"cancelled":false},"state":"queued","run":0});
        child["title"] = action["body"]["title"].clone();
        child["detail"] = action["body"]["text"].clone();
        s["items"].as_array_mut().unwrap().push(child.clone());
        assert!(!allows(&s, &p, &child));
        let turn = json!({"id":1,"kind":"task","job":1,"linked":3,"text":child["detail"],"office_version":2});
        for invalid in [json!({"id":0}), json!({"office_version":3})] {
            let mut bad = turn.clone();
            bad.as_object_mut()
                .unwrap()
                .extend(invalid.as_object().unwrap().clone());
            s["team"]["command_center"]["turns"] = json!([bad]);
            assert!(linked(&s, 1, &child).is_none());
        }
        s["team"]["command_center"]["turns"] = json!([turn,{"id":1,"kind":"note"}]);
        assert!(linked(&s, 1, &child).is_none());
        s["team"]["command_center"]["turns"] = json!([turn, turn]);
        assert!(!allows(&s, &p, &child));
        s["team"]["command_center"]["turns"] = json!([turn]);
        assert_eq!(linked(&s, 1, &child), Some(2));
        assert!(linked(&s, 2, &child).is_none());
        assert!(allows(&s, &p, &child));
        assert!(next(&s, &p, d.path(), &cov).unwrap().is_none());
        s["items"][0]["plan"]["held"] = json!(true);
        assert!(!allows(&s, &p, &child));
        s["items"][0]["plan"]["held"] = json!(false);
        p["supply"]["enabled"] = json!(false);
        assert!(!allows(&s, &p, &child));
        assert!(allows(&s, &p, &s["items"][0]));
        p["supply"]["enabled"] = json!(true);
        s["items"][2]["state"] = json!("done");
        fs::write(d.path().join("checks/t.py"), "merged").unwrap();
        let row = &inspect(&s, &p, d.path(), &cov).unwrap()["rows"][0];
        assert_eq!(row["state"], "missing_evidence");
        assert_eq!(row["existing"], 3);
        assert_eq!(row["existing_state"], "done");
        assert!(!allows(&s, &p, &child));
    }

    #[test]
    fn rejected_registration_only_pauses_the_matching_key() {
        let (d, mut s, mut p, _) = fixture();
        let mut second = s["items"][0].clone();
        second["id"] = json!(3);
        second["group"] = json!(3);
        s["items"].as_array_mut().unwrap().push(second);
        s["team"]["sprint"]["mapping"]
            .as_array_mut()
            .unwrap()
            .push(json!({"job":3,"line":"unmapped","renew":false,"sprint":null}));
        s["team"]["resource_center"]["queue"]
            .as_array_mut()
            .unwrap()
            .push(json!({"job":3,"after":[]}));
        let mut other = p["supply"]["rules"][0].clone();
        other["id"] = json!(3);
        other["group"] = json!(3);
        other["child"]["key"] = json!("KM-SUP-3-OTHER");
        other["child"]["title"] = json!("[KM-SUP-3-OTHER] another");
        other["child"]["detail"] =
            json!("关联 #3，在 checks/t.py 补一项离线测试。验收核对第二个独立场景，禁止外发。");
        p["supply"]["rules"].as_array_mut().unwrap().push(other);
        p["observations"].as_array_mut().unwrap().push(
            json!({"id":3,"group":3,"fingerprint":sha("parent\nconfidential"),"needs":"proof"}),
        );
        let cov = crate::coverage::inspect(&s, &p).unwrap();
        assert_eq!(inspect(&s, &p, d.path(), &cov).unwrap()["ready"], 2);
        let request = crate::client::supply_request(&s, "KM-SUP-1-REG");
        fs::write(d.path().join(format!("rejected-supply-{request}.json")), []).unwrap();
        let report = inspect(&s, &p, d.path(), &cov).unwrap();
        assert_eq!(report["rows"][0]["state"], "registration_rejected");
        assert_eq!(report["ready"], 1);
        assert_eq!(next(&s, &p, d.path(), &cov).unwrap().unwrap()["parent"], 3);
    }

    #[test]
    fn policy_and_parent_changes_hold_only_the_affected_contract() {
        let (d, s, p, cov) = fixture();
        for (ptr, v) in [
            ("/items/0/task", json!(9)),
            ("/items/0/plan/cancelled", json!(true)),
            ("/items/0/detail", json!("new")),
            ("/items/0/group", json!(2)),
            ("/team/sprint/mapping/0/line", json!("member")),
            ("/team/sprint/rows", json!([{"state":"draft","jobs":[1]}])),
            ("/team/command_center/answers", json!([{"group":1}])),
            ("/team/command_center/permits", json!([{"groups":[1]}])),
            ("/team/command_center/audit/operations", json!([{"job":1}])),
            ("/team/resource_center/queue/0/after", json!([9])),
            (
                "/team/resource_center/dependencies/current",
                json!([{"job":1,"ready":false}]),
            ),
            ("/items/1/state", json!("acceptance")),
            ("/items/1/run", json!(9)),
            ("/team/command_center/audit/operations/0/job", json!(3)),
            (
                "/team/command_center/audit/operations/0/facts/next_state",
                json!("acceptance"),
            ),
            (
                "/team/command_center/audit/operations/1/facts/valid",
                json!(false),
            ),
        ] {
            let mut copy = s.clone();
            *copy.pointer_mut(ptr).unwrap() = v;
            assert!(next(&copy, &p, d.path(), &cov).unwrap().is_none(), "{ptr}");
        }
        for (field, v) in [
            ("kind", json!("evidence")),
            ("protected", json!(true)),
            ("gap", json!(" ")),
            ("fingerprint", json!("bad")),
            ("evidence", json!([])),
            ("child", Value::Null),
        ] {
            let mut copy = p.clone();
            copy["supply"]["rules"][0][field] = v;
            assert!(
                next(&s, &copy, d.path(), &cov).unwrap().is_none(),
                "{field}"
            );
        }
        let mut copy = p.clone();
        copy["supply"]["rules"][0]["child"]["detail"] = json!(
            "关联 #1，验收时检查不相关的文档完整性，保留旧契约且不改业务。这里只用于验证文件锚点。"
        );
        assert!(next(&s, &copy, d.path(), &cov).unwrap().is_none());
        let mut copy = p.clone();
        copy["observations"][0]["auto"] = json!(true);
        assert!(next(&s, &copy, d.path(), &cov).unwrap().is_none());
        copy["supply"] = Value::Null;
        assert!(next(&s, &copy, d.path(), &cov).unwrap().is_none());
    }

    #[test]
    fn all_history_blocks_collisions_even_if_closed_or_abandoned() {
        let (d, s, p, cov) = fixture();
        let c = &p["supply"]["rules"][0]["child"];
        for h in [
            json!({"title":"[KM-SUP-1-REG] other","state":"done"}),
            json!({"title":"regression","state":"returned"}),
            json!({"title":"elsewhere","detail":c["detail"],"plan":{"cancelled":true}}),
        ] {
            let mut copy = s.clone();
            copy["items"].as_array_mut().unwrap().push(h);
            assert!(next(&copy, &p, d.path(), &cov).unwrap().is_none());
        }
    }

    #[test]
    fn reference_types_never_close_or_grant_and_paths_are_bounded() {
        let (d, s, mut p, cov) = fixture();
        p["supply"]["rules"][0]["kind"] = json!("evidence");
        let info = inspect(&s, &p, d.path(), &cov).unwrap();
        assert_eq!(info["ready"], 0);
        let row = &info["rows"][0];
        assert_eq!(row["state"], "references_matched");
        assert_eq!(row["evidence"][0]["type"], "file_digest");
        assert_eq!(row["evidence"][1]["type"], "operation_receipt");
        assert_eq!(row["evidence"][2]["type"], "review_receipt");
        for path in [
            "checks/../checks/t.py",
            "checks//t.py",
            "checks/t.py:secret.py",
            "checks\\t.py",
            "checks/.hidden/t.py",
            "/checks/t.py",
        ] {
            assert!(file_hash(d.path(), path).is_none())
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("t.py", d.path().join("checks/link.py")).unwrap();
            assert!(file_hash(d.path(), "checks/link.py").is_none())
        }
    }
}
