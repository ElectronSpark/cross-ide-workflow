//! 单个 stdio 客户端的只读代理。只有宿主持有业务状态和席位授权。
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::env;
use std::io::{self, BufRead, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

const MCP: &str = "2025-06-18";
const TOOL: &str = "workflow_summary";
const BODY: &str =
    r#"{"area":"summary","body":{"protocol":1,"surface":"mcp.stdio","capability":"observe"}}"#;
const LIMIT: usize = 16 * 1024;
const TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Deserialize)]
struct Reply {
    ok: bool,
    result: Summary,
}

// 重新序列化这五个字段。宿主新增字段不自动对外开放。
#[derive(Deserialize, Serialize)]
struct Summary {
    protocol: u64,
    actor: u64,
    version: u64,
    paused: bool,
    pending: u64,
}

fn decode(bytes: &[u8]) -> Option<Summary> {
    let i = bytes.windows(4).position(|w| w == b"\r\n\r\n")?;
    let mut headers = std::str::from_utf8(&bytes[..i]).ok()?.split("\r\n");
    if !headers.next()?.starts_with("HTTP/1.1 200 ") {
        return None;
    }
    let body = &bytes[i + 4..];
    let mut length = None;
    let mut mime = None;
    for h in headers {
        let (key, value) = h.split_once(':')?;
        match key.to_ascii_lowercase().as_str() {
            "content-length" if length.is_none() => {
                length = Some(value.trim().parse::<usize>().ok()?)
            }
            "content-type" if mime.is_none() => mime = Some(value.split(';').next()?.trim()),
            "content-type" | "content-length" | "transfer-encoding" | "content-encoding" => {
                return None;
            }
            _ => {}
        }
    }
    if length? != body.len() || !mime?.eq_ignore_ascii_case("application/json") {
        return None;
    }
    let reply: Reply = serde_json::from_slice(body).ok()?;
    (reply.ok && reply.result.protocol == 1).then_some(reply.result)
}

fn valid_seat(seat: &str) -> bool {
    seat.len() == 64
        && seat
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn observe() -> Option<Summary> {
    let port = env::var("WORKFLOW_PORT").ok()?.parse::<u16>().ok()?;
    let seat = env::var("WORKFLOW_SEAT").ok()?;
    if port == 0 || !valid_seat(&seat) {
        return None;
    }
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&addr, TIMEOUT).ok()?;
    stream.set_write_timeout(Some(TIMEOUT)).ok()?;
    write!(
        stream,
        "POST /api/team HTTP/1.1\r\nHost: {addr}\r\nOrigin: http://{addr}\r\n\
        X-Workflow-Seat: {seat}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\
        Connection: close\r\n\r\n{BODY}",
        BODY.len()
    )
    .ok()?;
    let start = Instant::now();
    let mut bytes = [0; LIMIT + 1];
    let mut used = 0;
    while used <= LIMIT {
        stream
            .set_read_timeout(Some(TIMEOUT.checked_sub(start.elapsed())?))
            .ok()?;
        let n = stream.read(&mut bytes[used..]).ok()?;
        if n == 0 {
            return decode(&bytes[..used]);
        }
        used += n;
    }
    None
}

#[derive(PartialEq, Eq)]
enum Phase {
    New,
    Negotiated,
    Ready,
}

fn error(id: &Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

fn fields(v: &Value, allowed: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
}

fn handle(phase: &mut Phase, line: &[u8], read: impl FnOnce() -> Option<Summary>) -> Option<Value> {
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
    let meta_ok = params.get("_meta").is_none_or(Value::is_object);
    let no_args = meta_ok && fields(params, &["_meta"]);
    let Some(id) = req.get("id") else {
        if method == "notifications/initialized" && *phase == Phase::Negotiated && no_args {
            *phase = Phase::Ready;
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
        "initialize" if *phase == Phase::New => {
            if !meta_ok
                || !fields(
                    params,
                    &["protocolVersion", "clientInfo", "capabilities", "_meta"],
                )
                || params["protocolVersion"] != MCP
                || !params["capabilities"].is_object()
                || !params["clientInfo"]["name"].is_string()
                || !params["clientInfo"]["version"].is_string()
            {
                return bad_params();
            }
            *phase = Phase::Negotiated;
            json!({"protocolVersion":MCP,"capabilities":{"tools":{"listChanged":false}},
                "serverInfo":{"name":"workflow-mcp","version":env!("CARGO_PKG_VERSION")}})
        }
        "initialize" => return invalid(),
        _ if *phase != Phase::Ready => return Some(error(id, -32002, "Not initialized")),
        "tools/list" if no_args => json!({"tools":[{
            "name":TOOL,"description":"读取当前席位的本机工作流摘要",
            "inputSchema":{"type":"object","properties":{},"additionalProperties":false},
            "annotations":{"readOnlyHint":true,"openWorldHint":false}
        }]}),
        "tools/list" => return bad_params(),
        "tools/call" => {
            if !meta_ok
                || !fields(params, &["name", "arguments", "_meta"])
                || params["name"] != TOOL
                || params.get("arguments").is_some_and(|v| v != &empty)
            {
                return bad_params();
            }
            match read() {
                Some(summary) => {
                    let data = json!(summary);
                    json!({"isError":false,"structuredContent":data,"content":[{"type":"text","text":data.to_string()}]})
                }
                None => {
                    json!({"isError":true,"content":[{"type":"text","text":"本机宿主离线、拒绝访问或响应无效"}]})
                }
            }
        }
        _ => return Some(error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn serve(mut input: impl BufRead, mut output: impl Write) -> io::Result<()> {
    let mut phase = Phase::New;
    let mut line = Vec::new();
    loop {
        line.clear();
        let size = input
            .by_ref()
            .take((LIMIT + 1) as u64)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            return Ok(());
        }
        // 超长帧后直接断开，避免将尾部误作第二条指令。
        if size > LIMIT || !line.ends_with(b"\n") {
            writeln!(output, "{}", error(&Value::Null, -32600, "Invalid frame"))?;
            return output.flush();
        }
        if let Some(response) = handle(&mut phase, &line, observe) {
            writeln!(output, "{response}")?;
            output.flush()?;
        }
    }
}

fn main() -> io::Result<()> {
    serve(io::stdin().lock(), io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rpc(phase: &mut Phase, method: &str, params: Value) -> Value {
        let line = json!({"jsonrpc":"2.0","method":method,"params":params,"id":"x"});
        handle(phase, line.to_string().as_bytes(), || {
            panic!("unexpected host access")
        })
        .unwrap()
    }

    #[test]
    fn requires_exact_protocol_and_notification() {
        let p = &mut Phase::New;
        let mut init = json!({"protocolVersion":"other","clientInfo":{"name":"test","version":"1"},"capabilities":{}});
        assert_eq!(rpc(p, "initialize", init.clone())["error"]["code"], -32602);
        assert!(rpc(p, "tools/list", json!({}))["error"].is_object());
        init["protocolVersion"] = json!(MCP);
        assert_eq!(rpc(p, "initialize", init)["result"]["protocolVersion"], MCP);
        assert!(rpc(p, "tools/list", json!({}))["error"].is_object());
        assert!(
            handle(
                p,
                br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
                || panic!()
            )
            .is_none()
        );
        assert_eq!(rpc(p, "ping", json!({}))["result"], json!({}));
        let list = rpc(p, "tools/list", json!({}));
        let tools = list["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0]["name"], TOOL);
    }

    #[test]
    fn rejects_writes_parameters_and_invalid_seats() {
        let p = &mut Phase::Ready;
        for args in [
            json!({"name":"write"}),
            json!({"name":TOOL,"arguments":{"op":"send"}}),
            json!({"name":TOOL,"seat":"override"}),
            json!({"name":TOOL,"arguments":null}),
        ] {
            assert_eq!(rpc(p, "tools/call", args)["error"]["code"], -32602);
        }
        assert_eq!(rpc(p, "write", json!({}))["error"]["code"], -32601);
        assert!(valid_seat(&"a".repeat(64)));
        assert!(!valid_seat(&"A".repeat(64)));
        assert!(!valid_seat(&"a".repeat(63)));
        assert!(!valid_seat(&format!("{}\r\n", "a".repeat(62))));
    }

    fn response(body: &Value) -> String {
        let data = body.to_string();
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json; charset=utf-8\r\nContent-Length: {}\r\n\r\n{data}",
            data.len()
        )
    }

    #[test]
    fn fresh_read_only_and_no_unfiltered_fields() {
        let p = &mut Phase::Ready;
        let call = br#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"workflow_summary","arguments":{}}}"#;
        let mut body = json!({"ok":true,"result":{"protocol":1,"actor":9,"version":52,"paused":true,"pending":2,"extra":"private"}});
        let bytes = response(&body);
        let result = handle(p, call, || decode(bytes.as_bytes())).unwrap();
        assert_eq!(
            result["result"]["structuredContent"],
            json!({"protocol":1,"actor":9,"version":52,"paused":true,"pending":2})
        );
        assert!(!result.to_string().contains("private"));
        let offline = handle(p, call, || None).unwrap();
        assert_eq!(offline["result"]["isError"], true);
        assert!(offline["result"].get("structuredContent").is_none());
        assert!(decode(bytes.replace("200 OK", "403 Forbidden").as_bytes()).is_none());
        assert!(decode(&bytes.as_bytes()[..bytes.len() - 1]).is_none());
        body["result"]["protocol"] = json!(2);
        assert!(decode(response(&body).as_bytes()).is_none());
        body["result"]["protocol"] = json!(1);
        body["result"]["pending"] = json!("private");
        assert!(decode(response(&body).as_bytes()).is_none());
    }

    #[test]
    fn frame_limit_disconnects_before_trailing_request() {
        let mut input = vec![b' '; LIMIT + 1];
        input.extend_from_slice(b"\n{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"ping\"}\n");
        let mut out = Vec::new();
        serve(&input[..], &mut out).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&out).unwrap()["error"]["code"],
            -32600
        );
    }
}
