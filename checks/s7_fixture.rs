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

fn s712_work(root: &std::path::Path, prompt: &str) -> String {
    let file = if prompt.contains("正常候选只返回一个严格 JSON 对象") {
        assert!(prompt.contains("S712-PARENT"));
        Some("s712-design")
    } else if prompt.contains("S712-PARENT") {
        root.join("s712-report").is_file().then_some("s712-report")
    } else {
        None
    };
    if let Some(file) = file {
        let encoded = fs::read_to_string(root.join(file)).unwrap();
        return encoded
            .strip_prefix('"')
            .and_then(|text| text.strip_suffix('"'))
            .unwrap()
            .to_owned();
    }
    let markers: Vec<_> = ["S712-PARENT", "S712-PRODUCER", "S712-READER"]
        .into_iter()
        .filter(|marker| prompt.contains(marker))
        .collect();
    assert_eq!(markers.len(), 1);
    format!("candidate-{}", markers[0])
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
    let s712 = root.join("s712-enabled").is_file();
    let mut thread = format!("00000000-0000-4000-8000-{run:012x}");
    let (phase, text) = if let Some(i) = args.iter().position(|x| x == "resume") {
        assert_eq!(i + 3, args.len());
        thread.clone_from(&args[i + 1]);
        assert_eq!(thread.len(), 36);
        assert!(thread.bytes().all(|c| c == b'-' || c.is_ascii_hexdigit()));
        if s712 {
            let (_, candidate) = prompt.rsplit_once("冻结候选：\n").unwrap();
            assert!(
                matches!(
                    candidate,
                    "candidate-S712-PARENT" | "candidate-S712-PRODUCER" | "candidate-S712-READER"
                ) || (candidate.starts_with('{') && candidate.contains("\"integration\""))
            );
            ("review", "PASS\\nS712 synthetic review".into())
        } else {
            assert_eq!(labels.len(), 1);
            assert!(prompt.contains(&format!("candidate-{}", labels[0])));
            if root.join("coord-return-once").is_file() && !root.join("coord-return-seen").exists()
            {
                fs::write(root.join("coord-return-seen"), b"fixture").unwrap();
                ("review", "RETURN\\ncase|expected|observed".into())
            } else if root.join("coord-return-twice").is_file()
                && !root.join("coord-return-last").exists()
            {
                fs::write(root.join("coord-return-last"), b"fixture").unwrap();
                ("review", "RETURN\\nnew|expected|observed".into())
            } else {
                ("review", format!("PASS\\nverified-{}", labels[0]))
            }
        }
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
    } else if s712 {
        assert!(labels.is_empty());
        ("work", s712_work(&root, &prompt))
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
    let gated_fault =
        text == "candidate-集成故障" && root.join("hold-replay-dispute-work").is_file();
    if phase == "work" && (text == "candidate-S7-A1" || gated_fault) {
        // 让试验宿主有时间在首单派出后暂停并撤权。
        let start = Instant::now();
        while !root.join("release-first").is_file() {
            assert!(start.elapsed() < Duration::from_secs(30));
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    println!(r#"{{"type":"thread.started","thread_id":"{thread}"}}"#);
    if let Some(flag) = args.iter().position(|arg| arg == "--model") {
        let model = &args[flag + 1];
        assert!(model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b".-_".contains(&c)));
        println!(r#"{{"type":"turn.started","model":"{model}"}}"#);
    } else {
        println!(r#"{{"type":"turn.started"}}"#);
    }
    println!(r#"{{"type":"item.completed","item":{{"type":"agent_message","text":"{text}"}}}}"#);
    println!(r#"{{"type":"turn.completed"}}"#);
}
