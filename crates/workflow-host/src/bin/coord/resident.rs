//! Local companion. A supervisor owns one child; only the child can dispatch.
use super::*;
use std::process::{Command, Stdio};

fn acquire(dir: &Path) -> Result<File, String> {
    let guard = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(dir.join("supervisor.lock"))
        .map_err(|_| "cannot create supervisor lock")?;
    guard
        .try_lock()
        .map_err(|_| "project supervisor already running")?;
    Ok(guard)
}
fn stopped(dir: &Path) -> bool {
    !matches!(fs::symlink_metadata(dir.join("STOP")),Err(e) if e.kind()==std::io::ErrorKind::NotFound)
}
pub fn supervise(dir: &Path, args: &[String]) -> Result<(), String> {
    let _lock = acquire(dir)?;
    let pilot = args[0] == "pilot";
    let tick = Duration::from_millis(if pilot { 100 } else { 1000 });
    let mut crashes = 0;
    loop {
        if stopped(dir) {
            return Ok(());
        }
        let policy = read(Path::new(&args[5]), &args[6])?;
        if policy["routine"]["enabled"] != true {
            return Err("resident requires enabled project policy".into());
        }
        let start = Instant::now();
        let mut child = Command::new(env::current_exe().map_err(|_| "supervisor path")?)
            .args(&args[..7])
            .arg("watch")
            .stdin(Stdio::null())
            .spawn()
            .map_err(|_| "cannot start observer")?;
        println!("{}", json!({"worker":child.id(),"restart":crashes}));
        let status = loop {
            if let Some(exit) = child.try_wait().map_err(|_| "cannot observe worker")? {
                break exit;
            }
            std::thread::sleep(tick);
        };
        if status.success() || stopped(dir) {
            return Ok(());
        }
        // A controlled refusal never restarts into the same stop, revoked
        // policy, ambiguous outbox, or occupied project writer.
        if status.code() == Some(78) {
            return Err("worker interlock; check original and policy".into());
        }
        if start.elapsed() > Duration::from_secs(300) {
            crashes = 0;
        }
        crashes += 1;
        if crashes > 3 {
            return Err("restart circuit open".into());
        }
        for _ in 0..(2 << crashes) {
            if stopped(dir) {
                return Ok(());
            }
            std::thread::sleep(tick)
        }
    }
}

/// The host revision also advances on unrelated intake. Only confirmed
/// coordinator progress clears contention. Stale POSTs have an additional
/// per-Sprint ceiling, even if other actions succeed between attempts.
#[derive(Default)]
pub struct Contention {
    races: u32,
    sample: Option<(u64, u8)>,
    rejected: std::collections::BTreeMap<(u64, u64), u8>,
}

fn close_key(action: &Value) -> Option<(u64, u64)> {
    let body = &action["body"];
    if action["area"] == "sprint" && body["op"] == "close" {
        Some((body["id"].as_u64()?, body["version"].as_u64()?))
    } else {
        None
    }
}

impl Contention {
    // Recover only a restriction. An archive never reconciles pending or
    // grants permission to repeat a request after a crash or cold switch.
    pub fn restore(dir: &Path) -> Result<Self, String> {
        const BAD: &str = "关期冲突归档不完整，保留原件并核对";
        let mut guard = Self::default();
        for entry in fs::read_dir(dir).map_err(|_| BAD)? {
            let entry = entry.map_err(|_| BAD)?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Some(request) = name
                .strip_prefix("rejected-stale-")
                .and_then(|s| s.strip_suffix(".json"))
            else {
                continue;
            };
            let path = entry.path();
            let meta = client::metadata(&path)?;
            if !meta.is_file()
                || meta.len() > 8192
                || request.len() != 36
                || !request.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
            {
                return Err(BAD.into());
            }
            let record: Value =
                serde_json::from_slice(&fs::read(path).map_err(|_| BAD)?).map_err(|_| BAD)?;
            let audit = &record["audit"];
            if audit["request"] != request
                || audit["area"] != "sprint"
                || audit["op"] != "close"
                || record["rejection"]["ok"] != false
                || record["receipt"]
                    != json!({"ok":true,"result":{"request":request,"found":true,"accepted":false}})
            {
                return Err(BAD.into());
            }
            let row = &record["envelope"];
            let key = (
                row["id"].as_u64().ok_or(BAD)?,
                row["version"].as_u64().ok_or(BAD)?,
            );
            let count = guard.rejected.entry(key).or_default();
            *count = count.saturating_add(1);
        }
        Ok(guard)
    }

    pub fn raced(&mut self, rejected: Option<&Value>) {
        self.races = self.races.saturating_add(1);
        self.sample = None;
        if let Some(key) = rejected.and_then(close_key) {
            *self.rejected.entry(key).or_default() += 1;
        }
    }

    pub fn confirmed(&mut self, action: &Value) {
        self.races = 0;
        self.sample = None;
        if let Some(key) = close_key(action) {
            self.rejected.remove(&key);
        }
    }

    pub fn hold(&mut self, action: &Value, revision: u64) -> Option<&'static str> {
        let count = close_key(action)
            .and_then(|key| self.rejected.get(&key))
            .copied()
            .unwrap_or_default();
        if count >= 4 {
            return Some("close-review-required");
        }
        if self.races >= 3 || count >= 3 {
            let samples = match self.sample {
                Some((previous, n)) if previous == revision => n.saturating_add(1),
                _ => 1,
            };
            self.sample = Some((revision, samples));
            if samples < 3 {
                return Some("await-stable-version");
            }
        }
        None
    }
}

#[derive(Default)]
pub struct Monitor {
    last: String,
    idle: u32,
    heartbeat: Option<Instant>,
}
impl Monitor {
    pub fn sleep(&mut self, dir: &Path, pilot: bool, state: &str, s: &Value) {
        let summary = json!({"watch":state,"seat":s["executor_seat"]["state"]}).to_string();
        if summary != self.last {
            self.idle = 0;
            self.last = summary;
            println!(
                "{}",
                json!({"watch":state,"revision":s["revision"],"seat":s["executor_seat"]["state"]})
            );
        }
        if self
            .heartbeat
            .is_none_or(|t| t.elapsed() >= Duration::from_secs(60))
        {
            self.heartbeat = Some(Instant::now());
            println!(
                "{}",
                json!({"alive":std::process::id(),"revision":s["revision"],"state":state})
            );
        }
        let delay = if pilot {
            Duration::from_millis(220)
        } else if state == "busy" {
            Duration::from_secs(5)
        } else {
            Duration::from_secs((2u64 << self.idle.min(4)).min(30))
        };
        self.idle = self.idle.saturating_add(1);
        let end = Instant::now() + delay;
        while Instant::now() < end && !stopped(dir) {
            std::thread::sleep(
                end.saturating_duration_since(Instant::now())
                    .min(Duration::from_secs(1)),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restarted_watch_keeps_the_rejection_ceiling_without_clearing_pending() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let action = json!({"area":"sprint","body":{"op":"close","id":1,"version":7}});
        fs::write(dir.join("pending"), b"unresolved").unwrap();
        for i in 1..=4 {
            let request = format!("{i:036}");
            let record = json!({"audit":{"area":"sprint","op":"close","request":request},
                "envelope":{"id":1,"version":7},"rejection":{"ok":false},
                "receipt":{"ok":true,"result":{"request":request,"found":true,"accepted":false}}});
            fs::write(
                dir.join(format!("rejected-stale-{request}.json")),
                record.to_string(),
            )
            .unwrap();
            let mut guard = Contention::restore(dir).unwrap();
            assert_eq!(
                guard.hold(&action, 15),
                match i {
                    3 => Some("await-stable-version"),
                    4 => Some("close-review-required"),
                    _ => None,
                }
            );
        }
        assert_eq!(fs::read(dir.join("pending")).unwrap(), b"unresolved");
        fs::write(dir.join(format!("rejected-stale-{:036}.json", 4)), b"{").unwrap();
        assert!(Contention::restore(dir).is_err());
    }

    #[test]
    fn repeated_conflicts_need_stability_and_a_fourth_rejection_needs_review() {
        let mut guard = Contention::default();
        let close = json!({"area":"sprint","body":{"op":"close","id":1,"version":7}});
        for rev in 1..=3 {
            assert_eq!(guard.hold(&close, rev), None);
            guard.raced(Some(&close));
        }
        for rev in [4, 5, 6, 6] {
            assert_eq!(guard.hold(&close, rev), Some("await-stable-version"));
        }
        assert_eq!(guard.hold(&close, 6), None);
        guard.raced(Some(&close));
        guard.confirmed(&json!({"area":"board"}));
        for rev in 7..20 {
            assert_eq!(guard.hold(&close, rev), Some("close-review-required"));
        }
        let mut next = close.clone();
        next["body"]["id"] = json!(2);
        assert_eq!(guard.hold(&next, 20), None);
    }
}
