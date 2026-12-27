//! Plans are an exact projection of a chosen, signed design. They never create jobs.
use super::*;

fn exact_coverage(expected: &[&str], actual: &[&str]) -> bool {
    if expected.is_empty() || expected.len() != actual.len() {
        return false;
    }

    let valid = |items: &[&str]| {
        items.iter().enumerate().all(|(i, &item)| {
            !item.is_empty() && item.trim() == item && !items[..i].contains(&item)
        })
    };

    valid(expected) && valid(actual) && expected.iter().all(|item| actual.contains(item))
}

pub(super) fn derive(id: u64, s: &Office, v: &Version) -> R<Value> {
    let signed = baseline::validate(s, v)?;
    let terms = v.criteria.lines().map(clause).collect::<R<Vec<_>>>()?;
    let steps = v
        .proposal
        .as_ref()
        .and_then(|p| p["steps"].as_array())
        .ok_or("缺少验收步骤")?;
    let expected: Vec<_> = terms.iter().map(|t| t.0).collect();
    let actual: Vec<_> = steps
        .iter()
        .map(|t| t["clause"].as_str().unwrap_or_default())
        .collect();
    if !exact_coverage(&expected, &actual) {
        let missing: Vec<_> = expected
            .iter()
            .filter(|key| !actual.contains(key))
            .copied()
            .collect();
        return Err(format!("条款映射重复或不一致，缺项 {}", missing.join("、")));
    }
    let mut cards = Vec::new();
    let state = "awaiting_approval";
    for (key, criterion) in terms {
        let row = steps
            .iter()
            .find(|t| t["clause"] == key)
            .ok_or_else(|| format!("缺少 {key}"))?;
        let code = format!("D{id}-v{}-{key}", v.revision);
        cards.push(json!({
            "id":code,"check_id":format!("{code}-check"),"clause":key,"criterion":criterion,
            "work":row["work"],"test":row["test"],"expected":row["expected"],
            "evidence":row["evidence"],"state":state
        }));
    }
    Ok(
        json!({"baseline":signed["digest"],"job":signed["job"],"option":signed["option"],
              "exclude":v.exclude,"cards":cards,"state":state}),
    )
}

pub(super) fn generate(id: u64, s: &Office, v: &mut Version, b: &Value) -> R<Value> {
    if s.paused {
        return Err("暂停期间不生成计划".into());
    }
    let plan = derive(id, s, v)?;
    if b["digest"] != plan["baseline"] {
        return Err("设计基线已变".into());
    }
    let unchanged = v.plan.is_some();
    if let Some(old) = &v.plan {
        if old != &plan {
            return Err("计划与签认原件冲突，请核查".into());
        }
    } else {
        v.plan = Some(plan);
    }
    Ok(json!({"id":id,"revision":v.revision,"job":v.job,"unchanged":unchanged}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_check_per_clause() {
        assert!(exact_coverage(&["C1", "C2"], &["C2", "C1"]));
        assert!(!exact_coverage(&[], &[]));
        assert!(!exact_coverage(&["C1"], &["C2"]));
        for invalid in [
            vec!["C1", "C1"],
            vec!["C1 ", "C2"],
            vec![""],
            vec![" C1"],
            vec!["\u{3000}"],
        ] {
            assert!(!exact_coverage(&invalid, &invalid));
            assert!(!exact_coverage(&invalid, &["C1"]));
            assert!(!exact_coverage(&["C1"], &invalid));
        }
    }
}
