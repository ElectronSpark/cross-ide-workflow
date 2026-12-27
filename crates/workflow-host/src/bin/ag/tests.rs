use super::*;

const UUID: &str = "12345678-1234-4567-890a-1234567890ab";
const EPOCH: &str = "00112233445566778899aabb";

#[test]
fn private_binding_requires_this_root_and_actor() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let path = root.join("antigravity.json");
    let child = root.join("child");
    fs::create_dir(&child).unwrap();
    assert!(binding(root, root).is_none());
    let record = json!({"root":root,"actor":ACTOR,"port":1234,"seat":"a".repeat(64),"epoch":EPOCH});
    let write = |data: &Value| fs::write(&path, data.to_string()).unwrap();
    write(&record);
    assert!(binding(root, root).is_some());
    assert!(binding(root, &child).is_none());
    for (field, value) in [
        ("actor", json!(1)),
        ("port", json!(0)),
        ("epoch", json!("old")),
        ("seat", json!("A".repeat(64))),
        ("seat", json!(format!("{}\r\n", "a".repeat(62)))),
        ("access", json!("override")),
        ("root", json!(".")),
    ] {
        let mut bad = record.clone();
        bad[field] = value;
        write(&bad);
        assert!(binding(root, root).is_none());
    }
}

fn summary() -> Value {
    json!({"actor":ACTOR,"protocol":1,"version":15,"paused":false,"pending":1,
        "interfaces":INTERFACES,"extra":"private"})
}

fn snapshot() -> Value {
    json!({"actor":ACTOR,"version":15,"inbox":{"messages":[{"material":"private"}],"roles":[]},
        "decisions":{"decisions":[{"id":2}],"knowledge":[{"id":3}]}})
}

#[test]
fn handshake_requires_complete_interfaces_without_reading_material() {
    for (stdio, surface) in [(true, "antigravity.stdio"), (false, "antigravity.local")] {
        let mut calls = vec![];
        let result = execute("workflow_connect", &json!({}), EPOCH, stdio, |req| {
            calls.push(req);
            Ok(summary())
        })
        .unwrap();
        assert_eq!(
            calls,
            [
                json!({"area":"summary","body":{"protocol":1,"capability":"observe","surface":surface}})
            ]
        );
        assert_eq!(result["tools"].as_array().unwrap().len(), 7);
        assert_eq!(result["interfaces"], json!(INTERFACES));
        assert_eq!(result["transport"], if stdio { "stdio" } else { "local" });
        assert!(!result.to_string().contains("private"));
    }
    for (key, val) in [
        ("version", json!("15")),
        ("actor", json!(42)),
        ("interfaces", Value::Null),
        (
            "interfaces",
            json!(["inbox", "decisions", "knowledge", "receipt"]),
        ),
        (
            "interfaces",
            json!(["inbox", "decisions", "knowledge", "receipt", "receipt"]),
        ),
    ] {
        let mut bad = summary();
        bad[key] = val;
        assert!(
            execute("workflow_connect", &json!({}), EPOCH, true, |_| Ok(
                bad.clone()
            ))
            .is_err()
        );
    }
    let data = execute("workflow_knowledge", &json!({}), EPOCH, true, |_| {
        Ok(snapshot())
    })
    .unwrap();
    assert_eq!(
        data,
        json!({"actor":ACTOR,"version":15,"epoch":EPOCH,"knowledge":[{"id":3}]})
    );
}

#[test]
fn deny_identity_overrides_other_ops_stale_epoch_and_no_retry() {
    let args =
        json!({"request":UUID,"epoch":EPOCH,"expected":15,"body":{"op":"inbox_take","id":1}});
    for bad in [
        json!({"op":"inbox_take","actor":1,"id":1}),
        json!({"op":"inbox_take ","id":1}),
        json!({"op":"inbox_claim","id":1}),
        json!({"op":"decision_review","id":1,"revision":1,"result":"pass","evidence":{"seat":"override"}}),
        json!({"op":"decision_accept","id":1,"revision":1}),
        json!({"op":"codex_budget","id":1}),
    ] {
        assert!(area(&bad).is_none());
    }
    for (key, val) in [
        ("actor", json!(1)),
        ("seat", json!("key")),
        ("area", json!("board")),
        ("epoch", json!("old")),
        ("request", json!("-".repeat(36))),
        ("request", json!(UUID.to_ascii_uppercase())),
    ] {
        let mut bad = args.clone();
        bad[key] = val;
        assert!(execute("workflow_action", &bad, EPOCH, false, |_| panic!()).is_err());
    }
    let mut n = 0;
    let outcome = execute("workflow_action", &args, EPOCH, false, |req| {
        n += 1;
        if n == 1 {
            return Ok(summary());
        }
        assert_eq!(
            req,
            json!({"area":"inbox","request":UUID,"expected":15,"body":args["body"]})
        );
        Err("private")
    });
    assert_eq!(n, 2);
    assert_eq!(outcome, Err(UNCERTAIN));
    let denied = execute("workflow_action", &args, EPOCH, true, |_| Err(REJECTED));
    assert_eq!(denied, Err("本次请求已拒绝，原号回执仅指原文，勿自动补发"));
    let outcome = execute("workflow_action", &args, EPOCH, false, |req| {
        assert_eq!(req["area"], "summary");
        Ok(json!({"actor":42,"protocol":1,"version":15,"paused":false,"pending":1}))
    });
    assert!(outcome.is_err());
}

#[test]
fn receipt_is_scoped_by_actor_and_original_request() {
    let uppercase = json!({"request":UUID.to_ascii_uppercase()});
    assert_eq!(
        execute("workflow_receipt", &uppercase, EPOCH, true, |_| panic!()),
        Err(INVALID)
    );
    let args = json!({"request":UUID});
    let read = |result: Value| {
        execute("workflow_receipt", &args, EPOCH, true, |req| {
            assert_eq!(req, json!({"area":"receipt","request":UUID}));
            Ok(result.clone())
        })
    };
    let ok = json!({"actor":ACTOR,"request":UUID,"found":true,"accepted":false,"extra":"private"});
    assert!(!read(ok.clone()).unwrap().to_string().contains("private"));
    for (key, val) in [
        ("actor", json!(1)),
        ("request", json!("other")),
        ("found", json!(false)),
    ] {
        let mut bad = ok.clone();
        bad[key] = val;
        assert!(read(bad).is_err());
    }
}

#[test]
fn negotiation_lists_the_same_tools_and_blocks_preconnect() {
    for version in ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"] {
        let mut bridge = Bridge {
            runtime: PathBuf::new(),
            stdio: true,
            connected: None,
        };
        let stream = [
            json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":version,
                "capabilities":{},"clientInfo":{"name":"test","version":"1"}}}),
            json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"workflow_inbox"}}),
        ].map(|v|format!("{v}\n")).concat();
        let mut out = Vec::new();
        rpc::serve(&mut bridge, stream.as_bytes(), &mut out).unwrap();
        let replies: Vec<Value> = serde_json::Deserializer::from_slice(&out)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(replies.len(), 4);
        assert_eq!(replies[0]["result"]["protocolVersion"], version);
        assert_eq!(replies[1]["error"]["code"], -32002);
        let tools = replies[2]["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 7);
        for (entry, (name, _)) in tools.iter().zip(TOOLS) {
            assert_eq!(entry["name"], name);
            assert_eq!(entry["inputSchema"]["additionalProperties"], false);
        }
        assert_eq!(replies[3]["result"]["isError"], true);
    }
}
