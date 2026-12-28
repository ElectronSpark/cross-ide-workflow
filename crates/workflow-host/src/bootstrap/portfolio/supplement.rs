//! Curated, read-only follow-ups. Do not grant credit towards planned delivery.
use super::*;

pub(super) fn fingerprint(s: &Office, group: u64) -> Option<String> {
    let mut digest = Sha256::new();
    let mut jobs = s.items.iter().filter(|j| j.group == group).peekable();
    if jobs.peek()?.id != group {
        return None;
    }
    for j in jobs {
        for field in [
            j.id.to_string(),
            j.group.to_string(),
            j.title.clone(),
            j.detail.clone(),
        ] {
            let b = field.replace("\r\n", "\n");
            digest.update((b.len() as u64).to_le_bytes());
            digest.update(b.as_bytes());
        }
    }
    Some(format!("{:x}", digest.finalize()))
}
pub(super) fn supplements(s: &Office, plan: &str, links: &Links) -> Result<Vec<Value>, Error> {
    let rows: Vec<Value> = serde_json::from_str(include_str!(
        "../../../../../docs/design/field-reports.json"
    ))
    .map_err(|_| Error::InvalidData)?;
    let mut seen = BTreeSet::new();
    let mut result = Vec::new();
    for mut row in rows {
        if row["plan"] != plan {
            continue;
        }
        let id = row["group"].as_u64().ok_or(Error::InvalidData)?;
        if !seen.insert(id) {
            return Err(Error::InvalidData);
        }
        if links.active.values().any(|v| v.contains(&id))
            || fingerprint(s, id).as_deref() != Some(row["sha"].as_str().ok_or(Error::InvalidData)?)
        {
            continue;
        }
        row["related"] = json!(
            row["related"]
                .as_array()
                .ok_or(Error::InvalidData)?
                .iter()
                .filter(|g| g
                    .as_u64()
                    .is_some_and(|v| v != id && s.items.iter().any(|j| j.id == v && j.group == v)))
                .collect::<Vec<_>>()
        );
        result.push(row);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_use_a_title_or_a_partial_match_as_evidence() {
        let mut s = Office::default();
        assert_eq!(fingerprint(&s, 77), None);
        s.items.push(Job {
            id: 77,
            group: 77,
            title: "S7.9g-03 · 修复独立验证阻塞另一已批目标的调度问题".into(),
            detail: "one\r\ntwo".into(),
            ..Default::default()
        });
        assert!(
            supplements(&s, "S79G", &Links::default())
                .unwrap()
                .is_empty()
        );
        let key = fingerprint(&s, 77).unwrap();
        s.items[0].detail = "one\ntwo".into();
        assert_eq!(fingerprint(&s, 77).unwrap(), key);
        s.items.push(Job {
            id: 78,
            group: 77,
            ..Default::default()
        });
        assert_ne!(fingerprint(&s, 77).unwrap(), key);
    }
}
