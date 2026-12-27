//! Routes describe automatic validation and consolidation, not votes or seat identities.
use super::*;

fn route_for(kind: &str) -> &'static [&'static str] {
    match kind {
        "dispatch" => &["执行岗", "工作线", "总协调", "用户"],
        "external" => &["执行岗", "工作线", "总协调", "原平台"],
        "reconcile" | "revise" => &["执行岗", "工作线", "总协调"],
        _ => &[],
    }
}

fn valid<'a>(d: &'a Value, link: &Value) -> Option<&'a Value> {
    d["decisions"].as_array()?.iter().find(|row| {
        row["id"] == link["decision"]
            && row["revision"] == link["revision"]
            && row["gate"] == "accepted"
            && row["deadline"].as_u64().is_some_and(|t| t > now())
    })
}

pub(super) fn bind(c: &mut Center, d: &Value, b: &Value) -> R<Value> {
    let reason = field(b, "reason", 500)?;
    let row = c
        .requests
        .iter()
        .find(|r| r["key"] == b["key"] && r["active"] == true)
        .ok_or("原申请已变化")?;
    let origin = valid(d, b).ok_or("请核对决定原版、期限和签认")?;
    let key = &row["key"];
    if c.links
        .iter()
        .any(|l| l["key"] == *key && l["decision"] == b["decision"])
    {
        return Err("已经关联此决定".into());
    }
    c.links.push(
        json!({"key":key,"decision":origin["id"],"revision":origin["revision"],
        "actor":1,"reason":reason,"time":now()}),
    );
    Ok(json!({"request":row["id"]}))
}

pub(super) fn project(c: &Center, d: &Value) -> (Vec<Value>, Vec<Value>) {
    let mut rows = c.requests.clone();
    let mut bundles = std::collections::BTreeMap::<(String, String), Vec<&Value>>::new();
    for row in &mut rows {
        let kind = row["kind"].as_str().unwrap_or_default();
        row["route"] = json!(route_for(kind));
        let refs: Vec<_> = c
            .links
            .iter()
            .filter(|link| link["key"] == row["key"])
            .map(|link| {
                let mut view = link.clone();
                let original = valid(d, link);
                view["valid"] = json!(original.is_some());
                view["gate"] = json!(if original.is_some() {
                    "accepted"
                } else {
                    "invalid"
                });
                view
            })
            .collect();
        row["references"] = json!(refs);
        if row["active"] == true {
            let group = (
                row["kind"].as_str().unwrap_or_default().to_owned(),
                row["reason"].as_str().unwrap_or_default().to_owned(),
            );
            bundles.entry(group).or_default().push(row);
        }
    }
    let groups = bundles
        .into_iter()
        .map(|((kind, reason), parts)| {
            let ids: Vec<_> = parts.iter().map(|r| &r["id"]).collect();
            let affected: std::collections::BTreeSet<_> = parts
                .iter()
                .filter_map(|r| r["affected"].as_array())
                .flatten()
                .filter_map(Value::as_u64)
                .collect();
            json!({"kind":kind,"reason":reason,"ids":ids,"affected":affected})
        })
        .collect();
    (rows, groups)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn accepted_evidence_has_its_own_lifetime() {
        let mut c = Center::default();
        c.requests
            .push(json!({"key":"current","active":true,"id":1,"kind":"external"}));
        let mut d =
            json!({"decisions":[{"id":3,"revision":2,"gate":"accepted","deadline":now()+300}]});
        let b = json!({"key":"current","decision":3,"revision":2,"reason":"scope checked"});
        bind(&mut c, &d, &b).unwrap();
        assert!(bind(&mut c, &d, &b).is_err());
        let (rows, _) = project(&c, &d);
        assert_eq!(rows[0]["route"][3], "原平台");
        assert_eq!(rows[0]["references"][0]["valid"], true);
        for field in ["revision", "gate", "deadline"] {
            let previous = d.clone();
            d["decisions"][0][field] = json!(0);
            assert_eq!(project(&c, &d).0[0]["references"][0]["valid"], false);
            d = previous;
        }
        assert!(route_for("unknown").is_empty());
    }
}
