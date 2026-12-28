//! A single, explicit paid production slot. Codex owns both independent review operations.
//! No generic command, provider URL, retries or untrusted model tools.
use super::*;
use std::process::Stdio;
const MAKER: &str = include_str!("../../../../ops/deepseek/maker.mjs");
pub(super) const MODEL: &str = "deepseek-v4-pro";
pub(super) const UNCONFIRMED: &str = "DeepSeek 计费结果未决，只核对原操作";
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
    if !r.eligible(s) {
        return Err(Error::Pending);
    }
    Ok(Some(Ticket {
        route: r.clone(),
        run: j.run,
        until: s.native.expires(),
        operation: secret().map_err(|_| Error::InvalidData)?[..32].to_owned(),
    }))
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
#[derive(Deserialize)]
#[serde(untagged)]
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
        error: String,
    },
}
fn invoke(dir: &Path, req: &codex::Request, t: &Ticket) -> R<Reply> {
    let (exe, digest) = runtime()?;
    if digest != t.route.runtime_sha256 {
        return Err("Harness 版本指纹已变，停止外发".into());
    }
    let cwd = dir.join("empty");
    regular_root(&cwd)?;
    if fs::read_dir(&cwd).map_err(err)?.next().is_some() {
        return Err("执行目录非空".into());
    }
    let script = dir.join("maker.mjs");
    save(&script, MAKER.as_bytes())?;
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
        return Err("双端许可已过期".into());
    }
    let mut child = proc.spawn().map_err(|_| "Harness 未启动")?;
    let Ok(()) = child
        .stdin
        .take()
        .unwrap()
        .write_all(packet.to_string().as_bytes())
    else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(UNCONFIRMED.into());
    };
    let output = child.wait_with_output().map_err(|_| UNCONFIRMED)?;
    let response: Reply = serde_json::from_slice(&output.stdout).map_err(|_| UNCONFIRMED)?;
    if !output.status.success() && matches!(response, Reply::Done { .. }) {
        return Err(UNCONFIRMED.into());
    }
    Ok(response)
}
pub(super) fn run(
    cfg: &Config,
    dir: &Path,
    req: &codex::Request,
    t: &Ticket,
) -> R<codex::ResultFile> {
    if !t.valid(t.route.job, req.run) || !req.resume.is_empty() || now() >= t.until {
        return Err("制作许可不匹配或已过期".into());
    }
    let h = if cfg.mode == "pilot" {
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
        match invoke(dir, req, t)? {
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
            Reply::Fault { error } if error == "quota" => {
                return Err("DeepSeek 额度不足或限流，禁止自动重发".into());
            }
            Reply::Fault { error }
                if matches!(error.as_str(), "sign_in_required" | "unauthorized") =>
            {
                return Err("请核对 DeepSeek 账户授权".into());
            }
            _ => return Err(UNCONFIRMED.into()),
        }
    };
    if !h.check(t, req) {
        return Err(UNCONFIRMED.into());
    }
    save(
        &dir.join("handoff.json"),
        &serde_json::to_vec(&h).map_err(|_| UNCONFIRMED)?,
    )
    .map_err(|_| UNCONFIRMED)?;
    Ok(h.result(t))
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
    let Some(h) = read(dir, req, t) else {
        return Ok(false);
    };
    if !t.drill() && now().saturating_sub(j.updated) < 10 {
        return Ok(false);
    }
    let path = dir.join("result.json");
    if !path.try_exists().map_err(err)? {
        save(&path, &serde_json::to_vec(&h.result(t)).map_err(err)?)?;
        save(&dir.join("reconnected"), sha(h.text.as_bytes()).as_bytes())?;
    }
    Ok(true)
}
