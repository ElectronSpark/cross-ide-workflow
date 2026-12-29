//! A single, explicit paid production slot. Codex owns both independent review operations.
//! No generic command, provider URL, retries or untrusted model tools.
use super::*;
use std::process::Stdio;
const MAKER: &str = include_str!("../../../../ops/deepseek/maker.mjs");
pub(super) const MODEL: &str = "deepseek-v4-pro";
pub(super) const UNCONFIRMED: &str = "DeepSeek 计费结果未决，只核对原操作";
pub(super) const ACCOUNT_EXHAUSTED: &str = "DeepSeek 账户额度已用尽，停止付费制作";
pub(super) const EXHAUSTION_OUTBOX: &str = "account-exhausted.json";
fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn hex(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || matches!(c, b'a'..=b'f'))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Route {
    pub job: u64,
    maker: String,
    review: String,
    model: String,
    paid_calls: u64,
    max_tokens: u64,
    runtime_sha256: String,
    pub disconnect_after_save: bool,
}
pub(super) fn parse(v: &Value) -> R<Route> {
    let r: Route = serde_json::from_value(v.clone()).map_err(|_| "混合路由字段不完整")?;
    if r.job == 0
        || r.maker != "deepseek-harness"
        || r.review != "codex"
        || r.model != MODEL
        || r.paid_calls != 1
        || r.max_tokens != 2048
        || !hex(&r.runtime_sha256)
    {
        return Err("只允许 DeepSeek Pro 一次制作、Codex 两次复核".into());
    }
    Ok(r)
}
impl Route {
    pub(super) fn eligible(&self, s: &Office) -> bool {
        let mut jobs = s.items.iter().filter(|j| j.group == self.job);
        !s.paused
            && s.issue.is_empty()
            && jobs.next().is_some_and(|j| {
                j.id == self.job
                    && j.attempt == 0
                    && j.run == 0
                    && j.task == 0
                    && j.state == "queued"
                    && j.phase == "work"
                    && !j.plan.cancelled
                    && !j.plan.held
                    && j.candidate.is_empty()
                    && j.reason.is_empty()
                    && j.maker.is_none()
            })
            && jobs.next().is_none()
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Ticket {
    route: Route,
    run: u64,
    until: u64,
    operation: String,
}
impl Ticket {
    pub(super) fn context(&self) -> String {
        let n = &self.operation;
        format!(
            "{}-{}-{}-{}-{}",
            &n[..8],
            &n[8..12],
            &n[12..16],
            &n[16..20],
            &n[20..]
        )
    }
    pub(super) fn drill(&self) -> bool {
        self.route.disconnect_after_save
    }
    pub(super) fn valid(&self, job: u64, run: u64) -> bool {
        self.route.job == job
            && self.run == run
            && self.operation.len() == 32
            && self.operation.bytes().all(|b| b.is_ascii_hexdigit())
            && parse(&json!(self.route)).is_ok()
    }
}

pub(super) fn selected(
    s: &Office,
    j: &Job,
    grant: &resource_center::models::Grant,
) -> Result<Ticket, Error> {
    if s.native.deepseek_exhaustion.is_some() {
        return Err(Error::Pending);
    }
    let route = Route {
        job: grant.job,
        maker: "deepseek-harness".into(),
        review: "codex".into(),
        model: MODEL.into(),
        paid_calls: 1,
        max_tokens: 2048,
        runtime_sha256: grant.runtime_sha256.clone(),
        disconnect_after_save: false,
    };
    if j.attempt != 1 || grant.paid_calls != 1 || !route.eligible(s) {
        return Err(Error::Pending);
    }
    Ok(Ticket {
        route,
        run: j.run,
        until: s.native.expires(),
        operation: secret().map_err(|_| Error::InvalidData)?[..32].to_owned(),
    })
}
pub(super) fn ticket(s: &Office, j: &Job) -> Result<Option<Ticket>, Error> {
    let Some(r) = &s.native.dual else {
        return Ok(None);
    };
    if r.job != j.id || j.id != j.group {
        return Err(Error::Pending);
    }
    let stage = match j.phase.as_str() {
        "work" => 3,
        "check" => 2,
        "review" => 1,
        _ => return Err(Error::Pending),
    };
    if s.native.view("", false, None)["remaining"] != stage || j.attempt != 1 {
        return Err(Error::Pending);
    }
    if stage != 3 {
        if !j
            .maker
            .as_ref()
            .is_some_and(|m| m.valid(j.id, m.run) && m.route == *r && m.context() == j.author)
        {
            return Err(Error::Pending);
        }
        return Ok(None);
    }
    if s.native.deepseek_exhaustion.is_some() || !r.eligible(s) {
        return Err(Error::Pending);
    }
    Ok(Some(Ticket {
        route: r.clone(),
        run: j.run,
        until: s.native.expires(),
        operation: secret().map_err(|_| Error::InvalidData)?[..32].to_owned(),
    }))
}

// A terminal provider fault carries only the original operation identifiers.
// Recovery still requires the exact reserved input and the worker start evidence.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Exhaustion {
    job: u64,
    run: u64,
    operation: String,
}
impl Exhaustion {
    fn from_ticket(t: &Ticket) -> Self {
        Self {
            job: t.route.job,
            run: t.run,
            operation: t.operation.clone(),
        }
    }
    fn result(&self) -> codex::ResultFile {
        codex::ResultFile {
            meter: None,
            run: self.run,
            thread: String::new(),
            text: String::new(),
            fault: ACCOUNT_EXHAUSTED.into(),
        }
    }
    pub(super) fn matches_result(&self, f: &codex::ResultFile) -> bool {
        self.run == f.run
            && f.fault == ACCOUNT_EXHAUSTED
            && f.thread.is_empty()
            && f.text.is_empty()
            && f.meter.is_none()
    }
}
pub(super) fn save_exhaustion(dir: &Path, t: &Ticket) -> R<codex::ResultFile> {
    let receipt = Exhaustion::from_ticket(t);
    save(
        &dir.join(EXHAUSTION_OUTBOX),
        &serde_json::to_vec(&receipt).map_err(|_| UNCONFIRMED)?,
    )
    .map_err(|_| UNCONFIRMED)?;
    Ok(receipt.result())
}
pub(super) fn read_exhaustion(dir: &Path, req: &codex::Request) -> Option<Exhaustion> {
    let ticket = req.maker.as_ref()?;
    let proof: Exhaustion =
        serde_json::from_slice(&codex::read_regular(&dir.join(EXHAUSTION_OUTBOX), 256)?).ok()?;
    (proof == Exhaustion::from_ticket(ticket)).then_some(proof)
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Handoff {
    operation: String,
    input_sha256: String,
    request_sha256: String,
    input_tokens: u64,
    output_tokens: u64,
    run: u64,
    text: String,
    text_sha256: String,
}
impl Handoff {
    fn check(&self, t: &Ticket, req: &codex::Request) -> bool {
        self.run == req.run
            && self.operation == t.operation
            && self.input_sha256 == sha(req.prompt.as_bytes())
            && self.text_sha256 == sha(self.text.as_bytes())
            && !self.text.trim().is_empty()
            && self.text.len() <= 32000
            && hex(&self.request_sha256)
            && (1..=2048).contains(&self.output_tokens)
    }
    fn usage(&self, t: &Ticket) -> Value {
        json!({"model":MODEL,"provider":"deepseek-account","context_kind":"local-one-shot",
          "request_sha256":self.request_sha256,"prompt_sha256":self.input_sha256,
          "input_tokens":self.input_tokens,"output_tokens":self.output_tokens,"disconnected":t.drill()})
    }
    fn result(&self, t: &Ticket) -> codex::ResultFile {
        codex::ResultFile {
            meter: None,
            run: self.run,
            thread: t.context(),
            text: self.text.clone(),
            fault: String::new(),
        }
    }
}
pub(super) fn runtime() -> R<(PathBuf, String)> {
    let app = PathBuf::from(std::env::var_os("USERPROFILE").ok_or("本机账号不可用")?)
        .join("AppData/Local/Programs/DeepSeek Harness");
    regular_root(&app)?;
    let exe = app.join("DeepSeek Harness.exe");
    let mut fingerprint = Sha256::new();
    for file in [&exe, &app.join("resources/app.asar")] {
        let mut src = fs::File::open(file).map_err(|_| "未安装 Harness")?;
        let mut hash = Sha256::new();
        std::io::copy(&mut src, &mut hash).map_err(|_| "无法核对 Harness")?;
        fingerprint.update(hash.finalize());
    }
    Ok((exe, format!("{:x}", fingerprint.finalize())))
}
// A diagnostic is never a receipt, an outbox, or permission to run again.
// Persist only closed categories and digests of the exact wrapper inputs.
const DIAGNOSTIC: &str = "maker-fault.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Cause {
    Setup,
    Spawn,
    PreflightExpired,
    PreflightSignIn,
    PreflightModel,
    PreflightRejected,
    Pipe,
    WorkerExit,
    NoReply,
    Protocol,
    Timeout,
    Runtime,
    StreamExpired,
    StreamDenied,
    RateLimited,
    TokenLimit,
    TextLimit,
    InvalidText,
    InvalidUsage,
    MissingUsage,
    MissingRequestId,
    UnexpectedEvent,
    StreamOrder,
    TruncatedStream,
    FinishRejected,
    StreamError,
    InvalidHandoff,
    HandoffWrite,
}

impl Cause {
    fn before_generation(self) -> bool {
        matches!(
            self,
            Self::Setup
                | Self::Spawn
                | Self::PreflightExpired
                | Self::PreflightSignIn
                | Self::PreflightModel
                | Self::PreflightRejected
        )
    }
    fn message(self) -> &'static str {
        match self {
            Self::Setup => "Harness 本机预检失败，未发起制作",
            Self::Spawn => "Harness 未启动，未发起制作",
            Self::PreflightExpired => "DeepSeek 许可已过期，未发起制作",
            Self::PreflightSignIn => "请核对 DeepSeek 账户授权，未发起制作",
            Self::PreflightModel => "DeepSeek 模型不可用，未发起制作",
            Self::PreflightRejected => "DeepSeek 模型发现失败，未发起制作",
            _ => UNCONFIRMED,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Detail {
    stage: String,
    reason: String,
    operation_sha256: String,
    input_sha256: String,
}
impl Detail {
    fn matches(&self, t: &Ticket, req: &codex::Request) -> bool {
        self.operation_sha256 == sha(t.operation.as_bytes())
            && self.input_sha256 == sha(req.prompt.as_bytes())
    }
}

fn cause(error: &str, detail: Option<&Detail>, t: &Ticket, req: &codex::Request) -> Cause {
    let Some(d) = detail else {
        return match error {
            "timeout" => Cause::Timeout,
            "runtime" => Cause::Runtime,
            _ => Cause::Protocol,
        };
    };
    if !d.matches(t, req) {
        return Cause::Protocol;
    }
    match (d.stage.as_str(), error, d.reason.as_str()) {
        ("preflight", "expired", "expired") => Cause::PreflightExpired,
        ("preflight", "sign_in_required", "sign_in_required")
        | ("preflight", "unauthorized", "unauthorized") => Cause::PreflightSignIn,
        ("preflight", "model_unavailable", "model_unavailable") => Cause::PreflightModel,
        ("preflight", "rate_limited", "rate_limited")
        | ("preflight", "unconfirmed", "sdk_error") => Cause::PreflightRejected,
        ("stream", "expired", "expired") => Cause::StreamExpired,
        ("stream", "unauthorized", "unauthorized") => Cause::StreamDenied,
        ("stream", "rate_limited", "rate_limited") => Cause::RateLimited,
        ("stream", "unconfirmed", reason) => match reason {
            "token_limit" => Cause::TokenLimit,
            "text_limit" => Cause::TextLimit,
            "invalid_text" => Cause::InvalidText,
            "invalid_usage" => Cause::InvalidUsage,
            "missing_usage" => Cause::MissingUsage,
            "missing_request_id" => Cause::MissingRequestId,
            "unexpected_event" => Cause::UnexpectedEvent,
            "stream_order" => Cause::StreamOrder,
            "truncated_stream" => Cause::TruncatedStream,
            "finish_rejected" => Cause::FinishRejected,
            "sdk_error" => Cause::StreamError,
            _ => Cause::Protocol,
        },
        _ => Cause::Protocol,
    }
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Diagnostic {
    job: u64,
    run: u64,
    input_sha256: String,
    started_sha256: String,
    cause: Cause,
}

impl Diagnostic {
    fn bound(dir: &Path, req: &codex::Request, cause: Cause) -> Option<Self> {
        regular_root(dir).ok()?;
        let t = req.maker.as_ref()?;
        if !t.valid(t.route.job, req.run) || !req.resume.is_empty() {
            return None;
        }
        Some(Self {
            job: t.route.job,
            run: req.run,
            input_sha256: sha(&serde_json::to_vec(req).ok()?),
            started_sha256: sha(&codex::read_regular(&dir.join("started"), 32)?),
            cause,
        })
    }
}

fn rejected(dir: &Path, req: &codex::Request, cause: Cause) -> String {
    let saved = || -> Option<()> {
        let note = Diagnostic::bound(dir, req, cause)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir).ok()?;
        tmp.write_all(&serde_json::to_vec(&note).ok()?).ok()?;
        tmp.as_file().sync_all().ok()?;
        tmp.persist_noclobber(dir.join(DIAGNOSTIC)).ok()?;
        Some(())
    };
    if saved().is_some() {
        cause.message().into()
    } else {
        UNCONFIRMED.into()
    }
}

fn bound_diagnostic(dir: &Path, req: &codex::Request) -> Option<(Cause, String)> {
    let bytes = codex::read_regular(&dir.join(DIAGNOSTIC), 1024)?;
    let note: Diagnostic = serde_json::from_slice(&bytes).ok()?;
    if note != Diagnostic::bound(dir, req, note.cause)? {
        return None;
    }
    Some((note.cause, sha(&bytes)))
}

// Only these causes require a bound stage=stream reply and a completed child wait.
// Bare bridge errors, absent replies and preflight notes retain the normal timeout.
pub(super) fn terminal_stream(dir: &Path, req: &codex::Request) -> Option<String> {
    let (cause, digest) = bound_diagnostic(dir, req)?;
    matches!(
        cause,
        Cause::StreamExpired
            | Cause::StreamDenied
            | Cause::RateLimited
            | Cause::TokenLimit
            | Cause::TextLimit
            | Cause::InvalidText
            | Cause::InvalidUsage
            | Cause::MissingUsage
            | Cause::MissingRequestId
            | Cause::UnexpectedEvent
            | Cause::StreamOrder
            | Cause::TruncatedStream
            | Cause::FinishRejected
            | Cause::StreamError
    )
    .then_some(digest)
}

pub(super) fn diagnostic(
    dir: &Path,
    req: &codex::Request,
    failure: Option<&codex::ResultFile>,
) -> Option<Value> {
    let (cause, digest) = bound_diagnostic(dir, req)?;
    let generation = if let Some(f) = failure {
        if !cause.before_generation()
            || f.run != req.run
            || !f.thread.is_empty()
            || !f.text.is_empty()
            || f.meter.is_some()
            || cause.message() != f.fault
        {
            return None;
        }
        "not_started"
    } else {
        // Even a preflight note alone cannot settle or release an operation.
        "unconfirmed"
    };
    Some(json!({"cause":cause, "generation":generation, "diagnostic_sha256":digest}))
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Reply {
    Done {
        ok: bool,
        operation: String,
        input_sha256: String,
        text: String,
        request_sha256: String,
        input_tokens: u64,
        output_tokens: u64,
    },
    Fault {
        ok: bool,
        error: String,
        diagnostic: Option<Detail>,
    },
}
fn invoke(dir: &Path, req: &codex::Request, t: &Ticket) -> Result<Reply, Cause> {
    let (exe, digest) = runtime().map_err(|_| Cause::Setup)?;
    if digest != t.route.runtime_sha256 {
        return Err(Cause::Setup);
    }
    let cwd = dir.join("empty");
    regular_root(&cwd).map_err(|_| Cause::Setup)?;
    if fs::read_dir(&cwd)
        .map_err(|_| Cause::Setup)?
        .next()
        .is_some()
    {
        return Err(Cause::Setup);
    }
    let script = dir.join("maker.mjs");
    save(&script, MAKER.as_bytes()).map_err(|_| Cause::Setup)?;
    let mut proc = Command::new(exe);
    hidden(&mut proc);
    proc.env_clear();
    for k in [
        "WINDIR",
        "SystemRoot",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "TEMP",
        "TMP",
    ] {
        if let Some(v) = std::env::var_os(k) {
            proc.env(k, v);
        }
    }
    proc.env("ELECTRON_RUN_AS_NODE", "1")
        .env("DSH_TELEMETRY_MODE", "DISABLED")
        .current_dir(cwd)
        .arg("--expose-internals")
        .arg(script)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let packet = json!({"protocol":1,"job":t.route.job,"run":req.run,"operation":t.operation,
        "prompt":req.prompt,"input_sha256":sha(req.prompt.as_bytes()),"model":MODEL,
        "until":t.until,"max_tokens":2048});
    if t.until <= now() {
        return Err(Cause::PreflightExpired);
    }
    let mut child = proc.spawn().map_err(|_| Cause::Spawn)?;
    let Ok(()) = child
        .stdin
        .take()
        .unwrap()
        .write_all(packet.to_string().as_bytes())
    else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(Cause::Pipe);
    };
    let output = child.wait_with_output().map_err(|_| Cause::WorkerExit)?;
    decode(&output.stdout, output.status.code())
}

fn decode(bytes: &[u8], exit: Option<i32>) -> Result<Reply, Cause> {
    if bytes.is_empty() {
        return Err(Cause::NoReply);
    }
    let response: Reply = serde_json::from_slice(bytes).map_err(|_| Cause::Protocol)?;
    match (&response, exit) {
        (Reply::Done { ok: true, .. }, Some(0)) | (Reply::Fault { ok: false, .. }, Some(1)) => {
            Ok(response)
        }
        _ => Err(Cause::Protocol),
    }
}
pub(super) fn missing_drill(home: &Path, cfg: &Config, maker: Option<&Ticket>) -> bool {
    cfg.mode == "pilot" && maker.is_some() && home.join("cost-missing").is_file()
}

pub(super) fn run(
    cfg: &Config,
    dir: &Path,
    req: &codex::Request,
    t: &Ticket,
) -> R<codex::ResultFile> {
    if !t.valid(t.route.job, req.run) || !req.resume.is_empty() || req.maker.as_ref() != Some(t) {
        return Err("制作许可不匹配或已过期".into());
    }
    if now() >= t.until {
        return Err(rejected(dir, req, Cause::PreflightExpired));
    }
    let h = if cfg.mode == "pilot" {
        if dir
            .parent()
            .and_then(Path::parent)
            .is_some_and(|home| home.join("cost-exhausted").is_file())
        {
            return save_exhaustion(dir, t);
        }
        Handoff {
            operation: t.operation.clone(),
            run: req.run,
            input_sha256: sha(req.prompt.as_bytes()),
            request_sha256: sha(b"pilot"),
            input_tokens: 1,
            output_tokens: 1,
            text: "candidate-S7-A1".into(),
            text_sha256: sha(b"candidate-S7-A1"),
        }
    } else {
        match invoke(dir, req, t).map_err(|fault| rejected(dir, req, fault))? {
            Reply::Done {
                ok: true,
                operation,
                input_sha256,
                text,
                request_sha256,
                input_tokens,
                output_tokens,
            } => {
                let text_sha256 = sha(text.as_bytes());
                Handoff {
                    operation,
                    input_sha256,
                    text,
                    request_sha256,
                    input_tokens,
                    output_tokens,
                    run: req.run,
                    text_sha256,
                }
            }
            Reply::Fault {
                ok: false,
                error,
                diagnostic: Some(ref d),
            } if error == "account_exhausted"
                && d.reason == error
                && matches!(d.stage.as_str(), "preflight" | "stream")
                && d.matches(t, req) =>
            {
                return save_exhaustion(dir, t);
            }
            Reply::Fault {
                ok: false,
                error,
                diagnostic,
            } => {
                return Err(rejected(
                    dir,
                    req,
                    cause(&error, diagnostic.as_ref(), t, req),
                ));
            }
            _ => return Err(rejected(dir, req, Cause::Protocol)),
        }
    };
    if !h.check(t, req) {
        return Err(rejected(dir, req, Cause::InvalidHandoff));
    }
    save(
        &dir.join("handoff.json"),
        &serde_json::to_vec(&h).map_err(|_| rejected(dir, req, Cause::HandoffWrite))?,
    )
    .map_err(|_| rejected(dir, req, Cause::HandoffWrite))?;
    Ok(h.result(t))
}

pub(super) fn outbox_present(dir: &Path) -> R<bool> {
    Ok(dir.join("handoff.json").try_exists().map_err(err)?
        || dir.join(EXHAUSTION_OUTBOX).try_exists().map_err(err)?)
}

fn read(dir: &Path, req: &codex::Request, t: &Ticket) -> Option<Handoff> {
    let h: Handoff =
        serde_json::from_slice(&codex::read_regular(&dir.join("handoff.json"), 262144)?).ok()?;
    h.check(t, req).then_some(h)
}
pub(super) fn usage(dir: &Path, req: &codex::Request, f: &codex::ResultFile) -> Option<Value> {
    let t = req.maker.as_ref()?;
    let h = read(dir, req, t)?;
    (f.fault.is_empty() && f.run == h.run && f.thread == t.context() && f.text == h.text)
        .then(|| h.usage(t))
}
// Recovery only copies an existing, bound response. No launch or model call here.
pub(super) fn reconnect(dir: &Path, j: &Job, req: &codex::Request) -> R<bool> {
    let Some(t) = req.maker.as_ref() else {
        return Ok(false);
    };
    if !t.valid(j.id, j.run) || !dir.exists() {
        return Ok(false);
    }
    regular_root(dir)?;
    if !t.drill() && now().saturating_sub(j.updated) < 10 {
        return Ok(false);
    }
    let (result, reconnected) = match (read(dir, req, t), read_exhaustion(dir, req)) {
        (Some(h), None) => (h.result(t), sha(h.text.as_bytes())),
        (None, Some(exhaustion)) => (exhaustion.result(), sha(ACCOUNT_EXHAUSTED.as_bytes())),
        _ => return Ok(false),
    };
    let path = dir.join("result.json");
    if !path.try_exists().map_err(err)? {
        save(&path, &serde_json::to_vec(&result).map_err(err)?)?;
        save(&dir.join("reconnected"), reconnected.as_bytes())?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request() -> codex::Request {
        let route = parse(
            &json!({"job":12,"maker":"deepseek-harness","review":"codex",
            "model":MODEL,"paid_calls":1,"max_tokens":2048,"runtime_sha256":"a".repeat(64),
            "disconnect_after_save":false}),
        )
        .unwrap();
        codex::Request {
            run: 55,
            prompt: "private fixture".into(),
            resume: String::new(),
            selection: None,
            maker: Some(Ticket {
                route,
                run: 55,
                until: 10,
                operation: "bf".repeat(16),
            }),
        }
    }

    #[test]
    fn faults_require_bound_preflight_before_non_delivery_is_reported() {
        let request = request();
        let t = request.maker.as_ref().unwrap();
        for (stage, error, reason, expected) in [
            ("preflight", "expired", "expired", Cause::PreflightExpired),
            ("stream", "expired", "expired", Cause::StreamExpired),
            (
                "preflight",
                "unauthorized",
                "unauthorized",
                Cause::PreflightSignIn,
            ),
            (
                "stream",
                "unauthorized",
                "unauthorized",
                Cause::StreamDenied,
            ),
            ("stream", "rate_limited", "rate_limited", Cause::RateLimited),
            (
                "stream",
                "unconfirmed",
                "missing_usage",
                Cause::MissingUsage,
            ),
            ("stream", "unconfirmed", "token_limit", Cause::TokenLimit),
            ("stream", "unconfirmed", "private fixture", Cause::Protocol),
            ("preflight", "unconfirmed", "missing_usage", Cause::Protocol),
        ] {
            let bytes = serde_json::to_vec(&json!({"ok":false,"error":error,
                "diagnostic":{"stage":stage,"reason":reason,"input_sha256":sha(request.prompt.as_bytes()),
                    "operation_sha256":sha(t.operation.as_bytes())}})).unwrap();
            assert!(decode(&bytes, Some(0)).is_err());
            let Reply::Fault {
                diagnostic: Some(mut d),
                ..
            } = decode(&bytes, Some(1)).unwrap()
            else {
                panic!()
            };
            assert_eq!(cause(error, Some(&d), t, &request), expected);
            d.operation_sha256 = "0".repeat(64);
            assert_eq!(cause(error, Some(&d), t, &request), Cause::Protocol);
            if stage == "stream" {
                assert_eq!(expected.message(), UNCONFIRMED);
            }
        }
        assert!(matches!(decode(b"", Some(1)), Err(Cause::NoReply)));
        assert!(matches!(
            decode(
                br#"{"ok":false,"error":"expired","extra":"private"}"#,
                Some(1)
            ),
            Err(Cause::Protocol)
        ));
        assert_eq!(cause("timeout", None, t, &request).message(), UNCONFIRMED);
        assert_eq!(cause("expired", None, t, &request).message(), UNCONFIRMED);
    }

    #[test]
    fn diagnostics_are_redacted_immutable_and_cannot_replace_a_receipt() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let mut req = request();
        save(&dir.join("started"), b"137\n").unwrap();
        assert_eq!(rejected(dir, &req, Cause::TokenLimit), UNCONFIRMED);
        let bytes = fs::read_to_string(dir.join(DIAGNOSTIC)).unwrap();
        assert!(!bytes.contains(&req.prompt));
        assert!(!bytes.contains(&req.maker.as_ref().unwrap().operation));
        assert_eq!(rejected(dir, &req, Cause::PreflightSignIn), UNCONFIRMED);
        let note = diagnostic(dir, &req, None).unwrap();
        assert_eq!(note["cause"], "token_limit");
        assert_eq!(note["generation"], "unconfirmed");
        assert!(!outbox_present(dir).unwrap());
        assert!(!dir.join("result.json").exists());
        req.prompt.push('x');
        assert!(diagnostic(dir, &req, None).is_none());
        req.prompt.pop();
        save(&dir.join("started"), b"138\n").unwrap();
        assert!(diagnostic(dir, &req, None).is_none());
    }
}
