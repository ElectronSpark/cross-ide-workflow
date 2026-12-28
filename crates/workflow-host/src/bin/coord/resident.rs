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

#[derive(Default)]
pub struct Monitor {
    last: String,
    idle: u32,
    heartbeat: Option<Instant>,
}
impl Monitor {
    pub fn sleep(&mut self, dir: &Path, pilot: bool, state: &str, s: &Value) {
        let summary =
            json!({"watch":state,"revision":s["revision"],"seat":s["executor_seat"]["state"]})
                .to_string();
        if summary != self.last {
            self.idle = 0;
            self.last = summary.clone();
            println!("{summary}");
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
