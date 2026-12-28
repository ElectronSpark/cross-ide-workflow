use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Component, Path};
use std::time::{Duration, Instant};

const PROJECT: &str = "workflow-35";
const FORMAL_PORT: u16 = 17836;
const MAX_CONFIG: u64 = 1024 * 1024;
const MAX_BODY: usize = 64 * 1024;
const MAX_RESPONSE: usize = 32 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(100);
const INVALID: &str = "本机工作台响应无效或未授权";
const UNCONFIRMED: &str = "本机动作未确认。保留 pending 并按请求号核对原操作";

#[derive(Deserialize)]
struct Config {
    format: u32,
    root: String,
    mode: String,
    port: u16,
    access: String,
}

pub struct Client {
    config: Config,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Submission {
    Confirmed,
    ChangedBeforeSend,
    StaleClose,
}

pub fn open(home: &Path, root: &Path, mode: &str, port: u16) -> Result<Client, String> {
    if !(matches!((mode, port), ("selfhost", FORMAL_PORT))
        || mode == "pilot" && port >= 1024 && port != FORMAL_PORT)
    {
        return Err("运行模式与回环端口不匹配".into());
    }
    plain_dir(home)?;
    let config_path = home.join("config.json");
    if !metadata(&config_path)?.is_file() {
        return Err("工作台配置须为普通文件".into());
    }
    let mut bytes = Vec::new();
    File::open(config_path)
        .and_then(|file| file.take(MAX_CONFIG + 1).read_to_end(&mut bytes))
        .map_err(|_| "无法读取工作台配置")?;
    if bytes.len() as u64 > MAX_CONFIG {
        return Err("工作台配置过长".into());
    }
    let config: Config = serde_json::from_slice(&bytes).map_err(|_| "工作台配置无效")?;
    if config.format != 1
        || config.mode != mode
        || config.port != port
        || !valid_secret(&config.access)
        || canonical_root(Path::new(&config.root))? != canonical_root(root)?
    {
        return Err("本机工作台配置与指定工程、端口或模式不匹配".into());
    }
    Ok(Client { config })
}

impl Client {
    pub fn status(&self) -> Result<Value, String> {
        self.read_status().map(|(snapshot, _token)| snapshot)
    }

    pub fn submit(
        &self,
        dir: &Path,
        s: &Value,
        action: &Value,
        watch: bool,
    ) -> Result<Submission, String> {
        plain_dir(dir)?;
        let pending = dir.join("pending");
        match fs::symlink_metadata(&pending) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            _ => return Err(UNCONFIRMED.into()),
        }

        let (path, area, op) = action_route(action)?;
        let (fresh, token) = self.read_status()?;
        // This is the only retryable preflight race. No request number or
        // pending entry exists yet. Never infer it from a later status read.
        if watch
            && let (Some(old), Some(new)) = (
                s["team"]["version"].as_u64(),
                fresh["team"]["version"].as_u64(),
            )
            && new > old
            && s["runtime"] == fresh["runtime"]
            && s["team"]["gateway"]["epoch"] == fresh["team"]["gateway"]["epoch"]
            && s["build"] == fresh["build"]
            && s["baseline"] == fresh["baseline"]
            && s["pid"] == fresh["pid"]
        {
            return Ok(Submission::ChangedBeforeSend);
        }
        let version = preflight(s, &fresh, area, op, &action["body"])?;
        let request = request_id()?;
        let envelope = if let Some(area) = area {
            json!({"request": request, "area": area, "expected": version, "body": action["body"]})
        } else {
            let mut body = action["body"].clone();
            body["request"] = json!(request);
            body
        };
        let payload = serde_json::to_vec(&envelope).map_err(|_| "本机动作编码失败")?;
        if payload.len() > MAX_BODY {
            return Err("本机动作内容过长".into());
        }
        let audit = json!({"request": request, "area": area, "op": op, "expected": version,
            "digest":workflow_host::bootstrap::controller_digest(area.is_some(),&payload)?,
            "epoch":fresh["team"]["gateway"]["epoch"],"build":fresh["build"],
            "payload_sha256": format!("{:x}", Sha256::digest(&payload))});
        let mut file = File::create_new(&pending).map_err(|_| UNCONFIRMED)?;
        let audit = serde_json::to_vec(&audit).map_err(|_| UNCONFIRMED)?;
        file.write_all(&audit)
            .and_then(|()| file.sync_all())
            .map_err(|_| UNCONFIRMED)?;
        drop(file);
        sync_dir(dir).map_err(|_| UNCONFIRMED)?;

        if !absent(&dir.join("STOP")) {
            return Err(UNCONFIRMED.into());
        }
        let response = self
            .exchange(path, Some((&token, &payload)))
            .map_err(|_| UNCONFIRMED)?;
        let watch_close = watch && area == Some("sprint") && op == "close";
        if watch_close {
            if fresh["build"] != s["build"]
                || fresh["baseline"] != s["baseline"]
                || fresh["pid"] != s["pid"]
            {
                return Err(UNCONFIRMED.into());
            }
            if let Ok((409, rejection)) = decode_response(&response) {
                self.archive_stale_close(dir, &fresh, &envelope, &audit, rejection)
                    .map_err(|_| UNCONFIRMED)?;
                return Ok(Submission::StaleClose);
            }
            let id = envelope["body"]["id"]
                .as_u64()
                .filter(|id| *id > 0)
                .ok_or(UNCONFIRMED)?;
            let version = envelope["body"]["version"]
                .as_u64()
                .and_then(|v| v.checked_add(1))
                .ok_or(UNCONFIRMED)?;
            let event = fresh["team"]["sprint"]["events"]
                .as_array()
                .ok_or(UNCONFIRMED)?
                .len()
                + 1;
            let expected = json!({"ok":true, "result":{"id":id,"version":version,"event":event}});
            if !exact_success(&response, &expected) || !can_confirm(dir, &request, &audit) {
                return Err(UNCONFIRMED.into());
            }
        } else {
            let reply = decode_success(&response).map_err(|_| UNCONFIRMED)?;
            let confirmed = if area.is_some() {
                reply.get("result").is_some() && reply["result"]["replay"] != true
            } else {
                reply["action"].as_str().is_some()
            };
            if reply["ok"] != true || !confirmed {
                return Err(UNCONFIRMED.into());
            }
        }

        // Link the confirmed record before removing the cross-process send gate.
        // On interruption between these operations, pending still blocks writing.
        let record = dir.join(format!("action-{request}.json"));
        fs::hard_link(&pending, record).map_err(|_| UNCONFIRMED)?;
        sync_dir(dir).map_err(|_| UNCONFIRMED)?;
        if watch_close && !can_confirm(dir, &request, &audit) {
            return Err(UNCONFIRMED.into());
        }
        fs::remove_file(pending).map_err(|_| UNCONFIRMED)?;
        Ok(Submission::Confirmed)
    }

    // Only the live POST can prove WHY a matching negative receipt exists.
    // A restart, lost response or digest-only lookup cannot supply that proof.
    fn archive_stale_close(
        &self,
        dir: &Path,
        before: &Value,
        envelope: &Value,
        audit: &[u8],
        rejection: &str,
    ) -> Result<(), String> {
        let (now, token) = self.read_status()?;
        let current = preflight(&now, &now, Some("sprint"), "close", &envelope["body"])?;
        let expected = envelope["expected"].as_u64().ok_or(UNCONFIRMED)?;
        let request = envelope["request"].as_str().ok_or(UNCONFIRMED)?;
        let error =
            json!({"ok":false,"error":format!("版本冲突，当前版本 {current}，请核对最新状态")});
        let wire_error = error.to_string();
        if current <= expected
            || now["revision"] != current
            || before["revision"] != expected
            || before["issue"] != ""
            || now["issue"] != ""
            || now["runtime"] != before["runtime"]
            || now["pid"].as_u64().is_none_or(|pid| pid == 0)
            || now["pid"] != before["pid"]
            || now["build"].as_str().is_none_or(str::is_empty)
            || now["build"] != before["build"]
            || !now["baseline"].is_string()
            || now["baseline"] != before["baseline"]
            || now["team"]["gateway"]["epoch"] != before["team"]["gateway"]["epoch"]
            || now["items"]
                .as_array()
                .is_none_or(|items| items.iter().any(|j| j["state"] == "uncertain"))
            || envelope["body"]["id"].as_u64().is_none_or(|id| id == 0)
            || !envelope["body"]["version"].is_u64()
            || rejection != wire_error
        {
            return Err(UNCONFIRMED.into());
        }
        let query = json!({"area":"receipt_query","body":envelope});
        let bytes = self.exchange(
            "POST /api/team",
            Some((&token, query.to_string().as_bytes())),
        )?;
        let receipt = json!({"ok":true,"result":{"request":request,"found":true,"accepted":false}});
        // Compare the host's exact JSON encoding, including the complete set
        // of fields. Duplicate, missing or ambiguous values must not qualify.
        if !exact_success(&bytes, &receipt) {
            return Err(UNCONFIRMED.into());
        }
        let intent: Value = serde_json::from_slice(audit).map_err(|_| UNCONFIRMED)?;
        let record = json!({"audit":intent, "envelope":{"id":envelope["body"]["id"],
            "version":envelope["body"]["version"]}, "rejection":error, "receipt":receipt});
        let file = dir.join(format!("rejected-stale-{request}.json"));
        let pending = dir.join("pending");
        let check =
            || unchanged_pending(dir, audit) && absent(&dir.join(format!("action-{request}.json")));
        if !check() {
            return Err(UNCONFIRMED.into());
        }
        let bytes = record.to_string();
        let mut out = File::create_new(&file).map_err(|_| UNCONFIRMED)?;
        out.write_all(bytes.as_bytes())
            .and_then(|()| out.sync_all())
            .and_then(|()| sync_dir(dir))
            .map_err(|_| UNCONFIRMED)?;
        if fs::read(&file).map_err(|_| UNCONFIRMED)? != bytes.as_bytes() || !check() {
            return Err(UNCONFIRMED.into());
        }
        fs::remove_file(pending).map_err(|_| UNCONFIRMED)?;
        sync_dir(dir).map_err(|_| UNCONFIRMED)?;
        Ok(())
    }

    // Do not replay a request whose transport outcome is unknown. The
    // lookup route compares the entire original request against the ledger.
    pub fn reconcile(&self, dir: &Path) -> Result<bool, String> {
        let file = dir.join("pending");
        let meta = fs::symlink_metadata(&file).map_err(|_| UNCONFIRMED)?;
        if !meta.is_file() || meta.len() > MAX_BODY as u64 + 2048 {
            return Err(UNCONFIRMED.into());
        }
        let bytes = fs::read(&file).map_err(|_| UNCONFIRMED)?;
        let rec: Value = serde_json::from_slice(&bytes).map_err(|_| UNCONFIRMED)?;
        let request = rec["request"].as_str().ok_or(UNCONFIRMED)?;
        if request.len() != 36 || !request.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return Err(UNCONFIRMED.into());
        }
        let digest = rec["digest"]
            .as_str()
            .filter(|value| value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or(UNCONFIRMED)?;
        let (s, token) = self.read_status()?;
        if s["paused"] != false
            || s["team"]["command_center"]["audit"]["ok"] != true
            || s["build"] != rec["build"]
            || s["team"]["gateway"]["epoch"] != rec["epoch"]
        {
            return Ok(false);
        }
        let ledger = if rec["area"].is_string() {
            "team"
        } else {
            "command"
        };
        let q = json!({"area":"receipt_query","body":{"request":request,"ledger":ledger,"digest":digest}});
        let reply = self.exchange(
            "POST /api/team",
            Some((&token, &serde_json::to_vec(&q).map_err(|_| UNCONFIRMED)?)),
        )?;
        let expected = json!({"ok":true,"result":{"request":request,"matched":true}});
        if !exact_success(&reply, &expected) || !can_confirm(dir, request, &bytes) {
            return Ok(false);
        }
        let dst = dir.join(format!("action-{request}.json"));
        if !dst.exists() {
            fs::hard_link(&file, &dst).map_err(|_| UNCONFIRMED)?;
            sync_dir(dir).map_err(|_| UNCONFIRMED)?
        }
        if fs::read(&dst).map_err(|_| UNCONFIRMED)? != bytes || !can_confirm(dir, request, &bytes) {
            return Err(UNCONFIRMED.into());
        }
        fs::remove_file(file).map_err(|_| UNCONFIRMED)?;
        sync_dir(dir).map_err(|_| UNCONFIRMED)?;
        Ok(true)
    }

    fn read_status(&self) -> Result<(Value, String), String> {
        let mut snapshot = self.call("GET /api/status", None)?;
        if snapshot["project"] != PROJECT
            || snapshot["root"] != self.config.root
            || snapshot["mode"] != self.config.mode
        {
            return Err(INVALID.into());
        }
        let token = snapshot
            .as_object_mut()
            .and_then(|v| v.remove("token"))
            .and_then(|v| v.as_str().filter(|s| valid_secret(s)).map(str::to_owned))
            .ok_or(INVALID)?;
        Ok((snapshot, token))
    }

    fn call(&self, path: &str, post: Option<(&str, &[u8])>) -> Result<Value, String> {
        decode_success(&self.exchange(path, post)?)
    }

    fn exchange(&self, path: &str, post: Option<(&str, &[u8])>) -> Result<Vec<u8>, String> {
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, self.config.port));
        let deadline = Instant::now() + TIMEOUT;
        let mut stream =
            TcpStream::connect_timeout(&address, TIMEOUT).map_err(|_| "本机工作台未连接")?;
        stream
            .set_write_timeout(Some(remaining(deadline)?))
            .map_err(|_| INVALID)?;
        let body = post.map_or(&[][..], |(_, body)| body);
        let token = post.map_or_else(String::new, |(token, _)| {
            format!("X-Workflow-Token: {token}\r\n")
        });
        let mut request = format!(
            "{path} HTTP/1.1\r\nHost: {address}\r\nOrigin: http://{address}\r\nX-Workflow-Access: {}\r\n{token}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.config.access, body.len()
        ).into_bytes();
        request.extend_from_slice(body);
        stream.write_all(&request).map_err(|_| INVALID)?;
        let mut response = Vec::new();
        let mut chunk = [0; 8192];
        loop {
            stream
                .set_read_timeout(Some(remaining(deadline)?))
                .map_err(|_| INVALID)?;
            let read = stream.read(&mut chunk).map_err(|_| INVALID)?;
            if read == 0 {
                break;
            }
            if response.len() + read > MAX_RESPONSE {
                return Err(INVALID.into());
            }
            response.extend_from_slice(&chunk[..read]);
        }
        Ok(response)
    }
}

fn absent(path: &Path) -> bool {
    matches!(fs::symlink_metadata(path), Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

fn unchanged_pending(dir: &Path, audit: &[u8]) -> bool {
    let pending = dir.join("pending");
    absent(&dir.join("STOP"))
        && metadata(&pending).is_ok_and(|m| m.is_file() && m.len() == audit.len() as u64)
        && fs::read(pending).is_ok_and(|bytes| bytes == audit)
}

fn can_confirm(dir: &Path, request: &str, audit: &[u8]) -> bool {
    absent(&dir.join(format!("rejected-stale-{request}.json"))) && unchanged_pending(dir, audit)
}

pub(super) fn metadata(path: &Path) -> Result<fs::Metadata, String> {
    let meta = fs::symlink_metadata(path).map_err(|_| "指定本机路径不存在或不可用")?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return Err("本机运行路径含重解析点".into());
        }
    }
    if meta.is_symlink() {
        return Err("本机运行路径含符号链接".into());
    }
    Ok(meta)
}

fn local_absolute(path: &Path) -> bool {
    if !path.is_absolute() || path.components().any(|c| c == Component::ParentDir) {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::Prefix;
        matches!(path.components().next(), Some(Component::Prefix(p))
            if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_)))
    }
    #[cfg(not(windows))]
    true
}

fn plain_dir(path: &Path) -> Result<(), String> {
    if !local_absolute(path) {
        return Err("请指定本机绝对运行路径".into());
    }
    for dir in path.ancestors() {
        if dir.has_root() && !metadata(dir)?.is_dir() {
            return Err("本机运行路径须为目录".into());
        }
    }
    Ok(())
}

fn canonical_root(path: &Path) -> Result<std::path::PathBuf, String> {
    if !local_absolute(path) || !metadata(path)?.is_dir() {
        return Err("请核对工程根目录".into());
    }
    path.canonicalize().map_err(|_| "无法核对工程根目录".into())
}

fn sync_dir(dir: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    return File::open(dir)?.sync_all();
    #[cfg(not(unix))]
    {
        // Windows exposes regular-file flushing through std. The flushed marker
        // remains linked until the record has a directory entry of its own.
        let _ = dir;
        Ok(())
    }
}

fn valid_secret(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn request_id() -> Result<String, String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|_| "无法生成请求号")?;
    random[6] = (random[6] & 0x0f) | 0x40;
    random[8] = (random[8] & 0x3f) | 0x80;
    let mut result = String::with_capacity(36);
    for (index, byte) in random.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            result.push('-');
        }
        use std::fmt::Write as _;
        write!(result, "{byte:02x}").expect("writing to String cannot fail");
    }
    Ok(result)
}

fn action_route(action: &Value) -> Result<(&str, Option<&str>, &str), String> {
    let body = action["body"]
        .as_object()
        .ok_or("本机动作必须提供请求对象")?;
    if body.contains_key("request") || body.contains_key("expected") {
        return Err("请求编号和版本由本机客户端填写".into());
    }
    let api = action["api"].as_str();
    let area = action["area"].as_str();
    let op = action["body"]["op"].as_str().ok_or("本机动作缺少操作名")?;
    match (api, area, op) {
        (Some("command"), None, "accept" | "retry" | "detach_charge") => {
            Ok(("POST /api/command", None, op))
        }
        (Some("team"), Some("planning"), "order")
        | (Some("team"), Some("board"), "move")
        | (Some("team"), Some("sprint"), "draft" | "freeze" | "start" | "close")
        | (Some("team"), Some("command_center"), "ballot" | "activate") => {
            Ok(("POST /api/team", area, op))
        }
        (Some("team"), Some("resource_center"), "model_layer")
            if body.get("level").and_then(Value::as_str) == Some("job")
                && action["body"]["layer"]["tier"] == "standard" =>
        {
            Ok(("POST /api/team", area, op))
        }
        _ => Err("本机调度不允许此操作".into()),
    }
}

fn preflight(
    s: &Value,
    fresh: &Value,
    area: Option<&str>,
    op: &str,
    body: &Value,
) -> Result<u64, String> {
    let version = fresh["team"]["version"].as_u64().ok_or(INVALID)?;
    let center = &fresh["team"]["command_center"];
    let epoch = &fresh["team"]["gateway"]["epoch"];
    let runtime = &fresh["runtime"];
    let detach = op == "detach_charge";
    if s["team"]["version"].as_u64() != Some(version)
        || s["team"]["gateway"]["epoch"] != *epoch
        || epoch.as_str().is_none_or(str::is_empty)
        || s["runtime"] != *runtime
        || runtime.as_u64().is_none_or(|v| v == 0)
        || fresh["paused"] != false
        || fresh["busy"] != false
        || center["audit"]["ok"] != true
        || (!detach
            && (fresh["executor_seat"]["state"] != "free"
                || fresh["team"]["gateway"]["codex"].get("pending") != Some(&Value::Null)
                || matches!(
                    fresh["scheduler"]["state"].as_str(),
                    None | Some("fault" | "conflict" | "uncertain")
                )))
    {
        return Err("本机工作台状态已变化或存在停令、在途、审计异常，请重新核对".into());
    }
    if area == Some("command_center") {
        let requests = center["requests"].as_array().ok_or(INVALID)?;
        let (keys, approval) = if op == "ballot" {
            let answers = body["answers"].as_array().ok_or("缺少要核准的原申请")?;
            if answers.iter().any(|answer| answer["choice"] != "approve") {
                return Err("本机调度只可核对并答复指定派发申请".into());
            }
            (
                answers
                    .iter()
                    .map(|answer| &answer["key"])
                    .collect::<Vec<_>>(),
                "approval",
            )
        } else {
            let keys = body["keys"].as_array().ok_or("缺少要启用的原申请")?;
            (keys.iter().collect(), "activate")
        };
        if keys.is_empty()
            || keys.iter().any(|key| {
                key.as_str().is_none_or(str::is_empty)
                    || !requests.iter().any(|row| {
                        row["key"] == **key
                            && row["active"] == true
                            && row["kind"] == "dispatch"
                            && row["approval"] == approval
                    })
            })
        {
            return Err("原派发申请已失效或审批状态不符，请重新核对".into());
        }
    }
    if area == Some("resource_center") {
        let models = &fresh["team"]["resource_center"]["models"];
        let items = fresh["items"].as_array().ok_or(INVALID)?;
        if body["id"].as_u64().is_none_or(|id| id == 0)
            || body["version"].as_u64().is_none()
            || body["version"] != models["version"]
            || !items.iter().any(|item| {
                item["id"] == body["id"]
                    && item["state"] == "queued"
                    && item["phase"] == "work"
                    && item["attempt"] == 0
                    && item["task"] == 0
                    && item["run"] == 0
            })
        {
            return Err("原工单已经领取或模型策略版本变化，请重新核对".into());
        }
    }
    if area.is_none() {
        let items = fresh["items"].as_array().ok_or(INVALID)?;
        let fallback = op == "retry"
            && items
                .iter()
                .any(|j| j["id"] == body["id"] && j["state"] == "blocked");
        if (detach || fallback)
            && (fresh["issue"] != ""
                || fresh["items"] != s["items"]
                || fresh["scheduler"]["item"] != body["id"]
                || fresh["scheduler"]["run"] != body["run"]
                || fresh["scheduler"]["state"] != if detach { "uncertain" } else { "blocked" }
                || fresh["scheduler"].get("watch_until") != Some(&Value::Null)
                || fresh["executor_seat"] != s["executor_seat"]
                || fresh["team"]["gateway"] != s["team"]["gateway"]
                || center["audit"] != s["team"]["command_center"]["audit"]
                || center["permits"] != s["team"]["command_center"]["permits"]
                || body["reason"].as_str().is_none_or(|s| s.trim().is_empty()))
        {
            return Err("原操作、自然观察期或费用记录已变化，请重新核对".into());
        }
        if detach
            && (fresh["executor_seat"]["state"] != "uncertain"
                || fresh["executor_seat"]["run"] != body["run"]
                || fresh["team"]["gateway"]["codex"]["pending"] != body["run"])
        {
            return Err("原操作的逻辑席或通道占用已变化，请重新核对".into());
        }
        if body["id"].as_u64().is_none_or(|v| v == 0)
            || body["attempt"].as_u64().is_none_or(|v| v == 0)
            || body["run"].as_u64().is_none_or(|v| v == 0)
            || !items.iter().any(|item| {
                item["id"] == body["id"]
                    && item["attempt"] == body["attempt"]
                    && item["run"] == body["run"]
                    && (if detach {
                        item["state"] == "uncertain"
                            && item["attempt"] == 1
                            && item["phase"] == "work"
                    } else if fallback {
                        item["state"] == "blocked"
                            && item["attempt"] == 1
                            && item["phase"] == "work"
                            && center["audit"]["operations"]
                                .as_array()
                                .is_some_and(|rows| {
                                    rows.iter().any(|row| {
                                        row["run"] == body["run"]
                                            && row["job"] == body["id"]
                                            && row["event"] == "cost_pending"
                                    })
                                })
                    } else if op == "retry" {
                        item["state"] == "returned"
                            && item["checks"].as_u64().is_some_and(|n| {
                                (1..=3).contains(&n)
                                    && (item["checks"] == item["attempt"]
                                        || (item["attempt"] == n + 1
                                            && fresh["items"] == s["items"]
                                            && center["audit"]
                                                == s["team"]["command_center"]["audit"]
                                            && center["audit"]["operations"]
                                                .as_array()
                                                .is_some_and(|ops| {
                                                    ops.iter()
                                                        .filter(|row| {
                                                            row["job"] == item["id"]
                                                                && row["attempt"] == 1
                                                                && row["phase"] == "work"
                                                                && row["event"] == "cost_pending"
                                                        })
                                                        .count()
                                                        == 1
                                                })))
                            })
                            && item["phase"] == "work"
                            && item["review"]
                                .as_str()
                                .is_some_and(|r| r.starts_with("RETURN\n"))
                    } else {
                        item["state"] == "acceptance"
                    })
            })
        {
            return Err("原工单的验收状态或执行版本已变化，请重新核对".into());
        }
    }
    Ok(version)
}

fn remaining(deadline: Instant) -> Result<Duration, String> {
    deadline
        .checked_duration_since(Instant::now())
        .filter(|d| !d.is_zero())
        .ok_or_else(|| "本机工作台请求超时".into())
}

fn exact_success(bytes: &[u8], expected: &Value) -> bool {
    let wire = expected.to_string();
    bytes.starts_with(b"HTTP/1.1 200 OK\r\n")
        && matches!(decode_response(bytes), Ok((200, body)) if body == wire)
}

fn decode_success(bytes: &[u8]) -> Result<Value, String> {
    let (status, body) = decode_response(bytes)?;
    if status != 200 {
        return Err(INVALID.into());
    }
    serde_json::from_str(body).map_err(|_| INVALID.into())
}

fn decode_response(bytes: &[u8]) -> Result<(u16, &str), String> {
    let (header, body) = std::str::from_utf8(bytes)
        .ok()
        .and_then(|s| s.split_once("\r\n\r\n"))
        .ok_or(INVALID)?;
    let mut lines = header.split("\r\n");
    let status = match lines.next() {
        Some("HTTP/1.1 409 Conflict") => 409,
        Some(s) if s.starts_with("HTTP/1.1 200 ") => 200,
        _ => return Err(INVALID.into()),
    };
    let mut length = None;
    let mut json = false;
    for line in lines {
        let (key, value) = line.split_once(':').ok_or(INVALID)?;
        match key.to_ascii_lowercase().as_str() {
            "content-length" if length.is_none() => {
                length = Some(value.trim().parse::<usize>().map_err(|_| INVALID)?);
            }
            "content-type"
                if !json
                    && value
                        .split(';')
                        .next()
                        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json")) =>
            {
                json = true
            }
            "content-type" | "content-length" | "transfer-encoding" | "content-encoding" => {
                return Err(INVALID.into());
            }
            _ => {}
        }
    }
    if !json || length != Some(body.len()) {
        return Err(INVALID.into());
    }
    Ok((status, body))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::net::TcpListener;
    use std::thread;

    fn snapshot() -> Value {
        json!({"project": PROJECT, "root": "fixture", "mode": "pilot", "runtime": 10,
            "paused": false, "busy": false, "scheduler": {"state": "approval"},
            "executor_seat": {"state": "free"},
            "items": [{"id": 4, "attempt": 1, "run": 9, "state": "acceptance"}],
            "team": {"version": 20, "gateway": {"epoch": "fixture-epoch", "codex": {"pending": null}},
                "command_center": {"audit": {"ok": true}, "requests": [
                    {"key": "test-key", "kind": "dispatch", "active": true, "approval": "approval"}]}}})
    }

    #[test]
    fn mode_and_root_are_pinned_to_the_configuration() {
        let base = tempfile::tempdir().unwrap();
        let root = base.path().join("root");
        fs::create_dir(&root).unwrap();
        let config = json!({"format": 1, "root": root, "mode": "pilot", "port": 43210,
            "access": "a".repeat(64)});
        fs::write(base.path().join("config.json"), config.to_string()).unwrap();
        assert!(open(base.path(), &root, "pilot", 43210).is_ok());
        assert!(open(base.path(), &root, "pilot", FORMAL_PORT).is_err());
        assert!(open(base.path(), &root, "selfhost", FORMAL_PORT).is_err());
        assert!(open(base.path(), base.path(), "pilot", 43210).is_err());
    }

    #[test]
    fn preflight_rejects_changed_epoch_version_approval_or_original_run() {
        let s = snapshot();
        let ballot = json!({"op": "ballot", "answers": [{"key": "test-key", "choice": "approve"}]});
        let activate = json!({"op": "activate", "keys": ["test-key"]});
        assert_eq!(
            preflight(&s, &s, Some("command_center"), "ballot", &ballot),
            Ok(20)
        );
        assert!(preflight(&s, &s, Some("command_center"), "activate", &activate).is_err());
        for (pointer, value) in [
            ("/team/version", json!(21)),
            ("/team/gateway/epoch", json!("other")),
            ("/team/gateway/codex/pending", json!(9)),
            ("/team/command_center/audit/ok", json!(false)),
            ("/executor_seat/state", json!("held")),
            ("/paused", json!(true)),
        ] {
            let mut fresh = s.clone();
            *fresh.pointer_mut(pointer).unwrap() = value;
            assert!(
                preflight(&s, &fresh, Some("command_center"), "ballot", &ballot).is_err(),
                "{pointer}"
            );
        }
        let accept = json!({"op": "accept", "id": 4, "attempt": 1, "run": 9});
        assert_eq!(preflight(&s, &s, None, "accept", &accept), Ok(20));
        let mut fresh = s.clone();
        fresh["items"][0]["run"] = json!(8);
        assert!(preflight(&s, &fresh, None, "accept", &accept).is_err());
    }

    #[test]
    fn detach_requires_the_same_expired_observation_and_occupied_run() {
        let mut s = snapshot();
        s["issue"] = json!("");
        s["items"][0]["phase"] = json!("work");
        s["items"][0]["state"] = json!("uncertain");
        s["scheduler"] = json!({"state":"uncertain","item":4,"run":9,"watch_until":null});
        s["executor_seat"] = json!({"state":"uncertain","run":9,"fence":10});
        s["team"]["gateway"]["codex"]["pending"] = json!(9);
        let action = json!({"api":"command","body":{
            "op":"detach_charge","id":4,"attempt":1,"run":9,"reason":"original timeout"}});
        let (_, area, op) = action_route(&action).unwrap();
        assert_eq!(preflight(&s, &s, area, op, &action["body"]), Ok(20));
        assert!(preflight(&s, &s, area, "retry", &action["body"]).is_err());
        for (path, value) in [
            ("/scheduler/watch_until", json!(12)),
            ("/scheduler/run", json!(10)),
            ("/executor_seat/fence", json!(11)),
            ("/team/gateway/codex/pending", Value::Null),
        ] {
            let mut changed = s.clone();
            *changed.pointer_mut(path).unwrap() = value;
            assert!(
                preflight(&s, &changed, area, op, &action["body"]).is_err(),
                "{path}"
            );
        }
    }

    #[test]
    fn model_policy_change_requires_a_standard_job_layer_and_fresh_original() {
        let mut s = snapshot();
        s["team"]["resource_center"] = json!({"models": {"version": 4}});
        s["items"][0] = json!({"id": 4, "state": "queued", "phase": "work", "attempt": 0,
            "task": 0, "run": 0});
        let mut action = json!({"api": "team", "area": "resource_center", "body": {
            "op": "model_layer", "level": "job", "id": 4, "version": 4,
            "layer": {"tier": "standard"}}});
        let (_, area, op) = action_route(&action).unwrap();
        assert!(preflight(&s, &s, area, op, &action["body"]).is_ok());
        let mut claimed = s.clone();
        claimed["items"][0]["attempt"] = json!(1);
        assert!(preflight(&s, &claimed, area, op, &action["body"]).is_err());
        action["body"]["level"] = json!("project");
        assert!(action_route(&action).is_err());
    }

    fn respond(stream: &mut TcpStream, expected: &str, token: bool, reply: &Value) -> Value {
        respond_with_status(stream, expected, token, "200 OK", reply)
    }

    fn respond_with_status(
        stream: &mut TcpStream,
        expected: &str,
        token: bool,
        status: &str,
        reply: &Value,
    ) -> Value {
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        assert_eq!(line, format!("{expected} HTTP/1.1\r\n"));
        let mut length = 0;
        let mut access = false;
        let mut has_token = false;
        loop {
            line.clear();
            assert_ne!(reader.read_line(&mut line).unwrap(), 0);
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.strip_prefix("Content-Length: ") {
                length = value.trim().parse().unwrap();
            }
            access |= line.trim_end() == format!("X-Workflow-Access: {}", "a".repeat(64));
            has_token |= line.trim_end() == format!("X-Workflow-Token: {}", "b".repeat(64));
        }
        assert!(access);
        assert_eq!(has_token, token);
        let mut incoming = vec![0; length];
        reader.read_exact(&mut incoming).unwrap();
        let body = reply
            .as_str()
            .map_or_else(|| reply.to_string(), str::to_owned);
        write!(reader.get_mut(), "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        if incoming.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&incoming).unwrap()
        }
    }

    #[test]
    fn watch_close_requires_exact_success_or_live_conflict_with_matching_negative_receipt() {
        for case in [
            "closed",
            "null",
            "wrong-event",
            "wrong-version",
            "wrong-id",
            "lookup",
            "duplicate",
            "stale",
            "refused",
            "paused",
            "epoch",
            "occupied",
            "unsettled",
            "missing",
            "different",
            "success",
            "stop",
            "changed-marker",
            "non-watch",
            "other-op",
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_owned();
            let client = Client {
                config: Config {
                    format: 1,
                    root: "fixture".into(),
                    mode: "pilot".into(),
                    port: listener.local_addr().unwrap().port(),
                    access: "a".repeat(64),
                },
            };
            let mut before = snapshot();
            before["revision"] = json!(20);
            before["issue"] = json!("");
            before["pid"] = json!(1);
            before["build"] = json!("fixture-build");
            before["baseline"] = json!("fixture-baseline");
            before["team"]["sprint"] = json!({"events":[{"id":1}]});
            let mut status = before.clone();
            status["token"] = json!("b".repeat(64));
            let server = thread::spawn(move || {
                listener.set_nonblocking(true).unwrap();
                let next = || {
                    let deadline = Instant::now() + Duration::from_secs(5);
                    loop {
                        match listener.accept() {
                            Ok((stream, _)) => {
                                stream.set_nonblocking(false).unwrap();
                                break stream;
                            }
                            Err(e)
                                if e.kind() == std::io::ErrorKind::WouldBlock
                                    && Instant::now() < deadline =>
                            {
                                thread::sleep(Duration::from_millis(5))
                            }
                            _ => panic!("missing request for {case}"),
                        }
                    }
                };
                respond(&mut next(), "GET /api/status", false, &status);
                let direct = match case {
                    "closed" => Some(json!({"ok":true,"result":{"id":7,"version":4,"event":2}})),
                    "null" => Some(json!({"ok":true,"result":null})),
                    "wrong-event" => {
                        Some(json!({"ok":true,"result":{"id":7,"version":4,"event":3}}))
                    }
                    "wrong-version" => {
                        Some(json!({"ok":true,"result":{"id":7,"version":3,"event":2}}))
                    }
                    "wrong-id" => Some(json!({"ok":true,"result":{"id":8,"version":4,"event":2}})),
                    "lookup" => {
                        Some(json!({"ok":true,"result":{"request":"other","matched":true}}))
                    }
                    "duplicate" => Some(json!(
                        r#"{"ok":false,"ok":true,"result":{"event":2,"id":7,"version":4}}"#
                    )),
                    _ => None,
                };
                if let Some(ok) = direct {
                    let sent = respond(&mut next(), "POST /api/team", true, &ok);
                    return sent["request"].as_str().unwrap().to_owned();
                }
                let error = if case == "refused" {
                    "请求号冲突"
                } else {
                    "版本冲突，当前版本 22，请核对最新状态"
                };
                let sent = respond_with_status(
                    &mut next(),
                    "POST /api/team",
                    true,
                    "409 Conflict",
                    &json!({"ok":false,"error":error}),
                );
                let request = sent["request"].as_str().unwrap();
                if matches!(case, "non-watch" | "other-op") {
                    return request.to_owned();
                }
                status["revision"] = json!(22);
                status["team"]["version"] = json!(22);
                match case {
                    "paused" => status["paused"] = json!(true),
                    "epoch" => status["team"]["gateway"]["epoch"] = json!("new-epoch"),
                    "occupied" => status["team"]["gateway"]["codex"]["pending"] = json!(9),
                    "unsettled" => status["items"][0]["state"] = json!("uncertain"),
                    _ => {}
                }
                respond(&mut next(), "GET /api/status", false, &status);
                if matches!(
                    case,
                    "refused" | "paused" | "epoch" | "occupied" | "unsettled"
                ) {
                    return request.to_owned();
                }
                let mut response =
                    json!({"ok":true,"result":{"request":request,"found":true,"accepted":false}});
                match case {
                    "missing" => response["result"]["found"] = json!(false),
                    "different" => response["result"]["request"] = json!("other"),
                    "success" => response["result"]["accepted"] = json!(true),
                    "stop" => fs::write(path.join("STOP"), "").unwrap(),
                    "changed-marker" => fs::write(path.join("pending"), "other").unwrap(),
                    _ => {}
                }
                let query = respond(&mut next(), "POST /api/team", true, &response);
                assert_eq!(query, json!({"area":"receipt_query","body":sent}));
                request.to_owned()
            });
            let op = if case == "other-op" {
                "freeze"
            } else {
                "close"
            };
            let action = json!({"api":"team","area":"sprint","body":{"op":op,"id":7,"version":3,"reason":"private-text"}});
            let result = client.submit(dir.path(), &before, &action, case != "non-watch");
            let request = server.join().unwrap();
            match case {
                "stale" => assert_eq!(result, Ok(Submission::StaleClose)),
                "closed" => assert_eq!(result, Ok(Submission::Confirmed)),
                _ => assert!(result.is_err(), "{case}"),
            }
            assert_eq!(
                dir.path().join(format!("action-{request}.json")).exists(),
                case == "closed"
            );
            assert_eq!(
                dir.path().join("pending").exists(),
                !matches!(case, "stale" | "closed"),
                "{case}"
            );
            let archive = dir.path().join(format!("rejected-stale-{request}.json"));
            assert_eq!(archive.exists(), case == "stale", "{case}");
            if case == "stale" {
                let text = fs::read_to_string(archive).unwrap();
                assert!(!text.contains("private-text") && !text.contains(&"b".repeat(64)));
                let value: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(value["audit"]["request"], request);
                assert_eq!(value["audit"]["expected"], 20);
                assert_eq!(value["envelope"], json!({"id":7,"version":3}));
                assert_eq!(value["receipt"]["result"]["accepted"], false);
            }
        }
    }

    #[test]
    fn digest_recovery_requires_an_unambiguous_positive_receipt_and_open_gate() {
        for case in ["confirmed", "mixed", "duplicate", "stop", "rejected"] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let client = Client {
                config: Config {
                    format: 1,
                    root: "fixture".into(),
                    mode: "pilot".into(),
                    port: listener.local_addr().unwrap().port(),
                    access: "a".repeat(64),
                },
            };
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().to_owned();
            let request = "12345678-1234-4234-8234-123456789abc";
            let pending = path.join("pending");
            let rec = json!({"request":request, "digest":"c".repeat(64), "area":"sprint", "op":"close",
                "build":"test", "epoch":"fixture-epoch"});
            fs::write(&pending, rec.to_string()).unwrap();
            let server = thread::spawn(move || {
                let mut status = snapshot();
                status["token"] = json!("b".repeat(64));
                status["build"] = json!("test");
                respond(
                    &mut listener.accept().unwrap().0,
                    "GET /api/status",
                    false,
                    &status,
                );
                let mut reply = json!({"ok":true,"result":{"request":request,"matched":true}});
                match case {
                    "mixed" => reply["result"]["accepted"] = json!(false),
                    "duplicate" => {
                        reply = json!(
                            reply
                                .to_string()
                                .replace(r#""matched":true"#, r#""matched":false,"matched":true"#)
                        )
                    }
                    "stop" => fs::write(path.join("STOP"), "").unwrap(),
                    "rejected" => {
                        fs::write(path.join(format!("rejected-stale-{request}.json")), "{}")
                            .unwrap()
                    }
                    _ => {}
                }
                let query = respond(
                    &mut listener.accept().unwrap().0,
                    "POST /api/team",
                    true,
                    &reply,
                );
                assert_eq!(
                    query,
                    json!({"area":"receipt_query","body":{"ledger":"team","request":request,"digest":"c".repeat(64)}})
                );
            });
            let confirmed = case == "confirmed";
            assert_eq!(client.reconcile(dir.path()), Ok(confirmed), "{case}");
            server.join().unwrap();
            assert_eq!(pending.exists(), !confirmed);
            assert_eq!(
                dir.path().join(format!("action-{request}.json")).exists(),
                confirmed
            );
        }
    }

    #[test]
    fn journal_gates_the_first_send_and_preserves_unknown_outcomes() {
        for confirmed in [true, false] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let dir = tempfile::tempdir().unwrap();
            let pending = dir.path().join("pending");
            let client = Client {
                config: Config {
                    format: 1,
                    root: "fixture".into(),
                    mode: "pilot".into(),
                    port: listener.local_addr().unwrap().port(),
                    access: "a".repeat(64),
                },
            };
            let mut status = snapshot();
            status["token"] = json!("b".repeat(64));
            let server = thread::spawn(move || {
                for _ in 0..2 {
                    let (mut stream, _) = listener.accept().unwrap();
                    respond(&mut stream, "GET /api/status", false, &status);
                }
                let (mut stream, _) = listener.accept().unwrap();
                let marker = fs::read_to_string(pending).unwrap();
                assert!(!marker.contains("fixture-reason"));
                assert!(!marker.contains(&"a".repeat(64)));
                assert!(!marker.contains(&"b".repeat(64)));
                let record: Value = serde_json::from_str(&marker).unwrap();
                let command = respond(
                    &mut stream,
                    "POST /api/command",
                    true,
                    &json!({"ok": confirmed, "action": ""}),
                );
                assert_eq!(command["request"], record["request"]);
                assert!(command.get("expected").is_none());
                let id = command["request"].as_str().unwrap();
                assert_eq!(id.len(), 36);
                assert_eq!(id.as_bytes()[14], b'4');
                assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
                format!("action-{id}.json")
            });
            let s = client.status().unwrap();
            assert!(s.get("token").is_none());
            let action = json!({"api": "command", "body": {"op":"accept","id":4,"attempt":1,
                "run":9,"reason":"fixture-reason"}});
            assert_eq!(
                client.submit(dir.path(), &s, &action, true).is_ok(),
                confirmed
            );
            let record = server.join().unwrap();
            assert_eq!(dir.path().join(record).is_file(), confirmed);
            assert_eq!(dir.path().join("pending").is_file(), !confirmed);
            if !confirmed {
                assert_eq!(
                    client.submit(dir.path(), &s, &action, true),
                    Err(UNCONFIRMED.into())
                );
            }
        }
    }
}
