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

// V2 uses only fixed text and literal, reviewed insert locations. Never
// interpolate a source line, a parent requirement or a runtime value here.
struct InsertionBrief {
    suffix: &'static str,
    name: &'static str,
    anchors: &'static [&'static [&'static str]],
    instructions: &'static str,
    acceptance: &'static str,
}

impl InsertionBrief {
    fn render(&self, id: u64, file: &str, digest: &str, source: &str) -> Option<Value> {
        // Require each block exactly once, in order, including indentation.
        let lines: Vec<_> = source.lines().collect();
        let mut end = 0;
        for &block in self.anchors {
            let mut matches = lines
                .windows(block.len())
                .enumerate()
                .filter(|(_, w)| *w == block);
            let (at, _) = matches.next()?;
            if at < end || matches.next().is_some() {
                return None;
            }
            end = at + block.len();
        }
        let key = format!("KM-SUP-{id}-{}", self.suffix);
        let title = format!("[{key}] {}", self.name);
        let detail = format!(
            "{title}\n答复首行逐字照抄上行（含方括号和键），无前缀或围栏。先推演分支可达性，再按锚点给仅插入的代码和缩进，末尾简述验收预期。禁工具，勿编造上下文、行号或实测。\n\
             #{id} {file} {digest}\n{}\n验收 {}",
            self.instructions, self.acceptance
        );
        (key.len() <= 48 && title.chars().count() <= 120 && detail.chars().count() <= 1000).then(
            || {
                json!({"key":key,"title":title,"detail":detail,"authority":"routine-v1",
                            "independent":true,"enabled":true})
            },
        )
    }
}

const SECONDS: &str = "            run.add_argument('--seconds',type=int,required=True)";
const WINDOW: &str = "    while time.monotonic() < end:";
const SLEEP: &str = "        time.sleep(min(1, max(0, end - time.monotonic())))";

const HEARTBEAT: InsertionBrief = InsertionBrief {
    suffix: "WATCH-HEARTBEAT",
    name: "监听窗口可选心跳与回执分列",
    anchors: &[
        &["import time"],
        &[WATCH],
        &[
            "    end = time.monotonic() + args.seconds",
            "    states = {}",
            "    permanent_digests = {}",
            WINDOW,
            "        for path in sorted(args.input.glob('*.json')):",
            "            if time.monotonic() >= end:",
            "                break",
        ],
        &[
            "                if time.monotonic() >= end:",
            "                    return True",
            "                excluded = process(args, path, deadline=end)['report']['excluded']",
        ],
        &[
            "                    permanent_digests.pop(path, None)",
            SLEEP,
            "    return any(value[1] != 'done' for value in states.values())",
        ],
        &[
            "def main():",
            "    parser=argparse.ArgumentParser(description=__doc__)",
            "    sub=parser.add_subparsers(dest='op',required=True)",
            "    branch=sub.add_parser('branches')",
            "    branch.add_argument('source',type=Path)",
            "    branch.add_argument('destination',type=Path)",
            "    branch.add_argument('base')",
            "    branch.add_argument('jobs',nargs='+',type=int)",
            "    for op in ('revise', 'inspect-revision'):",
            "        repair=sub.add_parser(op)",
            "        repair.add_argument('repo',type=Path)",
            "        repair.add_argument('report',type=Path)",
            "        repair.add_argument('pr',type=int)",
            "        repair.add_argument('destination',type=Path)",
            "    for op in ['run','watch']:",
            "        run=sub.add_parser(op)",
            "        for name in ['repo','engine','checker','input','out']:",
            "            run.add_argument('--'+name,required=True,type=Path)",
            "        run.add_argument('--pin',required=True)",
            "        run.add_argument('--timeout',type=int,default=1200)",
            "        run.add_argument('--office',type=Path)",
            "        run.add_argument('--project',type=Path)",
            "        if op=='watch':",
            SECONDS,
            "    args=parser.parse_args()",
        ],
    ],
    instructions: "只用已有 import time 和内置函数，禁新导入、后台、联网、文件写入和Web。
① main 共用解析循环中紧随下方末行同级加 run.add_argument('--heartbeat',action='store_true')，run 子命令须拒绝。
        if op=='watch':
            run.add_argument('--seconds',type=int,required=True)
② def watch(args): 在下行前4空格初始化局部开关 getattr(args,'heartbeat',False)、seq=0和上次发送单调时间None。
    while time.monotonic() < end:
③ while 内、文件 for 循环外，在下行前8空格插入。空轮也须可达。保留所有提前退出、blocked、指纹、退避、回执、返回和休眠。
        time.sleep(min(1, max(0, end - time.monotonic())))
仅开启时，每轮扫描完成（含空轮）seq加一。取当前单调钟，严格小于end且（首次或距上次≥30秒）才输出一行并记录本次单调时间，长停顿不追发。只准 print('heartbeat', int(time.time()), seq, flush=True)，无路径或错误。",
    acceptance: "python -I -B -X utf8 checks/watch_heartbeat.py。默认或缺属性无心跳。空目录逐秒扫65秒，仅0/30/60秒发，序号1/31/61。另测128秒，0跳97秒再逐秒扫，仅0/97/127秒发第1/2/32轮，截止不补发。",
};

// These are boundaries inside the ordered, unique blocks checked by render.
// The model supplies bodies only. Never execute or splice them into a file.
struct Slot {
    anchor: &'static str,
    after: bool,
}

const SLOTS: &[Slot] = &[
    Slot {
        anchor: SECONDS,
        after: true,
    },
    Slot {
        anchor: WINDOW,
        after: false,
    },
    Slot {
        anchor: SLEEP,
        after: false,
    },
];
const V3: &str = "插槽 v3";

// Called only with the already verified heartbeat child. Keep its identity,
// digest, acceptance examples and scope. Render no new source material.
pub(super) fn preview_v3(task: &Value) -> Option<String> {
    let title = task["title"].as_str()?;
    let reference = task["detail"].as_str()?.lines().nth(2)?;
    let mut detail = format!(
        "{title}\n{V3}。禁工具、编造实测、新导入、后台、联网、写文件和Web。\n{reference}\n\
         首行照抄标题。各@@编号顶格独占一行，后接新增代码，嵌套加4空格。禁复述或移动锚点、说明、空行、注释、围栏、制表符。独验违例须RETURN，另核行为。\n"
    );
    for (i, slot) in SLOTS.iter().enumerate() {
        let anchor = slot.anchor;
        let width = anchor.len() - anchor.trim_start().len();
        let marker = format!("@@{}", i + 1);
        let (a, b) = if slot.after {
            (anchor, marker.as_str())
        } else {
            (marker.as_str(), anchor)
        };
        detail.push_str(&format!("代码缩进{width}空格\n{a}\n{b}\n"));
    }
    detail.push_str(
        "@@END\n末行也顶格照抄。\n① main 中 if op=='watch' 内加 run.add_argument('--heartbeat',action='store_true')，run 子命令拒绝 --heartbeat。\n\
         ② watch初始化开关 getattr(args,'heartbeat',False)、seq=0、上次发送None。\n\
         ③ while内文件for外，含空轮，扫描后休眠前。放在sleep后首睡97秒将漏第0秒。仅开启时seq加一，取单调钟，严格小于end且（首次或已隔30秒）才 print('heartbeat', int(time.time()), seq, flush=True) 并记本次单调时间，不补发。只输出这一行，禁路径和错误。只用已有time和内置函数，保留提前退出、blocked、指纹、退避、回执、返回和休眠。\n验收 "
    );
    detail.push_str(HEARTBEAT.acceptance);
    (detail.chars().count() <= 1000).then_some(detail)
}

// Pure text envelope, not Python syntax checking or proof of behavior.
fn valid_slots(title: &str, text: &str, slots: &[Slot]) -> bool {
    let compact = |line: &str| line.split_whitespace().collect::<String>();
    let anchors: Vec<_> = slots.iter().map(|s| compact(s.anchor)).collect();
    let mut lines = text.lines().peekable();
    if lines.next() != Some(title) {
        return false;
    }
    for (i, slot) in slots.iter().enumerate() {
        let marker = format!("@@{}", i + 1);
        if lines.next() != Some(marker.as_str()) {
            return false;
        }
        let depth = slot.anchor.len() - slot.anchor.trim_start().len();
        let mut first = true;
        while let Some(line) = lines.next_if(|l| !l.starts_with("@@")) {
            let body = line.trim_start_matches(' ');
            let indent = line.len() - body.len();
            let flat = compact(body);
            if body.is_empty()
                || body.starts_with(char::is_whitespace)
                || line.chars().any(char::is_control)
                || body.contains('#')
                || body.contains("@@")
                || body.contains('`')
                || indent < depth
                || (first && indent != depth)
                || !(indent - depth).is_multiple_of(4)
                || anchors.iter().any(|anchor| flat.contains(anchor))
            {
                return false;
            }
            first = false;
        }
        if first {
            return false;
        }
    }
    lines.next() == Some("@@END") && lines.next().is_none()
}

pub(super) fn slot_check(card: &Value) -> Option<bool> {
    let title = card["title"].as_str()?;
    let mut detail = card["detail"].as_str()?.lines();
    if !super::key(card)?.ends_with(HEARTBEAT.suffix)
        || detail.next()? != title
        || !detail.next()?.starts_with(V3)
    {
        return None;
    }
    Some(valid_slots(title, card["candidate"].as_str()?, SLOTS))
}

pub(super) fn child(
    id: u64,
    feature: &str,
    file: &str,
    digest: &str,
    source: &str,
) -> Option<Value> {
    if feature == "idle_heartbeat" {
        if id == 0
            || file != "checks/batch_git.py"
            || sha(source) != digest
            || source.contains("heartbeat")
        {
            return None;
        }
        return HEARTBEAT.render(id, file, digest, source);
    }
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

    #[test]
    fn v2_binds_copyable_title_anchors_and_timing_without_forwarding_source() {
        let source = HEARTBEAT
            .anchors
            .iter()
            .map(|block| block.join("\r\n"))
            .collect::<Vec<_>>()
            .join("\r\n# PRIVATE_MARKER\r\n");
        let make = |s: &str| child(u64::MAX, "idle_heartbeat", FILE, &sha(s), s);
        let task = make(&source).unwrap();
        let detail = task["detail"].as_str().unwrap();
        assert_eq!(detail.lines().next(), task["title"].as_str());
        assert!(detail.starts_with("[KM-SUP-18446744073709551615-WATCH-HEARTBEAT] "));
        assert!(!detail.contains("PRIVATE_MARKER") && !detail.contains('\r'));
        assert!(detail.contains(&sha(&source)));
        for field in [
            "--heartbeat",
            "getattr(args,'heartbeat',False)",
            "print('heartbeat', int(time.time()), seq, flush=True)",
            "0/30/60",
            "1/31/61",
            "0/97/127",
            "1/2/32",
            "blocked",
            "python -I -B -X utf8 checks/watch_heartbeat.py",
        ] {
            assert!(detail.contains(field), "{field}");
        }
        for anchor in detail.lines().filter(|line| line.starts_with(' ')) {
            assert!(source.lines().any(|line| line == anchor));
        }
        for block in HEARTBEAT.anchors {
            for &line in *block {
                assert!(
                    make(&source.replace(line, "PRIVATE_MARKER")).is_none(),
                    "{line}"
                );
            }
        }
        assert!(make(&format!("{source}\n{WATCH}")).is_none());
        assert!(make(&format!("{source}\n# --heartbeat")).is_none());
        assert!(child(104, "idle_heartbeat", FILE, "", &source).is_none());
        assert!(child(104, FEATURE, FILE, &sha(&source), &source).is_none());
    }

    #[test]
    fn slot_envelope_pins_boundaries_without_running_bodies() {
        let source = HEARTBEAT
            .anchors
            .iter()
            .map(|block| block.join("\n"))
            .collect::<Vec<_>>()
            .join("\n# PRIVATE\n");
        let mut task = child(u64::MAX, "idle_heartbeat", FILE, &sha(&source), &source).unwrap();
        let title = task["title"].as_str().unwrap().to_owned();
        let preview = preview_v3(&task).unwrap();
        assert!(!preview.contains("PRIVATE"));
        assert!(preview.contains(&format!("{SECONDS}\n@@1\n")));
        assert!(preview.contains(&format!("@@2\n{WINDOW}\n")));
        assert!(preview.contains(&format!("@@3\n{SLEEP}\n")));
        let text = format!(
            "{title}\n@@1\n            first()\n@@2\n    second()\n@@3\n        if ready:\n            third()\n@@END"
        );
        task["candidate"] = json!("old format");
        assert_eq!(slot_check(&task), None);
        task["detail"] = json!(preview);
        assert_eq!(slot_check(&task), Some(false));
        task["candidate"] = json!(text.replace('\n', "\r\n"));
        assert_eq!(slot_check(&task), Some(true));
        for bad in [
            text.replace(&title, "other"),
            text.replace("@@2", "@@1"),
            text.replace("    second()\n", ""),
            text.replace("@@3", "        @@3"),
            text.replace("        if", "            if"),
            text.replace("            third()", "    third()"),
            text.replace("    second()", "\tsecond()"),
            text.replace("    second()", "    # omitted"),
            text.replace("        if ready:", SLEEP),
            text.replace("        if ready:", &SLEEP.replace(", ", ",")),
            text.replace("@@END", "@@4"),
            format!("{text}\nextra"),
        ] {
            assert!(!valid_slots(&title, &bad, SLOTS), "{bad}");
        }
    }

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
