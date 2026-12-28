//! Two isolated ingresses and one SQLite owner. The client never supplies an authority.
use std::{
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
    thread,
    time::Duration,
};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Outcome, Role, Service,
    domain::{
        scheduling::Priority,
        work::{ActorId, Change as WorkChange, Intake},
    },
};
use workflow_store::{
    Fault, Head, SqliteLedger,
    cutover::{Authority, Change, Gate, Plan, Replica},
};

const WAIT: Duration = Duration::from_secs(10);
const ADMIN: Caller = Caller {
    actor: ActorId(1),
    role: Role::Coordinator,
};
const WORKER: Caller = Caller {
    actor: ActorId(2),
    role: Role::Worker,
};

type Answer = Result<Outcome, Error>;

struct Request {
    id: CommandId,
    action: Action,
    reply: Sender<Answer>,
}

struct Routed {
    authority: Authority,
    request: Request,
}

fn receive<T>(channel: &Receiver<T>, stage: &str) -> T {
    channel
        .recv_timeout(WAIT)
        .unwrap_or_else(|error| panic!("{stage}: {error}"))
}

fn enqueue(client: &Sender<Request>, id: u64, action: Action) -> Receiver<Answer> {
    let (reply, answer) = mpsc::channel();
    client
        .send(Request {
            id: CommandId(id),
            action,
            reply,
        })
        .unwrap_or_else(|_| panic!("ingress closed before command {id}"));
    answer
}

fn ingress(authority: Authority, client: Receiver<Request>, broker: Sender<Routed>) {
    while let Ok(request) = client.recv_timeout(WAIT) {
        if broker.send(Routed { authority, request }).is_err() {
            return;
        }
    }
}

fn dispatch(gate: &Gate<'_>, routed: Routed) {
    let Request { id, action, reply } = routed.request;
    let result = Service::new(gate.port(routed.authority, 1)).issue(WORKER, id, action);
    reply.send(result).expect("client dropped its response");
}

fn follow(source: &Sender<Sender<Head>>, stage: &str) -> Head {
    let (reply, head) = mpsc::channel();
    source.send(reply).expect("read-only follower unavailable");
    receive(&head, stage)
}

fn register(source: &str) -> Action {
    Action::Register(Intake {
        source: source.into(),
        slot: source.into(),
        priority: Priority::P2,
        operation_required: false,
    })
}

#[test]
fn queued_old_ingress_cannot_cross_the_writer_fence_and_new_ingress_keeps_original_receipts() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("queue");
    let db = SqliteLedger::init(&root, "cutover-ingress").unwrap();
    let gate = Gate::start(&db, 7, 1).unwrap();
    let old = gate.status().unwrap().0;
    let admin = Service::new(gate.port(old, 1));
    let first = admin
        .execute(ADMIN, CommandId(1), register("first"))
        .unwrap();
    let second = admin
        .execute(ADMIN, CommandId(2), register("second"))
        .unwrap();
    let plan = Plan {
        operation: 1,
        source: old,
        candidate: 8,
        reads_through: 1,
        change: Change::Restart,
    };

    thread::scope(|scope| {
        let (a, old_client) = mpsc::channel();
        let (broker, incoming) = mpsc::channel();
        let send_old = broker.clone();
        let old_thread = scope.spawn(move || ingress(old, old_client, send_old));

        let (catch_up, read_requests) = mpsc::channel();
        let (reviewed, replica_ready) = mpsc::channel();
        let (grant, activation) = mpsc::channel();
        let (candidate, active_client) = mpsc::channel();
        let read_only =
            |replica: &mut Replica| replica.follow(&db).expect("verified journal prefix");
        let new_thread = scope.spawn(move || {
            let mut replica = Replica::default();
            for stage in ["initial shadow prefix", "final frozen prefix"] {
                let result: Sender<Head> = receive(&read_requests, stage);
                result
                    .send(read_only(&mut replica))
                    .expect("broker stopped");
            }
            reviewed.send(replica).expect("reviewed replica dropped");
            let authority = receive(&activation, "trusted activation");
            let (write, client) = mpsc::channel();
            candidate.send(write).expect("activation response dropped");
            ingress(authority, client, broker);
        });

        let prefix = follow(&catch_up, "B initial prefix");
        assert_eq!(db.head().unwrap(), prefix);
        assert!(matches!(active_client.try_recv(), Err(TryRecvError::Empty)));
        assert!(matches!(
            SqliteLedger::open(&root, "cutover-ingress"),
            Err(Fault::Busy)
        ));

        let original_reply = enqueue(&a, 3, Action::ClaimNext);
        dispatch(&gate, receive(&incoming, "A original claim"));
        let original = receive(&original_reply, "A original receipt").unwrap();
        let held = original.result.unwrap();
        assert_eq!(held.task, first.task);
        let held_ticket = held.ticket.expect("real work ticket");

        let old_reply = enqueue(&a, 4, Action::ClaimNext);
        // Deterministic barrier: accepted by A and now held by the broker,
        // before the write transaction has entered Gate::port.
        let delayed = receive(&incoming, "A request queued before freeze");
        assert_eq!(delayed.authority, old);
        assert!(matches!(old_reply.try_recv(), Err(TryRecvError::Empty)));
        assert_eq!(Service::new(&db).lookup(WORKER, CommandId(4)), Ok(None));
        gate.freeze(plan).unwrap();
        assert!(matches!(active_client.try_recv(), Err(TryRecvError::Empty)));
        let final_prefix = follow(&catch_up, "B frozen prefix");
        assert_eq!(final_prefix, db.head().unwrap());
        assert!(final_prefix.revision > prefix.revision);
        let replica = receive(&replica_ready, "broker receives read-only observation");
        assert_eq!(gate.lookup(plan), Ok(None));
        let new = gate.commit(plan, &replica).unwrap();
        assert_eq!(gate.lookup(plan), Ok(Some(new)));
        assert_eq!(new.instance, plan.candidate);
        assert_eq!(new.generation, old.generation + 1);
        assert!(new.term > old.term && new.fence > old.fence);

        let cutover_head = db.head().unwrap();
        let cutover_facts = db.snapshot().unwrap();
        dispatch(&gate, delayed);
        assert_eq!(
            receive(&old_reply, "A delayed write fenced"),
            Err(Error::InvalidData)
        );
        let late_replay = enqueue(&a, 3, Action::ClaimNext);
        dispatch(&gate, receive(&incoming, "A old ingress replay"));
        assert_eq!(
            receive(&late_replay, "A old replay fenced"),
            Err(Error::InvalidData)
        );
        assert_eq!(db.head().unwrap(), cutover_head);
        assert_eq!(db.snapshot().unwrap(), cutover_facts);

        grant.send(new).expect("candidate missed activation");
        let b = receive(&active_client, "B active ingress");
        let same = enqueue(&b, 3, Action::ClaimNext);
        dispatch(&gate, receive(&incoming, "B same-number replay"));
        assert_eq!(receive(&same, "B original result"), Ok(original));

        let different = enqueue(
            &b,
            3,
            Action::Update {
                task: held.task,
                expected_version: held.version,
                change: WorkChange::Release(held_ticket),
            },
        );
        dispatch(&gate, receive(&incoming, "B changed replay"));
        assert_eq!(
            receive(&different, "B conflicting command"),
            Err(Error::CommandConflict)
        );
        assert_eq!(db.head().unwrap(), cutover_head);
        assert_eq!(db.snapshot().unwrap(), cutover_facts);

        let next = enqueue(&b, 5, Action::ClaimNext);
        dispatch(&gate, receive(&incoming, "B new command"));
        let next = receive(&next, "B new receipt").unwrap().result.unwrap();
        assert_eq!(next.task, second.task);
        assert_ne!(next.ticket.expect("B real work ticket"), held_ticket);
        assert_eq!(db.head().unwrap().revision, cutover_head.revision + 1);
        let visible = Service::new(&db);
        assert_eq!(visible.lookup(WORKER, CommandId(3)), Ok(Some(original)));
        assert_eq!(visible.lookup(WORKER, CommandId(4)), Ok(None));

        drop(a);
        drop(b);
        old_thread.join().unwrap();
        new_thread.join().unwrap();
    });
}
