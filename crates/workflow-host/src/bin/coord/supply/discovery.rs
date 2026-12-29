//! Read-only findings for pinned parent requirements. The scanner never runs
//! repository code. Unknown control flow is inconclusive, not a failed test.
use super::*;

const FILE: &str = "checks/batch_git.py";
const CONTENT: &str = "-WATCH-CONTENT";
const HEARTBEAT: &str = "-WATCH-HEARTBEAT";
const SILENT: &str = "4da9be02fbdd9d5edbdfa223692c24ae084833e8becbc9387edb3034b43a8705";

pub(super) fn suffix(k: &str) -> Option<&'static str> {
    [CONTENT, HEARTBEAT]
        .into_iter()
        .find(|suffix| k.ends_with(suffix))
}
// Template 1's field reproduction covers these exact bytes. A change
// outside watch can also alter its behavior, even if the loop still matches.
const REPRODUCED: &str = "246dc107f527911af8b1f1669baddc5a4d298b292217642db78cc9642a89a303";

fn clause<'a>(text: &'a str, terms: &[&str]) -> Option<&'a str> {
    text.split(['。', '\n', '；'])
        .find(|sentence| terms.iter().all(|t| sentence.contains(t)))
}

// Recognise the cache's guard, exception classification and retry horizon
// together. Without all three, the same stat projection is insufficient to
// infer a dropped event. The witness is a counterexample to the projection,
// not a claim that the listener ran or that an external receipt is missing.
fn loop_digest(source: &str) -> Option<String> {
    let mut sections = source.split("\ndef watch(args):");
    sections.next()?;
    let body = sections.next()?.split_once("\ndef main(")?.0;
    // This version of the projection has been reproduced only for this
    // complete loop. Extra guards or resets invalidate the witness.
    sections
        .next()
        .is_none()
        .then(|| sha(body.replace("\r\n", "\n").trim()))
}

fn replay(source: &str) -> Option<Value> {
    if loop_digest(source)? != "73202ad3d3c6824999b808fe04fcfc4910be846ef6bef88e76d637e3e7a392d2" {
        return None;
    }
    let first = r#"{"id":0}"#;
    let repaired = r#"{"id":1}"#;
    let peer = r#"{"id":12}"#;
    let project = |payload: &str| (1, 2, payload.len(), 100);
    if project(first) != project(repaired)
        || project(first) == project(peer)
        || sha(first) == sha(repaired)
    {
        return None;
    }
    Some(
        json!({"method":"static_projection","event":"ValueError","retry":"infinite_wait",
        "fields":["st_dev","st_ino","st_size","st_mtime_ns"],
        "unchanged":first,"replacement":repaired,"control":peer,
        "expected_calls":["A","B","A"],"predicted_calls":["A","B"],"control_calls":["A","B","A"]}),
    )
}

fn mentions_listener(text: &str) -> bool {
    let path = text.replace('\\', "/").to_ascii_lowercase();
    let name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    path.match_indices(FILE).any(|(i, _)| {
        !path[..i].ends_with(name) && !path[i + FILE.len()..].starts_with(|c| name(c) || c == '/')
    })
}

pub(super) fn overlaps(job: &Value, marker: &str) -> bool {
    let title = job["title"].as_str().unwrap_or_default();
    let text = job["detail"].as_str().unwrap_or_default();
    key(job).is_some_and(|k| k.ends_with(marker)) || {
        let t = format!("{title}\n{text}").to_ascii_lowercase();
        if marker == HEARTBEAT {
            return t.contains("--heartbeat")
                || (["心跳", "heartbeat"].iter().any(|term| t.contains(term))
                    && (mentions_listener(&t)
                        || ["watch", "监听", "收件", "空目录", "扫描"]
                            .iter()
                            .any(|term| t.contains(term))));
        }
        [
            "同元数据",
            "等元数据",
            "同一元数据",
            "同时间戳",
            "同戳",
            "等长更正",
            "等长修正",
            "等长改写",
            "相同时间戳",
            "修改时间不变",
            "同 mtime",
            "相同元数据",
            "mtime_ns",
        ]
        .iter()
        .any(|w| t.contains(w))
            && ["清单", "永久失败", "永久阻塞", "watch", "漏件"]
                .iter()
                .any(|w| t.contains(w))
    }
}

fn bind(s: &Value, p: &Value, id: u64, j: &Value, row: &mut Value, c: Value) {
    let Some(marker) = key(&c).and_then(suffix) else {
        return;
    };
    if !contract(&c, id, j) || !c["detail"].as_str().is_some_and(|d| d.contains(FILE)) {
        return;
    }
    row["key"] = c["key"].clone();
    row["child"] = c;
    let c = &row["child"];
    let mut matches = rows(&s["items"])
        .iter()
        .filter(|x| x["id"] != id && (same(c, x) || overlaps(x, marker)));
    let prior = matches.next();
    let conflict = matches.next().is_some()
        || rows(&s["items"]).iter().any(|x| {
            x["id"] != id
                && x["state"] != "done"
                && !same(c, x)
                && !overlaps(x, marker)
                && (key(x).and_then(suffix).is_some()
                    || ["title", "detail"]
                        .iter()
                        .any(|field| x[*field].as_str().is_some_and(mentions_listener)))
        })
        || rows(&p["supply"]["rules"]).iter().any(|other| {
            let child = &other["child"];
            same(c, child) || overlaps(child, marker)
        })
        || (prior.is_none()
            && rows(&s["team"]["command_center"]["turns"])
                .iter()
                .any(|t| t["kind"] == "task" && t["text"] == c["detail"]));
    if conflict {
        row["state"] = json!("conflict");
    } else if let Some(x) = prior {
        if x["title"] == c["title"] && x["detail"] == c["detail"] && linked(s, id, x).is_some() {
            row["existing"] = x["id"].clone();
            row["existing_state"] = x["state"].clone();
            row["state"] = json!("existing");
        } else {
            row["collision"] = x["id"].clone();
            row["state"] = json!("conflict");
        }
    } else {
        row["state"] = json!("ready");
    }
}

// Operation numbers describe ordering, not causality. A receipt proves a
// stage, never the reviewer's identity, the deployment or a field drill.
fn stages(s: &Value, proofs: &Value) -> Value {
    use std::collections::{BTreeMap, BTreeSet};
    let mut chains = BTreeMap::<u64, BTreeMap<u64, &str>>::new();
    let mut files = 0usize;
    for proof in rows(proofs) {
        if proof["verified"] != true {
            continue;
        }
        if proof["type"] == "file_digest" {
            files += 1;
            continue;
        }
        if s["mode"] != "selfhost" || proof["scope"] != "real" {
            continue;
        }
        let Some(job) = proof["job"].as_u64() else {
            continue;
        };
        let track = chains.entry(job).or_default();
        if let Some(run) = proof["run"].as_u64() {
            track.insert(run, "review");
        } else if let Some(run) = proof["operation"].as_u64() {
            let kind = match (proof["phase"].as_str(), proof["next_state"].as_str()) {
                (Some("work"), Some("queued")) => "work",
                (Some("review"), Some("returned")) => "return",
                (Some("check"), Some("queued")) => "check",
                (_, Some("blocked")) => "blocked",
                _ => "other",
            };
            track.insert(run, kind);
        }
    }
    let mut links = Vec::new();
    let mut pending = BTreeSet::new();
    for (job, track) in &chains {
        let last = |name: &str| {
            track
                .iter()
                .rev()
                .find_map(|(&op, &kind)| (kind == name).then_some(op))
        };
        let review = last("review");
        let returned = last("return");
        let work = last("work");
        let repair = work.filter(|w| returned.is_some_and(|r| r < *w));
        let verified = review
            .filter(|r| work.is_some_and(|w| w < *r) && returned.is_none_or(|_| repair.is_some()));
        let following = verified.and_then(|r| {
            chains
                .iter()
                .filter(|(other, _)| *other != job)
                .flat_map(|(other, t)| {
                    t.iter().filter_map(move |(&op, &kind)| {
                        (op > r && kind == "work").then_some((op, *other))
                    })
                })
                .min()
        });
        if returned.is_some() && repair.is_none() {
            pending.insert("本规则未列同原号退回后的制作回件，回查原账");
        } else if work.is_none() {
            pending.insert("本规则未列制作回件，回查原账");
        } else if verified.is_none() {
            pending.insert("本规则未列制作后的末次独验回件，回查原账");
        } else {
            pending.insert("对照原验收条款、独立身份、实测及交付版本");
        }
        let later = following.map(|(op, id)| {
            let operations = rows(&s["team"]["command_center"]["audit"]["operations"]);
            let attempt = operations
                .iter()
                .find(|o| o["event"] == "receipt" && o["job"] == id && o["run"] == op)
                .and_then(|o| o["attempt"].as_u64());
            // A selected evidence subset may omit the first pass. Check
            // earlier same-job receipts too, and never infer a first pass
            // from ordering or from absence of a pinned return.
            let revised = chains[&id].range(..op).any(|(_, &kind)| kind == "return")
                || operations.iter().any(|o| {
                    o["job"] == id
                        && o["event"] == "receipt"
                        && o["run"].as_u64().is_some_and(|run| run < op)
                        && o["facts"]["next_state"] == "returned"
                });
            let kind = match attempt {
                Some(2..) => "revision",
                Some(1) if !revised && chains[&id].range(..op).next().is_none() => "first",
                None if revised => "revision",
                _ => "unknown",
            };
            json!({"job":id,"operation":op,"attempt":attempt,"kind":kind})
        });
        links.push(json!({"job":job,"operations":track,"returned":returned,
            "repair":repair,"review_after_work":verified,
            "later_work":later}));
    }
    if links.is_empty() {
        pending.insert("本规则未列可核对的正式阶段链，保留现场或专项核验");
    }
    json!({"file_references":files,"real_chains":links,"next":pending,
        "scope":"仅本规则已核回件。较晚制作按所列操作号排序，不能证明首次接续或因果关系。"})
}

// A successor needs the original task link and a fresh, pinned final
// review receipt. A title, a prior grant or a done flag alone cannot qualify.
fn completed_replay(s: &Value, base: &Value, id: u64) -> bool {
    let target = format!("KM-SUP-{id}{CONTENT}");
    let mut matches = rows(&s["items"])
        .iter()
        .filter(|j| key(j) == Some(target.as_str()));
    let Some(j) = matches.next() else {
        return false;
    };
    matches.next().is_none()
        && linked(s, id, j).is_some()
        && j["state"] == "done"
        && j["plan"]["cancelled"] == false
        && rows(&base["evidence"]).iter().any(|e| {
            e["verified"] == true
                && e["type"] == "review_receipt"
                && e["job"] == j["id"]
                && e["run"] == j["run"]
                && (e["scope"] == "real" || s["mode"] == "pilot")
        })
}

pub(super) fn inspect(s: &Value, p: &Value, base: &Value) -> Vec<Value> {
    let config = &p["supply"]["discovery"];
    if config["version"] != 1 || config["enabled"] != true || !enabled(p) {
        return vec![];
    }
    let Some(id) = base["job"].as_u64() else {
        return vec![];
    };
    // Keep task-event ancestry visible on drift or after a fix. History
    // alone never qualifies a child to execute under today's evidence.
    let history: Vec<_> = rows(&s["items"])
        .iter()
        .filter(|x| key(x).and_then(suffix).is_some() && linked(s, id, x).is_some())
        .map(|x| json!({"key":key(x),"job":x["id"],"state":x["state"],"run":x["run"]}))
        .collect();
    let mut row = json!({"job":id,"state":"observe","feature":"acceptance","history":history,"progress":stages(s,&base["evidence"]),
        "evidence":base["evidence"],"gap":"未发现可独立复现的本地反例，保留原单待核。"});
    if base["state"] != "references_matched"
        && !(base["state"] == "existing" && base["existing_state"] == "done")
    {
        row["state"] = json!(if base["state"] == "missing_evidence" {
            "missing_evidence"
        } else {
            "parent_wait"
        });
        row["gap"] = json!("先核对原规则、证据和已有子项。");
        return vec![row];
    }
    let (Some(j), Some(r)) = (
        unique(&s["items"], "id", id),
        unique(&p["supply"]["rules"], "id", id),
    ) else {
        return vec![row];
    };
    if r.get("protected").is_some_and(|v| v != false) || !available(s, p, id, j) {
        row["state"] = json!("parent_wait");
        row["gap"] = json!("原单受限，暂不提出开发。");
        return vec![row];
    }
    let detail = j["detail"].as_str().unwrap_or_default();
    if base["existing_state"] == "done" {
        row["state"] = json!("covered");
        row["existing"] = base["existing"].clone();
        row["gap"] = json!("已签收范围只覆盖已有子项，原单其余条款仍待核验。");
    }
    let scope = format!("{}\n{detail}", j["title"].as_str().unwrap_or_default());
    if [
        "真实接入",
        "真实事件",
        "实机",
        "正式发布",
        "真实合入",
        "真实回派",
        "现场",
        "跨工程",
        "真实开发",
        "明确延期",
        "禁止拆分",
        "禁止另建",
        "不得实施",
        "不得开发",
        "不实施",
        "仅讨论",
        "不允许实施",
        "仅供参考",
        "暂不实施",
        "禁止实施",
        "禁止派发",
    ]
    .iter()
    .any(|term| scope.contains(term))
    {
        row["state"] = json!("external");
        row["gap"] = json!("需核对真实环境或专项许可，隔离证据不能替代。");
        return vec![row];
    }
    let mut report = vec![row];
    if !detail.contains("清单") && !detail.contains("固定集成") {
        return report;
    }
    let mut files = rows(&r["evidence"])
        .iter()
        .filter(|e| e["file"] == FILE && e["scope"] == "isolated");
    let Some(e) = files.next() else { return report };
    if files.next().is_some() {
        return report;
    }
    let Some(source) = p["root"]
        .as_str()
        .and_then(|root| file_bytes(Path::new(root), FILE))
        .and_then(|bytes| String::from_utf8(bytes).ok())
    else {
        return report;
    };
    let digest = sha(&source);
    if e["sha256"] != digest {
        return report;
    }
    let proof = json!({"file":FILE,"sha256":digest,"scope":"isolated"});
    if clause(
        detail,
        &["重启", "重复投递", "环境中断", "不漏件", "不重派"],
    )
    .is_some()
        && (s["mode"] == "pilot" || (s["mode"] == "selfhost" && digest == REPRODUCED))
        && let Some(witness) = replay(&source)
    {
        let finding = json!({"job":id,"feature":"metadata_replay","state":"proposal","evidence":[proof],
        "requirement":"重启、重复投递和环境中断时不漏件、不重派","witness":witness,
        "gap":"永久失败清单原地等长更正且保留修改时间时，旧四元组仍命中无限等待，窗口内不再处理。"});
        report.push(finding);
    }
    if clause(detail, &["回执", "心跳", "环境告警"]).is_some()
        && source.contains("        for path in sorted(args.input.glob('*.json')):")
        && !source.contains("heartbeat")
    {
        report.push(
            json!({"job":id,"feature":"idle_heartbeat","state":"proposal","evidence":[proof],
            "gap":"需另核空目录扫描时的心跳来源，阻塞告警与最近回执均不能证明监听器在线。"}),
        );
    }
    for finding in report.iter_mut().skip(1) {
        finding["authorized"] = json!(false);
        let (feature, template) = match finding["feature"].as_str() {
            Some("metadata_replay") => ("metadata_replay", 1),
            Some("idle_heartbeat")
                if (s["mode"] == "pilot" || (s["mode"] == "selfhost" && digest == SILENT))
                    && loop_digest(&source).as_deref()
                        == Some(
                            "ad709e2cd273dc58fa7755d93812d7a5d5fe58e44df1c6f2c79e9d0b3ea3768c",
                        )
                    && completed_replay(s, base, id) =>
            {
                finding["witness"] = json!({"method":"static_projection","seconds":4,"empty_scans":4,"predicted_stdout":"","expected_heartbeat_scans":[1]});
                finding["gap"] =
                    json!("空目录扫描没有在线信号，仅为 watch 增加默认关闭的 --heartbeat。");
                ("idle_heartbeat", 2)
            }
            _ => continue,
        };
        let Some(mut child) = context::child(id, feature, FILE, &digest, &source) else {
            continue;
        };
        let mut grant = json!({"job":id,"feature":feature,"fingerprint":r["fingerprint"],
                "sha256":digest,"template":template});
        let supplied = unique(&config["grants"], "job", id);
        if template == 2 && supplied != Some(&grant) {
            grant["template"] = json!(3);
            let Some(v3) = context::preview_v3(&child) else {
                continue;
            };
            grant["slots_sha256"] = json!(sha(&v3));
            // A withdrawn or malformed grant cannot change a recorded
            // original into a different proposal. An explicit v2 grant still
            // reaches bind with v2 text and conflicts with an existing v3.
            if supplied == Some(&grant)
                || rows(&s["items"]).iter().any(|x| {
                    x["title"] == child["title"] && x["detail"] == v3 && linked(s, id, x).is_some()
                })
            {
                child["detail"] = json!(v3);
            }
            if supplied != Some(&grant) {
                finding["preview_v3"] = json!(v3);
                finding["slots_sha256"] = grant["slots_sha256"].clone();
            }
        }
        bind(s, p, id, j, finding, child);
        let authorized = supplied == Some(&grant);
        finding["authorized"] = json!(authorized);
        if !authorized && matches!(finding["state"].as_str(), Some("ready" | "existing")) {
            finding["state"] = json!("proposal");
        }
        if grant["template"] == 3
            && let Some(existing) = finding["existing"].as_u64()
            && let Some(card) = unique(&s["items"], "id", existing)
            && card["candidate"]
                .as_str()
                .is_some_and(|text| !text.is_empty())
            && let Some(valid) = context::slot_check(card)
        {
            finding["slot_check"] = json!(if valid { "valid" } else { "invalid" });
        }
    }
    report
}

#[test]
fn chains_require_pinned_same_job_order_and_real_host() {
    let proof = json!([
        {"verified":true,"scope":"real","job":6,"operation":7,"phase":"review","next_state":"returned"},
        {"verified":true,"scope":"real","job":6,"run":11},
        {"verified":true,"scope":"real","job":8,"operation":12,"phase":"work","next_state":"queued"},
        {"verified":true,"scope":"real","job":6,"operation":9,"phase":"work","next_state":"queued"},
        {"verified":true,"scope":"isolated","type":"file_digest"}]);
    let s = json!({"mode":"selfhost"});
    let progress = stages(&s, &proof);
    let chain = &progress["real_chains"][0];
    assert_eq!(chain["repair"], 9);
    assert_eq!(chain["review_after_work"], 11);
    assert_eq!(
        chain["later_work"],
        json!({"job":8,"operation":12,"kind":"unknown","attempt":null})
    );
    assert_eq!(progress["file_references"], 1);
    for (attempt, expected) in [(1, "first"), (2, "revision"), (0, "unknown")] {
        let mut host = s.clone();
        host["team"]["command_center"]["audit"]["operations"] = json!([
            {"job":8,"event":"receipt","run":12,"attempt":attempt}]);
        assert_eq!(
            stages(&host, &proof)["real_chains"][0]["later_work"]["kind"],
            expected
        );
        host["team"]["command_center"]["audit"]["operations"]
            .as_array_mut()
            .unwrap()
            .push(json!({"job":8,"event":"receipt","run":6,"facts":{"next_state":"returned"}}));
        assert_ne!(
            stages(&host, &proof)["real_chains"][0]["later_work"]["kind"],
            "first"
        );
    }
    for (field, value) in [
        ("verified", json!(false)),
        ("scope", json!("isolated")),
        ("job", json!(8)),
        ("operation", json!(5)),
    ] {
        let mut changed = proof.clone();
        changed[3][field] = value;
        let result = stages(&s, &changed);
        assert_eq!(result["real_chains"][0]["repair"], Value::Null);
        assert_eq!(result["real_chains"][0]["review_after_work"], Value::Null);
    }
    assert_eq!(
        stages(&json!({"mode":"pilot"}), &proof)["real_chains"],
        json!([])
    );
}
