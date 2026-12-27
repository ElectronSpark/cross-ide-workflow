//! A shared definition can carry arbitrary information even without any rows.
//! Restrict it to vocabulary common to both principals. Never send the private name.
use super::*;

fn common(kind: &str, field: &Value) -> bool {
    matches!(
        (kind, field.as_str()),
        (
            "inbox",
            Some("id" | "version" | "mode" | "phase" | "summary" | "until" | "expired")
        ) | ("decision", Some("id" | "revision" | "deadline"))
            | (
                "knowledge",
                Some("id" | "layer" | "scope" | "summary" | "expires" | "valid")
            )
    )
}

fn literal(kind: &str, field: &str, value: &Value) -> bool {
    match (kind, field) {
        ("inbox", "expired") | ("knowledge", "valid") => value.is_boolean(),
        ("inbox", "mode") => matches!(value.as_str(), Some("notice" | "each" | "race")),
        ("inbox", "phase") => matches!(
            value.as_str(),
            Some("open" | "reserved" | "compensating" | "released" | "ready" | "started")
        ),
        ("knowledge", "layer") => matches!(
            value.as_str(),
            Some("project" | "decision" | "line" | "task" | "temporary")
        ),
        _ => false,
    }
}

// Called only after strict #67 shape, depth and field validation.
fn condition(kind: &str, node: &Value) -> bool {
    for op in ["all", "any"] {
        if let Some(parts) = node[op].as_array() {
            return !parts.is_empty() && parts.iter().all(|part| condition(kind, part));
        }
    }
    if let Some(inner) = node.get("not") {
        return condition(kind, inner);
    }
    if !common(kind, &node["field"]) {
        return false;
    }
    let field = node["field"].as_str().unwrap_or_default();
    let value = &node["value"];
    match node["op"].as_str() {
        Some("exists") => value.is_boolean(),
        Some("eq" | "ne") => literal(kind, field, value),
        Some("in" | "not_in") => value
            .as_array()
            .is_some_and(|a| !a.is_empty() && a.iter().all(|item| literal(kind, field, item))),
        _ => false,
    }
}

pub(super) fn shareable(spec: &Value) -> bool {
    let kind = spec["kind"].as_str().unwrap_or_default();
    matches!(kind, "inbox" | "decision" | "knowledge")
        && spec["columns"]
            .as_array()
            .is_some_and(|list| !list.is_empty() && list.iter().all(|field| common(kind, field)))
        && spec.get("group").is_none_or(|g| common(kind, g))
        && spec.get("sort").is_none_or(|sort| {
            sort.as_array()
                .is_some_and(|a| a.iter().all(|s| common(kind, &s["field"])))
        })
        && spec.get("filter").is_none_or(|tree| condition(kind, tree))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sibling_predicates_and_hidden_columns_are_checked_before_sharing() {
        let mut spec = json!({"schema":1,"kind":"inbox","columns":["id","phase"],
            "filter":{"any":[{"field":"expired","op":"eq","value":false},
                {"not":{"field":"mode","op":"in","value":["notice","each"]}}]}});
        assert!(shareable(&spec));
        for bad in [
            json!({"field":"id","op":"eq","value":1}),
            json!({"field":"summary","op":"contains","value":"hidden text"}),
            json!({"field":"until","op":"le","value":123}),
            json!({"field":"mode","op":"in","value":["notice","private"]}),
        ] {
            spec["filter"]["any"][1]["not"] = bad;
            assert!(!shareable(&spec));
        }
        let mut decision =
            json!({"kind":"decision","columns":["id","deadline"],"group":"revision"});
        assert!(shareable(&decision));
        decision["sort"] = json!([{"field":"gate","desc":true}]);
        assert!(!shareable(&decision));
        assert!(!shareable(
            &json!({"kind":"decision","columns":["question"]})
        ));
        assert!(!shareable(&json!({"kind":"job","columns":["id"]})));
    }
}
