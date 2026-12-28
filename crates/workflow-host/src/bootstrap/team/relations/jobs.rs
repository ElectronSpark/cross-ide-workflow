//! A milestone can reference an existing goal. The authoritative clause is
//! identified by its baseline version and clause, never by its position.
use super::*;

fn goals(
    tree: &mut Tree,
    selected: &BTreeSet<u64>,
    board: &Value,
    plans: &Value,
) -> Result<(), Error> {
    tree.node("project", "", "project", PROJECT, json!({}))?;
    let traced: BTreeSet<_> = rows(&plans["reconcile"]["traces"])
        .filter_map(|r| r["group"].as_u64())
        .collect();
    let mut locations = BTreeMap::<u64, Vec<&str>>::new();
    for plan in rows(&plans["rows"]) {
        for group in rows(&plan["groups"]) {
            let group = number(group)?;
            if !selected.contains(&group) {
                continue;
            }
            let id = name(&plan["id"])?;
            if filter::sensitive(id) {
                continue;
            }
            let parent = format!("plan:{id}");
            if !tree.keys.contains(&parent) {
                let label = plan["title"]
                    .as_str()
                    .filter(|title| !filter::sensitive(title))
                    .map_or_else(|| id.to_owned(), |title| format!("{id} · {title}"));
                tree.node(&parent, "project", "milestone", &label, json!({"plan":id}))?;
            }
            locations.entry(group).or_default().push(id);
        }
    }
    for goal in rows(&board["goals"]) {
        let group = number(&goal["group"])?;
        if !selected.contains(&group) {
            continue;
        }
        let plans = locations.entry(group).or_default();
        plans.sort_unstable();
        plans.dedup();
        let parent = if let Some(plan) = plans.first() {
            format!("plan:{plan}")
        } else if traced.contains(&group) {
            if !tree.keys.contains("trace") {
                tree.node("trace", "project", "milestone", "追溯与独立登记", json!({}))?;
            }
            "trace".into()
        } else {
            if !tree.keys.contains("unassigned") {
                tree.node("unassigned", "project", "milestone", "未归类", json!({}))?;
            }
            "unassigned".into()
        };
        let key = format!("goal:{group}");
        let label = format!("目标 #{group}");
        tree.node(
            &key,
            &parent,
            "goal",
            &label,
            json!({
                "group":group, "closed":goal["closed"], "conflict":goal["conflict"] == true
            }),
        )?;
        for plan in plans.iter().skip(1) {
            tree.reference(&format!("plan:{plan}"), &key, &label)?;
        }
    }
    Ok(())
}

#[derive(Default, Serialize)]
struct Counts {
    expected: usize,
    covered: usize,
    legacy: usize,
    signed: usize,
}

// Every selected implementation uses the entire signed baseline. Unplanned
// clauses remain visible even when only one ticket has been created so far.
fn clauses(
    tree: &mut Tree,
    groups: &BTreeSet<u64>,
    board: &Value,
    counts: &mut Counts,
) -> Result<BTreeMap<u64, String>, Error> {
    let mut parent = BTreeMap::new();
    for delivery in rows(&board["deliveries"]) {
        let cards = &delivery["cards"];
        let selected: BTreeSet<_> = rows(cards)
            .filter_map(|c| c["group"].as_u64())
            .filter(|group| groups.contains(group))
            .collect();
        let Some(&first) = selected.first() else {
            continue;
        };
        let design = number(&delivery["id"])?;
        let revision = number(&delivery["revision"])?;
        let current = delivery["read_only"] == false;
        for card in rows(cards) {
            let group = card["group"].as_u64().filter(|g| selected.contains(g));
            let owner = group.unwrap_or(first);
            let raw = card["clause"]
                .as_str()
                .or_else(|| card["id"].as_str())
                .ok_or(Error::InvalidData)?;
            let clause = if filter::sensitive(raw) {
                "条款内容受限"
            } else {
                raw
            };
            let code = name(&card["id"])?;
            let key = if filter::sensitive(code) {
                format!("masked:{}", tree.nodes.len())
            } else {
                format!("clause:{code}")
            };
            let label = format!("需求 #{design} 第 {revision} 版 · {clause}");
            let covered = current && card["covered"] == true;
            let safe = |field: &str| {
                card[field]
                    .as_str()
                    .filter(|value| !filter::sensitive(value))
            };
            tree.node(&key, &format!("goal:{owner}"), "clause", &label, json!({
                "design":design,"version":revision,"clause":clause,"current":current,"check":safe("check_id"),
                "criterion":safe("criterion"),"created":card["group"].is_number(),
                "signed":card["signed"],"joint":card["joint"],"covered":covered,
                "integration":card["integration"],"verification":card["verification"],"release":card["release"]
            }))?;
            if let Some(id) = group
                && parent.insert(id, key.clone()).is_some()
            {
                return Err(Error::InvalidData);
            }
            counts.expected += usize::from(current);
            counts.covered += usize::from(covered);
            for other in selected.iter().filter(|&&g| g != owner) {
                tree.reference(&format!("goal:{other}"), &key, &label)?;
            }
        }
    }
    Ok(parent)
}

pub(super) fn build(
    matches: &[Value],
    s: &Office,
    board: &Value,
    plans: &Value,
) -> Result<Value, Error> {
    let mut index: BTreeMap<_, _> = s.items.iter().map(|j| (j.id, j)).collect();
    let mut jobs = Vec::with_capacity(matches.len());
    let mut groups = BTreeSet::new();
    for hit in matches {
        let job = index
            .remove(&number(&hit["id"])?)
            .ok_or(Error::InvalidData)?;
        groups.insert(job.group);
        jobs.push((job, hit));
    }
    let mut tree = Tree::default();
    let mut counts = Counts::default();
    goals(&mut tree, &groups, board, plans)?;
    let parents = clauses(&mut tree, &groups, board, &mut counts)?;
    let signed: BTreeSet<_> = rows(&board["goals"])
        .filter(|g| g["delivery"].is_null() && g["conflict"] != true)
        .flat_map(|g| rows(&g["covered"]))
        .filter_map(Value::as_u64)
        .collect();
    for (job, hit) in jobs {
        let id = job.id;
        let valid = signed.contains(&id);
        let owner = if let Some(key) = parents.get(&job.group) {
            key.clone()
        } else {
            let key = format!("legacy:{id}");
            let conflict = job.origin.starts_with("实施 · ");
            counts.legacy += usize::from(!conflict);
            counts.signed += usize::from(!conflict && valid);
            let label = if conflict {
                "条款待核对"
            } else {
                "原签收条款"
            };
            tree.node(
                &key,
                &format!("goal:{}", job.group),
                "legacy",
                &format!("{label} #{id}"),
                json!({"signed":valid && !conflict,"conflict":conflict}),
            )?;
            key
        };
        let label = if hit.get("title").is_some_and(Value::is_null) || filter::sensitive(&job.title)
        {
            format!("#{id}")
        } else {
            format!("#{id} · {}", job.title)
        };
        tree.node(&format!("job:{id}"),&owner,"job",&label,json!({
            "id":id,"group":job.group,"version":job.plan.version,"state":job.state,
            "held":job.plan.held,"cancelled":job.plan.cancelled,
            "candidate":!job.candidate.trim().is_empty(),"review":!job.review.trim().is_empty(),
            "signed":job.state=="done" && job.binding.is_some() && !job.candidate.trim().is_empty() && !job.plan.cancelled
        }))?;
    }
    for link in rows(&board["links"]).filter(|l| l["correction"] == "") {
        let a = number(&link["from"])?;
        let b = number(&link["to"])?;
        let left = format!("job:{a}");
        let right = format!("job:{b}");
        if tree.keys.contains(&left) && tree.keys.contains(&right) {
            let relation = match link["kind"].as_str() {
                Some("related") => "关联",
                Some("regression") => "回归",
                Some("duplicate") => "重复",
                _ => return Err(Error::InvalidData),
            };
            tree.reference(&left, &right, &format!("{relation} #{b}"))?;
            tree.reference(&right, &left, &format!("{relation} #{a}"))?;
        }
    }
    Ok(tree.finish(json!(counts)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn references_preserve_one_baseline_and_one_canonical_position() {
        let mut s = Office::default();
        for id in 1..=4 {
            s.items.push(Job {
                id,
                group: id,
                title: if id == 4 {
                    "filtered out".into()
                } else {
                    format!("trial {id}")
                },
                candidate: "not for projection".into(),
                review: "not for projection".into(),
                ..Job::default()
            });
        }
        let board = json!({
            "goals":[{"group":1},{"group":2},{"group":3},{"group":4}],
            "deliveries":[{"id":42,"revision":1,"read_only":false,"cards":[
                {"id":"D42-v1-A","group":1,"clause":"A","covered":true},
                {"id":"D42-v1-B","group":2,"clause":"B","covered":false,"criterion":"password=synthetic"},
                {"id":"D42-v1-C","group":null,"clause":"C","covered":false}
            ]}],
            "links":[{"from":1,"to":2,"kind":"related","correction":""},
                     {"from":1,"to":3,"kind":"related","correction":"withdrawn"},
                     {"from":4,"to":1,"kind":"related","correction":""}]
        });
        let plans = json!({"rows":[{"id":"B","title":"second","groups":[1]},
                                   {"id":"A","title":"first","groups":[1,2]},
                                   {"id":"C","title":"filtered out","groups":[4]}]});
        let tree = build(
            &[json!({"id":2}), json!({"id":1}), json!({"id":3})],
            &s,
            &board,
            &plans,
        )
        .unwrap();
        assert_eq!(
            tree["summary"],
            json!({"covered":1,"expected":3,"legacy":1,"signed":0})
        );
        let nodes = &tree["nodes"];
        assert_eq!(rows(nodes).filter(|r| r["kind"] == "job").count(), 3);
        assert_eq!(rows(nodes).filter(|r| r["kind"] == "clause").count(), 3);
        assert_eq!(rows(nodes).filter(|r| r["target"] == "goal:1").count(), 1);
        assert_eq!(rows(nodes).filter(|r| r["target"] == "job:1").count(), 1);
        assert_eq!(rows(nodes).filter(|r| r["target"] == "job:3").count(), 0);
        assert_eq!(
            rows(nodes).find(|r| r["key"] == "goal:1").unwrap()["parent"],
            "plan:A"
        );
        assert_eq!(
            rows(nodes).find(|r| r["key"] == "goal:3").unwrap()["parent"],
            "unassigned"
        );
        for text in [
            "not for projection",
            "filtered out",
            "job:4",
            "goal:4",
            "password=",
        ] {
            assert!(!tree.to_string().contains(text));
        }
    }
}
