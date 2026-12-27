//! 固定岗位的本机入口。宿主独占授权、业务校验、收件和原号重放。
#[path = "ag/http.rs"]
mod http;
#[path = "ag/rpc.rs"]
mod rpc;
#[cfg(test)]
#[path = "ag/tests.rs"]
mod tests;

use serde::Deserialize;
use serde_json::{Value, json};
use std::env;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const ACTOR: u64 = 40004;
const INTERFACES: [&str; 5] = ["inbox", "decisions", "knowledge", "receipt", "action"];
const LIMIT: usize = 64 * 1024;
const INVALID: &str = "工具名或参数无效，请核对本岗工具清单";
const OFFLINE: &str = "本机宿主不可用、拒绝访问或响应无效";
const RECONNECT: &str = "请在已绑定工程根目录核对授权并重新调用 workflow_connect";
const REJECTED: &str = "本次请求已拒绝，原号回执仅指原文，勿自动补发";
const UNCERTAIN: &str = "操作未获确认，请用原请求号查询 workflow_receipt，禁止自动补发";
type Outcome = Result<Value, &'static str>;

const TOOLS: [(&str, &str); 7] = [
    (
        "workflow_connect",
        "第一步。实查本机岗位、版本、停令和待收数量，建立或重建连接，不取正文。",
    ),
    (
        "workflow_summary",
        "重新核对本岗摘要、当前版本及代次，不返回正文。",
    ),
    (
        "workflow_inbox",
        "查看本岗当前获准读取的收件、材料、轮次与预留阶段。",
    ),
    (
        "workflow_decisions",
        "查看本岗的决定申请及委托。复核须先无材料自检。",
    ),
    ("workflow_knowledge", "查看本岗当前可用的知识及其依据。"),
    (
        "workflow_receipt",
        "按原请求的小写 UUID 查本岗回执。accepted 仅表示原文是否获准登记，实际施行结果须查本岗视图。found 为假时仍待核实，勿自动补发。",
    ),
    (
        "workflow_action",
        "仅办理明确授权的本岗操作。新操作用新的小写 UUID 和刚读取的版本及代次。响应不明先查原号，禁止自动补发。",
    ),
];

// op 和 id 为公共必填字段。仅上报已有下级问题时可另传 issue。
const ACTIONS: [(&str, &[&str]); 10] = [
    ("inbox_take", &[]),
    ("inbox_claim", &["round"]),
    ("inbox_start", &["round"]),
    ("decision_vote", &["revision", "choice", "evidence"]),
    ("decision_check", &["revision", "clean"]),
    ("decision_review", &["revision", "result", "evidence"]),
    (
        "decision_delegate",
        &["revision", "parent", "to", "deadline", "budget", "options"],
    ),
    (
        "decision_reply",
        &["revision", "branch", "choice", "evidence"],
    ),
    ("decision_escalate", &["revision", "branch", "evidence"]),
    ("decision_revoke", &["revision", "branch"]),
];

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Binding {
    root: PathBuf,
    actor: u64,
    port: u16,
    seat: String,
    epoch: String,
}

fn lower_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn binding(runtime: &Path, cwd: &Path) -> Option<Binding> {
    let path = runtime.join("antigravity.json");
    if !runtime.is_absolute() || !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() > LIMIT {
        return None;
    }
    let b: Binding = serde_json::from_slice(&bytes).ok()?;
    if b.actor != ACTOR
        || b.port == 0
        || !lower_hex(&b.seat, 64)
        || !lower_hex(&b.epoch, 24)
        || !b.root.is_absolute()
        || !b.root.is_dir()
        || b.root.canonicalize().ok()? != cwd.canonicalize().ok()?
    {
        return None;
    }
    Some(b)
}

fn fields(v: &Value, allowed: &[&str]) -> bool {
    v.as_object()
        .is_some_and(|o| o.keys().all(|k| allowed.contains(&k.as_str())))
}

fn uuid(v: &Value) -> bool {
    v.as_str().is_some_and(|s| {
        s.len() == 36
            && s.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_digit() || matches!(b, b'a'..=b'f')
                }
            })
    })
}

fn area(body: &Value) -> Option<&'static str> {
    let op = body["op"].as_str()?;
    let (_, required) = ACTIONS.iter().find(|(name, _)| *name == op)?;
    if !body["id"].is_u64() || !required.iter().all(|key| body.get(*key).is_some()) {
        return None;
    }
    for (key, val) in body.as_object()? {
        let k = key.as_str();
        if matches!(k, "op" | "id") {
            continue;
        }
        if !(required.contains(&k) || op == "decision_escalate" && k == "issue") {
            return None;
        }
        let valid = match k {
            "clean" => val.is_boolean(),
            "choice" | "evidence" => val.is_string(),
            "result" => matches!(val.as_str(), Some("pass" | "missing" | "return")),
            "options" => val
                .as_array()
                .is_some_and(|v| v.iter().all(Value::is_string)),
            _ => val.is_u64(),
        };
        if !valid {
            return None;
        }
    }
    Some(if op.starts_with("inbox_") {
        "inbox"
    } else {
        "decisions"
    })
}

fn observe(stdio: bool, post: &mut impl FnMut(Value) -> Outcome) -> Outcome {
    let surface = if stdio {
        "antigravity.stdio"
    } else {
        "antigravity.local"
    };
    let s = post(
        json!({"area":"summary","body":{"protocol":1,"surface":surface,"capability":"observe"}}),
    )?;
    if s["actor"] != ACTOR
        || s["protocol"] != 1
        || !s["version"].is_u64()
        || !s["paused"].is_boolean()
        || !s["pending"].is_u64()
        || !s["interfaces"].as_array().is_some_and(|names| {
            names.len() == INTERFACES.len()
                && INTERFACES.iter().all(|key| names.iter().any(|n| n == *key))
        })
    {
        return Err(OFFLINE);
    }
    Ok(s)
}

fn view(post: &mut impl FnMut(Value) -> Outcome) -> Outcome {
    let v = post(json!({"area":"view"}))?;
    if v["actor"] != ACTOR
        || !v["version"].is_u64()
        || !v["inbox"]["messages"].is_array()
        || !v["inbox"]["roles"].is_array()
        || !v["decisions"]["decisions"].is_array()
        || !v["decisions"]["knowledge"].is_array()
        || v.get("board").is_some()
        || v.get("gateway").is_some()
    {
        return Err(OFFLINE);
    }
    Ok(v)
}

fn execute(
    name: &str,
    args: &Value,
    epoch: &str,
    stdio: bool,
    mut post: impl FnMut(Value) -> Outcome,
) -> Outcome {
    match name {
        "workflow_connect" | "workflow_summary" if fields(args, &[]) => {
            let s = observe(stdio, &mut post)?;
            let transport = if stdio { "stdio" } else { "local" };
            Ok(
                json!({"actor":ACTOR,"version":s["version"],"protocol":1,"paused":s["paused"],
                "pending":s["pending"],"epoch":epoch,"tools":TOOLS.map(|(name,_)|name),
                "interfaces":INTERFACES, "transport":transport}),
            )
        }
        "workflow_inbox" | "workflow_decisions" | "workflow_knowledge" if fields(args, &[]) => {
            let v = view(&mut post)?;
            let key = name.trim_start_matches("workflow_");
            let data = if key == "inbox" {
                &v[key]
            } else {
                &v["decisions"][key]
            };
            Ok(json!({"actor":ACTOR,"version":v["version"],"epoch":epoch,(key):data}))
        }
        "workflow_receipt" if fields(args, &["request"]) && uuid(&args["request"]) => {
            let request = &args["request"];
            let r = post(json!({"area":"receipt","request":request}))?;
            if r["actor"] != ACTOR
                || r["request"] != *request
                || !matches!(
                    (r["found"].as_bool(), r.get("accepted")),
                    (Some(true), Some(Value::Bool(_))) | (Some(false), Some(Value::Null))
                )
            {
                return Err(OFFLINE);
            }
            Ok(
                json!({"actor":ACTOR,"epoch":epoch,"request":request,"found":r["found"],"accepted":r["accepted"]}),
            )
        }
        "workflow_action"
            if fields(args, &["request", "expected", "epoch", "body"])
                && uuid(&args["request"])
                && args["expected"].is_u64() =>
        {
            if args["epoch"] != epoch {
                return Err(RECONNECT);
            }
            let area = area(&args["body"]).ok_or(INVALID)?;
            // 一次性 CLI 没有已握手的会话。发写请求前先确认凭据所属岗位。
            if !stdio {
                observe(false, &mut post)?;
            }
            let mut reply = post(json!({"area":area,"request":args["request"],
                "expected":args["expected"],"body":args["body"]}))
            .map_err(|error| {
                if error == REJECTED {
                    REJECTED
                } else {
                    UNCERTAIN
                }
            })?;
            if !reply.is_object()
                || !fields(
                    &reply,
                    &[
                        "replay", "id", "taken", "round", "phase", "received", "clean", "revision",
                        "reviewer", "branch", "late", "applied", "issue", "answered", "revoked",
                    ],
                )
            {
                return Err(UNCERTAIN);
            }
            reply["actor"] = json!(ACTOR);
            reply["epoch"] = json!(epoch);
            reply["request"] = args["request"].clone();
            Ok(reply)
        }
        _ => Err(INVALID),
    }
}

struct Bridge {
    runtime: PathBuf,
    stdio: bool,
    connected: Option<Binding>,
}

impl Bridge {
    fn call(&mut self, call: &Value) -> Outcome {
        if !fields(call, &["name", "arguments"]) {
            return Err(INVALID);
        }
        let name = call["name"].as_str().ok_or(INVALID)?;
        let args = call.get("arguments").cloned().unwrap_or_else(|| json!({}));
        let current = env::current_dir()
            .ok()
            .and_then(|cwd| binding(&self.runtime, &cwd));
        if current.is_none() || current != self.connected || name == "workflow_connect" {
            self.connected = None;
        }
        let b = current.ok_or(RECONNECT)?;
        if self.stdio && self.connected.is_none() && name != "workflow_connect" {
            return Err(RECONNECT);
        }
        let result = execute(name, &args, &b.epoch, self.stdio, |req| http::post(&b, req))?;
        if self.stdio && name == "workflow_connect" {
            self.connected = Some(b);
        }
        Ok(result)
    }
}

fn run() -> Result<(), &'static str> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let [flag, path, mode] = args.as_slice() else {
        return Err(INVALID);
    };
    if flag != "--runtime" {
        return Err(INVALID);
    }
    let mut bridge = Bridge {
        runtime: PathBuf::from(path),
        stdio: mode == "stdio",
        connected: None,
    };
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let call = match mode.to_str() {
        Some("stdio") => return rpc::serve(&mut bridge, input, output).map_err(|_| OFFLINE),
        Some("connect") => json!({"name":"workflow_connect"}),
        Some("call") => {
            let mut bytes = Vec::new();
            input
                .by_ref()
                .take((LIMIT + 1) as u64)
                .read_to_end(&mut bytes)
                .map_err(|_| INVALID)?;
            if bytes.len() > LIMIT {
                return Err(INVALID);
            }
            serde_json::from_slice(&bytes).map_err(|_| INVALID)?
        }
        _ => return Err(INVALID),
    };
    let result = bridge.call(&call)?;
    writeln!(output, "{result}").map_err(|_| OFFLINE)
}

fn main() -> ExitCode {
    if let Err(reason) = run() {
        let _ = writeln!(io::stdout().lock(), "{}", json!({"error": reason}));
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    }
}
