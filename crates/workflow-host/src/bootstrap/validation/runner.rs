//! Fixed, compiled-in adapter for an operator-pinned local commit.
//! No request or model text is interpreted as a command, source, or tool path.
use super::super::{PROJECT, R};
use super::{Manifest, Outcome, StepResult, Ticket, Tool};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

const ADAPTER: &str = include_str!("runner.py");
const GUI: &str = include_str!("runner.cjs");
const TOOLS: [&str; 11] = [
    "git",
    "cargo",
    "rustc",
    "rustfmt",
    "cargo-fmt",
    "cargo-clippy",
    "clippy-driver",
    "python",
    "node",
    "chrome",
    "node_path",
];
const STEPS: [&str; 9] = [
    "scope", "format", "test", "clippy", "build", "gui", "diff", "boundary", "cleanup",
];
const TOOL_ERROR: &str = "受信工具或隔离路径不匹配";
const SCOPE_ERROR: &str = "核对已批准的提交、仓库边界与原始文件";
const IO_ERROR: &str = "固定验证工具未返回有效记录";
const TIMEOUT: &str = "达到隔离验证的总时限";
fn sha(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
fn pinned() -> String {
    sha([
        include_bytes!("runner.rs").as_slice(),
        ADAPTER.as_bytes(),
        GUI.as_bytes(),
    ]
    .concat())
}
fn ensure(ok: bool, message: &str) -> R<()> {
    if ok { Ok(()) } else { Err(message.to_owned()) }
}
fn hex(s: &str, len: usize) -> bool {
    s.len() == len
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && s.bytes().any(|b| b != b'0')
}
fn canonical(path: &Path) -> R<PathBuf> {
    ensure(path.is_absolute(), TOOL_ERROR)?;
    path.canonicalize().map_err(|_| TOOL_ERROR.into())
}
fn local(path: &Path) -> R<&str> {
    let text = path.to_str().ok_or(TOOL_ERROR)?;
    let plain = text.strip_prefix(r"\\?\").unwrap_or(text);
    ensure(
        !plain.starts_with(r"\\") && !plain.starts_with(r"UNC\"),
        TOOL_ERROR,
    )?;
    Ok(plain)
}
fn file_hash(path: &Path) -> R<String> {
    let mut file = fs::File::open(path).map_err(|_| TOOL_ERROR)?;
    let mut hash = Sha256::new();
    std::io::copy(&mut file, &mut hash).map_err(|_| TOOL_ERROR)?;
    Ok(format!("{:x}", hash.finalize()))
}
fn module_hash(dir: &Path) -> R<String> {
    let mut rows = BTreeMap::new();
    let mut folders = Vec::new();
    for package in ["playwright", "playwright-core"] {
        let path = dir.join(package);
        ensure(path.join("package.json").is_file(), TOOL_ERROR)?;
        folders.push(path);
    }
    while let Some(folder) = folders.pop() {
        ensure(canonical(&folder)? == folder, TOOL_ERROR)?;
        for item in fs::read_dir(&folder).map_err(|_| TOOL_ERROR)? {
            let item = item.map_err(|_| TOOL_ERROR)?;
            let path = item.path();
            let kind = item.file_type().map_err(|_| TOOL_ERROR)?;
            if kind.is_dir() {
                folders.push(path)
            } else {
                ensure(kind.is_file(), TOOL_ERROR)?;
                rows.insert(path, file_hash(&item.path())?);
            }
        }
    }
    Ok(sha(json!(rows).to_string()))
}
fn toolset(root: &Path, paths: &BTreeMap<String, PathBuf>) -> R<BTreeMap<String, Tool>> {
    ensure(paths.len() == TOOLS.len(), TOOL_ERROR)?;
    let mut set = BTreeMap::new();
    for key in TOOLS {
        let path = canonical(paths.get(key).ok_or(TOOL_ERROR)?)?;
        ensure(
            !path.starts_with(root) && !local(&path)?.contains(';'),
            TOOL_ERROR,
        )?;
        let sha256 = if key == "node_path" {
            module_hash(&path)?
        } else {
            let name = path
                .file_stem()
                .and_then(|x| x.to_str())
                .ok_or(TOOL_ERROR)?;
            ensure(
                path.is_file()
                    && name.eq_ignore_ascii_case(key)
                    && path
                        .extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|e| e.eq_ignore_ascii_case("exe")),
                TOOL_ERROR,
            )?;
            file_hash(&path)?
        };
        set.insert(key.to_string(), Tool { path, sha256 });
    }
    // Cargo locates its fmt and clippy subcommands beside the pinned toolchain.
    for key in [
        "rustc",
        "rustfmt",
        "cargo-fmt",
        "cargo-clippy",
        "clippy-driver",
    ] {
        ensure(
            set[key].path.parent() == set["cargo"].path.parent(),
            TOOL_ERROR,
        )?;
    }
    Ok(set)
}

fn validate(m: &Manifest, root: &Path) -> R<()> {
    ensure(
        m.schema == 1
            && m.project == PROJECT
            && m.root == canonical(root)?
            && hex(&m.commit, 40)
            && hex(&m.tree, 64)
            && m.runner == pinned()
            && m.steps == STEPS,
        SCOPE_ERROR,
    )?;
    let paths = m
        .tools
        .iter()
        .map(|(k, v)| (k.clone(), v.path.clone()))
        .collect();
    ensure(toolset(&m.root, &paths)? == m.tools, TOOL_ERROR)
}

pub(super) fn prepare(
    root: &Path,
    expected: &str,
    paths: &BTreeMap<String, PathBuf>,
    synthetic: bool,
) -> R<Manifest> {
    let root = canonical(root)?;
    ensure(root.is_dir() && hex(expected, 40), SCOPE_ERROR)?;
    let mut m = Manifest {
        schema: 1,
        project: PROJECT.into(),
        tools: toolset(&root, paths)?,
        root,
        commit: expected.into(),
        tree: String::new(),
        runner: pinned(),
        steps: STEPS.map(str::to_owned).to_vec(),
        synthetic,
    };
    let probe = adapter(
        &m,
        "prepare",
        None,
        "",
        Instant::now() + Duration::from_secs(45),
    )?;
    check_layout(&m, &probe)?;
    m.tree = probe["tree"].as_str().ok_or(SCOPE_ERROR)?.into();
    ensure(hex(&m.tree, 64), SCOPE_ERROR)?;
    Ok(m)
}

fn check_layout(m: &Manifest, probe: &Value) -> R<()> {
    let paths = probe["paths"].as_array().ok_or(SCOPE_ERROR)?;
    let mut needed = vec![
        "Cargo.lock",
        "Cargo.toml",
        "crates/workflow-host/src/office.html",
    ];
    if m.synthetic {
        needed.push("src/main.rs");
        if paths.contains(&json!(".gitattributes")) {
            needed.push(".gitattributes")
        }
        ensure(paths.len() == needed.len(), SCOPE_ERROR)?;
    } else {
        needed.extend([
            "crates/workflow-host/src/bin/workflow.rs",
            "crates/workflow-host/src/bootstrap/mod.rs",
            "crates/workflow-host/src/bootstrap/sprint/tests.rs",
            "crates/workflow-host/src/bootstrap/workflow/tests.rs",
            "crates/workflow-domain/src/workflow.rs",
        ]);
    }
    ensure(
        needed.iter().all(|name| paths.contains(&json!(name))),
        SCOPE_ERROR,
    )
}

pub(super) fn verify(root: &Path, m: &Manifest) -> R<()> {
    validate(m, root)?;
    check_layout(
        m,
        &adapter(
            m,
            "verify",
            None,
            "",
            Instant::now() + Duration::from_secs(45),
        )?,
    )
}
fn adapter(m: &Manifest, step: &str, work: Option<&Path>, build: &str, until: Instant) -> R<Value> {
    ensure(Instant::now() < until, TIMEOUT)?;
    let mut tools = BTreeMap::new();
    for (name, tool) in &m.tools {
        tools.insert(name, local(&tool.path)?);
    }
    let python = &m.tools["python"];
    ensure(file_hash(&python.path)? == python.sha256, TOOL_ERROR)?;
    let cache = env::var_os("CARGO_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|s| PathBuf::from(s).join(".cargo")));
    let request = json!({"step":step,"tools":tools,"root":local(&m.root)?,"commit":m.commit,
        "tree":m.tree,"synthetic":m.synthetic,"work":work.map(local).transpose()?,
        "cache":cache,"build":build,"gui":if step=="gui"{GUI}else{""}});
    let mut cmd = Command::new(&python.path);
    cmd.env_clear()
        .current_dir(python.path.parent().ok_or(TOOL_ERROR)?);
    for name in [
        "SystemRoot",
        "WINDIR",
        "ComSpec",
        "ProgramFiles",
        "ProgramFiles(x86)",
        "ProgramW6432",
        "CommonProgramFiles",
        "ProgramData",
        "ALLUSERSPROFILE",
        "PUBLIC",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
    ] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let system = PathBuf::from(env::var_os("SystemRoot").ok_or(TOOL_ERROR)?);
    let mut path = vec![system.join("System32"), system];
    for name in ["cargo", "rustc", "git", "node", "python"] {
        let dir = m.tools[name].path.parent().ok_or(TOOL_ERROR)?;
        path.push(PathBuf::from(local(dir)?));
    }
    if let Some(work) = work {
        let home = Path::new(local(work)?);
        for key in [
            "TMP",
            "TEMP",
            "TMPDIR",
            "HOME",
            "USERPROFILE",
            "LOCALAPPDATA",
            "APPDATA",
            "XDG_CONFIG_HOME",
        ] {
            cmd.env(key, home);
        }
        cmd.env("CARGO_HOME", home.join("cargo"))
            .env("CARGO_TARGET_DIR", home.join("target"))
            .env("CARGO", local(&m.tools["cargo"].path)?)
            .env("RUSTC", local(&m.tools["rustc"].path)?)
            .env("RUSTFMT", local(&m.tools["rustfmt"].path)?)
            .env("CARGO_NET_OFFLINE", "true")
            .env("CARGO_PROFILE_DEV_DEBUG", "0")
            .env("CARGO_PROFILE_TEST_DEBUG", "0")
            .env("CARGO_BUILD_JOBS", "2")
            .env("RUST_TEST_THREADS", "2")
            .env("CARGO_TERM_COLOR", "never")
            .env("PLAYWRIGHT_SKIP_BROWSER_DOWNLOAD", "1")
            .env("NODE_PATH", local(&m.tools["node_path"].path)?);
    }
    cmd.env("PATH", env::join_paths(path).map_err(|_| TOOL_ERROR)?)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .args(["-I", "-B", "-X", "utf8", "-c", ADAPTER])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().map_err(|_| IO_ERROR)?;
    let mut input = child.stdin.take().ok_or(IO_ERROR)?;
    let output = child.stdout.take().ok_or(IO_ERROR)?;
    let io = thread::spawn(move || -> R<Value> {
        input
            .write_all(request.to_string().as_bytes())
            .map_err(|_| IO_ERROR)?;
        drop(input);
        serde_json::from_reader(output.take(4 * 1024 * 1024)).map_err(|_| IO_ERROR.into())
    });
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(25)),
            result => {
                // The adapter holds the only handle to its private process-tree job.
                let _ = child.kill();
                let _ = child.wait();
                let _ = io.join();
                return Err(if result.is_ok() { TIMEOUT } else { IO_ERROR }.into());
            }
        }
    };
    let parsed = io.join().map_err(|_| IO_ERROR)?;
    ensure(
        status.success(),
        if matches!(step, "prepare" | "verify" | "scope" | "boundary") {
            SCOPE_ERROR
        } else {
            IO_ERROR
        },
    )?;
    parsed
}

struct Reserved {
    root: PathBuf,
    work: PathBuf,
    owner: String,
}
fn reserve(root: &Path, ticket: &Ticket) -> R<Reserved> {
    let temp = canonical(&env::temp_dir())?;
    local(&temp)?;
    ensure(
        !temp.starts_with(root) && !temp.ancestors().any(|p| p.join(".git").exists()),
        TOOL_ERROR,
    )?;
    for key in ["OneDrive", "OneDriveConsumer", "OneDriveCommercial"] {
        if let Some(path) = env::var_os(key).and_then(|p| PathBuf::from(p).canonicalize().ok()) {
            ensure(!temp.starts_with(path), TOOL_ERROR)?;
        }
    }
    ensure(
        !temp.components().any(|c| {
            c.as_os_str()
                .to_string_lossy()
                .to_ascii_lowercase()
                .starts_with("onedrive")
        }),
        TOOL_ERROR,
    )?;
    let first = tempfile::Builder::new()
        .prefix("km-valid-")
        .rand_bytes(16)
        .tempdir_in(temp)
        .map_err(|_| IO_ERROR)?;
    let work = first.path().join("work");
    let owner = sha(json!(["validation-owner-v1", ticket.plan, ticket.id]).to_string());
    fs::File::create_new(first.path().join("owner.sha256"))
        .and_then(|mut f| f.write_all(owner.as_bytes()))
        .map_err(|_| IO_ERROR)?;
    fs::create_dir(&work).map_err(|_| IO_ERROR)?;
    Ok(Reserved {
        root: first.keep(),
        work,
        owner,
    })
}

fn binding(m: &Manifest, ticket: &Ticket, step: &str) -> (String, String) {
    let program = match step {
        "format" => "rustfmt",
        "test" => "cargo",
        "clippy" => "clippy-driver",
        "build" => "rustc",
        "gui" => "chrome",
        "scope" | "boundary" => "git",
        _ => "python",
    };
    (
        sha(json!([ticket, step, m.tree, m.commit, m.runner, m.tools]).to_string()),
        m.tools
            .get(program)
            .map(|v| v.sha256.clone())
            .unwrap_or_else(pinned),
    )
}
pub(super) fn matches_step(m: &Manifest, ticket: &Ticket, row: &StepResult) -> bool {
    let (input, program) = binding(m, ticket, &row.kind);
    STEPS.contains(&row.kind.as_str())
        && row.plan == ticket.plan
        && row.input == input
        && row.program == program
}
fn cases(step: &str, report: &Value) -> BTreeMap<String, bool> {
    let mut map = BTreeMap::new();
    if step == "test" {
        for item in report["cases"].as_array().into_iter().flatten() {
            if let (Some(name), Some(passed)) = (item[0].as_str(), item[1].as_bool())
                && !name.is_empty()
                && name.is_ascii()
            {
                map.entry(sha(name))
                    .and_modify(|old| *old = None)
                    .or_insert(Some(passed));
            }
        }
    }
    map.into_iter()
        .filter_map(|(key, v)| v.map(|p| (key, p)))
        .collect()
}
fn step_result(
    m: &Manifest,
    ticket: &Ticket,
    step: &str,
    start: Instant,
    report: &Value,
    passed: bool,
) -> StepResult {
    let (input, program) = binding(m, ticket, step);
    let output = report["output"]
        .as_str()
        .filter(|s| hex(s, 64))
        .map(str::to_owned)
        .unwrap_or_else(|| sha(report.to_string()));
    StepResult {
        kind: step.into(),
        plan: ticket.plan.clone(),
        cases: cases(step, report),
        input,
        program,
        output,
        elapsed_ms: start.elapsed().as_millis() as u64,
        code: report["code"]
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .or_else(|| passed.then_some(0)),
        passed,
    }
}
fn check_tests(m: &Manifest, report: &Value) -> R<()> {
    let tests = report["tests"].as_array().ok_or(IO_ERROR)?;
    ensure(!tests.is_empty(), "未找到实际执行的 Rust 测试")?;
    if !m.synthetic {
        for required in [
            "bootstrap::sprint::tests::",
            "bootstrap::workflow::tests::",
            "workflow::tests::",
        ] {
            ensure(
                tests
                    .iter()
                    .any(|x| x.as_str().is_some_and(|s| s.starts_with(required))),
                "缺少 S7.9 的实际测试结果",
            )?;
        }
    }
    Ok(())
}

// Only a live hint, never evidence. The writer is single-seat and publishes
// its ticket and plan together to avoid crossing jobs during settlement.
struct LiveStep {
    id: u64,
    plan: String,
    kind: &'static str,
}
static LIVE: std::sync::Mutex<Option<LiveStep>> = std::sync::Mutex::new(None);
pub(super) fn current(id: u64, plan: &str) -> Option<&'static str> {
    LIVE.lock()
        .ok()?
        .as_ref()
        .filter(|s| s.id == id && s.plan == plan)
        .map(|s| s.kind)
}

pub(super) fn run(root: &Path, m: &Manifest, ticket: &Ticket) -> Outcome {
    let mut out = Outcome {
        ticket: ticket.id,
        steps: vec![],
        passed: false,
        reclaimed: false,
        unchanged: false,
        error: None,
    };
    let until = Instant::now() + Duration::from_secs(ticket.timeout_secs.min(7200));
    let mut directory = None;
    let mut original = Value::Null;
    let mut build = String::new();
    for step in STEPS {
        if let Ok(mut active) = LIVE.lock() {
            *active = Some(LiveStep {
                id: ticket.id,
                plan: ticket.plan.clone(),
                kind: step,
            });
        }
        let start = Instant::now();
        let mut report = Value::Null;
        let result = (|| -> R<bool> {
            if step == "cleanup" {
                if let Some(dir) = directory.take() {
                    cleanup(m, dir)?;
                    out.reclaimed = true;
                }
                report = json!({"reclaimed":out.reclaimed});
                return Ok(out.reclaimed);
            }
            if step == "scope" {
                ensure(
                    (1..=7200).contains(&ticket.timeout_secs)
                        && hex(&ticket.candidate, 64)
                        && hex(&ticket.plan, 64)
                        && [ticket.id, ticket.job, ticket.attempt, ticket.run]
                            .iter()
                            .all(|&id| id > 0),
                    SCOPE_ERROR,
                )?;
                validate(m, root)?;
                directory = Some(reserve(&m.root, ticket)?);
                let source = directory.as_ref().ok_or(IO_ERROR)?.work.join("source");
                fs::create_dir(&source).map_err(|_| IO_ERROR)?;
            } else if step == "boundary" {
                validate(m, root)?;
            } else {
                ensure(out.error.is_none(), "前序验证未通过，本步未执行")?;
            }
            let dir = &directory.as_ref().ok_or(IO_ERROR)?.work;
            report = adapter(m, step, Some(dir), &build, until)?;
            match step {
                "scope" => {
                    check_layout(m, &report)?;
                    original = report.clone();
                }
                "diff" => ensure(
                    report["content"].is_string() && report["content"] == original["content"],
                    "隔离目录出现未预计的文件差异",
                )?,
                "boundary" => {
                    out.unchanged = original == report && original.is_object();
                    ensure(out.unchanged, "原始工作树或提交发生变化")?;
                }
                "gui" => ensure(report["output"].is_string(), "浏览器验证缺少证据")?,
                _ => {
                    if step == "test" {
                        check_tests(m, &report)?;
                        if report["code"] == 101 && report["failed"] == true {
                            return Ok(false);
                        }
                    }
                    ensure(
                        report["code"] == 0,
                        match step {
                            "format" => "格式检查未通过",
                            "test" => "Rust 编译或测试环境故障",
                            "clippy" => "Clippy 未通过",
                            _ => "受测程序构建失败",
                        },
                    )?;
                    if step == "build" {
                        build = report["output"].as_str().ok_or(IO_ERROR)?.into();
                        ensure(hex(&build, 64), IO_ERROR)?;
                    }
                }
            }
            Ok(true)
        })();
        if let Err(error) = &result {
            if step == "cleanup"
                && let Some(message) = out.error.as_mut()
            {
                message.push_str(&format!(" · {error}"));
            } else if out.error.is_none() {
                out.error = Some(format!("{step} · {error}"))
            }
            if report.is_null() {
                report = json!({"failure":error})
            }
        }
        out.steps.push(step_result(
            m,
            ticket,
            step,
            start,
            &report,
            result == Ok(true),
        ));
    }
    if let Ok(mut active) = LIVE.lock() {
        *active = None;
    }
    out.passed =
        out.reclaimed && out.unchanged && out.error.is_none() && out.steps.iter().all(|s| s.passed);
    out
}

fn cleanup(m: &Manifest, dir: Reserved) -> R<()> {
    // Never discover roots by prefix. The marker lives outside every child process's
    // working directory and is checked before each retry.
    let temp = canonical(&env::temp_dir())?;
    let marker = dir.root.join("owner.sha256");
    let id = dir
        .root
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(TOOL_ERROR)?;
    let mut last = 0;
    for delay in [0, 100, 250, 500, 1000, 2000, 3000, 4000, 5000] {
        thread::sleep(Duration::from_millis(delay));
        ensure(
            dir.root.parent() == Some(&temp)
                && canonical(&dir.root)? == dir.root
                && dir.work == dir.root.join("work")
                && canonical(&marker)? == marker
                && fs::read(&marker).is_ok_and(|data| data == dir.owner.as_bytes()),
            "临时资产归属已变化，保留现场",
        )?;
        if dir.work.try_exists().map_err(|_| IO_ERROR)? {
            ensure(canonical(&dir.work)? == dir.work, TOOL_ERROR)?;
            if let Err(e) = fs::remove_dir_all(&dir.work) {
                last = e.raw_os_error().unwrap_or_default();
                if delay == 250 && last == 5 {
                    // Only ordinary, single-link files still under the checked work root.
                    let _ = adapter(
                        m,
                        "attributes",
                        Some(&dir.work),
                        "",
                        Instant::now() + Duration::from_secs(5),
                    );
                }
                continue;
            }
        }
        if let Err(e) = fs::remove_file(&marker) {
            last = e.raw_os_error().unwrap_or_default();
            continue;
        }
        if let Err(e) = fs::remove_dir(&dir.root) {
            last = e.raw_os_error().unwrap_or_default();
            fs::File::create_new(&marker)
                .and_then(|mut f| f.write_all(dir.owner.as_bytes()))
                .map_err(|_| IO_ERROR)?;
            continue;
        }
        return ensure(
            !dir.root.try_exists().map_err(|_| IO_ERROR)?,
            "临时目录仍然存在",
        );
    }
    Err(format!("未能回收本次临时目录 · {id} · 系统错误 {last}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_names_cannot_prove_a_test_pass_or_failure() {
        let report = json!({"cases":[
            ["distinct",true],["repeated",false],["repeated",true],
            ["duplicate",true],["duplicate",true],["adjacent",false],
            ["",true],["非英文",false]
        ]});
        assert_eq!(
            cases("test", &report),
            BTreeMap::from([(sha("distinct"), true), (sha("adjacent"), false)])
        );
        assert!(cases("build", &report).is_empty());
    }

    #[test]
    fn synthetic_layout_cannot_stand_in_for_a_real_workspace() {
        let mut m = Manifest {
            schema: 1,
            synthetic: true,
            project: PROJECT.into(),
            root: PathBuf::new(),
            commit: "a".repeat(40),
            tree: "b".repeat(64),
            runner: pinned(),
            tools: BTreeMap::new(),
            steps: STEPS.map(str::to_owned).to_vec(),
        };
        let mut probe = json!({"paths":[
            "Cargo.toml","Cargo.lock","src/main.rs","crates/workflow-host/src/office.html"
        ]});
        assert!(check_layout(&m, &probe).is_ok());
        m.synthetic = false;
        assert!(check_layout(&m, &probe).is_err());
        m.synthetic = true;
        probe["paths"]
            .as_array_mut()
            .unwrap()
            .push(json!("build.rs"));
        assert!(check_layout(&m, &probe).is_err());
    }
}
