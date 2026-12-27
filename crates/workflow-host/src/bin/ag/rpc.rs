//! 单个 stdio 管道对应一个 MCP 生命周期及一个可重新核验的岗位。
use super::{ACTIONS, Bridge, LIMIT, TOOLS, Value, fields, json};
use std::io::{self, BufRead, Read, Write};

const VERSIONS: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

fn schema(name: &str) -> Value {
    let request = json!({"type":"string","description":"请求号须为 8-4-4-4-12 格式的小写 UUID",
        "pattern":"^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$"});
    let mut schema = json!({"type":"object","properties":{},"additionalProperties":false});
    match name {
        "workflow_receipt" => {
            schema["required"] = json!(["request"]);
            schema["properties"]["request"] = request;
        }
        "workflow_action" => {
            let number = json!({"type":"integer","minimum":0});
            let descriptions = ACTIONS.map(|(op, extras)| {
                let mut keys = vec!["id"];
                keys.extend_from_slice(extras);
                format!("{op}({})", keys.join(","))
            });
            let description = format!(
                "按 op 填写所列字段。deadline 是 Unix 秒，decision_escalate 可另带 issue。{}",
                descriptions.join("，")
            );
            schema["required"] = json!(["request", "expected", "epoch", "body"]);
            schema["properties"] = json!({
                "request":request,
                "expected":{"type":"integer","minimum":0,"description":"本次操作所依据的 version"},
                "epoch":{"type":"string","description":"本次连接核实的 24 位十六进制 epoch"},
                "body":{"type":"object","description":description,"additionalProperties":false,"required":["op","id"],
                    "properties":{
                        "op":{"type":"string","enum":ACTIONS.map(|(name, _)|name)},
                        "id":number,"round":number,"revision":number,"parent":number,"branch":number,
                        "to":number,"deadline":number,"budget":number,"issue":number,
                        "clean":{"type":"boolean","description":"如实报告复核前是否未接触材料"},
                        "result":{"type":"string","enum":["pass","missing","return"]},
                        "choice":{"type":"string"},"evidence":{"type":"string"},
                        "options":{"type":"array","items":{"type":"string"}}}}
            });
        }
        _ => {}
    }
    schema
}

fn tools() -> Value {
    json!({"tools":TOOLS.map(|(name, description)| json!({
        "name":name,"description":description,"inputSchema":schema(name),
        "annotations":{"readOnlyHint":name!="workflow_action","openWorldHint":false}
    }))})
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

#[derive(Default)]
struct Session {
    protocol: Option<&'static str>,
    ready: bool,
}

impl Session {
    fn handle(&mut self, bridge: &mut Bridge, line: &[u8]) -> Option<Value> {
        let Ok(req) = serde_json::from_slice::<Value>(line) else {
            return Some(error(&Value::Null, -32700, "Parse error"));
        };
        let invalid = || Some(error(&Value::Null, -32600, "Invalid request"));
        let Some(method) = req["method"].as_str() else {
            return invalid();
        };
        if req["jsonrpc"] != "2.0" || !fields(&req, &["jsonrpc", "id", "method", "params"]) {
            return invalid();
        }
        let empty = json!({});
        let params = req.get("params").unwrap_or(&empty);
        let meta = params.get("_meta").is_none_or(Value::is_object);
        let no_args = meta && fields(params, &["_meta"]);
        let Some(id) = req.get("id") else {
            if method == "notifications/initialized" && self.protocol.is_some() && no_args {
                self.ready = true;
            }
            return None;
        };
        if !(id.is_i64() || id.is_u64() || id.as_str().is_some_and(|s| s.len() <= 128)) {
            return invalid();
        }
        let bad_params = || Some(error(id, -32602, "Invalid params"));
        let result = match method {
            "ping" if no_args => empty,
            "ping" => return bad_params(),
            "initialize" if self.protocol.is_none() => {
                let Some(version) = VERSIONS
                    .into_iter()
                    .find(|v| params["protocolVersion"] == *v)
                else {
                    return bad_params();
                };
                if !meta
                    || !fields(
                        params,
                        &["protocolVersion", "clientInfo", "capabilities", "_meta"],
                    )
                    || !params["capabilities"].is_object()
                    || !params["clientInfo"]["name"].is_string()
                    || !params["clientInfo"]["version"].is_string()
                {
                    return bad_params();
                }
                self.protocol = Some(version);
                json!({"protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},
                    "serverInfo":{"name":"workflow-antigravity","version":env!("CARGO_PKG_VERSION")}})
            }
            "initialize" => return invalid(),
            _ if !self.ready => return Some(error(id, -32002, "Not initialized")),
            "tools/list" if no_args => tools(),
            "tools/list" => return bad_params(),
            "tools/call" => {
                if !meta
                    || !fields(params, &["name", "arguments", "_meta"])
                    || !TOOLS.iter().any(|(name, _)| params["name"] == *name)
                    || params.get("arguments").is_some_and(|v| !v.is_object())
                {
                    return bad_params();
                }
                let mut call = params.clone();
                call.as_object_mut()?.remove("_meta");
                match bridge.call(&call) {
                    Ok(data) => {
                        let mut result = json!({"isError":false,"content":[{"type":"text","text":data.to_string()}]});
                        if matches!(self.protocol, Some("2025-06-18" | "2025-11-25")) {
                            result["structuredContent"] = data;
                        }
                        result
                    }
                    Err(reason) => {
                        json!({"isError":true,"content":[{"type":"text","text":reason}]})
                    }
                }
            }
            _ => return Some(error(id, -32601, "Method not found")),
        };
        Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
    }
}

pub(super) fn serve(
    bridge: &mut Bridge,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let mut session = Session::default();
    let mut line = Vec::new();
    loop {
        line.clear();
        let n = input
            .by_ref()
            .take((LIMIT + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if n == 0 {
            return Ok(());
        }
        if n > LIMIT || !line.ends_with(b"\n") {
            writeln!(output, "{}", error(&Value::Null, -32600, "Invalid frame"))?;
            return output.flush();
        }
        if let Some(response) = session.handle(bridge, &line) {
            writeln!(output, "{response}")?;
            output.flush()?;
        }
    }
}
