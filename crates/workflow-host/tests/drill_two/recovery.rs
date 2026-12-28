//! 两条受管条款完成后，使用按集成摘要登记的同槽后续工作。
//! 手动后续单不修改当前目标版。预演只比较效果规则，不切换程序版本。
use super::*;
use std::{process::Command, time::Duration};
use workflow_application::{Project, control::StopToken};
use workflow_host::driver::{Driver, Trigger};

pub(super) struct Backup {
    pub(super) tip: Head,
    tail: Vec<u8>,
    durable: Project,
    held: Ticket,
    unrelated: Ticket,
    blocked: TaskId,
    ready: TaskId,
    permitted: StopToken,
    keep: StopToken,
    signed: [u8; 32],
    since: Instant,
}
pub(super) fn prepare(a: &SqliteLedger, signed: [u8; 32], signed_head: Head) -> Backup {
    let s = Service::new(a);
    let register = |id, slot: &str| {
        s.execute(
            ADMIN,
            CommandId(id),
            Action::Register(Intake {
                source: format!("after-{signed:x?}-{slot}"),
                slot: slot.into(),
                priority: Priority::P2,
                operation_required: false,
            }),
        )
        .unwrap()
        .task
    };
    let start = |id, n| {
        s.execute(who(n, Role::Worker), CommandId(id), Action::ClaimNext)
            .unwrap()
            .ticket
            .unwrap()
    };
    let left = register(101, "left");
    let held = start(102, 21);
    assert_eq!(held.task, left);
    let control = register(103, "control");
    let unrelated = start(104, 22);
    assert_eq!(unrelated.task, control);
    let blocked = register(105, "hold");
    let ready = register(106, "right");
    let since = Instant::now();
    let permitted = s.stop(StopScope::Slot("left".into())).unwrap();
    let keep = s.stop(StopScope::Slot("hold".into())).unwrap();
    assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Stopped);
    let durable = a.snapshot().unwrap();
    let tip = a.head().unwrap();
    let tail = a.backup(Some(signed_head)).unwrap();
    eprintln!(
        "D2_STOPS A left={} hold={} active={:?} untouched={:?} blocked={} ready={} tip={}",
        permitted.order(),
        keep.order(),
        held.task,
        unrelated.task,
        blocked.0,
        ready.0,
        tip.revision
    );
    Backup {
        tip,
        tail,
        durable,
        held,
        unrelated,
        blocked,
        ready,
        permitted,
        keep,
        signed,
        since,
    }
}

// 只有父测试设置的临时工作目录和完整水位匹配才启动。主测试没有环境变量短路。
#[test]
#[ignore = "only launched by empty_to_reconciled_successor"]
fn observer() {
    let root = std::env::current_dir().unwrap().canonicalize().unwrap();
    let temp = std::env::temp_dir().canonicalize().unwrap();
    assert_eq!(root.parent(), Some(temp.as_path()));
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("wf-drill-two-")
    );
    let requested: Head =
        serde_json::from_slice(&fs::read(root.join("observer.request")).unwrap()).unwrap();
    let db = SqliteLedger::open(&root.join(A), A).unwrap();
    let s = Service::new(&db);
    let driver = Driver {
        service: &s,
        coordinator: ADMIN,
        roster: &[],
    };
    let port = Endpoint::bind_checked(&s, Ide::Codex, ADMIN, ctx(1));
    assert_eq!(driver.status().unwrap().rows[0].wait, Waiting::Stopped);
    assert!(!port.query(None, 20).unwrap().items.is_empty());
    assert_eq!(db.head().unwrap(), requested);
    fs::write(
        root.join("starting"),
        serde_json::to_vec(&requested).unwrap(),
    )
    .unwrap();
    fs::rename(root.join("starting"), root.join("observer.ready")).unwrap();
    thread::sleep(Duration::from_secs(45));
    panic!("observer not interrupted")
}

pub(super) fn interrupt(root: &Path, tip: Head) -> Instant {
    let request = serde_json::to_vec(&tip).unwrap();
    fs::write(root.join("observer.request"), &request).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--ignored", "recovery::observer", "--nocapture"])
        .current_dir(root)
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !root.join("observer.ready").exists() {
        if let Some(status) = child.try_wait().unwrap() {
            panic!("observer early exit: {status}");
        }
        if start.elapsed() > Duration::from_secs(25) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("observer timeout")
        }
        thread::sleep(Duration::from_millis(10));
    }
    let busy = SqliteLedger::open(&root.join(A), A);
    let at = Instant::now();
    child.kill().unwrap();
    assert!(!child.wait().unwrap().success());
    assert!(matches!(busy, Err(Fault::Busy)));
    assert_eq!(fs::read(root.join("observer.ready")).unwrap(), request);
    at
}

impl Backup {
    pub(super) fn restore(&self, root: &Path, base: &[u8], middle: &[u8]) -> SqliteLedger {
        let path = root.join(A);
        let file = path.join("ledger-1.sqlite");
        // 只损坏本轮私有演练库。原水位、完整冷副本及受损原件各自保留至本轮结束。
        let cold = SqliteLedger::open(&path, A).unwrap();
        assert_eq!(cold.head().unwrap(), self.tip);
        assert_eq!(cold.snapshot().unwrap(), self.durable);
        drop(cold);
        fs::copy(&file, root.join("before-gap.sqlite")).unwrap();
        let raw = rusqlite::Connection::open(&file).unwrap();
        assert_eq!(
            raw.execute("DELETE FROM journal WHERE seq=?", [self.tip.revision - 1])
                .unwrap(),
            1
        );
        drop(raw);
        assert!(matches!(SqliteLedger::open(&path, A), Err(Fault::Gap)));
        let damaged = fs::read(&file).unwrap();
        let tail = self.tail.as_slice();
        for pieces in [
            &[base, tail][..],
            &[base, middle][..],
            &[base, tail, middle][..],
        ] {
            assert!(matches!(verify_chain(A, self.tip, pieces), Err(Fault::Gap)));
            assert!(matches!(
                SqliteLedger::restore(&path, A, self.tip, pieces),
                Err(Fault::Gap)
            ));
            assert!(matches!(SqliteLedger::open(&path, A), Err(Fault::Gap)));
            assert!(!path.join("ledger-2.sqlite").exists());
            assert_eq!(fs::read(&file).unwrap(), damaged);
        }
        let complete = [base, middle, &self.tail];
        let verified = verify_chain(A, self.tip, &complete).unwrap();
        assert_eq!(verified.snapshot().unwrap(), self.durable);
        verified.rebuild(&root.join("read-only")).unwrap();
        let a = SqliteLedger::restore(&path, A, self.tip, &complete).unwrap();
        assert_eq!(fs::read(&file).unwrap(), damaged);
        assert_eq!(a.snapshot().unwrap(), self.durable);
        assert_eq!(a.head().unwrap(), self.tip);
        eprintln!(
            "D2_GAP missing_journal={} missing_middle=Gap missing_tail=Gap reorder=Gap missing_commits={} head={}",
            self.tip.revision - 1,
            self.tip.revision - a.head().unwrap().revision,
            self.tip.revision
        );
        a
    }

    pub(super) fn resume(&self, a: &SqliteLedger, stop: Instant) {
        let s = Service::new(a);
        let driver = Driver {
            service: &s,
            coordinator: ADMIN,
            roster: &[],
        };
        assert_eq!(
            driver.notify(Trigger::HistoryReplay, 8).unwrap(),
            Default::default()
        );
        assert_eq!(s.active_stops().unwrap().len(), 2);
        assert!(s.verify_object(self.signed).unwrap() > 0);
        let rules = Rules {
            version: 1,
            charge_limit: 10,
            publish: false,
            send: false,
        };
        let restricted = Rules {
            version: 2,
            charge_limit: 5,
            ..rules
        };
        let inputs = s.preview_input(ADMIN).unwrap();
        let (prior, trial) = compare_rules(&inputs, 10, rules, restricted).unwrap();
        assert_eq!(
            compare_rules(&inputs, 10, restricted, rules).unwrap(),
            (trial.clone(), prior.clone())
        );
        assert_eq!((prior.remaining, trial.remaining), (3, 10));
        assert_eq!(a.head().unwrap(), self.tip);
        let next = who(23, Role::Worker);
        let take = |t| s.takeover(&self.permitted, t, next, Some(ctx(23)));
        assert_eq!(take(self.unrelated), Err(Error::NotAuthorized));
        assert_eq!(a.head().unwrap(), self.tip);
        let reconciled = stop.elapsed().as_micros();
        let successor = take(self.held).unwrap();
        assert_eq!(successor.attempt, self.held.attempt);
        assert!(successor.owner_epoch.0 > self.held.owner_epoch.0);
        let release = |t: Ticket| {
            s.issue_bound(
                who(t.owner.0, Role::Worker),
                Some(ctx(t.owner.0)),
                CommandId(110),
                Action::Update {
                    task: t.task,
                    expected_version: s.inspect().unwrap().get(t.task).unwrap().version(),
                    change: Change::Release(t),
                },
            )
        };
        assert_eq!(release(successor), Err(Error::Stopped));
        s.release_stop(&self.permitted).unwrap();
        assert_eq!(s.active_stops().unwrap(), std::slice::from_ref(&self.keep));
        assert_eq!(take(self.unrelated), Err(Error::NotAuthorized));
        let old = who(self.held.owner.0, Role::Worker);
        assert!(s.query_bound(old, None, None, 10).unwrap().items.is_empty());
        let controlled = s.query_bound(next, Some(ctx(23)), None, 10).unwrap();
        assert_eq!(only(&controlled.items).task, self.held.task);
        assert_eq!(
            s.inspect()
                .unwrap()
                .get(self.unrelated.task)
                .unwrap()
                .ticket(),
            Some(self.unrelated)
        );
        assert_eq!(
            s.inspect().unwrap().get(self.held.task).unwrap().ticket(),
            Some(successor)
        );
        assert!(s.progress(ADMIN).unwrap().complete);
        let w = who(24, Role::Worker);
        let cmd = CommandId(111);
        let actual = s.execute(w, cmd, Action::ClaimNext).unwrap();
        let elapsed = stop.elapsed().as_micros();
        let wait = self.since.elapsed().as_micros();
        assert_eq!(
            (actual.task, actual.stage),
            (self.ready, Stage::Active(w.actor))
        );
        assert_eq!(
            s.inspect().unwrap().get(self.blocked).unwrap().stage(),
            Stage::Ready
        );
        assert_eq!(
            s.execute(w, CommandId(112), Action::ClaimNext),
            Err(Error::Stopped)
        );
        assert_eq!(s.execute(w, cmd, Action::ClaimNext), Ok(actual));
        assert_eq!(
            s.inspect()
                .unwrap()
                .events()
                .iter()
                .filter(|e| e.receipt.task == self.ready && matches!(e.action, Action::ClaimNext))
                .count(),
            1
        );
        let head = a.head().unwrap();
        eprintln!(
            "D2_RESUME A head_before={} after={} preview_v1_v2_v1={}/{}/{} held={} owner_epoch={}->{} stopped={} claimed={} cmd={} sequence={} interrupted_to_checked_us={reconciled} interrupted_to_claim_us={elapsed} ready_to_claim_us={}",
            self.tip.revision,
            head.revision,
            prior.remaining,
            trial.remaining,
            prior.remaining,
            successor.task.0,
            self.held.owner_epoch.0,
            successor.owner_epoch.0,
            self.blocked.0,
            actual.task.0,
            cmd.0,
            actual.sequence,
            wait
        );
    }
}
