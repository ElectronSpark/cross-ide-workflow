//! S7 本机试验专用的假执行器。只在 s7_native.py 创建的隔离目录内模拟三种回件。
//! rustc --edition 2021 checks/s7_fixture.rs -o <仓外临时目录>/s7_fixture.exe
use std::env;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[used]
static MARKER: &str = "WORKFLOW_S7_SYNTHETIC_EXECUTOR_ONLY_V1";

fn pilot() -> (PathBuf, u64) {
    let root = PathBuf::from(env::var_os("WORKFLOW_S7_TEST_ROOT").expect("missing pilot root"))
        .canonicalize()
        .unwrap();
    assert!(root
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .starts_with("workflow-s7-pilot-"));
    let cwd = env::current_dir().unwrap().canonicalize().unwrap();
    let run: u64 = cwd
        .parent()
        .unwrap()
        .file_name()
        .unwrap()
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=0xffff_ffff_ffff).contains(&run));
    let runs = root.join("pilot").join("runs");
    assert_eq!(cwd, runs.join(run.to_string()).join("empty"));
    assert_eq!(
        fs::read_to_string(root.join("fixture-only")).unwrap(),
        MARKER
    );
    (root, run)
}

fn main() {
    let (root, run) = pilot();
    let args: Vec<_> = env::args().skip(1).collect();
    assert_eq!(args[0], "exec");
    assert_eq!(args.last().unwrap(), "-");
    assert!(args.iter().any(|x| x == "--json"));
    let mut prompt = String::new();
    io::stdin()
        .take(32_769)
        .read_to_string(&mut prompt)
        .unwrap();
    assert!(prompt.len() <= 32_768);
    let labels: Vec<_> = ["S7-A1", "S7-A2", "S7-B1", "集成故障"]
        .iter()
        .copied()
        .filter(|label| prompt.contains(*label))
        .collect();
    let mut thread = format!("00000000-0000-4000-8000-{run:012x}");
    let (phase, text) = if let Some(i) = args.iter().position(|x| x == "resume") {
        assert_eq!(i + 3, args.len());
        thread.clone_from(&args[i + 1]);
        assert_eq!(thread.len(), 36);
        assert!(thread.bytes().all(|c| c == b'-' || c.is_ascii_hexdigit()));
        assert_eq!(labels.len(), 1);
        assert!(prompt.contains(&format!("candidate-{}", labels[0])));
        ("review", format!("PASS\\nverified-{}", labels[0]))
    } else if prompt.contains("CONTAMINATED") && prompt.contains("CLEAN") {
        assert!(labels.is_empty() && !prompt.contains("candidate-"));
        let mode = fs::read_to_string(root.join("check-mode")).unwrap_or_default();
        let dirty = "aaaaaaaa-bbbb-4ccc-8ddd-eeeeeeeeeeee";
        match mode.as_str() {
            "same" | "dirty" => thread = dirty.to_owned(),
            "alias" => thread = dirty.to_uppercase(),
            "fresh" | "" => {}
            _ => panic!("unknown synthetic check mode"),
        }
        (
            "check",
            if mode == "dirty" {
                "CONTAMINATED"
            } else {
                "CLEAN"
            }
            .into(),
        )
    } else {
        assert_eq!(labels.len(), 1);
        let sample = root.join("design-sample");
        if labels[0] == "S7-A2" && sample.is_file() {
            ("work", fs::read_to_string(sample).unwrap())
        } else {
            ("work", format!("candidate-{}", labels[0]))
        }
    };
    // 仅记合成进程调用。重复调用也会留下第二行，测试据此判重。
    let mut log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("fixture.calls"))
        .unwrap();
    writeln!(log, "{run} {phase} {thread}").unwrap();
    drop(log);
    if phase == "work" && text == "candidate-S7-A1" {
        // 让试验宿主有时间在首单派出后暂停并撤权。
        let start = Instant::now();
        while !root.join("release-first").is_file() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    println!(r#"{{"type":"thread.started","thread_id":"{thread}"}}"#);
    println!(r#"{{"type":"turn.started"}}"#);
    println!(r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"{text}"}}}}"#);
    println!(r#"{{"type":"turn.completed"}}"#);
}
