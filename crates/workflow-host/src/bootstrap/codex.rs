//! 进程独立于宿主。收件前不发第二次，文件只承载这一轮的最少输入和输出。
use super::*;
use std::{
    io::{BufRead, BufReader},
    process::Stdio,
    time::{Duration, Instant},
};
#[derive(Serialize, Deserialize, Debug)]
pub(super) struct Request {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maker: Option<deepseek::Ticket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<workflow_application::model_policy::Pick>,
    pub run: u64,
    pub prompt: String,
    pub resume: String,
}
#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub(super) struct ResultFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meter: Option<Meter>,
    pub run: u64,
    pub thread: String,
    pub text: String,
    pub fault: String,
}

#[derive(Debug, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(super) struct Meter {
    reported_model: Option<String>,
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
}
pub(super) fn canonical_session(id: &str) -> Option<String> {
    if id.len() != 36 {
        return None;
    }

    let mut nonzero = false;
    for (i, byte) in id.bytes().enumerate() {
        match i {
            8 | 13 | 18 | 23 if byte == b'-' => {}
            8 | 13 | 18 | 23 => return None,
            _ if byte.is_ascii_hexdigit() => nonzero |= byte != b'0',
            _ => return None,
        }
    }

    nonzero.then(|| id.to_ascii_lowercase())
}

fn fingerprint(cfg: &Config, input: &[u8]) -> R<String> {
    let mut h = Sha256::new();
    h.update(serde_json::to_vec(cfg).map_err(err)?);
    h.update(input);
    Ok(format!("{:x}", h.finalize()))
}
pub(super) fn read_regular(path: &Path, limit: u64) -> Option<Vec<u8>> {
    let md = fs::symlink_metadata(path).ok()?;
    if !md.is_file() || md.len() > limit {
        return None;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if md.file_attributes() & 0x400 != 0 {
            return None;
        }
    }
    fs::read(path).ok().filter(|v| v.len() as u64 <= limit)
}
pub(super) fn seal_unstarted(home: &Path, run: u64) -> R<bool> {
    let base = home.join("runs");
    regular_root(&base)?;
    let dir = base.join(run.to_string());
    if !dir.exists() {
        fs::create_dir(&dir).map_err(err)?;
    }
    regular_root(&dir)?;
    let path = dir.join("started");
    match fs::File::create_new(&path) {
        Ok(mut marker) => {
            marker.write_all(b"sealed").map_err(err)?;
            marker.sync_all().map_err(err)?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            Ok(read_regular(&path, 6).is_some_and(|b| b == b"sealed"))
        }
        Err(e) => Err(err(e)),
    }
}
pub(super) fn launch(home: &Path, cfg: &Config, req: &Request) -> R<u32> {
    let base = home.join("runs");
    regular_root(&base)?;
    let dir = base.join(req.run.to_string());
    fs::create_dir(&dir).map_err(err)?;
    fs::create_dir(dir.join("empty")).map_err(err)?;
    let input = serde_json::to_vec(req).map_err(err)?;
    save(&dir.join("input.json"), &input)?;
    let mut c = Command::new(std::env::current_exe().map_err(err)?);
    hidden(&mut c);
    let original = Config::load(home)?;
    let rebound = original.codex != cfg.codex || original.codex_digest != cfg.codex_digest;
    c.arg("agent")
        .arg(home)
        .arg(req.run.to_string())
        .arg(fingerprint(cfg, &input)?);
    if rebound {
        c.arg(&cfg.codex).arg(&cfg.codex_digest);
    }
    let mut child = c
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(err)?;
    let pid = child.id();
    let observed = super::agents::watch(cfg.port, req.run);
    std::thread::spawn(move || {
        let _ = child.wait();
        drop(observed);
    });
    Ok(pid)
}
pub(super) fn agent(home: &Path, run: u64, expected: &str, binding: &[String]) -> R<()> {
    let mut cfg = Config::load(home)?;
    if let [path, digest] = binding {
        codex_rebind::apply(&mut cfg, Path::new(path), digest)?;
    }
    let dir = home.join("runs").join(run.to_string());
    regular_root(&dir)?;
    let input = fs::read(dir.join("input.json")).map_err(err)?;
    if fingerprint(&cfg, &input)? != expected {
        return Err("执行器或任务绑定已改变".into());
    }
    let req: Request = serde_json::from_slice(&input).map_err(err)?;
    if req.run != run {
        return Err("原号不一致".into());
    }
    let mut marker = fs::File::create_new(dir.join("started")).map_err(err)?;
    writeln!(marker, "{}", std::process::id()).map_err(err)?;
    marker.sync_all().map_err(err)?;
    let mut receipt = ResultFile {
        meter: None,
        run,
        thread: String::new(),
        text: String::new(),
        fault: String::new(),
    };
    if let Some(t) = &req.maker {
        if deepseek::missing_drill(home, &cfg, Some(t)) {
            return Err(deepseek::UNCONFIRMED.into());
        }
        match deepseek::run(&cfg, &dir, &req, t) {
            // Drop the worker transport after the durable response. The host must
            // reconstruct the missing result from the original outbox on its own.
            Ok(_) if t.drill() => std::process::exit(74),
            Ok(result) => receipt = result,
            // Missing receipt enters the normal uncertain state, retaining the
            // original reservation. Never turn an unknown charge into a free retry.
            Err(e) if e == deepseek::UNCONFIRMED => return Err(e),
            Err(e) => receipt.fault = e,
        }
    } else if let Err(e) = execute(&cfg, &dir, &req, &mut receipt) {
        receipt.fault = e;
        receipt.text.clear();
    }
    save(
        &dir.join("result.json"),
        &serde_json::to_vec(&receipt).map_err(err)?,
    )
}
fn receipt_text(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed
        .lines()
        .next()
        .is_some_and(|line| matches!(line, "ESCALATE" | "BLOCKED"))
    {
        // Keep the original first line when trimming could change signal recognition.
        text.into()
    } else {
        trimmed.into()
    }
}

fn execute(cfg: &Config, dir: &Path, req: &Request, out: &mut ResultFile) -> R<()> {
    if !cfg.codex_digest.is_empty()
        && cfg.codex_digest != format!("{:x}", Sha256::digest(fs::read(&cfg.codex).map_err(err)?))
    {
        return Err("执行器文件已变，需重新核验版本".into());
    }
    let cwd = dir.join("empty");
    regular_root(&cwd)?;
    if fs::read_dir(&cwd).map_err(err)?.next().is_some() {
        return Err("执行目录非空".into());
    }
    let mut c = Command::new(&cfg.codex);
    hidden(&mut c);
    c.current_dir(&cwd).args([
        "exec",
        "--json",
        "--skip-git-repo-check",
        "--sandbox",
        "read-only",
        "--web-search",
        "disabled",
        "--ignore-user-config",
        // 排除带旧任务原文的历史预批准命令。工具关闭，保留只读沙箱和原有审批。
        "--ignore-rules",
        "--disable",
        "shell_tool",
        "--disable",
        "unified_exec",
        "--disable",
        "apps",
        "--disable",
        "plugins",
        "--disable",
        "memories",
        "--disable",
        "multi_agent",
        "--disable",
        "multi_agent_v2",
    ]);
    if let Some(pick) = &req.selection {
        if pick.executor != "codex" {
            return Err("模型执行端不一致".into());
        }
        c.args(["--model", &pick.model, "--effort", &pick.effort]);
        if pick.tier == "fast" {
            c.args(["--service-tier", "fast"]);
        }
    }
    if req.resume.is_empty() {
        c.args(["--no-read-memories", "--no-subagents"]);
    } else {
        c.args(["resume", &req.resume]);
    }
    let mut child = c
        .arg("-")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(err)?;
    let stdout = child.stdout.take().ok_or("缺少输出管道")?;
    let reader = std::thread::spawn(move || {
        let mut content = Vec::new();
        for line in BufReader::new(stdout).lines() {
            let line = line.map_err(err)?;
            if line.len() > 256_000 || content.len() >= 256 {
                return Err("执行输出超限".into());
            }
            content.push(line);
        }
        Ok(content) as R<Vec<String>>
    });
    let start = Instant::now();
    let mut pipe = child.stdin.take().ok_or("缺少输入管道")?;
    let prompt = req.prompt.clone();
    let writer = std::thread::spawn(move || pipe.write_all(prompt.as_bytes()));
    let status = loop {
        if let Some(status) = child.try_wait().map_err(err)? {
            break status;
        }
        if start.elapsed() > Duration::from_secs(210) {
            let _ = child.kill();
            child.wait().map_err(err)?;
            return Err("执行超时或输入失败，原进程已结束".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    while !writer.is_finished() || !reader.is_finished() {
        if start.elapsed() > Duration::from_secs(215) {
            return Err("原进程退出后管道未关闭，拒收".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    if !status.success() {
        return Err(format!(
            "Codex 已退出 {status}，未采信输出。请核对连接、版本和账号可用性"
        ));
    }
    writer.join().map_err(|_| "输入线程失败")?.map_err(err)?;
    let lines = reader.join().map_err(|_| "读取执行进程失败")??;
    let mut done = false;
    let mut meter = Meter::default();
    for line in lines {
        let v: Value = serde_json::from_str(&line).map_err(|_| "执行协议不匹配")?;
        if let Some(model) = v["model"].as_str().filter(|id| {
            id.len() <= 100
                && id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_'))
        }) {
            meter.reported_model = Some(model.to_owned());
        }
        match v["type"].as_str() {
            Some("thread.started") if out.thread.is_empty() => {
                out.thread = v["thread_id"].as_str().ok_or("无会话号")?.into()
            }
            Some("turn.started") => {}
            Some("item.completed") if v["item"]["type"] == "agent_message" => {
                if v["item"]["phase"] != "commentary" {
                    out.text = receipt_text(v["item"]["text"].as_str().unwrap_or(""))
                }
            }
            Some("item.completed" | "item.started") if v["item"]["type"] == "reasoning" => {}
            Some("turn.completed") => {
                let usage = &v["usage"];
                meter.input_tokens = usage["input_tokens"].as_u64();
                meter.output_tokens = usage["output_tokens"].as_u64();
                meter.cached_input_tokens = usage["cached_input_tokens"].as_u64();
                if req.selection.is_some() {
                    out.meter = Some(std::mem::take(&mut meter));
                }
                done = true
            }
            _ => return Err("执行包含非预期事件，拒收".into()),
        }
    }
    if !done
        || out.text.is_empty()
        || out.text.len() > 32000
        || canonical_session(&out.thread).is_none()
        || (!req.resume.is_empty() && req.resume != out.thread)
    {
        return Err("输出缺失、超限或复核会话原号不符".into());
    }
    Ok(())
}

#[cfg(test)]
mod receipt_text_tests {
    use super::receipt_text;

    #[test]
    fn preserves_report_signal_position_without_changing_regular_codex_output() {
        for raw in [
            " ESCALATE\n{}",
            "\nBLOCKED\n{}",
            "ESCALATE\r\n{} ",
            "BLOCKED ",
        ] {
            assert_eq!(receipt_text(raw), raw);
        }
        for raw in ["候选", " CLEAN \n", "\nPASS\n依据 "] {
            assert_eq!(receipt_text(raw), raw.trim());
        }
    }
}
