//! 只使用合成身份、进程内账本和静态扩展描述。
use workflow_adapters::port::{
    AdapterId, Artifact, Description, Origin, QueueSummary, bind_summary,
};
use workflow_adapters::{Endpoint, Ide};
use workflow_application::control::StopScope;
use workflow_application::domain::review::{ContextId, Evidence};
use workflow_application::domain::scheduling::Priority;
use workflow_application::domain::work::{ActorId, Change, Intake, Seat, TaskId, Verdict};
use workflow_application::query::{MAX_PAGE_SIZE, QueueStage, Summary};
use workflow_application::{Action, Caller, CommandId, Error, Role, Service};
use workflow_store::MemoryLedger;

fn principal(actor: u64, role: Role) -> Caller {
    Caller {
        actor: ActorId(actor),
        role,
    }
}

fn register(n: u64, priority: Priority) -> Action {
    Action::Register(Intake {
        source: format!("private-source-{n}"),
        slot: format!("private-slot-{n}"),
        priority,
        operation_required: false,
    })
}

fn project(size: u64) -> Service<MemoryLedger> {
    let service = Service::new(MemoryLedger::default());
    let coordinator = Endpoint::bind(&service, Ide::Codex, principal(1, Role::Coordinator));
    for n in 1..=size {
        let priority = if n == 1 || n == size - 1 {
            Priority::P1
        } else {
            Priority::P3
        };
        coordinator
            .send(CommandId(n), register(n, priority))
            .unwrap();
    }
    service
}

#[test]
fn cursor_requires_same_project_subject_role_context_and_commit() {
    let service = project(3);
    let actor = principal(1, Role::Coordinator);
    let coordinator = Endpoint::bind(&service, Ide::Codex, actor);
    let before = service.inspect().unwrap();
    for limit in [0, MAX_PAGE_SIZE + 1, usize::MAX] {
        assert_eq!(coordinator.query(None, limit), Err(Error::InvalidData));
    }
    let first = coordinator.query(None, 2).unwrap();
    assert_eq!((first.event_watermark, first.lag), (3, 0));
    assert_eq!(
        first.items.iter().map(|s| s.task).collect::<Vec<_>>(),
        [TaskId(1), TaskId(2)]
    );
    let cursor = first.next.unwrap();
    let last = Endpoint::bind(&service, Ide::ClaudeCode, actor)
        .query(Some(cursor), 2)
        .unwrap();
    assert_eq!(
        last.items,
        [Summary {
            task: TaskId(3),
            stage: QueueStage::Ready,
            revision: 1,
            version: Some(1),
        }]
    );
    assert_eq!(last.next, None);
    for (who, context) in [
        (principal(7, Role::Coordinator), None),
        (principal(1, Role::Worker), None),
        (actor, Some(ContextId(9))),
    ] {
        assert_eq!(
            service.query_bound(who, context, Some(cursor), 2),
            Err(Error::NotAuthorized)
        );
    }
    assert_eq!(
        project(3).query_bound(actor, None, Some(cursor), 2),
        Err(Error::NotAuthorized)
    );
    assert_eq!(before, service.inspect().unwrap());

    // 同源别名只提高提交水位，仍不得拼接不同水位的页面。
    coordinator
        .send(CommandId(4), register(1, Priority::P1))
        .unwrap();
    assert_eq!(coordinator.query(Some(cursor), 1), Err(Error::StaleVersion));
    let fresh = coordinator.query(None, 1).unwrap();
    assert!(fresh.watermark > first.watermark);
    assert_eq!(fresh.event_watermark, first.event_watermark);
    service.revoke(actor.actor).unwrap();
    assert_eq!(coordinator.query(fresh.next, 1), Err(Error::NotAuthorized));
    assert_eq!(coordinator.query(None, 1), Err(Error::NotAuthorized));
}

#[test]
fn worker_pages_skip_hidden_rows_and_check_the_current_holder_context() {
    let size = MAX_PAGE_SIZE as u64 + 4;
    let service = project(size);
    let caller = principal(2, Role::Worker);
    let worker = Endpoint::bind_checked(&service, Ide::Codex, caller, ContextId(20));
    let other = Endpoint::bind_checked(&service, Ide::Codex, caller, ContextId(21));
    let held = worker.send(CommandId(size + 1), Action::ClaimNext).unwrap();
    let second = worker.send(CommandId(size + 2), Action::ClaimNext).unwrap();
    assert_eq!((held.task, second.task), (TaskId(1), TaskId(size - 1)));
    assert!(other.query(None, 1).unwrap().items.is_empty());
    assert!(
        service
            .query_bound(principal(3, Role::Worker), Some(ContextId(20)), None, 1)
            .unwrap()
            .items
            .is_empty()
    );
    let first = worker.query(None, 1).unwrap();
    assert_eq!(first.items[0].task, held.task);
    let last = worker.query(Some(first.next.unwrap()), 1).unwrap();
    assert_eq!(last.items[0].task, second.task);
    assert_eq!(last.next, None);
    let stop = service.stop(StopScope::Global).unwrap();
    service
        .takeover(&stop, held.ticket.unwrap(), caller, Some(ContextId(21)))
        .unwrap();
    assert_eq!(worker.query(first.next, 1), Err(Error::StaleVersion));
    assert_eq!(worker.query(None, 1).unwrap().items[0].task, second.task);
    assert_eq!(other.query(None, 1).unwrap().items[0].task, held.task);
}

#[test]
fn only_the_open_review_seat_sees_its_redacted_summary() {
    let service = project(2);
    let worker = Endpoint::bind(&service, Ide::Codex, principal(2, Role::Worker));
    let held = worker.send(CommandId(3), Action::ClaimNext).unwrap();
    assert_eq!(
        worker.query(None, 1).unwrap().items[0].stage,
        QueueStage::Active
    );
    let digest = service.seal(b"private-candidate").unwrap();
    let at = worker
        .send(
            CommandId(4),
            Action::Update {
                task: held.task,
                expected_version: held.version,
                change: Change::Submit {
                    ticket: held.ticket.unwrap(),
                    digest,
                },
            },
        )
        .unwrap();
    assert!(worker.query(None, 1).unwrap().items.is_empty());
    let blind = principal(3, Role::Reviewer(Seat::Blind));
    let reviewer = Endpoint::bind_checked(&service, Ide::Antigravity, blind, ContextId(30));
    let acceptor = Endpoint::bind(&service, Ide::ClaudeCode, principal(5, Role::Acceptor));
    let taken = reviewer
        .send(
            CommandId(5),
            Action::TakeReview {
                task: at.task,
                revision: at.revision,
                digest,
            },
        )
        .unwrap();
    assert_eq!(
        service.query_bound(blind, None, None, 1),
        Err(Error::NotAuthorized)
    );
    for (who, context) in [
        (principal(4, blind.role), ContextId(30)),
        (principal(3, Role::Reviewer(Seat::Operation)), ContextId(30)),
        (blind, ContextId(31)),
    ] {
        let page = service.query_bound(who, Some(context), None, 1).unwrap();
        assert!(page.items.is_empty() && page.next.is_none());
    }
    let page = reviewer.query(None, 1).unwrap();
    assert_eq!(
        page.items,
        [Summary {
            task: at.task,
            stage: QueueStage::Reviewing,
            revision: at.revision,
            version: None,
        }]
    );
    assert!(acceptor.query(None, 1).unwrap().items.is_empty());
    let binding = reviewer.packet(at.task, taken.branch.unwrap()).unwrap();
    reviewer
        .send(
            CommandId(6),
            Action::Respond {
                binding,
                evidence: Evidence {
                    kind: Seat::Blind,
                    digest: service.seal(b"private-proof").unwrap(),
                },
                verdict: Verdict::Pass,
            },
        )
        .unwrap();
    assert!(reviewer.query(None, 1).unwrap().items.is_empty());
    assert_eq!(
        acceptor.query(None, 1).unwrap().items[0].stage,
        QueueStage::AwaitingAcceptance
    );
}

#[test]
fn static_extension_metadata_neither_authenticates_nor_executes() {
    let service = project(2);
    let caller = principal(1, Role::Coordinator);
    let description = Description {
        adapter: AdapterId::new("example.fourth").unwrap(),
        origin: Origin::Ide,
        protocol: (1, 0),
        contract: 1,
    };
    let artifact = Artifact {
        source: "example",
        id: "example.queue",
        version: "0.1.0",
        digest: [5; 32],
    };
    let before = service.inspect().unwrap();
    let expected = service.query_bound(caller, None, None, 1).unwrap();
    for origin in [
        Origin::Ide,
        Origin::Plugin(artifact),
        Origin::Skill(artifact),
    ] {
        let spec = Description {
            origin,
            ..description
        };
        let port = bind_summary(&service, caller, None, spec).unwrap();
        let read_only: &dyn QueueSummary = &port;
        assert_eq!(read_only.describe(), spec);
        assert_eq!(read_only.describe().adapter.as_str(), "example.fourth");
        assert_eq!(read_only.query(None, 1).unwrap(), expected);
        let reviewer = principal(9, Role::Reviewer(Seat::Blind));
        let unchecked = bind_summary(&service, reviewer, None, spec).unwrap();
        assert_eq!(unchecked.query(None, 1), Err(Error::NotAuthorized));
    }
    assert!(AdapterId::new(" ").is_err());
    let bad_skill = Description {
        origin: Origin::Skill(Artifact {
            id: "one\ntwo",
            ..artifact
        }),
        ..description
    };
    assert!(matches!(
        bind_summary(&service, caller, None, bad_skill),
        Err(Error::InvalidData)
    ));
    for (protocol, contract) in [((2, 0), 1), ((1, 1), 1), ((1, 0), 2)] {
        let bad = Description {
            protocol,
            contract,
            ..description
        };
        assert!(matches!(
            bind_summary(&service, caller, None, bad),
            Err(Error::InvalidData)
        ));
    }
    assert_eq!(before, service.inspect().unwrap());
    let port = bind_summary(&service, caller, None, description).unwrap();
    service.restrict_writes(caller.actor).unwrap();
    assert_eq!(port.query(expected.next, 1), Err(Error::StaleVersion));
    let restricted = port.query(None, 1).unwrap();
    assert_eq!(restricted.items, expected.items);
    assert_eq!(
        service.execute(caller, CommandId(3), register(3, Priority::P1)),
        Err(Error::NotAuthorized)
    );
    service.revoke(caller.actor).unwrap();
    assert_eq!(port.query(restricted.next, 1), Err(Error::NotAuthorized));
}
