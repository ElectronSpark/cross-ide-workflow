//! Build a bounded first-pass task from verified code. Only exact, public
//! interface lines and synthetic examples may cross the context boundary.
use super::sha;
use serde_json::{Value, json};

const WATCH: &str = "def watch(args):";
const PRIOR: &str = "prior = states.get(path)";
const STAMP: &str = "stamp = (info.st_dev, info.st_ino, info.st_size, info.st_mtime_ns)";
const SKIP: &str = "if prior is not None and stamp == prior[0] and time.monotonic() < prior[3]:";
const CALL: &str = "excluded = process(args, path, deadline=end)['report']['excluded']";
const SUCCESS: &str = "states[path] = (stamp, 'held' if excluded else 'done', 0, float('inf'))";
const STORE: &str = "states[path] = (stamp, 'blocked', attempt, next_at)";
const RETURN: &str = "return any(value[1] != 'done' for value in states.values())";
const LIMIT: &str = "raw = read_regular(manifest, 65535)";

// The projection recognizer pins the whole loop. Independently require
// contiguous evidence for each line and each compressed rule in the brief.
const LOOP: &[(usize, &str)] = &[
    (12, "stamp = None"),
    (12, PRIOR),
    (12, "try:"),
    (16, "info = path.lstat()"),
    (16, STAMP),
    (16, SKIP),
    (20, "continue"),
    (16, "physical(path, stat.S_ISREG)"),
    (16, CALL),
    (16, SUCCESS),
    (
        12,
        "except (OSError, ValueError, RuntimeError, KeyError, TypeError,",
    ),
    (
        20,
        "subprocess.SubprocessError, http.client.HTTPException) as exc:",
    ),
    (
        16,
        "same = prior is not None and stamp == prior[0] and prior[1] == 'blocked'",
    ),
    (16, "attempt = prior[2] + 1 if same else 1"),
    (
        16,
        "retry = isinstance(exc, (Retryable, OSError, subprocess.TimeoutExpired, http.client.HTTPException)) \\",
    ),
    (20, "and not isinstance(exc, PermissionError)"),
    (16, "if not same:"),
    (
        20,
        "reason = str(exc) if isinstance(exc, (ValueError, RuntimeError)) else type(exc).__name__",
    ),
    (
        20,
        "print('blocked', json.dumps(path.name), reason, flush=True)",
    ),
    (
        16,
        "next_at = time.monotonic() + min(30, 2**min(attempt - 1, 5)) if retry else float('inf')",
    ),
    (16, STORE),
    (8, "time.sleep(min(1, max(0, end - time.monotonic())))"),
    (4, RETURN),
];

// Bind names, offsets within the loop and return shape to the inspected
// function. Never forward slices, comments, exception strings or filenames
// from untrusted sources, even with a correct digest.
fn watch_context(source: &str) -> Option<String> {
    let mut lines = source.lines();
    if source.lines().filter(|line| *line == WATCH).count() != 1
        || !lines.any(|l| l == "def sha(data):")
        || !lines.any(|l| l == "def read_regular(path, limit=1024 * 1024):")
        || !lines.any(|l| l == "def process(args, manifest, *, deadline=None):")
        || !lines
            .by_ref()
            .take_while(|l| l.is_empty() || l.starts_with(' '))
            .any(|l| l.strip_prefix("    ") == Some(LIMIT))
        || !lines.any(|l| l == WATCH)
    {
        return None;
    }
    let mut body = lines
        .take_while(|l| l.is_empty() || l.starts_with(' '))
        .skip_while(|l| *l != "            stamp = None");
    for &(depth, anchor) in LOOP {
        let indent = body.next()?.strip_suffix(anchor)?;
        if indent.len() != depth || !indent.bytes().all(|b| b == b' ') {
            return None;
        }
    }
    if body.any(|l| !l.is_empty()) {
        return None;
    }
    Some(format!(
        "{WATCH}\n{PRIOR}\n{STAMP}\n{SKIP} continue\n{CALL}\n{SUCCESS}\n\
         同戳blocked累加attempt，仅Retryable/OSError/subprocess.TimeoutExpired/http.client.HTTPException且非PermissionError重试，next_at为单调钟加1至30秒指数退避，否则inf。\n{STORE}\n{RETURN}"
    ))
}

// An unchanged rewrite is a negative control. A length change protects
// the old path. Only the equal-length correction exposes the missing case.
fn replay_cases() -> String {
    let mut cases = String::new();
    for replacement in [1, 0, 12] {
        let changed = replacement != 0;
        let order = if changed { "0a,0b,2a" } else { "0a,0b" };
        let result = if changed { "False" } else { "True" };
        cases.push_str(&format!("id={replacement}→{order}/{result}；"));
    }
    cases
}

pub(super) fn child(
    id: u64,
    feature: &str,
    file: &str,
    digest: &str,
    source: &str,
) -> Option<Value> {
    if id == 0
        || feature != "metadata_replay"
        || file != "checks/batch_git.py"
        || sha(source) != digest
    {
        return None;
    }
    let anchors = watch_context(source)?;
    let key = format!("KM-SUP-{id}-WATCH-CONTENT");
    let title = format!("[{key}] 同窗口永久失败清单等长更正后恢复");
    let cases = replay_cases();
    let detail = format!(
        "#{id} {file} {digest}。复述完整标题，给局部补丁。节选\n{anchors}\n\
         process前存sha(read_regular(path,65535))，仅永久内容失败同戳重读，变才重试。初读错走原异常，比对读错保留原阻塞及指纹，不派不重报。禁轮读其余项。保留期限、元组、普通件检查。\n\
         验收4秒逐秒扫，0秒a.json仅id=0抛ValueError，b成功。t=2 在同一轮 watch 原位改a复原mtime。调用/返回 {cases}各一次blocked。python -I -B checks/watch_replay.py。仅离线推演，禁派发发布。"
    );
    (detail.chars().count() <= 1000).then(|| {
        json!({"key":key,"title":title,"detail":detail,"authority":"routine-v1",
               "independent":true,"enabled":true})
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const FILE: &str = "checks/batch_git.py";
    const FEATURE: &str = "metadata_replay";

    fn fixture() -> String {
        let body = LOOP
            .iter()
            .map(|&(depth, line)| format!("{}{line}", " ".repeat(depth)))
            .collect::<Vec<_>>()
            .join("\n");
        format!(
            "def sha(data):\ndef read_regular(path, limit=1024 * 1024):\n\
             def process(args, manifest, *, deadline=None):\n    {LIMIT}\n{WATCH}\n    # LOCAL_ONLY\n{body}"
        )
    }

    #[test]
    fn first_window_and_negative_controls_are_explicit() {
        let text = fixture().replace('\n', "\r\n");
        let c = child(u64::MAX, FEATURE, FILE, &sha(&text), &text).unwrap();
        let detail = c["detail"].as_str().unwrap();
        assert!(!detail.contains("LOCAL_ONLY"));
        assert!(!detail.contains('\r'));
        assert!(detail.contains("t=2 在同一轮 watch"));
        assert!(detail.contains("id=1→0a,0b,2a/False"));
        assert!(detail.contains("id=0→0a,0b/True"));
        assert!(detail.contains("id=12→0a,0b,2a/False"));
        assert!(detail.contains(RETURN));
        for expected in [
            PRIOR,
            SUCCESS,
            STORE,
            "PermissionError",
            "比对读错保留原阻塞及指纹",
            "python -I -B checks/watch_replay.py",
            "复述完整标题",
        ] {
            assert!(detail.contains(expected), "{expected}");
        }
        assert!(detail.contains("65535"));
        assert!(detail.contains(&sha(&text)));
        assert!(detail.chars().count() <= 1000);
    }

    #[test]
    fn drift_or_untrusted_material_cannot_form_a_task() {
        let s = fixture();
        let digest = sha(&s);
        assert!(child(0, FEATURE, FILE, &digest, &s).is_none());
        assert!(child(1, FEATURE, "private", &digest, &s).is_none());
        assert!(child(1, "idle_heartbeat", FILE, &digest, &s).is_none());
        assert!(child(1, FEATURE, FILE, "", &s).is_none());
        for &(_, line) in LOOP {
            let t = s.replace(line, "LOCAL_ONLY");
            assert!(child(1, FEATURE, FILE, &sha(&t), &t).is_none(), "{line}");
        }
        for t in [
            s.replace(STAMP, "stamp = unknown"),
            s.replace(RETURN, "return False"),
            s.replace("65535", "64"),
            format!("{s}\n{WATCH}"),
        ] {
            assert!(child(1, FEATURE, FILE, &sha(&t), &t).is_none());
        }
    }
}
