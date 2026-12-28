//! 本机入口。HTTP 线程只核对和搬运请求，只有 serve 所在的线程持有账本。
use super::{
    BUILD, Config, Head, Office, PROJECT, R, SqliteLedger, engine, err, fs, json, now,
    regular_root, secret,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::io::Cursor;
use std::net::Ipv4Addr;
use std::path::Path;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};
use tiny_http::{Header, Method, Request, Response, Server};

mod registration;

const PAGE: &str = include_str!("../office.html");
const MAX_BODY: usize = 64 * 1024;
const RECEIPT_WRAPPER: usize = 64;
const WORKERS: usize = 8;
type Reply = Response<Cursor<Vec<u8>>>;

struct Access {
    host: String,
    key: String,
    token: String,
    browsers: Mutex<Browsers>,
}

const MAX_PENDING: usize = 32;
const MAX_BROWSERS: usize = 16;

struct Pending {
    hash: String,
    until: Instant,
    approved: bool,
}

#[derive(Default)]
struct Browsers {
    waiting: Vec<Pending>,
    // 保存已消费的随机数摘要和临时访问凭据摘要，进程退出即失效。
    issued: Vec<(String, String)>,
}

fn hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

fn lower_hex(text: &str, size: usize) -> bool {
    text.len() == size
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

impl Browsers {
    fn valid(&self, key: &str) -> bool {
        if !lower_hex(key, 64) {
            return false;
        }
        let digest = hash(key);
        self.issued.iter().any(|(_, k)| *k == digest)
    }

    fn pair(&mut self, digest: String, at: Instant) -> Result<Option<String>, u16> {
        self.waiting.retain(|p| p.until > at);
        if self.issued.iter().any(|(n, _)| *n == digest) {
            return Err(409);
        }
        if self.issued.len() >= MAX_BROWSERS {
            return Err(429);
        }
        if let Some(index) = self.waiting.iter().position(|p| p.hash == digest) {
            if !self.waiting[index].approved {
                return Ok(None);
            }
            let key = secret().map_err(|_| 503u16)?;
            self.waiting.swap_remove(index);
            self.issued.push((digest, hash(&key)));
            return Ok(Some(key));
        }
        if self.waiting.len() >= MAX_PENDING {
            return Err(429);
        }
        self.waiting.push(Pending {
            hash: digest,
            until: at + Duration::from_secs(180),
            approved: false,
        });
        Ok(None)
    }

    fn approve(&mut self, code: &str, at: Instant) -> Result<(), u16> {
        self.waiting.retain(|p| p.until > at);
        if self.issued.len() + self.waiting.iter().filter(|p| p.approved).count() >= MAX_BROWSERS {
            return Err(429);
        }
        let mut matches = self.waiting.iter_mut().filter(|p| p.hash.starts_with(code));
        let pending = matches.next().ok_or(409u16)?;
        if pending.approved || matches.next().is_some() {
            return Err(409);
        }
        pending.approved = true;
        pending.until = at + Duration::from_secs(60);
        Ok(())
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair<'a> {
    nonce: &'a str,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Approval<'a> {
    code: &'a str,
}

fn response(code: u16, body: String, page_nonce: Option<&str>) -> Reply {
    let mut csp = "default-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'"
        .to_owned();
    let mime = if let Some(nonce) = page_nonce {
        csp.push_str(&format!(
            "; script-src 'nonce-{nonce}'; style-src 'nonce-{nonce}'; connect-src 'self'"
        ));
        "text/html; charset=utf-8"
    } else {
        "application/json; charset=utf-8"
    };
    let mut response = Response::from_string(body)
        .with_status_code(code)
        .with_chunked_threshold(usize::MAX);
    for (name, value) in [
        ("Content-Type", mime),
        ("Cache-Control", "no-store"),
        ("Content-Security-Policy", &csp),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
        ("Referrer-Policy", "same-origin"),
        ("Cross-Origin-Resource-Policy", "same-origin"),
    ] {
        response.add_header(Header::from_bytes(name, value).expect("ASCII response header"));
    }
    response
}

fn json_reply(code: u16, body: Value) -> Reply {
    response(code, body.to_string(), None)
}

fn reject(code: u16, message: &str) -> Reply {
    json_reply(code, json!({"ok":false, "error":message}))
}

fn page() -> Reply {
    let Ok(nonce) = secret() else {
        return reject(503, "无法建立安全页面");
    };
    let html = PAGE
        .replace("<script>", &format!(r#"<script nonce="{nonce}">"#))
        .replace("<style>", &format!(r#"<style nonce="{nonce}">"#));
    response(200, html, Some(&nonce))
}

// 重复的身份、来源或长度头一律拒绝，禁止取其中一个继续办理。
fn one<'a>(req: &'a Request, name: &'static str) -> Result<Option<&'a str>, u16> {
    let mut headers = req.headers().iter().filter(|h| h.field.equiv(name));
    let first = headers.next();
    if headers.next().is_some() {
        return Err(400);
    }
    Ok(first.map(|h| h.value.as_str()))
}

#[derive(Debug, PartialEq)]
enum Route {
    Page,
    Health,
    Status,
    Agents,
    Observe(Vec<u8>),
    Pair(String),
    Approve(String),
    Command(Vec<u8>),
    CommandReceipt(Vec<u8>),
    Seat(Vec<u8>),
    Team(Option<String>, Vec<u8>),
}

fn route(req: &mut Request, access: &Access) -> Result<Route, u16> {
    if req
        .remote_addr()
        .is_none_or(|addr| addr.ip() != Ipv4Addr::LOCALHOST)
        || one(req, "Host")? != Some(access.host.as_str())
    {
        return Err(403);
    }
    if req.headers().len() > 64
        || req
            .headers()
            .iter()
            .map(|h| h.field.as_str().len() + h.value.len())
            .sum::<usize>()
            > 16384
    {
        return Err(431);
    }
    if one(req, "Transfer-Encoding")?.is_some()
        || one(req, "Content-Encoding")?.is_some()
        || one(req, "Upgrade")?.is_some()
        || one(req, "Connection")?
            .is_some_and(|value| value.to_ascii_lowercase().contains("upgrade"))
    {
        return Err(400);
    }
    let length = one(req, "Content-Length")?;
    if length
        .is_some_and(|value| Some(value) != req.body_length().map(|n| n.to_string()).as_deref())
    {
        return Err(400);
    }
    let oversized = req.body_length().unwrap_or_default() > MAX_BODY;
    if oversized
        && (req.body_length().unwrap_or_default() > MAX_BODY + RECEIPT_WRAPPER
            || req.method() != &Method::Post
            || req.url() != "/api/team"
            || one(req, "X-Workflow-Seat")?.is_some())
    {
        return Err(413);
    }
    if req.method() == &Method::Get && req.body_length().unwrap_or_default() != 0 {
        return Err(400);
    }
    match (req.method(), req.url()) {
        (&Method::Get, "/") => return Ok(Route::Page),
        (&Method::Get, "/health") => return Ok(Route::Health),
        (&Method::Get, "/api/status" | "/api/agents")
        | (
            &Method::Post,
            "/api/command"
            | "/api/command/receipt"
            | "/api/pair"
            | "/api/approve-browser"
            | "/api/agents"
            | "/api/seat"
            | "/api/team",
        ) => {}
        (
            _,
            "/"
            | "/health"
            | "/api/status"
            | "/api/agents"
            | "/api/command"
            | "/api/command/receipt"
            | "/api/pair"
            | "/api/approve-browser",
        ) => return Err(405),
        _ => return Err(404),
    }
    let origin = one(req, "Origin")?;
    let expected = format!("http://{}", access.host);
    if origin.is_some_and(|value| value != expected)
        || (req.method() == &Method::Post && origin.is_none())
    {
        return Err(403);
    }
    let pair = req.url() == "/api/pair";
    let approve = req.url() == "/api/approve-browser";
    let key = one(req, "X-Workflow-Access")?.unwrap_or_default();
    let seat = one(req, "X-Workflow-Seat")?;
    if let Some(k) = seat
        && (req.url() != "/api/team" || !key.is_empty() || !lower_hex(k, 64))
    {
        return Err(403);
    }
    let seat = seat.map(hash);
    if !pair
        && seat.is_none()
        && key != access.key
        && (approve || !access.browsers.lock().map_err(|_| 503u16)?.valid(key))
    {
        return Err(403);
    }
    if req.method() == &Method::Get {
        return Ok(if req.url() == "/api/agents" {
            Route::Agents
        } else {
            Route::Status
        });
    }
    // Only the local controller may relay observations. No paired browser or seat can write.
    if req.url() == "/api/agents" && key != access.key {
        return Err(403);
    }
    if !pair && seat.is_none() && one(req, "X-Workflow-Token")? != Some(access.token.as_str()) {
        return Err(403);
    }
    let mime = one(req, "Content-Type")?.unwrap_or_default();
    let mut parts = mime.split(';').map(str::trim);
    if !parts
        .next()
        .unwrap_or_default()
        .eq_ignore_ascii_case("application/json")
        || parts
            .next()
            .is_some_and(|charset| !charset.eq_ignore_ascii_case("charset=utf-8"))
        || parts.next().is_some()
    {
        return Err(415);
    }
    let size = req.body_length().ok_or(411u16)?;
    if ((pair || approve) && size > 256) || (req.url() == "/api/agents" && size > 1024) {
        return Err(413);
    }
    if size == 0 {
        return Err(400);
    }
    let mut data = vec![0; size];
    let started = Instant::now();
    req.as_reader().read_exact(&mut data).map_err(|_| 400u16)?;
    if started.elapsed() > Duration::from_secs(10) {
        return Err(408);
    }
    if oversized && !super::team::receipt_query::wrapped_receipt_fits(&data, MAX_BODY) {
        return Err(413);
    }
    if !serde_json::from_slice::<Value>(&data).is_ok_and(|v| v.is_object()) {
        return Err(400);
    }
    if pair {
        let Pair { nonce } = serde_json::from_slice(&data).map_err(|_| 400u16)?;
        if !lower_hex(nonce, 64) {
            return Err(400);
        }
        return Ok(Route::Pair(hash(nonce)));
    }
    if approve {
        let Approval { code } = serde_json::from_slice(&data).map_err(|_| 400u16)?;
        if !lower_hex(code, 20) {
            return Err(400);
        }
        return Ok(Route::Approve(code.into()));
    }
    match req.url() {
        "/api/command/receipt" => Ok(Route::CommandReceipt(data)),
        "/api/agents" => Ok(Route::Observe(data)),
        "/api/seat" => Ok(Route::Seat(data)),
        "/api/team" => Ok(Route::Team(seat, data)),
        _ => Ok(Route::Command(data)),
    }
}

// 只显示与当前工程提交历史吻合的完整备份，按数字水位而非文件名字典序选择。
// 在启动和备份后复核，普通页面轮询不需要反复导出历史。
fn last_backup(home: &Path, db: &SqliteLedger) -> Option<String> {
    let root = home.join("backups");
    regular_root(&root).ok()?;
    let current = db.head().ok()?;
    let mut revisions = fs::read_dir(&root)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let seq = entry
                .file_name()
                .to_str()?
                .strip_prefix("snapshot-")?
                .parse::<u64>()
                .ok()?;
            (seq <= current.revision).then_some(seq)
        })
        .collect::<Vec<_>>();
    if revisions.is_empty() {
        return None;
    }
    revisions.sort_unstable();
    let mut segment: Value = serde_json::from_slice(&db.backup(None).ok()?).ok()?;
    revisions.into_iter().rev().find_map(|seq| {
        let name = format!("snapshot-{seq}");
        let dir = root.join(&name);
        regular_root(&dir).ok()?;
        let head = dir.join("head");
        let records = dir.join("records");
        let info = head.symlink_metadata().ok()?;
        if !info.is_file() || info.len() > 4096 {
            return None;
        }
        let head: Head = serde_json::from_slice(&fs::read(head).ok()?).ok()?;
        if head.revision != seq || head.lineage != current.lineage {
            return None;
        }
        db.backup(Some(head)).ok()?;
        segment["entries"]
            .as_array_mut()?
            .truncate(usize::try_from(seq).ok()?);
        segment["tip"] = json!(head);
        let info = records.symlink_metadata().ok()?;
        if !info.is_file() {
            return None;
        }
        // 比较 JSON 内容，避免依赖序列化后字段的顺序。
        let size = serde_json::to_vec(&segment).ok()?.len();
        if info.len() != size as u64 {
            return None;
        }
        let data: Value = serde_json::from_slice(&fs::read(records).ok()?).ok()?;
        (data == segment).then_some(name)
    })
}

struct Runtime {
    started: u64,
    build: String,
    last_backup: Option<String>,
    issue: String,
}

impl Runtime {
    fn status(&self, cfg: &Config, db: &SqliteLedger, token: &str) -> R<Value> {
        let state = Office::snapshot(db)?;
        let busy = state
            .items
            .iter()
            .any(|item| matches!(item.state.as_str(), "running" | "reviewing"));
        let mut value = serde_json::to_value(&state).map_err(err)?;
        value.as_object_mut().ok_or("投影失败")?.remove("native");
        value["team"] = super::team::view(db, &state, &hash(token)[..24], cfg)?;
        value["registration"] = registration::view(&state, &value["team"]);
        value["executor_seat"] = super::engine::executor_seat(db)?;
        value["token"] = json!(token);
        value["mode"] = json!(cfg.mode);
        value["project"] = json!(PROJECT);
        value["version"] = json!(BUILD);
        value["build"] = json!(self.build);
        value["baseline"] = json!(cfg.baseline);
        value["root"] = json!(cfg.root);
        value["runtime"] = json!(self.started);
        value["pid"] = json!(std::process::id());
        value["busy"] = json!(busy);
        value["last_backup"] = json!(self.last_backup);
        if !self.issue.is_empty() {
            let issue = [state.issue.as_str(), &self.issue]
                .into_iter()
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            value["issue"] = json!(issue);
        }
        value["scheduler"] = super::scheduler::view(
            db,
            &state,
            &hash(token)[..24],
            &value["team"],
            &value["executor_seat"],
            !self.issue.is_empty(),
        )?;
        super::command_center::project_notices(&state, &mut value);
        value["agents"] = super::agents::project(db, &value, cfg.port, &hash(token)[..24], now());
        Ok(value)
    }
}

struct Call {
    route: Route,
    reply: mpsc::Sender<Reply>,
    flushed: mpsc::Receiver<()>,
}

// tiny_http 的读取、响应及 Request 的析构均可能等待客户端，不能在单写者上处理。
fn receive(mut req: Request, access: &Access, queue: &mpsc::Sender<Call>) {
    let reply = match route(&mut req, access) {
        Ok(Route::Page) => page(),
        Ok(Route::Health) => json_reply(200, json!({"ok":true})),
        Ok(Route::Pair(digest)) => {
            let result = access
                .browsers
                .lock()
                .map_err(|_| 503u16)
                .and_then(|mut b| b.pair(digest, Instant::now()));
            match result {
                Ok(Some(key)) => json_reply(200, json!({"access":key})),
                Ok(None) => json_reply(202, json!({})),
                Err(code) => reject(code, "本次浏览器配对不可用"),
            }
        }
        Ok(Route::Approve(code)) => {
            let result = access
                .browsers
                .lock()
                .map_err(|_| 503u16)
                .and_then(|mut b| b.approve(&code, Instant::now()));
            match result {
                Ok(()) => json_reply(200, json!({"ok":true})),
                Err(status) => reject(status, "配对请求无效或已过期"),
            }
        }
        Ok(route) => {
            let (reply, response) = mpsc::channel();
            let (sent, flushed) = mpsc::channel();
            if queue
                .send(Call {
                    route,
                    reply,
                    flushed,
                })
                .is_err()
            {
                return;
            }
            if let Ok(response) = response.recv() {
                let _ = req.respond(response);
                let _ = sent.send(());
            }
            return;
        }
        Err(code) => reject(code, "请求无效或访问未获准"),
    };
    let _ = req.respond(reply);
}

fn wakes_scheduler(route: &Route) -> bool {
    #[derive(serde::Deserialize)]
    #[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
    enum PassiveSeatChange {
        ObserveHealth { actor: u64, guard: u64 },
    }

    match route {
        Route::Team(_, bytes) => !serde_json::from_slice::<Value>(bytes).is_ok_and(|v| {
            matches!(
                v["area"].as_str(),
                Some(
                    "receipt_query"
                        | "health_query"
                        | "filter"
                        | "view_query"
                        | "saved_views"
                        | "relations"
                        | "waits"
                        | "workflow_query"
                        | "validation_query"
                        | "proposal_query"
                        | "proposal"
                        | "defect_query"
                        | "integration_query"
                        | "retrieval_query"
                        | "retrieval"
                        | "defects"
                        | "workflow"
                )
            ) || (v["area"] == "command_center"
                && (v["body"]["op"] == "read" || super::command_center::local_input(&v["body"])))
                || (v["area"] == "integration"
                    && matches!(v["body"]["op"].as_str(), Some("bind_pr" | "observe_pr")))
        }),
        Route::Seat(bytes) => !matches!(
            serde_json::from_slice(bytes),
            Ok(PassiveSeatChange::ObserveHealth { actor, guard })
                if (2..=1_000_000).contains(&actor) && actor != super::antigravity::ACTOR && guard != 0
        ),
        Route::Command(_) => true,
        _ => false,
    }
}

pub(super) fn serve(home: &Path, cfg: Config, db: SqliteLedger) -> R<bool> {
    let access = Arc::new(Access {
        host: format!("127.0.0.1:{}", cfg.port),
        key: cfg.access.clone(),
        token: secret()?,
        browsers: Mutex::default(),
    });
    let exe = std::env::current_exe().map_err(err)?;
    let digest = format!("{:x}", Sha256::digest(fs::read(exe).map_err(err)?));
    let epoch = &hash(&access.token)[..24];
    let mut runtime = Runtime {
        started: now(),
        build: digest[..12].to_owned(),
        last_backup: last_backup(home, &db),
        issue: String::new(),
    };
    let server = Arc::new(Server::http((Ipv4Addr::LOCALHOST, cfg.port)).map_err(err)?);
    let (queue, incoming) = mpsc::channel();
    for _ in 0..WORKERS {
        let (server, access, queue) = (Arc::clone(&server), Arc::clone(&access), queue.clone());
        thread::Builder::new()
            .spawn(move || {
                while let Ok(req) = server.recv() {
                    receive(req, &access, &queue);
                }
            })
            .map_err(err)?;
    }
    drop(queue);
    let mut due = Some(Instant::now());
    let mut validations = super::validation::Queue::default();
    let mut seats = super::team::Seats::default();
    let mut link = super::antigravity::Link::boot(home, &cfg);
    loop {
        if due.is_some_and(|time| Instant::now() >= time) {
            let site = super::validation::Site { home, cfg: &cfg };
            due = match super::scheduler::drive(home, &cfg, &db, epoch)
                .and_then(|delay| validations.advance(site, &db, delay))
            {
                Ok(delay) => {
                    runtime.issue.clear();
                    delay.map(|d| Instant::now() + d)
                }
                Err(error) => {
                    runtime.issue = format!("推进失败，已降低重试频率。{error}");
                    Some(Instant::now() + Duration::from_secs(15))
                }
            };
        }
        let call = if let Some(time) = due {
            match incoming.recv_timeout(time.saturating_duration_since(Instant::now())) {
                Ok(call) => call,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("本机入口不可用，停止服务".into());
                }
            }
        } else {
            incoming.recv().map_err(|_| "本机入口不可用，停止服务")?
        };
        let mut exit = None;
        let before = wakes_scheduler(&call.route)
            .then(|| db.head())
            .transpose()
            .map_err(err)?;
        let reply = match call.route {
            Route::Seat(bytes) => match seats.change(&bytes, &mut link, &db, home, &cfg, epoch) {
                Ok(v) => json_reply(200, v),
                Err(e) => reject(400, &e),
            },
            Route::Team(hash, bytes) => match if hash.as_deref().is_some_and(|h| link.accepts(h)) {
                Some(super::antigravity::ACTOR)
            } else {
                seats.identity(&hash)
            } {
                None => reject(403, "岗位未核验或已失效"),
                Some(actor) => match super::team::execute(
                    &db,
                    actor,
                    &bytes,
                    epoch,
                    &cfg,
                    seats.read_only(actor),
                    home,
                ) {
                    Ok(result) => {
                        if actor == super::antigravity::ACTOR {
                            link.observed(&bytes);
                        }
                        json_reply(200, json!({"ok":true,"result":result}))
                    }
                    Err(e) => reject(409, &e),
                },
            },
            Route::Observe(bytes) => match super::agents::write(&db, &bytes, epoch, now()) {
                Ok(reply) => json_reply(200, reply),
                Err(_) => reject(409, "登记条件不符，请核对原会话、状态与版本"),
            },
            Route::Agents => match runtime.status(&cfg, &db, &access.token) {
                Ok(mut snapshot) => json_reply(200, snapshot["agents"].take()),
                Err(_) => reject(503, "会话投影暂不可用"),
            },
            Route::Status => match runtime.status(&cfg, &db, &access.token) {
                Ok(mut snapshot) => {
                    link.render(&mut snapshot);
                    json_reply(200, snapshot)
                }
                Err(_) => reject(503, "项目状态暂不可用，请检查原库"),
            },
            Route::CommandReceipt(bytes) => match engine::command_receipt(&db, &bytes) {
                Ok(result) => json_reply(200, json!({"ok":true,"result":result})),
                Err(error) => reject(409, &error),
            },
            Route::Command(bytes) => match engine::command(home, &cfg, &db, &bytes) {
                Ok(action) => {
                    match action.as_str() {
                        "stop" => exit = Some(false),
                        "restart" => exit = Some(true),
                        _ => {}
                    }
                    if serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| v["op"] == "backup") {
                        runtime.last_backup = last_backup(home, &db);
                    }
                    json_reply(200, json!({"ok":true,"action":action}))
                }
                Err(error) => reject(409, &error),
            },
            _ => unreachable!("page and health checks bypass the writer"),
        };
        if let Some(head) = before
            && reply.status_code().0 == 200
            && head != db.head().map_err(err)?
        {
            due = Some(Instant::now());
        }
        let _ = call.reply.send(reply);
        if let Some(restart) = exit {
            let _ = call.flushed.recv_timeout(Duration::from_secs(1));
            for _ in 0..WORKERS {
                server.unblock();
            }
            return Ok(restart);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Job, Ledger, backup};
    use super::*;
    use tiny_http::TestRequest;

    #[test]
    fn agent_observations_are_not_dispatch_requests() {
        assert!(!wakes_scheduler(&Route::Observe(vec![])));
        assert!(!wakes_scheduler(&Route::Agents));
    }
    #[test]
    fn reading_notices_does_not_wake_dispatch() {
        let call = |op| {
            Route::Team(
                None,
                json!({"area":"command_center","body":{"op":op}})
                    .to_string()
                    .into_bytes(),
            )
        };
        assert!(!wakes_scheduler(&call("read")));
        assert!(!wakes_scheduler(&call("ask")));
        assert!(!wakes_scheduler(&call("note")));
        assert!(wakes_scheduler(&call("analysis")));
        assert!(wakes_scheduler(&call("task")));
        assert!(wakes_scheduler(&call("withdraw")));
        for area in ["filter", "view_query", "saved_views", "relations", "waits"] {
            let data = json!({"area":area}).to_string().into_bytes();
            assert!(!wakes_scheduler(&Route::Team(None, data)));
        }
        assert!(wakes_scheduler(&call("ballot")));
        assert!(wakes_scheduler(&call("activate")));
        assert!(wakes_scheduler(&Route::Command(vec![])));
    }

    #[test]
    fn reading_an_integration_repair_plan_does_not_wake_dispatch() {
        let query = br#"{"area":"integration_query","body":{"op":"repair_plan","id":"batch","report_sha256":"digest","issue":7}}"#;
        assert!(!wakes_scheduler(&Route::Team(None, query.to_vec())));
        let write = br#"{"area":"integration","body":{"op":"link_repair"}}"#;
        assert!(wakes_scheduler(&Route::Team(None, write.to_vec())));
    }

    #[test]
    fn only_synthetic_pr_observations_are_passive_in_integration() {
        let route = |area, op, request| {
            Route::Team(
                None,
                json!({"area":area,"request":request,"expected":1,"body":{"op":op}})
                    .to_string()
                    .into_bytes(),
            )
        };
        let first = "00000000-0000-4000-8000-000000000001";
        let next = "00000000-0000-4000-8000-000000000002";
        for op in ["bind_pr", "observe_pr"] {
            for request in [first, next] {
                assert!(!wakes_scheduler(&route("integration", op, request)));
            }
            assert!(wakes_scheduler(&route("board", op, first)));
        }
        for op in ["record", "link_repair", "other"] {
            assert!(wakes_scheduler(&route("integration", op, first)));
        }
    }

    #[test]
    fn only_a_well_formed_health_observer_seat_change_is_passive() {
        let seat = |raw: &[u8]| Route::Seat(raw.to_vec());
        assert!(!wakes_scheduler(&seat(
            br#"{"op":"observe_health","actor":4,"guard":7}"#
        )));
        assert!(!wakes_scheduler(&Route::Team(
            None,
            br#"{"area":"health_query","body":{"id":7}}"#.to_vec()
        )));
        for op in ["issue", "observe", "revoke", "ag_enable", "ag_disable"] {
            let raw = serde_json::to_vec(&json!({"op":op,"actor":4})).unwrap();
            assert!(wakes_scheduler(&seat(&raw)));
        }
        for raw in [
            br#"{"op":"observe_health","actor":4}"#.as_slice(),
            br#"{"op":"observe_health","actor":4,"guard":0}"#,
            br#"{"op":"observe_health","actor":1,"guard":7}"#,
            br#"{"op":"observe_health","actor":4,"guard":7,"guard":8}"#,
            br#"{"op":"issue","op":"observe_health","actor":4,"guard":7}"#,
            br#"{"op":"observe_health","actor":4,"guard":7,"extra":true}"#,
        ] {
            assert!(wakes_scheduler(&seat(raw)));
        }
    }

    fn access() -> Access {
        Access {
            host: "127.0.0.1:39500".into(),
            key: "local-test".into(),
            token: "current-process".into(),
            browsers: Mutex::default(),
        }
    }

    fn field(name: &str, value: &str) -> Header {
        Header::from_bytes(name, value).unwrap()
    }

    fn get(path: &str) -> TestRequest {
        TestRequest::new()
            .with_path(path)
            .with_header(field("Host", &access().host))
    }

    fn command() -> TestRequest {
        get("/api/command")
            .with_method(Method::Post)
            .with_header(field("X-Workflow-Access", &access().key))
            .with_header(field("Origin", "http://127.0.0.1:39500"))
            .with_header(field("Content-Type", "application/json"))
            .with_body(r#"{"op":"pause"}"#)
    }

    fn check(req: TestRequest) -> Result<Route, u16> {
        route(&mut req.into(), &access())
    }

    #[test]
    fn command_receipt_requires_controller_and_never_wakes_dispatch() {
        const PATH: &str = "/api/command/receipt";
        let post = || {
            get(PATH)
                .with_method(Method::Post)
                .with_header(field("Origin", "http://127.0.0.1:39500"))
                .with_header(field("Content-Type", "application/json"))
                .with_body(r#"{"op":"new"}"#)
        };
        let key = || field("X-Workflow-Access", &access().key);
        let token = || field("X-Workflow-Token", &access().token);
        assert_eq!(check(get(PATH)), Err(405));
        assert_eq!(check(post().with_header(key())), Err(403));
        assert_eq!(
            check(
                post()
                    .with_header(key())
                    .with_header(field("X-Workflow-Token", "old"))
            ),
            Err(403)
        );
        assert_eq!(
            check(post().with_header(field("X-Workflow-Seat", &"a".repeat(64)))),
            Err(403)
        );
        let route = check(post().with_header(key()).with_header(token())).unwrap();
        assert!(matches!(&route, Route::CommandReceipt(_)));
        assert!(!wakes_scheduler(&route));
    }

    #[test]
    fn pairing_requires_primary_approval_and_allows_one_redemption() {
        let access = access();
        let post = |path: &str| {
            get(path)
                .with_method(Method::Post)
                .with_header(field("Content-Type", "application/json"))
        };
        let origin = || field("Origin", "http://127.0.0.1:39500");
        let pair = || {
            post("/api/pair").with_body(
                r#"{"nonce":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}"#,
            )
        };
        assert_eq!(check(pair()), Err(403));
        assert_eq!(
            check(pair().with_header(origin()).with_body(r#"{"nonce":"A"}"#)),
            Err(400)
        );
        let digest = hash(&"a".repeat(64));
        assert_eq!(
            check(pair().with_header(origin())),
            Ok(Route::Pair(digest.clone()))
        );
        let approve = |key: &str| {
            post("/api/approve-browser")
                .with_header(origin())
                .with_header(field("X-Workflow-Token", &access.token))
                .with_header(field("X-Workflow-Access", key))
                .with_body(r#"{"code":"ffe054fe7ae0cb6dc65c"}"#)
        };
        let code = &digest[..20];
        assert_eq!(check(approve(&access.key)), Ok(Route::Approve(code.into())));
        let at = Instant::now();
        let key = {
            let mut browsers = access.browsers.lock().unwrap();
            assert_eq!(browsers.approve(code, at), Err(409));
            assert_eq!(browsers.pair(digest.clone(), at), Ok(None));
            browsers.approve(code, at).unwrap();
            assert_eq!(browsers.approve(code, at), Err(409));
            let key = browsers.pair(digest.clone(), at).unwrap().unwrap();
            assert!(lower_hex(&key, 64));
            assert_eq!(browsers.pair(digest.clone(), at), Err(409));
            key
        };
        let status = || get("/api/status").with_header(field("X-Workflow-Access", &key));
        assert_eq!(route(&mut status().into(), &access), Ok(Route::Status));
        assert_eq!(route(&mut approve(&key).into(), &access), Err(403));
        assert_eq!(check(status()), Err(403));
    }

    #[test]
    fn pairing_deadlines_do_not_slide_and_pending_count_is_bounded() {
        let mut browsers = Browsers::default();
        let nonce = hash(&"f".repeat(64));
        let at = Instant::now();
        browsers.pair(nonce.clone(), at).unwrap();
        browsers
            .pair(nonce.clone(), at + Duration::from_secs(179))
            .unwrap();
        let expired = at + Duration::from_secs(180);
        assert_eq!(browsers.approve(&nonce[..20], expired), Err(409));
        browsers.pair(nonce.clone(), expired).unwrap();
        browsers.approve(&nonce[..20], expired).unwrap();
        let late = expired + Duration::from_secs(60);
        assert_eq!(browsers.pair(nonce, late), Ok(None));
        for i in 1..MAX_PENDING {
            browsers.pair(hash(&i.to_string()), late).unwrap();
        }
        assert_eq!(browsers.pair(hash("extra"), late), Err(429));
        assert!(browsers.issued.is_empty());
    }

    #[test]
    fn host_and_private_status_require_exact_binding() {
        assert_eq!(check(get("/")), Ok(Route::Page));
        assert_eq!(check(get("/health")), Ok(Route::Health));
        assert_eq!(check(get("/api/status")), Err(403));
        assert_eq!(check(get("/api/status?key=local-test")), Err(404));
        let valid = || get("/api/status").with_header(field("X-Workflow-Access", &access().key));
        assert_eq!(check(valid()), Ok(Route::Status));
        assert_eq!(
            check(valid().with_header(field("host", &access().host))),
            Err(400)
        );
        assert_eq!(
            check(valid().with_header(field("x-workflow-access", "other"))),
            Err(400)
        );
        assert_eq!(
            check(valid().with_header(field("Origin", "null"))),
            Err(403)
        );
        assert_eq!(check(valid().with_method(Method::Post)), Err(405));
        assert_eq!(
            check(get("/").with_remote_addr("192.0.2.1:4000".parse().unwrap())),
            Err(403)
        );
        assert_eq!(
            check(TestRequest::new().with_header(field("Host", "localhost:39500"))),
            Err(403)
        );
    }

    #[test]
    fn commands_require_same_origin_process_token_and_bounded_json() {
        let token = || field("X-Workflow-Token", &access().token);
        let valid = || command().with_header(token());
        assert_eq!(
            check(valid()),
            Ok(Route::Command(br#"{"op":"pause"}"#.to_vec()))
        );
        assert_eq!(check(command()), Err(403));
        assert_eq!(
            check(command().with_header(field("X-Workflow-Token", "old-process"))),
            Err(403)
        );
        let base = || {
            get("/api/command")
                .with_method(Method::Post)
                .with_header(field("X-Workflow-Access", &access().key))
                .with_header(token())
                .with_body("{}")
        };
        for origin in ["null", "http://127.0.0.1:39501", "https://127.0.0.1:39500"] {
            assert_eq!(check(base().with_header(field("Origin", origin))), Err(403));
        }
        assert_eq!(check(base()), Err(403));
        assert_eq!(
            check(
                base()
                    .with_header(field("Origin", "http://127.0.0.1:39500"))
                    .with_header(field("Content-Type", "text/plain"))
            ),
            Err(415)
        );
        assert_eq!(check(valid().with_body("[]")), Err(400));
        assert_eq!(check(valid().with_body("{")), Err(400));
        assert_eq!(
            check(valid().with_header(field("Content-Length", "65537"))),
            Err(413)
        );
        assert_eq!(
            check(valid().with_header(field("Content-Length", "4096"))),
            Err(400)
        );
        assert_eq!(
            check(valid().with_header(field("Transfer-Encoding", "chunked"))),
            Err(400)
        );
    }

    #[test]
    fn page_only_allows_its_own_scripts_and_cannot_be_cached() {
        let reply = page();
        let value = |r: &Reply, name: &'static str| {
            r.headers()
                .iter()
                .find(|h| h.field.equiv(name))
                .unwrap()
                .value
                .to_string()
        };
        assert_eq!(value(&reply, "Cache-Control"), "no-store");
        assert_eq!(value(&reply, "X-Frame-Options"), "DENY");
        let csp = value(&reply, "Content-Security-Policy");
        assert!(csp.contains("connect-src 'self'"));
        assert!(!csp.contains("unsafe-inline"));
        assert_ne!(value(&page(), "Content-Security-Policy"), csp);
        let nonce = csp
            .split("script-src 'nonce-")
            .nth(1)
            .unwrap()
            .split('\'')
            .next()
            .unwrap();
        let html = String::from_utf8(reply.into_reader().into_inner()).unwrap();
        for tag in ["script", "style"] {
            let count = html.matches(&format!("<{tag} nonce=\"{nonce}\">")).count();
            assert!(count > 0);
            assert_eq!(count, html.matches(&format!("<{tag}")).count());
        }
    }

    #[test]
    fn status_is_flat_read_only_and_uses_latest_intact_snapshot() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        fs::create_dir(home.join("backups")).unwrap();
        let db = SqliteLedger::init(&home.join("ledger"), PROJECT).unwrap();
        let mut state = Office::default();
        state.items.push(Job {
            state: "reviewing".into(),
            ..Job::default()
        });
        db.transact(|tx| state.put(tx)).unwrap();
        assert_eq!(last_backup(home, &db), None);
        let old = backup(&db, home).unwrap();
        for _ in 0..9 {
            db.transact(|tx| state.put(tx)).unwrap();
        }
        let newest = backup(&db, home).unwrap();
        let before = db.head().unwrap();
        assert_eq!(last_backup(home, &db), Some(newest.clone()));
        fs::write(home.join("backups").join(newest).join("records"), b"{}").unwrap();
        let runtime = Runtime {
            started: 1,
            build: "example".into(),
            last_backup: last_backup(home, &db),
            issue: "check".into(),
        };
        let cfg = Config {
            format: 1,
            mode: "pilot".into(),
            root: "test".into(),
            baseline: "0".repeat(40),
            port: 39500,
            codex: "dummy".into(),
            codex_digest: String::new(),
            access: "not-for-serialization".into(),
        };
        let output = runtime.status(&cfg, &db, "token").unwrap();
        assert_eq!(output["busy"], true);
        assert_eq!(output["executor_seat"]["state"], "conflict");
        assert_eq!(output["executor_seat"]["occupied"], 1);
        assert_eq!(output["token"], "token");
        assert_eq!(output["last_backup"], old);
        assert_eq!(output["items"][0]["state"], "reviewing");
        assert_eq!(output["issue"], "check");
        assert!(!output.to_string().contains(&cfg.access));
        assert_eq!(db.head().unwrap(), before);
    }
}
