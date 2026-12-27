//! 四个故障点均在真正的子进程中。只终止由本测试直接创建的进程。
use std::{
    fs::{self, File},
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Role, Service, Tx,
    domain::{
        scheduling::Priority,
        work::{ActorId, Intake},
    },
    operations::{Effect, Intent},
};
use workflow_store::{Fault, SqliteLedger};

const ADMIN: Caller = Caller {
    actor: ActorId(1),
    role: Role::Coordinator,
};
const WORKER: Caller = Caller {
    actor: ActorId(2),
    role: Role::Worker,
};
fn submit() -> Action {
    Action::Register(Intake {
        source: "one".into(),
        slot: "alpha".into(),
        priority: Priority::P2,
        operation_required: false,
    })
}
fn checkpoint(root: &Path) -> ! {
    File::create_new(root.join("at-boundary"))
        .unwrap()
        .sync_all()
        .unwrap();
    // 父进程只在见到标记后终止本进程。即使父进程异常退出也不留下常驻任务。
    thread::sleep(Duration::from_secs(25));
    panic!("supervisor did not terminate child");
}

struct Interrupted<'a>(&'a SqliteLedger, &'a Path, bool);
impl Ledger for Interrupted<'_> {
    fn transact<T>(&self, op: impl FnOnce(&mut dyn Tx) -> Result<T, Error>) -> Result<T, Error> {
        self.0.transact(|tx| {
            op(tx)?;
            if self.2 {
                checkpoint(self.1)
            }
            Ok(())
        })?;
        checkpoint(self.1)
    }
}

fn child_boundary(root: std::ffi::OsString) {
    let root = Path::new(&root);
    let step = std::env::var("WF_S2_TEST_STEP").unwrap();
    let opened = SqliteLedger::open(&root.join("private"), "s2");
    if step == "busy" {
        assert!(matches!(opened, Err(Fault::Busy)));
        return;
    }
    let db = opened.unwrap();
    let app = Service::new(&db);
    match step.as_str() {
        "before" | "after" => {
            let service = Service::new(Interrupted(&db, root, step == "before"));
            service.issue(ADMIN, CommandId(1), submit()).unwrap();
        }
        "unconsumed" => {
            app.execute(ADMIN, CommandId(1), submit()).unwrap();
            assert_eq!(app.cursor(ADMIN, "read"), Ok(0));
            checkpoint(root)
        }
        "external" => {
            app.execute(ADMIN, CommandId(1), submit()).unwrap();
            app.begin_effect(ADMIN, 1, Intent::Send).unwrap();
            // 模拟端单独落盘。此处尚未给框架提交任何对账结果。
            use std::io::Write;
            let mut log = File::options()
                .create(true)
                .append(true)
                .open(root.join("calls"))
                .unwrap();
            log.write_all(&[1]).unwrap();
            log.sync_all().unwrap();
            checkpoint(root)
        }
        _ => panic!("unknown injection"),
    }
}

fn child(root: &Path, step: &str) -> Command {
    let mut cmd = Command::new(std::env::current_exe().unwrap());
    cmd.args([
        "--exact",
        "exclusive_writer_is_enforced_across_processes",
        "--nocapture",
    ])
    .env("WF_S2_TEST_ROOT", root)
    .env("WF_S2_TEST_STEP", step);
    cmd
}

#[test]
fn exclusive_writer_is_enforced_across_processes() {
    if let Some(root) = std::env::var_os("WF_S2_TEST_ROOT") {
        return child_boundary(root);
    }
    let t = tempfile::tempdir().unwrap();
    let db = SqliteLedger::init(&t.path().join("private"), "s2").unwrap();
    assert!(child(t.path(), "busy").output().unwrap().status.success());
    assert_eq!(db.head().unwrap().revision, 0);
}

fn killed(step: &str) -> (tempfile::TempDir, SqliteLedger) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("private");
    drop(SqliteLedger::init(&path, "s2").unwrap());
    let mut child = child(root.path(), step).spawn().unwrap();
    let start = Instant::now();
    while !root.path().join("at-boundary").exists() {
        if let Some(code) = child.try_wait().unwrap() {
            panic!("{step} exited early: {code}")
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("boundary not reached: {step}")
        }
        thread::sleep(Duration::from_millis(10));
    }
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    let recover = Instant::now();
    let db = SqliteLedger::open(&path, "s2").unwrap();
    eprintln!("S2_TIMING {step} {}", recover.elapsed().as_micros());
    (root, db)
}

#[test]
fn kill_before_sql_commit_rolls_back_and_allows_original_number() {
    let (_t, db) = killed("before");
    let app = Service::new(&db);
    assert_eq!(app.lookup(ADMIN, CommandId(1)), Ok(None));
    assert_eq!(db.head().unwrap().revision, 0);
    assert_eq!(
        app.execute(ADMIN, CommandId(1), submit()).unwrap().sequence,
        1
    );
}

#[test]
fn kill_after_commit_before_reply_and_reconnect_read_only() {
    let (_t, db) = killed("after");
    let app = Service::new(&db);
    let first = app.lookup(ADMIN, CommandId(1)).unwrap().unwrap();
    assert_eq!(first.result.unwrap().sequence, 1);
    app.restrict_writes(ADMIN.actor).unwrap();
    let tip = db.head().unwrap();
    assert_eq!(app.issue(ADMIN, CommandId(1), submit()), Ok(first));
    assert_eq!(
        app.issue(ADMIN, CommandId(2), submit()),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        app.issue(WORKER, CommandId(1), Action::ClaimNext),
        Err(Error::CommandConflict)
    );
    assert_eq!(app.lookup(WORKER, CommandId(1)), Ok(None));
    assert_eq!(db.head(), Ok(tip));
    app.revoke(ADMIN.actor).unwrap();
    assert_eq!(app.lookup(ADMIN, CommandId(1)), Err(Error::NotAuthorized));
}

#[test]
fn kill_before_consumer_redelivery_is_idempotent() {
    let (_t, db) = killed("unconsumed");
    let app = Service::new(&db);
    assert_eq!(app.cursor(ADMIN, "read"), Ok(0));
    assert_eq!(app.consume(ADMIN, "read", 1), Ok(true));
    let tip = db.head().unwrap();
    assert_eq!(app.consume(ADMIN, "read", 1), Ok(false));
    assert_eq!(app.cursor(ADMIN, "read"), Ok(1));
    assert_eq!(db.head(), Ok(tip));
}

#[test]
fn kill_after_external_effect_only_original_receipt_can_unblock() {
    let (temp, db) = killed("external");
    let app = Service::new(&db);
    assert_eq!(app.effect(ADMIN, 1), Ok(Some(Effect::Pending)));
    assert_eq!(
        app.begin_effect(ADMIN, 1, Intent::Send),
        Err(Error::Pending)
    );
    assert_eq!(
        app.issue(WORKER, CommandId(2), Action::ClaimNext),
        Err(Error::Pending)
    );
    assert_eq!(app.lookup(WORKER, CommandId(2)), Ok(None));
    let receipt = fs::read(temp.path().join("calls")).unwrap();
    assert_eq!(receipt, [1]);
    let result = app.seal_receipt(1, Intent::Send, true, &receipt).unwrap();
    assert_eq!(
        app.reconcile_effect(ADMIN, 1, Intent::Send, result),
        Ok(true)
    );
    assert_eq!(
        app.reconcile_effect(ADMIN, 1, Intent::Send, result),
        Ok(false)
    );
    assert!(app.begin_effect(ADMIN, 1, Intent::Send).is_err());
    assert_eq!(
        app.execute(WORKER, CommandId(2), Action::ClaimNext)
            .unwrap()
            .sequence,
        2
    );
    assert_eq!(fs::read(temp.path().join("calls")).unwrap(), [1]);
}
