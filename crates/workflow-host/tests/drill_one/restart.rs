//! Keep the sole SQLite host open. Only the simulated coordinator process
//! changes. Pipes carry typed requests, never a raw ledger port.
use super::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdout, Command, Stdio};
use workflow_application::Outcome;

#[derive(Serialize, Deserialize)]
enum Start {
    Review(CommandId, Action),
    Replace(CommandId, Plan),
}

fn receive<T: DeserializeOwned>() -> T {
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}
fn send(message: impl Serialize) {
    println!("\nrequest {}", serde_json::to_string(&message).unwrap());
    std::io::stdout().flush().unwrap();
}

#[test]
#[ignore = "spawned with private pipes by round_one"]
fn coordinator() {
    // Bound either stalled pipe, including a parent that never acknowledges.
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_secs(20));
        eprintln!("coordinator timed out waiting for the trusted host");
        std::process::exit(74);
    });
    match receive::<Start>() {
        Start::Review(id, action) => {
            let Action::Respond { binding, .. } = &action else {
                panic!()
            };
            send((id, &action));
            let confirmed: Outcome = receive();
            let receipt = confirmed.result.unwrap();
            assert_eq!(
                (receipt.task, receipt.revision),
                (binding.task, binding.revision)
            );
            // Durable receipt reached this coordinator but not the original client.
            send("before-forward");
            receive::<()>();
        }
        Start::Replace(id, plan) => {
            send(id);
            let original: Outcome = receive();
            assert_eq!(original.result.unwrap().stage, Stage::AwaitingAcceptance);
            send(plan);
            let _: Authority = receive();
        }
    }
    panic!("unexpected successful reply");
}

struct Coordinator(Child, BufReader<ChildStdout>);
impl Coordinator {
    fn new(start: Start) -> Self {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "restart::coordinator",
                "--nocapture",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let output = child.stdout.take().unwrap();
        let mut instance = Self(child, BufReader::new(output));
        instance.reply(start);
        instance
    }
    fn reply(&mut self, body: impl Serialize) {
        writeln!(
            self.0.stdin.as_mut().unwrap(),
            "{}",
            serde_json::to_string(&body).unwrap()
        )
        .unwrap();
    }
    fn request<T: DeserializeOwned>(&mut self) -> T {
        loop {
            let mut line = String::new();
            assert_ne!(
                self.1.read_line(&mut line).unwrap(),
                0,
                "coordinator exited early"
            );
            if let Some(json) = line.strip_prefix("request ") {
                return serde_json::from_str(json).unwrap();
            }
        }
    }
    fn interrupt(mut self) {
        assert!(
            self.0.try_wait().unwrap().is_none(),
            "coordinator exited before interruption"
        );
        self.0.kill().unwrap();
        assert!(!self.0.wait().unwrap().success());
    }
}
impl Drop for Coordinator {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn switch(
    db: &SqliteLedger,
    gate: &Gate<'_>,
    action: Action,
    lease: res::Ticket,
    manifest: [u8; 32],
) -> (Authority, Receipt) {
    let source = gate.status().unwrap().0;
    let s = Service::new(gate.port(source, 1));
    let (reviewer, ctx) = reviewer(&s, &action);
    let id = CommandId(32);
    let plan = Plan {
        operation: 100,
        source,
        candidate: source.instance + 1,
        reads_through: 1,
        change: Switch::Restart,
    };
    let mut replica = Replica::default();
    let initial = replica.follow(db).unwrap();
    let mut first = Coordinator::new(Start::Review(id, action.clone()));
    let req: (CommandId, Action) = first.request();
    assert_eq!(req, (id, action.clone()));
    let (original, fresh) = s.reply_at(reviewer, ctx, req.0, req.1, 12).unwrap();
    assert!(fresh);
    first.reply(original);
    assert_eq!(first.request::<String>(), "before-forward");
    let received = db.head().unwrap();
    assert_eq!(received.revision, initial.revision + 1);
    let recovery = Instant::now();
    first.interrupt();
    let mut next = Coordinator::new(Start::Replace(id, plan));
    let lookup: CommandId = next.request();
    assert_eq!(lookup, id);
    let stored = s
        .lookup_bound(reviewer, Some(ctx), lookup)
        .unwrap()
        .unwrap();
    assert_eq!(stored, original);
    next.reply(stored);
    let proposed: Plan = next.request();
    assert_eq!(proposed, plan);
    assert_eq!(db.head().unwrap(), received);
    let downtime = Instant::now();
    gate.freeze(proposed).unwrap();
    assert!(
        gate.freeze(Plan {
            operation: 101,
            change: Switch::Relocate { manifest },
            ..plan
        })
        .is_err()
    );
    assert_eq!(
        gate.preview(plan, &replica),
        Ok(Preview::Blocked(
            workflow_store::cutover::PreviewBlock::ReplicaNotCurrent
        ))
    );
    let frozen = replica.follow(db).unwrap();
    assert_eq!(gate.preview(plan, &replica), Ok(Preview::Ready));
    assert!(gate.commit(proposed, &replica).is_ok());
    next.interrupt(); // no response to the candidate
    let gate = Gate::open(db).unwrap();
    let new = gate.lookup(plan).unwrap().unwrap();
    assert_eq!(new.generation, source.generation + 1);
    assert_eq!(gate.status().unwrap(), (new, false, None));
    let switched = db.head().unwrap();
    assert_eq!(switched.revision, frozen.revision + 1);
    assert_eq!(gate.commit(plan, &replica).unwrap(), new);
    assert_eq!(
        s.reply_at(reviewer, ctx, id, action.clone(), 12),
        Err(Error::InvalidData)
    );
    let port = gate.port(new, 1);
    let live = Service::new(gate.port(new, 1));
    assert_eq!(
        live.reply_at(reviewer, ctx, id, action.clone(), 12)
            .unwrap(),
        (original, false)
    );
    assert_eq!(db.head().unwrap(), switched);
    assert_eq!(
        port.transact(|tx| res::logical_seat(tx, POOL)).unwrap(),
        Some((lease, res::Phase::Running))
    );
    res::transact(&port, |a| {
        assert!(a.writable(lease));
        assert_eq!(a.balance(Budget::Account)?.active, 0);
        Ok(())
    })
    .unwrap();
    let verified = Instant::now();
    team::review(&port, &action, 12);
    let effect = Instant::now();
    assert_eq!(team::view(&port, 12)["gate"], "passed");
    let count = live
        .inspect()
        .unwrap()
        .events()
        .iter()
        .filter(|event| event.command == id)
        .count();
    assert_eq!(count, 1);
    println!(
        "04 recovered={:?} matching_events={count}",
        original.result.unwrap()
    );
    assert_eq!(db.head().unwrap().revision, switched.revision + 1);
    println!(
        "04 cmd={} response_lost=true op={} generation={} -> {} heads={} -> {} -> {} -> {} -> {} fence={} charged_pending=0 recovery_us={} freeze_to_first_write_us={} freeze_to_verified_us={}",
        id.0,
        plan.operation,
        source.generation,
        new.generation,
        initial.revision,
        received.revision,
        frozen.revision,
        switched.revision,
        db.head().unwrap().revision,
        lease.fence,
        effect.duration_since(recovery).as_micros(),
        effect.duration_since(downtime).as_micros(),
        verified.duration_since(downtime).as_micros()
    );
    (new, original.result.unwrap())
}
