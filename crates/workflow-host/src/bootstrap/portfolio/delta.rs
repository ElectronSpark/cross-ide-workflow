//! Compiled metadata cannot create an order or silently link a like-named task.
use super::*;
#[derive(Deserialize)]
struct Row {
    id: u64,
    origin: u64,
    area: String,
    title: String,
    suggested: String,
    needs: Vec<u64>,
}
#[derive(Deserialize)]
struct Plan {
    items: Vec<Row>,
}

fn metadata() -> Result<&'static Plan, Error> {
    static MAP: std::sync::OnceLock<Option<Plan>> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        serde_json::from_str(include_str!("../../../../../docs/design/s79-plan.json")).ok()
    })
    .as_ref()
    .ok_or(Error::InvalidData)
}

fn proposed_links(
    expected: &[(u64, &str)],
    existing: &[(u64, &str)],
    rows: &[(u64, &str)],
) -> Option<Vec<u64>> {
    let mut indexes = Vec::new();

    for entries in [expected, existing, rows] {
        let mut index = std::collections::HashMap::new();
        for &(id, title) in entries {
            if id == 0 || title.trim().is_empty() || index.insert(id, title).is_some() {
                return None;
            }
        }
        indexes.push(index);
    }

    let [expected_index, existing_index, rows_index] = indexes.as_slice() else {
        return None;
    };

    for &(id, title) in existing {
        if expected_index.get(&id) != Some(&title) {
            return None;
        }
    }

    let mut missing = Vec::new();
    for &(id, title) in expected {
        if rows_index.get(&id) != Some(&title) {
            return None;
        }
        if !existing_index.contains_key(&id) {
            missing.push(id);
        }
    }

    Some(missing)
}

pub(super) fn preview(
    plan: &str,
    groups: &BTreeSet<u64>,
    s: &Office,
    turns: &[Value],
) -> Result<Value, Error> {
    let entries: Vec<_> = metadata()?
        .items
        .iter()
        .filter(|r| r.area == plan)
        .collect();
    if entries.is_empty() {
        return Ok(Value::Null);
    }
    let mut all = Vec::new();
    let mut expected = Vec::new();
    let mut found = Vec::new();
    let mut linked = Vec::new();
    for (pos, e) in entries.iter().enumerate() {
        let code = format!(
            "S7.9{}-{:02}",
            plan.chars()
                .last()
                .ok_or(Error::InvalidData)?
                .to_ascii_lowercase(),
            pos + 1
        );
        let id = e.id;
        let title = format!("{} · {code} · {}", e.suggested, e.title);
        let job = s.items.iter().find(|j| j.id == id);
        let links: Vec<_> = turns.iter().filter(|v| v["linked"] == id).collect();
        let status = match job {
            None => "missing",
            Some(j)
                if j.title != title
                    || j.group != id
                    || links.len() != 1
                    || links[0]["kind"] != "task"
                    || links[0]["job"] != e.origin
                    || links[0]["text"]
                        .as_str()
                        .is_none_or(|t| t.replace("\r\n", "\n") != j.detail)
                    || !s.items.iter().any(|job| job.id == e.origin) =>
            {
                "conflict"
            }
            Some(_) if groups.contains(&id) => "linked",
            _ => "ready",
        };
        expected.push((id, e.title.as_str()));
        if status == "linked" {
            linked.push((id, e.title.as_str()));
        }
        if matches!(status, "linked" | "ready") {
            found.push((id, e.title.as_str()));
        }
        all.push(json!({"id":id,"origin":e.origin,"code":code,"suggested":e.suggested,"title":e.title,
           "needs":e.needs,"status":status,"turn":if matches!(status,"linked"|"ready"){links[0]["id"].clone()}else{Value::Null}}));
    }
    let extra: Vec<_> = groups
        .iter()
        .copied()
        .filter(|v| !linked.iter().any(|(id, _)| v == id))
        .collect();
    let add = proposed_links(&expected, &linked, &found).filter(|_| extra.is_empty());
    let digest = format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&(&all, &extra)).map_err(|_| Error::InvalidData)?)
    );
    Ok(
        json!({"items":all,"add":add,"unexpected":extra,"digest":digest,"complete":add.is_some_and(|v|v.is_empty())}),
    )
}

pub(super) fn reconcile(
    tx: &mut dyn Tx,
    s: &Office,
    links: &mut Links,
    b: &Value,
    reason: &str,
) -> Result<R<Value>, Error> {
    let plan = b["plan"].as_str().ok_or(Error::InvalidData)?;
    let groups = links.active.entry(plan.to_owned()).or_default();
    let preview = preview(plan, groups, s, &command_center::transfers(tx)?)?;
    if preview.is_null() || preview["digest"] != b["digest"] || b["groups"] != preview["add"] {
        return Ok(Err("原单或预览已变，重新逐项核对".into()));
    }
    let Some(add) = preview["add"].as_array() else {
        return Ok(Err("原单有缺口或冲突".into()));
    };
    if add.is_empty() {
        return Ok(Ok(json!({"unchanged":true,"groups":[]})));
    }
    for group in add {
        let group = group.as_u64().ok_or(Error::InvalidData)?;
        if !groups.insert(group) {
            return Err(Error::InvalidData);
        }
        links.history.push(json!({"op":"attach","plan":plan,"group":group,"reason":reason,"time":now(),"preview":preview["digest"]}));
    }
    tx.put(
        "office",
        "plan_links",
        serde_json::to_vec(links).map_err(|_| Error::InvalidData)?,
    )?;
    Ok(Ok(json!({"plan":plan,"groups":add,"dispatched":false})))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn complete_compiled_delta() {
        let m = metadata().unwrap();
        let rows = catalog(&Office::default());
        let ids = m.items.iter().map(|r| r.id).collect::<BTreeSet<_>>();
        assert_eq!(ids, (47..=76).collect());
        assert_eq!(m.items.len(), 30);
        assert_eq!(
            rows.iter()
                .filter(|r| r["id"].as_str().unwrap().starts_with("S79"))
                .count(),
            13
        );
        assert!(
            m.items
                .iter()
                .all(|i| rows.iter().filter(|r| r["id"] == i.area).count() == 1)
        );
        assert_eq!(
            proposed_links(&[(1, "A"), (2, "B")], &[(1, "A")], &[(2, "B"), (1, "A")]),
            Some(vec![2])
        );
        for invalid in [
            vec![(1, "A"), (2, "A")],
            vec![(1, "B"), (2, "A")],
            vec![(1, "A"), (1, "A")],
            vec![(1, "A")],
        ] {
            assert_eq!(proposed_links(&[(1, "A"), (2, "B")], &[], &invalid), None);
        }
    }
}
