//! Existing controller clients acknowledge explicit notification IDs. The
//! authority is the actual record, never its position in a page or vector.
use super::*;
use std::collections::BTreeMap;

fn index(c: &Center) -> BTreeMap<u64, bool> {
    let mut ids = BTreeMap::new();
    for row in &c.notices {
        if let Some(id) = row["id"].as_u64().filter(|&v| v > 0) {
            ids.entry(id)
                .and_modify(|valid| *valid = false)
                .or_insert(true);
        }
    }
    ids
}

pub(super) fn next_id(c: &Center) -> Option<u64> {
    // Preserve gaps. An orphaned legacy acknowledgement must not mark a new event.
    c.notices
        .iter()
        .filter_map(|n| n["id"].as_u64())
        .chain(c.seen.iter().copied())
        .max()
        .unwrap_or_default()
        .checked_add(1)
}

pub(super) fn project(c: &Center) -> (Vec<Value>, usize) {
    let map = index(c);
    let seen: BTreeSet<_> = c.seen.iter().copied().collect();
    let mut rows = c.notices.clone();
    for row in &mut rows {
        if !row.is_object() {
            *row = json!({"text":"通知格式异常，请核对原件"});
        }
        let id = row["id"].as_u64().unwrap_or_default();
        let valid = map.get(&id) == Some(&true);
        row["read"] = json!(valid && seen.contains(&id));
        if !valid {
            row["conflict"] = json!(true);
        }
    }
    let valid: Vec<_> = map
        .into_iter()
        .filter_map(|(id, valid)| valid.then_some(id))
        .collect();
    let count = if valid.len() <= 256 {
        super::unread_count(&valid, &c.seen)
    } else {
        valid.iter().filter(|id| !seen.contains(*id)).count()
    };
    (rows, count)
}

pub(super) fn confirm(c: &mut Center, b: &Value) -> R<Value> {
    let requested: BTreeSet<u64> =
        serde_json::from_value(b["ids"].clone()).map_err(|_| "请明确选择通知")?;
    let map = index(c);
    if requested.is_empty() || requested.iter().any(|id| map.get(id) != Some(&true)) {
        return Err("通知编号不存在或不唯一，请核对原件".into());
    }
    let mut seen: BTreeSet<_> = c.seen.iter().copied().collect();
    let marked = requested.difference(&seen).count();
    if marked > 0 {
        seen.extend(requested);
        c.seen = seen.into_iter().collect();
    }
    Ok(json!({"unchanged":marked==0,"marked":marked}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_and_acknowledgements_use_the_same_ids_across_page_sizes() {
        for size in [255, 256, 257, 513] {
            let mut c = Center {
                notices: (1..=size).map(|id| json!({"id":id})).collect(),
                seen: vec![1, 1, 2],
                ..Center::default()
            };
            assert_eq!(project(&c).1, size - 2);
            assert_eq!(confirm(&mut c, &json!({"ids":[1,1]})).unwrap()["marked"], 0);
            assert_eq!(
                confirm(&mut c, &json!({"ids":[2,3,3]})).unwrap()["marked"],
                1
            );
            assert_eq!(project(&c).1, size - 3);
        }
    }

    #[test]
    fn refuse_ambiguous_ids_and_keep_orphan_acknowledgements_off_new_events() {
        let mut c = Center {
            notices: vec![
                json!({"id":1}),
                json!({"id":3,"event":"a"}),
                json!({"id":3,"event":"b"}),
                json!({"id":0}),
                Value::Null,
                json!({"id":20}),
            ],
            seen: vec![1, 21],
            ..Center::default()
        };
        assert_eq!(next_id(&c), Some(22));
        let (rows, count) = project(&c);
        assert_eq!(count, 1);
        assert!(rows.iter().filter(|row| row["conflict"] == true).count() == 4);
        for bad in [
            json!([0]),
            json!([2]),
            json!([20, 3]),
            json!([21]),
            json!([]),
        ] {
            assert!(confirm(&mut c, &json!({"ids":bad})).is_err());
            assert_eq!(c.seen, vec![1, 21]);
        }
        assert_eq!(
            confirm(&mut c, &json!({"ids":[20,20]})).unwrap()["marked"],
            1
        );
        assert_eq!(project(&c).1, 0);
        c.seen.push(u64::MAX);
        assert_eq!(next_id(&c), None);
    }
}
