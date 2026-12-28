//! Check an authorized caller's own original envelope without replaying it.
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

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Lookup {
    request: String,
    ledger: String,
    digest: String,
}

fn lookup(db: &SqliteLedger, body: Value) -> R<Value> {
    let Lookup {
        request,
        ledger,
        digest,
    } = serde_json::from_value(body).map_err(err)?;
    if request.len() != 36
        || !request.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
        || digest.len() != 64
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err("回执标识无效".into());
    }
    db.transact(|tx| {
        let matched = match ledger.as_str() {
            "command" => tx
                .get("web_requests", &request)?
                .is_some_and(|record| format!("{:x}", Sha256::digest(&record)) == digest),
            "team" => match tx.get("team_receipts", &format!("1-{request}"))? {
                Some(bytes) => {
                    let (prior, reply): (String, R<Value>) =
                        serde_json::from_slice(&bytes).map_err(|_| Error::InvalidData)?;
                    prior == digest && reply.is_ok()
                }
                None => false,
            },
            _ => return Ok(Err("未知回执类型".into())),
        };
        Ok(Ok(json!({"request":request,"matched":matched})))
    })
    .map_err(err)?
}

pub(super) fn query(db: &SqliteLedger, actor: u64, bytes: &[u8]) -> R<Value> {
    if actor != 1 {
        return Err("非主控岗位".into());
    }
    filter::strict(bytes)?;
    let mut shape: Value = serde_json::from_slice(bytes).map_err(err)?;
    if shape["area"] == "receipt_query"
        && shape["body"]["ledger"].is_string()
        && shape.as_object().is_some_and(|obj| obj.len() == 2)
    {
        return lookup(db, shape["body"].take());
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

const REPAIR_RECEIPTS: &str = "team_repair_receipts_v1";
pub(super) const REPAIR_DENIED: &str = "无法核对本岗原修订回执";

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RepairReceipt {
    reviewer: (u64, u64, u64),
    epoch: String,
    digest: String,
    accepted: bool,
}

pub(super) fn bind_repair(
    tx: &mut dyn Tx,
    key: &str,
    reviewer: (u64, u64, u64),
    epoch: &str,
    digest: &str,
    accepted: bool,
) -> Result<(), Error> {
    if tx.get(REPAIR_RECEIPTS, key)?.is_some() {
        return Err(Error::InvalidData);
    }
    let binding = RepairReceipt {
        reviewer,
        epoch: epoch.into(),
        digest: digest.into(),
        accepted,
    };
    tx.put(
        REPAIR_RECEIPTS,
        key,
        serde_json::to_vec(&binding).map_err(|_| Error::InvalidData)?,
    )
}

pub(super) fn query_repair(
    db: &SqliteLedger,
    actor: u64,
    bytes: &[u8],
    epoch: &str,
    pilot_writable: bool,
) -> R<Value> {
    if !pilot_writable || !registry::is_independent_actor(actor) {
        return Err(REPAIR_DENIED.into());
    }
    let original = parse(bytes).map_err(|_| REPAIR_DENIED)?;
    if original.area != "resource_center"
        || !matches!(
            original.body["op"].as_str(),
            Some("submit_repair" | "verify_repair")
        )
    {
        return Err(REPAIR_DENIED.into());
    }
    let normalized = serde_json::to_vec(&original).map_err(|_| REPAIR_DENIED)?;
    resource_center::check_call(&normalized).map_err(|_| REPAIR_DENIED)?;
    let digest = original.digest().map_err(|_| REPAIR_DENIED)?;
    let key = format!("{actor}-{}", original.request);
    let accepted = db
        .transact(|tx| {
            let reviewer = registry::reviewer(tx, actor, epoch)?
                .binding()
                .ok_or(Error::InvalidData)?;
            match (
                tx.get("team_receipts", &key)?,
                tx.get(REPAIR_RECEIPTS, &key)?,
            ) {
                (None, None) => Ok(None),
                (Some(raw), Some(binding)) => {
                    let (prior, reply): (String, Result<(), String>) =
                        serde_json::from_slice(&raw).map_err(|_| Error::InvalidData)?;
                    let binding: RepairReceipt =
                        serde_json::from_slice(&binding).map_err(|_| Error::InvalidData)?;
                    if prior != digest
                        || binding.digest != digest
                        || binding.reviewer != reviewer
                        || binding.epoch != epoch
                        || binding.accepted != reply.is_ok()
                    {
                        return Err(Error::InvalidData);
                    }
                    Ok(Some(binding.accepted))
                }
                _ => Err(Error::InvalidData),
            }
        })
        .map_err(|_| REPAIR_DENIED)?;
    Ok(json!({"request":original.request,"found":accepted.is_some(),"accepted":accepted}))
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

    const EPOCH: &str = "isolated-repair";
    const WORKER: u64 = 4;
    const VERIFIER: u64 = 5;

    fn command(db: &SqliteLedger, num: u64, area: &str, body: Value) -> Value {
        let expected = Office::snapshot(db).unwrap().revision;
        json!({"area":area,"request":format!("{num:036}"),"expected":expected,"body":body})
    }

    fn submit(db: &SqliteLedger, actor: u64, pilot: bool, body: &Value) -> R<Value> {
        handle(
            db,
            actor,
            body.to_string().as_bytes(),
            EPOCH,
            pilot,
            false,
            None,
        )
    }

    fn seats(db: &SqliteLedger, epoch: &str, credential: u64) {
        db.transact(|tx| {
            let mut office = Office::get(tx)?;
            let registry = json!({
                "4":{"identity":1,"credential":credential,"epoch":epoch,"writable":true},
                "5":{"identity":1,"credential":1,"epoch":epoch,"writable":true}
            });
            tx.put(
                "office",
                "seat_registry",
                serde_json::to_vec(&registry).unwrap(),
            )?;
            office.put(tx)
        })
        .unwrap();
    }

    fn repair_fixture() -> (tempfile::TempDir, SqliteLedger) {
        let tmp = tempfile::tempdir().unwrap();
        let db = SqliteLedger::init(&tmp.path().join("db"), PROJECT).unwrap();
        db.transact(|tx| Office::default().put(tx)).unwrap();
        for (num, actor) in [(1, WORKER), (2, VERIFIER)] {
            let role = command(
                &db,
                num,
                "inbox",
                json!({"op":"inbox_role","role":actor,"active":true,"groups":["checks"]}),
            );
            submit(&db, 1, true, &role).unwrap();
        }
        seats(&db, EPOCH, 1);
        (tmp, db)
    }

    fn verify_body(ticket: u64) -> Value {
        json!({"op":"verify_repair","id":1,"ticket":ticket,"passed":false,"evidence":"isolated check"})
    }

    fn disposition(original: &Value, accepted: Option<bool>) -> Value {
        json!({"request":original["request"],"found":accepted.is_some(),"accepted":accepted})
    }

    #[test]
    fn repair_lookup_binds_initial_dispositions_without_replaying() {
        let (_tmp, db) = repair_fixture();
        for (num, body) in [
            (
                3,
                json!({"op":"register","name":"builder","capacity":1,"unit":"slot",
                "mode":"logical","online":true,"evidence":"fixture"}),
            ),
            (
                4,
                json!({"op":"fault","pool":"builder","generation":1,"cause":"offline","evidence":"fixture"}),
            ),
        ] {
            submit(&db, 1, true, &command(&db, num, "resource_center", body)).unwrap();
        }
        let delegate = command(
            &db,
            5,
            "resource_center",
            json!({"op":"delegate_repair",
            "id":1,"worker":WORKER,"verifier":VERIFIER,"evidence":"fixture"}),
        );
        let grant = submit(&db, 1, true, &delegate).unwrap()["grant"]
            .as_u64()
            .unwrap();
        let original = command(
            &db,
            6,
            "resource_center",
            json!({"op":"submit_repair","id":1,"grant":grant,"evidence":"isolated work"}),
        );
        let ticket = submit(&db, WORKER, true, &original).unwrap()["ticket"]
            .as_u64()
            .unwrap();
        let wrong = command(&db, 7, "resource_center", verify_body(ticket + 1));
        assert!(submit(&db, VERIFIER, true, &wrong).is_err());
        let mut stale = command(&db, 9, "resource_center", verify_body(ticket));
        stale["expected"] = json!(0);
        assert!(submit(&db, VERIFIER, true, &stale).is_err());
        let review = command(&db, 8, "resource_center", verify_body(ticket));
        assert_eq!(
            submit(&db, VERIFIER, true, &review).unwrap()["passed"],
            false
        );
        let before = db.head().unwrap();
        for (actor, old, outcome) in [
            (WORKER, &original, Some(true)),
            (VERIFIER, &original, None),
            (VERIFIER, &wrong, Some(false)),
            (VERIFIER, &stale, Some(false)),
            (VERIFIER, &review, Some(true)),
        ] {
            assert_eq!(
                handle(&db, actor, &wire(old), EPOCH, true, false, None).unwrap(),
                disposition(old, outcome)
            );
        }
        let mut altered = original.clone();
        altered["body"]["evidence"] = json!("other content");
        assert_eq!(
            handle(&db, WORKER, &wire(&altered), EPOCH, true, false, None).unwrap_err(),
            REPAIR_DENIED
        );
        assert_eq!(
            submit(&db, WORKER, true, &original).unwrap(),
            json!({"replay":true})
        );
        assert_eq!(db.head().unwrap(), before);

        seats(&db, EPOCH, 2);
        assert_eq!(
            query_repair(&db, WORKER, &wire(&original), EPOCH, true).unwrap_err(),
            REPAIR_DENIED
        );
        seats(&db, "new-epoch", 1);
        assert_eq!(
            query_repair(&db, VERIFIER, &wire(&review), "new-epoch", true).unwrap_err(),
            REPAIR_DENIED
        );
    }

    #[test]
    fn repair_lookup_denies_legacy_inconsistent_and_out_of_scope_receipts() {
        let (_tmp, db) = repair_fixture();
        let legacy = command(&db, 3, "resource_center", verify_body(123));
        assert!(submit(&db, VERIFIER, false, &legacy).is_err());
        let legacy_head = db.head().unwrap();
        assert!(submit(&db, VERIFIER, true, &legacy).is_err());
        assert_eq!(
            query_repair(&db, VERIFIER, &wire(&legacy), EPOCH, true).unwrap_err(),
            REPAIR_DENIED
        );
        assert_eq!(
            handle(
                &db,
                VERIFIER,
                &json!({"area":"receipt","request":legacy["request"]})
                    .to_string()
                    .into_bytes(),
                EPOCH,
                true,
                false,
                None
            )
            .unwrap(),
            json!({"actor":VERIFIER,"request":legacy["request"],"found":true,"accepted":false})
        );
        assert_eq!(db.head().unwrap(), legacy_head);

        let recorded = command(&db, 4, "resource_center", verify_body(123));
        assert!(submit(&db, VERIFIER, true, &recorded).is_err());
        let boundary_head = db.head().unwrap();
        let recorded_wire = wire(&recorded);
        assert_eq!(
            query_repair(&db, VERIFIER, &recorded_wire, EPOCH, true).unwrap(),
            disposition(&recorded, Some(false))
        );
        for (actor, pilot, readonly) in [
            (VERIFIER, false, false),
            (VERIFIER, true, true),
            (antigravity::ACTOR, true, false),
        ] {
            assert_eq!(
                handle(&db, actor, &recorded_wire, EPOCH, pilot, readonly, None).unwrap_err(),
                REPAIR_DENIED
            );
        }
        assert_eq!(db.head().unwrap(), boundary_head);

        let format_head = db.head().unwrap();
        let missing = command(&db, 5, "resource_center", verify_body(123));
        assert_eq!(
            query_repair(&db, VERIFIER, &wire(&missing), EPOCH, true).unwrap(),
            disposition(&missing, None)
        );
        for body in [
            json!({"op":"repair","id":1,"verifier":VERIFIER,"evidence":"fixture"}),
            json!({"op":"verify_repair","id":1,"ticket":123,"passed":false,"evidence":"fixture","extra":1}),
            json!({"op":"verify_repair","id":1,"ticket":123,"passed":0,"evidence":"fixture"}),
        ] {
            let mut bad = missing.clone();
            bad["body"] = body;
            assert_eq!(
                query_repair(&db, VERIFIER, &wire(&bad), EPOCH, true).unwrap_err(),
                REPAIR_DENIED
            );
        }
        let plain = std::str::from_utf8(&recorded_wire).unwrap();
        let duplicated = plain.replacen(r#""ticket":123"#, r#""ticket":123,"ticket":123"#, 1);
        assert_ne!(duplicated, plain);
        assert_eq!(
            serde_json::from_str::<Value>(&duplicated).unwrap(),
            serde_json::from_str::<Value>(plain).unwrap()
        );
        assert!(filter::strict(plain.as_bytes()).is_ok());
        assert_eq!(
            filter::strict(duplicated.as_bytes()).unwrap_err(),
            "查询字段重复或格式错误"
        );
        assert_eq!(
            query_repair(&db, VERIFIER, duplicated.as_bytes(), EPOCH, true).unwrap_err(),
            REPAIR_DENIED
        );
        assert_eq!(db.head().unwrap(), format_head);

        let orphan = command(&db, 6, "resource_center", verify_body(123));
        let orphan_key = format!("{VERIFIER}-{}", orphan["request"].as_str().unwrap());
        db.transact(|tx| {
            let original = parse(&wire(&orphan)).unwrap();
            bind_repair(
                tx,
                &orphan_key,
                (VERIFIER, 1, 1),
                EPOCH,
                &original.digest().unwrap(),
                false,
            )
        })
        .unwrap();
        let orphan_head = db.head().unwrap();
        assert_eq!(
            query_repair(&db, VERIFIER, &wire(&orphan), EPOCH, true).unwrap_err(),
            REPAIR_DENIED
        );
        assert!(submit(&db, VERIFIER, true, &orphan).is_err());
        assert_eq!(db.head().unwrap(), orphan_head);

        assert_eq!(
            query_repair(&db, VERIFIER, &recorded_wire, EPOCH, true).unwrap(),
            disposition(&recorded, Some(false))
        );
        assert_eq!(db.head().unwrap(), orphan_head);
        let key = format!("{VERIFIER}-{}", recorded["request"].as_str().unwrap());
        db.transact(|tx| {
            let raw = tx.get(REPAIR_RECEIPTS, &key)?.unwrap();
            let mut binding: RepairReceipt = serde_json::from_slice(&raw).unwrap();
            assert!(!binding.accepted);
            binding.accepted = true;
            tx.put(REPAIR_RECEIPTS, &key, serde_json::to_vec(&binding).unwrap())
        })
        .unwrap();
        let damaged_head = db.head().unwrap();
        assert_eq!(
            query_repair(&db, VERIFIER, &recorded_wire, EPOCH, true).unwrap_err(),
            REPAIR_DENIED
        );
        assert_eq!(db.head().unwrap(), damaged_head);
    }
}
