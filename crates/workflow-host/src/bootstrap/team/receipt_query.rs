//! Check the controller's own original collaboration envelope without replaying it.
use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    area: String,
    body: Original,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Original {
    area: String,
    request: String,
    expected: u64,
    body: Value,
}

fn parse(bytes: &[u8]) -> R<Call> {
    filter::strict(bytes)?;
    let shape: Value = serde_json::from_slice(bytes).map_err(|_| "回执核对信封字段无效")?;
    if !shape.is_object() || !shape["body"].is_object() {
        return Err("回执核对信封必须为对象".into());
    }
    let envelope: Envelope = serde_json::from_slice(bytes).map_err(|_| "回执核对信封字段无效")?;
    let Original {
        area,
        request,
        expected,
        body,
    } = envelope.body;
    // Only areas that can write team_receipts, never the query or other read routes.
    if envelope.area != "receipt_query"
        || !matches!(
            area.as_str(),
            "planning"
                | "saved_views"
                | "workflow"
                | "integration"
                | "proposal"
                | "validation"
                | "sprint"
                | "defects"
                | "retrieval"
                | "escalations"
                | "board"
                | "portfolio"
                | "design"
                | "command_center"
                | "resource_center"
                | "gateway"
                | "routes"
                | "inbox"
                | "decisions"
        )
    {
        return Err("仅可核对原协作命令信封".into());
    }
    let original = Call {
        area,
        request,
        expected,
        body,
    };
    original.validate_command()?;
    Ok(original)
}

pub(in crate::bootstrap) fn wrapped_receipt_fits(bytes: &[u8], max_original: usize) -> bool {
    parse(bytes).is_ok_and(|original| {
        serde_json::to_vec(&original).is_ok_and(|body| body.len() <= max_original)
    })
}

pub(super) fn query(db: &SqliteLedger, actor: u64, bytes: &[u8]) -> R<Value> {
    if actor != 1 {
        return Err("非主控岗位".into());
    }
    let original = parse(bytes)?;
    let digest = original.digest()?;
    let key = format!("1-{}", original.request);
    db.transact(|tx| {
        let accepted = if let Some(data) = tx.get("team_receipts", &key)? {
            let (prior, reply): (String, R<Value>) =
                serde_json::from_slice(&data).map_err(|_| Error::InvalidData)?;
            if prior != digest {
                return Ok(Err("请求号冲突".into()));
            }
            Some(reply.is_ok())
        } else {
            None
        };
        Ok(Ok(
            json!({"request":original.request,"found":accepted.is_some(),"accepted":accepted}),
        ))
    })
    .map_err(err)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn original() -> Value {
        json!({"area":"inbox","request":"00000000-0000-4000-8000-000000000001",
            "expected":7,"body":{"op":"inbox_send","summary":"isolated"}})
    }

    fn wire(original: &Value) -> Vec<u8> {
        serde_json::to_vec(&json!({"area":"receipt_query","body":original})).unwrap()
    }

    #[test]
    fn receipt_lookup_requires_exact_complete_nonrecursive_envelopes() {
        let cmd = original();
        let valid = wire(&cmd);
        let ordered = json!([cmd["area"], cmd["request"], cmd["expected"], cmd["body"]]);
        assert!(parse(&wire(&ordered)).is_err());
        assert!(parse(&serde_json::to_vec(&json!(["receipt_query", cmd])).unwrap()).is_err());
        let normalized: Call = serde_json::from_value(cmd.clone()).unwrap();
        assert_eq!(
            parse(&valid).unwrap().digest().unwrap(),
            normalized.digest().unwrap()
        );
        for name in ["area", "request", "expected", "body"] {
            let mut missing = cmd.clone();
            missing.as_object_mut().unwrap().remove(name);
            assert!(parse(&wire(&missing)).is_err());
        }
        for (field, value) in [
            ("area", json!("receipt_query")),
            ("area", json!("receipt")),
            ("request", json!("short")),
            ("expected", json!("7")),
            ("body", json!({"op":""})),
            ("extra", json!(1)),
        ] {
            let mut invalid = cmd.clone();
            invalid[field] = value;
            assert!(parse(&wire(&invalid)).is_err());
        }
        let extra = json!({"area":"receipt_query","request":"","body":cmd});
        assert!(parse(&serde_json::to_vec(&extra).unwrap()).is_err());
        let duplicate = String::from_utf8(valid)
            .unwrap()
            .replace(r#""op":"inbox_send""#, r#""op":"bad","op":"inbox_send""#);
        assert!(parse(duplicate.as_bytes()).is_err());
    }

    #[test]
    fn receipt_lookup_is_scoped_and_returns_only_disposition() {
        let tmp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&tmp.path().join("db"), PROJECT).unwrap();
        let mut cmd = original();
        let original_request = cmd["request"].as_str().unwrap().to_owned();
        for (actor, reply) in [
            (2, Ok(json!({"material":"private"}))),
            (1, Err("private error".to_owned())),
        ] {
            let body = wire(&cmd);
            let parsed = parse(&body).unwrap();
            let stored = serde_json::to_vec(&(parsed.digest().unwrap(), reply)).unwrap();
            db.transact(|tx| {
                tx.put(
                    "team_receipts",
                    &format!("{actor}-{}", parsed.request),
                    stored,
                )
            })
            .unwrap();
        }
        let other = "00000000-0000-4000-8000-000000000002";
        cmd["request"] = json!(other);
        let accepted = wire(&cmd);
        db.transact(|tx| {
            tx.put(
                "team_receipts",
                &format!("1-{other}"),
                serde_json::to_vec(&(
                    parse(&accepted).unwrap().digest().unwrap(),
                    Ok::<_, String>(json!({"private":true})),
                ))
                .unwrap(),
            )
        })
        .unwrap();

        let before = db.head().unwrap();
        assert_eq!(
            query(&db, 1, &accepted).unwrap(),
            json!({"request":other,"found":true,"accepted":true})
        );
        let rejected = wire(&original());
        assert!(query(&db, 2, &rejected).is_err());
        assert_eq!(
            query(&db, 1, &rejected).unwrap(),
            json!({"request":original_request,"found":true,"accepted":false})
        );
        cmd["expected"] = json!(8);
        assert_eq!(query(&db, 1, &wire(&cmd)).unwrap_err(), "请求号冲突");
        cmd["request"] = json!("00000000-0000-4000-8000-000000000003");
        assert_eq!(
            query(&db, 1, &wire(&cmd)).unwrap(),
            json!({"request":cmd["request"],"found":false,"accepted":null})
        );
        assert_eq!(db.head().unwrap(), before);
    }
}
