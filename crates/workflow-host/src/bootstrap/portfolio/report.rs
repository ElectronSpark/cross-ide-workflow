//! Recomputed, not a task generator: even a clean register carries no delivery credit.
use super::*;
mod classification;
use classification::classify;

fn list(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn check(
    key: &str,
    label: &str,
    expected: usize,
    hit: usize,
    clash: bool,
    excluded: bool,
    detail: String,
) -> Value {
    let state = classify(expected, hit, usize::from(clash), excluded);
    json!({"key":key,"label":label,"expected":expected,"matched":hit,"state":state,"detail":detail})
}

fn caption(names: &[String], ok: &str) -> String {
    if names.is_empty() {
        return ok.to_owned();
    }
    let mut msg = names
        .iter()
        .take(20)
        .cloned()
        .collect::<Vec<_>>()
        .join("、");
    if names.len() > 20 {
        msg.push_str(&format!(" 等 {} 项", names.len()));
    }
    msg
}
fn matrix(source: &str, bo: bool) -> Vec<&str> {
    source
        .lines()
        .filter_map(|line| line.strip_prefix("| ")?.split_once(" |").map(|p| p.0))
        .filter(|id| {
            if bo {
                id.len() == 5
                    && id
                        .strip_prefix("BO-")
                        .is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))
            } else {
                matches!(id.as_bytes(), [b'A'..=b'M', b'1'..=b'9'])
            }
        })
        .collect()
}

fn baselines(rows: &[Value], checks: &mut Vec<Value>) -> Result<(), Error> {
    let mut expected = snapshot()?.to_vec();
    expected.extend(catalog(&Office::default()));
    let mut bad = Vec::new();
    for r in &expected {
        if rows
            .iter()
            .filter(|row| {
                row["id"] == r["id"]
                    && ["phase", "title", "summary", "source", "checks", "depends"]
                        .iter()
                        .all(|field| row[*field] == r[*field])
            })
            .count()
            != 1
        {
            bad.push(r["id"].as_str().unwrap_or("?").to_owned());
        }
    }
    let wanted: BTreeSet<_> = expected
        .iter()
        .map(|r| &r["id"])
        .filter_map(Value::as_str)
        .collect();
    let observed: BTreeSet<_> = rows.iter().filter_map(|r| r["id"].as_str()).collect();
    checks.push(check(
        "catalog",
        "历史清单与增量计划",
        expected.len(),
        expected.len() - bad.len(),
        wanted.len() != expected.len()
            || observed.len() != rows.len()
            || !observed.is_subset(&wanted),
        false,
        caption(&bad, "逐条核对原号、内容、来源、依赖及验收字段。"),
    ));
    let spec = include_str!("../../../../../docs/design/acceptance.md");
    let ids = matrix(spec, false);
    let actual: Vec<_> = rows
        .iter()
        .filter_map(|r| r["checks"].as_str())
        .flat_map(str::split_whitespace)
        .collect();
    let mut wrong = Vec::new();
    let mut repeated = false;
    for id in &ids {
        let count = actual.iter().filter(|v| *v == id).count();
        if count != 1 {
            wrong.push((*id).to_owned());
        }
        repeated |= count > 1;
    }
    checks.push(check(
        "matrix",
        "原验收场景索引",
        ids.len(),
        ids.len() - wrong.len(),
        repeated || ids.len() != 78 || ids.iter().collect::<BTreeSet<_>>().len() != 78,
        false,
        caption(&wrong, "检查每个场景只有一个主责条目，不核销验收。"),
    ));
    let tests = matrix(spec, true);
    let records = matrix(
        include_str!("../../../../../docs/design/s35-acceptance.md"),
        true,
    );
    let count = tests
        .iter()
        .filter(|id| records.iter().filter(|v| *v == *id).count() == 1)
        .count();
    let recorded: BTreeSet<_> = records.iter().copied().collect();
    checks.push(check(
        "bootstrap",
        "首次自托管独立记录",
        10,
        count,
        tests.len() != 10
            || tests.iter().collect::<BTreeSet<_>>().len() != 10
            || recorded.len() != records.len()
            || recorded.iter().any(|id| !tests.contains(id)),
        false,
        "BO-01 至 BO-10 在 s35-acceptance.md 独立核算，试验号不关联同号正式工单。".into(),
    ));
    let originals: Vec<_> = rows
        .iter()
        .flat_map(|r| list(&r["registration"]["items"]))
        .collect();
    let mut wrong = Vec::new();
    for n in 47..=76 {
        if originals
            .iter()
            .filter(|r| r["id"] == n && r["status"] == "linked")
            .count()
            != 1
        {
            wrong.push(format!("#{n}"));
        }
    }
    let mut seen = BTreeSet::new();
    let drift = rows
        .iter()
        .any(|r| !list(&r["registration"]["unexpected"]).is_empty())
        || originals.iter().any(|r| {
            !r["id"]
                .as_u64()
                .is_some_and(|id| (47..=76).contains(&id) && seen.insert(id))
                || !matches!(r["status"].as_str(), Some("linked" | "ready" | "missing"))
        });
    checks.push(check(
        "originals",
        "S7.9 原计划",
        30,
        30 - wrong.len(),
        drift,
        false,
        caption(&wrong, "原号、转单和正文匹配。挂起与已签收分开统计。"),
    ));
    let extra: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../../docs/design/field-reports.json"
    ))
    .map_err(|_| Error::InvalidData)?;
    let absent: Vec<_> = extra
        .iter()
        .filter(|e| {
            !rows.iter().any(|r| {
                r["id"] == e["plan"]
                    && list(&r["supplements"])
                        .iter()
                        .any(|n| n["group"] == e["group"] && n["sha"] == e["sha"])
            })
        })
        .map(|e| format!("#{}", e["group"]))
        .collect();
    checks.push(check(
        "extra",
        "追加目标",
        extra.len(),
        extra.len() - absent.len(),
        false,
        false,
        caption(&absent, "分组与全部子单摘要匹配，追加项不抵扣原计划。"),
    ));
    Ok(())
}

fn designs(s: &Office, design: &Value, rows: &[Value], audit: &Value) -> Value {
    let records = list(&design["records"]);
    let mut missing = Vec::new();
    let mut repeated = false;
    let mut seen = BTreeSet::new();
    for d in records {
        let id = &d["id"];
        let key = d["source"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let unique = seen.insert(key);
        repeated |= !unique;
        // A generic source can be reviewed as its own design. An explicit link
        // or an actual implementation order is needed to establish traceability.
        let linked = rows.iter().any(|r| list(&r["source_ids"]).contains(id))
            || list(&audit["traces"]).iter().any(|t| t["design"] == *id)
            || list(&d["versions"]).last().is_some_and(|v| {
                s.items.iter().any(|job| {
                    v["job"] == job.id
                        || list(&v["implementation"]["cards"])
                            .iter()
                            .any(|c| c["group"] == job.group)
                })
            });
        if !linked || !unique {
            missing.push(format!("需求 #{id}"));
        }
    }
    check(
        "design",
        "需求来源与去向",
        records.len(),
        records.len() - missing.len(),
        repeated,
        false,
        caption(&missing, "按来源或原单关联。草案和工单登记都不等于完成。"),
    )
}

pub(super) fn review(
    s: &Office,
    rows: &[Value],
    design: &Value,
    audit: &mut Value,
    unlinked: &[u64],
    sprints: &Value,
) -> Result<(), Error> {
    let mut checks = vec![];
    let scoped = audit["scoped"] == true;
    if scoped {
        baselines(rows, &mut checks)?;
    }
    let groups: BTreeSet<_> = s.items.iter().map(|j| j.group).collect();
    let unknown: Vec<_> = unlinked.iter().map(|n| format!("#{n}")).collect();
    let invalid = groups.iter().any(|id| {
        s.items
            .iter()
            .filter(|j| j.id == *id && j.group == *id)
            .count()
            != 1
    });
    checks.push(check(
        "goals",
        "工单目标归属",
        groups.len(),
        groups.len().saturating_sub(unknown.len()),
        invalid || !list(&audit["conflicts"]).is_empty(),
        false,
        caption(&unknown, "按唯一目标去重，分开记录追溯与交付。"),
    ));
    checks.push(designs(s, design, rows, audit));
    let mut owners = BTreeSet::new();
    let mut collisions = Vec::new();
    let mut claim_count = 0;
    for sprint in list(&sprints["rows"]) {
        if sprint["state"] == "closed" {
            continue;
        }
        for id in list(&sprint["jobs"]) {
            claim_count += 1;
            if !id
                .as_u64()
                .is_some_and(|n| owners.insert(n) && s.items.iter().any(|j| j.id == n))
                || list(&sprint["references"]).contains(id)
            {
                collisions.push(format!("#{id}"));
            }
        }
    }
    checks.push(check(
        "sprint",
        "Sprint 执行范围",
        claim_count,
        claim_count - collisions.len(),
        !collisions.is_empty(),
        false,
        caption(
            &collisions,
            "工作单必须存在且不可重复计入。只读引用不占执行范围。",
        ),
    ));
    if scoped {
        for (kind, label) in [
            ("history", "历史目标"),
            ("followup", "遗留核验单"),
            ("integration", "自动集成缺口"),
        ] {
            let needed = trace::expected(kind)?;
            let hits: BTreeSet<_> = list(&audit["traces"])
                .iter()
                .filter(|t| t["kind"] == kind)
                .filter_map(|t| t["group"].as_u64())
                .collect();
            let missing: Vec<_> = needed.difference(&hits).map(|n| format!("#{n}")).collect();
            checks.push(check(
                kind,
                label,
                needed.len(),
                hits.len(),
                !hits.is_subset(&needed),
                false,
                caption(
                    &missing,
                    if kind == "history" {
                        "按历史原件追溯，保留当时的验证范围。"
                    } else {
                        "工单已登记，实际执行和补证另核。"
                    },
                ),
            ));
        }
    }
    // Indexed history and future plans remain visible without turning a
    // deliberate deferral into a demand for an immediate dispatch.
    let open: Vec<_> = rows
        .iter()
        .filter(|r| {
            r["progress"] == "planned"
                && !list(&audit["traces"]).iter().any(|t| t["plan"] == r["id"])
        })
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    // The displayed count is the inventory of plans without a required match.
    checks.push(json!({"key":"planned","label":"仅列计划、尚无目标追溯","expected":open.len(),"matched":0,"state":classify(0, 0, 0, false),
        "detail":caption(&open,"其余均有登记或已另列。")}));
    let work: Vec<_> = rows
        .iter()
        .filter(|r| matches!(r["progress"].as_str(), Some("decision" | "deferred")))
        .filter_map(|r| r["id"].as_str().map(str::to_owned))
        .collect();
    checks.push(check(
        "deferred",
        "待议与延期",
        work.len(),
        0,
        false,
        true,
        caption(&work, "当前没有待议与延期。"),
    ));
    audit["checks"] = json!(checks);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_new_design_missing_order_duplicate_and_recovery() {
        let mut s = Office::default();
        let mut design = json!({"records":[{"id":2,"source":"custom/1","versions":[{"job":77}]}]});
        assert_eq!(designs(&s, &design, &[], &Value::Null)["state"], "missing");
        s.items.push(Job {
            id: 77,
            group: 77,
            ..Default::default()
        });
        assert_eq!(designs(&s, &design, &[], &Value::Null)["state"], "matched");
        design["records"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id":3,"source":"CUSTOM/1"}));
        assert_eq!(designs(&s, &design, &[], &Value::Null)["state"], "conflict");
    }

    #[test]
    fn catalog_joins_and_independent_scenario_tables_are_verified() {
        let s = Office {
            backlog: snapshot().unwrap().to_vec(),
            ..Default::default()
        };
        let mut rows = catalog(&s);
        let mut checks = vec![];
        baselines(&rows, &mut checks).unwrap();
        assert!(
            checks[..3].iter().all(|r| r["state"] == "matched"),
            "{checks:?}"
        );
        assert_eq!(checks[3]["state"], "missing");
        rows[0]["title"] = json!("drift");
        rows[1]["checks"] = json!("F1");
        checks.clear();
        baselines(&rows, &mut checks).unwrap();
        assert_eq!(checks[0]["state"], "missing");
        assert_eq!(checks[1]["state"], "missing");
        assert_eq!(checks[1]["matched"], 77);
        assert_eq!(checks[1]["detail"], "A4");

        rows[1]["checks"] = json!("F1 F1");
        checks.clear();
        baselines(&rows, &mut checks).unwrap();
        assert_eq!(checks[1]["state"], "conflict");
        assert_eq!(checks[1]["matched"], 76);
        let detail = checks[1]["detail"].as_str().unwrap();
        assert!(detail.contains("A4") && detail.contains("F1"));
    }

    fn reported(audit: &Value, key: &str) -> Value {
        list(&audit["checks"])
            .iter()
            .find(|c| c["key"] == key)
            .unwrap()
            .clone()
    }

    #[test]
    fn review_keeps_empty_scope_plans_and_explicit_exclusions_distinct() {
        let rows = [
            json!({"id":"PLAN","progress":"planned","groups":[]}),
            json!({"id":"TRACED","progress":"planned","groups":[]}),
            json!({"id":"DECISION","progress":"decision","groups":[]}),
            json!({"id":"DEFERRED","progress":"deferred","groups":[]}),
        ];
        let mut audit = json!({});
        review(
            &Office::default(),
            &rows,
            &Value::Null,
            &mut audit,
            &[],
            &Value::Null,
        )
        .unwrap();
        for key in ["goals", "design", "sprint"] {
            let check = reported(&audit, key);
            assert_eq!(check["state"], "unplanned", "{key}");
            assert_eq!(check["expected"], 0, "{key}");
        }
        let s = Office {
            items: vec![Job {
                id: 1,
                group: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        audit["traces"] = json!([{"kind":"manual","plan":"TRACED","group":1}]);
        review(&s, &rows, &Value::Null, &mut audit, &[], &Value::Null).unwrap();
        assert_eq!(reported(&audit, "goals")["state"], "matched");
        let planned = reported(&audit, "planned");
        assert_eq!(planned["state"], "unplanned");
        assert_eq!(planned["expected"], 1);
        assert_eq!(planned["detail"], "PLAN");
        let deferred = reported(&audit, "deferred");
        assert_eq!(deferred["state"], "excluded");
        assert_eq!(deferred["expected"], 2);
        assert_eq!(deferred["matched"], 0);
        assert_eq!(rows[1]["progress"], "planned");
        assert_eq!(rows[1]["groups"], json!([]));
    }

    #[test]
    fn review_checks_the_exact_history_scope_even_when_counts_agree() {
        let s = Office::default();
        let needed = trace::expected("history").unwrap();
        let mut groups = needed.clone();
        let omitted = groups.pop_first().unwrap();
        let unexpected = groups.last().unwrap() + 1;
        let report = |groups: &BTreeSet<u64>| {
            let traces: Vec<_> = groups
                .iter()
                .map(|n| json!({"kind":"history","group":n}))
                .collect();
            let mut audit = json!({"scoped":true,"traces":traces});
            review(&s, &[], &Value::Null, &mut audit, &[], &Value::Null).unwrap();
            reported(&audit, "history")
        };
        assert_eq!(report(&needed)["state"], "matched");
        assert_eq!(report(&groups)["state"], "missing");
        groups.insert(unexpected);
        let wrong = report(&groups);
        assert_eq!(wrong["matched"], wrong["expected"]);
        assert_eq!(wrong["state"], "conflict");
        groups.insert(omitted);
        let excess = report(&groups);
        assert_eq!(excess["matched"], needed.len() + 1);
        assert_eq!(excess["state"], "conflict");
    }

    #[test]
    fn only_sprint_members_count_and_duplicates_are_not_deliveries() {
        let s = Office {
            items: vec![Job {
                id: 1,
                group: 1,
                ..Default::default()
            }],
            ..Default::default()
        };
        let mut a = json!({});
        let mut sprint = json!({"rows":[{"state":"active","jobs":[1],"references":[2,3]}]});
        review(&s, &[], &Value::Null, &mut a, &[1], &sprint).unwrap();
        assert_eq!(reported(&a, "sprint")["matched"], 1);
        assert_eq!(a["checks"][0]["state"], "missing");
        let original = a.clone();
        review(&s, &[], &Value::Null, &mut a, &[1], &sprint).unwrap();
        assert_eq!(a, original);
        sprint["rows"][0]["references"] = json!([1]);
        review(&s, &[], &Value::Null, &mut a, &[], &sprint).unwrap();
        assert_eq!(reported(&a, "sprint")["state"], "conflict");
    }
}
