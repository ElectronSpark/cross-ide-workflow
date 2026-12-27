//! M1–M8。S2 的五个发现见设计目录中的 s2-acceptance 和 s21-acceptance。
//! 历史编号仅用于测试输入。后续“复发”均显式使用演练来源，绝不写入真实工程。
use std::{sync::Barrier, thread};
use workflow_application::{
    Action, Caller, CommandId, Error, Ledger, Role, Service,
    control::StopScope,
    domain::{
        defect_links::{Edge, LinkChange, Relation, Target},
        defects::{At, Change, Coverage, DefectId, Dossier, Finding, Fix, Refusal, Signal, Status},
        review::{ContextId, Evidence},
        work::{ActorId, Change as TaskChange, Intake, Seat, Stage, TaskId, Verdict},
    },
    history::{Applied, Command, Match, Proof, RequestId, Search},
    operations::Intent,
};
use workflow_store::{Fault, MemoryLedger, SqliteLedger};

const ADMIN: Caller = Caller {
    actor: ActorId(1),
    role: Role::Coordinator,
};
const CHECK: Caller = Caller {
    actor: ActorId(2),
    role: Role::Acceptor,
};
const BLIND: Caller = Caller {
    actor: ActorId(3),
    role: Role::Reviewer(Seat::Blind),
};
const WORKER: Caller = Caller {
    actor: ActorId(4),
    role: Role::Worker,
};
const ONE: DefectId = DefectId(1);
const TWO: DefectId = DefectId(2);
const WRONG: &str = "wrong_context_and_global_stop_precede_version_and_unknown_task_rejections";

struct Case {
    id: &'static str,
    component: &'static str,
    action: &'static str,
    assertion: &'static str,
    symptom: &'static str,
    cause: &'static str,
    guard: &'static str,
    file: &'static str,
    repair: &'static str,
}
const CASES: [Case; 5] = [
    Case {
        id: "S2-01",
        component: "workflow-store",
        action: "restore",
        assertion: "撤权不能回退",
        symptom: "提交后丢失撤权",
        cause: "锚点发布晚于提交且未标待核",
        guard: "interrupted_publication_requires_the_original_sqlite_outcome_before_restore",
        file: "disk.rs",
        repair: "提交前标记待核，等待原库对账",
    },
    Case {
        id: "S2-02",
        component: "workflow-store",
        action: "open",
        assertion: "副本不能成为第二写者",
        symptom: "复制后产生双写者",
        cause: "锁文件可随目录复制",
        guard: "copied_directory_cannot_become_a_second_writer",
        file: "disk.rs",
        repair: "绑定规范目录摘要",
    },
    Case {
        id: "S2-03",
        component: "workflow-application",
        action: "reconcile_effect",
        assertion: "未决只能凭原操作回执结清",
        symptom: "未封存和串号回执误清未决",
        cause: "未绑定原件与操作",
        guard: "offline_comparison_has_no_side_effects_and_a_receipt_cannot_move_between_operations",
        file: "operations.rs",
        repair: "封存并核实操作、意图和结果",
    },
    Case {
        id: "S2-04",
        component: "workflow-application",
        action: "commit",
        assertion: "全局停令期间不接受新命令",
        symptom: "未知任务推进水位",
        cause: "全局停令核对过晚",
        guard: WRONG,
        file: "commands.rs",
        repair: "先检查全局停令",
    },
    Case {
        id: "S2-05",
        component: "workflow-application",
        action: "release",
        assertion: "仅持票上下文可见版本",
        symptom: "错误上下文获得行版本并占用命令号",
        cause: "持票核验晚于版本判断",
        guard: WRONG,
        file: "commands.rs",
        repair: "先核验当前持票上下文",
    },
];
impl Case {
    fn finding(&self) -> Finding {
        Finding {
            source: self.id.into(),
            observed_at: "2026-12-26".into(),
            build: "S2 修复前开发副本".into(),
            environment: "Windows / SQLite".into(),
            cause: Some(self.cause.into()),
            signal: Signal {
                component: self.component.into(),
                action: self.action.into(),
                assertion: self.assertion.into(),
                deviation: self.symptom.into(),
                code: match self.id {
                    "S2-04" => Some("UnknownTask".into()),
                    "S2-05" => Some("StaleVersion".into()),
                    _ => None,
                },
            },
            affected: [self.file.into()].into(),
            coverage: Coverage::Absent,
            reproduced: true,
        }
    }
    fn fix(&self) -> Fix {
        Fix {
            reference: format!("{}-fix", self.id),
            build: "S2-cef3d8cb".into(),
            guard: self.guard.into(),
            cause: self.cause.into(),
            description: self.repair.into(),
        }
    }
}
fn report(finding: Finding) -> Command {
    Command::Report {
        slot: finding.signal.component.clone(),
        finding,
    }
}
fn test_observation(source: &str) -> Finding {
    let mut f = CASES[0].finding();
    f.source = format!("simulation/{source}");
    f.build = "simulation-after-S2".into();
    f.coverage = Coverage::Contains(CASES[0].fix().reference);
    f
}
fn submit<L: Ledger>(
    s: &Service<L>,
    who: Caller,
    id: u64,
    cmd: Command,
    raw: &str,
) -> Result<Applied, Error> {
    let proof = s.seal_history(who, RequestId(id), &cmd, raw.as_bytes())?;
    s.submit_history(who, RequestId(id), cmd, proof)?.result
}
fn run<L: Ledger>(s: &Service<L>, who: Caller, id: u64, cmd: Command) -> Result<Applied, Error> {
    submit(s, who, id, cmd, &format!("simulation/proof/{id}"))
}
fn get<L: Ledger>(s: &Service<L>) -> Dossier {
    s.dossier(ADMIN, ONE).unwrap()
}
fn change<L: Ledger>(
    s: &Service<L>,
    who: Caller,
    id: u64,
    change: Change,
) -> Result<Applied, Error> {
    run(
        s,
        who,
        id,
        Command::Revise {
            at: get(s).at(),
            change,
        },
    )
}
fn verified(f: &Fix) -> Change {
    Change::Verified {
        reference: f.reference.clone(),
        build: f.build.clone(),
        guard: f.guard.clone(),
    }
}
fn reopen(f: &Finding) -> Change {
    Change::Reopened {
        source: f.source.clone(),
    }
}
fn archived<L: Ledger>(s: &Service<L>, count: usize) {
    for (i, c) in CASES.iter().take(count).enumerate() {
        let id = DefectId(i as u64 + 1);
        let n = id.0 * 10;
        let entry = submit(
            s,
            ADMIN,
            n,
            report(c.finding()),
            &format!("S2 / {} / {} / {}", c.id, c.symptom, c.cause),
        )
        .unwrap();
        assert_eq!(
            entry,
            Applied::Case {
                at: At { id, version: 1 },
                status: Status::Open,
                cycle: 1
            }
        );
        let fix = c.fix();
        let cmd = Command::Revise {
            at: At { id, version: 1 },
            change: Change::Proposed(fix.clone()),
        };
        submit(
            s,
            ADMIN,
            n + 1,
            cmd,
            &format!("S2 / {} / {}", c.id, c.repair),
        )
        .unwrap();
        let code = if i == 0 {
            include_str!("../../workflow-store/src/disk.rs")
        } else {
            include_str!("recovery.rs")
        };
        let guard = code
            .split_once(&format!("fn {}()", c.guard))
            .expect("S2 保护用例存在")
            .1
            .split("\n#[test]")
            .next()
            .unwrap();
        let cmd = Command::Revise {
            at: At { id, version: 2 },
            change: verified(&fix),
        };
        submit(
            s,
            CHECK,
            n + 2,
            cmd,
            &format!("S2 验收记录 / {} / {} / {guard}", c.id, c.guard),
        )
        .unwrap();
        assert_eq!(s.dossier(CHECK, id).unwrap().status, Status::Closed);
    }
}
fn edge(from: Target, relation: Relation, to: Target) -> Edge {
    Edge { from, relation, to }
}
fn link<L: Ledger>(s: &Service<L>, id: u64, edit: LinkChange) -> Result<Applied, Error> {
    let version = s.history_links(ADMIN)?.version();
    run(
        s,
        ADMIN,
        id,
        Command::Link {
            version,
            edit,
            reason: "核对回归风险".into(),
        },
    )
}

#[test]
fn s3_scope_history_uses_current_goal_and_read_authority_without_dispatch() {
    use workflow_application::domain::goals::{Goal, Scope};
    let s = Service::new(MemoryLedger::default());
    archived(&s, 5);
    let goal = Goal {
        id: 1,
        scopes: CASES
            .iter()
            .enumerate()
            .map(|(i, c)| Scope {
                id: i as u64 + 1,
                clause: 1,
                slot: "demo".into(),
                criterion: c.assertion.into(),
                needs: Default::default(),
                priority: Default::default(),
                operation_required: false,
            })
            .collect(),
    };
    s.set_goal(ADMIN, 1, 0, goal).unwrap();
    let before = s.inspect().unwrap();
    for (i, c) in CASES.iter().enumerate() {
        let got = s.scope_history(ADMIN, 1, i as u64 + 1).unwrap();
        assert_eq!(got[0].source, c.id);
        assert!(got[0].guards.contains(c.guard));
    }
    assert_eq!(s.scope_history(ADMIN, 2, 1), Err(Error::StaleVersion));
    assert_eq!(
        s.scope_history(
            Caller {
                role: Role::Worker,
                ..ADMIN
            },
            1,
            1
        ),
        Err(Error::NotAuthorized)
    );
    assert_eq!(s.inspect().unwrap(), before);
}

#[test]
fn m1_retrieve_five_s2_incidents_without_importing_them_on_startup() {
    let s = Service::new(MemoryLedger::default());
    assert_eq!(s.dossier(ADMIN, ONE), Err(Error::UnknownDefect));
    archived(&s, 5);
    let baseline = s.inspect().unwrap();
    for c in &CASES {
        for text in [c.id, c.assertion, c.symptom] {
            let q = Search {
                text: text.into(),
                ..Default::default()
            };
            let hits = s.search_history(ADMIN, &q, 10).unwrap();
            assert_eq!(hits[0].source, c.id);
            assert!(hits[0].guards.contains(c.guard));
            assert_eq!(hits, s.search_history(CHECK, &q, 10).unwrap());
        }
        let q = Search {
            signal: Some(c.finding().signal),
            ..Default::default()
        };
        let found = s.search_history(ADMIN, &q, 1).unwrap();
        assert!(found[0].reasons.contains(&Match::Fingerprint));
        assert_eq!(found[0].source, c.id);
    }
    let module = Search {
        text: "workflow-application".into(),
        ..Default::default()
    };
    let ids = s
        .search_history(ADMIN, &module, 10)
        .unwrap()
        .into_iter()
        .map(|h| h.at.id.0)
        .collect::<Vec<_>>();
    assert_eq!(ids, [3, 4, 5]);
    let q = Search {
        affected: ["disk.rs".into()].into(),
        ..Default::default()
    };
    let hits = s.search_history(ADMIN, &q, 10).unwrap();
    assert_eq!(hits.iter().map(|h| h.at.id).collect::<Vec<_>>(), [ONE, TWO]);
    let q = Search {
        text: "staleversion".into(),
        ..Default::default()
    };
    assert_eq!(s.search_history(ADMIN, &q, 10).unwrap()[0].source, "S2-05");
    let no = Search {
        text: "unrelated".into(),
        ..Default::default()
    };
    assert!(s.search_history(ADMIN, &no, 100).unwrap().is_empty());
    assert_eq!(s.inspect().unwrap(), baseline);
}

#[test]
fn m2_same_source_and_proof_are_not_a_second_occurrence() {
    let s = Service::new(MemoryLedger::default());
    let f = CASES[0].finding();
    let a = submit(&s, ADMIN, 1, report(f.clone()), "original");
    let b = Caller {
        actor: ActorId(11),
        ..ADMIN
    };
    assert_eq!(submit(&s, b, 2, report(f.clone()), "original"), a);
    assert_eq!(
        submit(&s, b, 3, report(f.clone()), "changed"),
        Err(Error::SourceConflict)
    );
    let mut second = test_observation("second");
    assert_eq!(
        submit(&s, b, 4, report(second.clone()), "original"),
        Err(Error::History(Refusal::ReusedProof))
    );
    assert_eq!(get(&s).timeline().len(), 1);
    second.signal.action = "restore".into();
    run(&s, b, 5, report(second)).unwrap();
    assert_eq!(get(&s).timeline().len(), 2);
    let mut unknown = test_observation("unknown");
    unknown.cause = None;
    run(&s, b, 6, report(unknown)).unwrap();
    assert_eq!(s.dossier(ADMIN, TWO).unwrap().cause(), None);
    let cmd = report(test_observation("missing"));
    let proof = Proof {
        original: [0; 32],
        binding: [0; 32],
    };
    assert_eq!(
        s.submit_history(b, RequestId(7), cmd.clone(), proof),
        Err(Error::MissingEvidence)
    );
    let proof = s.seal_history(b, RequestId(7), &cmd, b"valid").unwrap();
    assert_eq!(
        s.submit_history(b, RequestId(8), cmd.clone(), proof),
        Err(Error::CommandConflict)
    );
    assert_eq!(
        s.submit_history(ADMIN, RequestId(7), cmd.clone(), proof),
        Err(Error::CommandConflict)
    );
    assert_eq!(s.history_receipt(b, RequestId(7)), Ok(None));
    s.submit_history(b, RequestId(7), cmd, proof)
        .unwrap()
        .result
        .unwrap();
}

#[test]
fn m3_edges_are_reversible_and_attachments_stay_at_the_original_id() {
    let s = Service::new(MemoryLedger::default());
    archived(&s, 2);
    let first = get(&s);
    let before = s.dossier(ADMIN, TWO).unwrap();
    let a = Target::Defect(ONE);
    let b = Target::Defect(TWO);
    let req = Target::Requirement("storage refactor".into());
    let risk = edge(req.clone(), Relation::MayReintroduce, a.clone());
    let other = edge(req.clone(), Relation::RelatedTo, b.clone());
    link(&s, 110, LinkChange::Add(risk.clone())).unwrap();
    let invalid = edge(a.clone(), Relation::SameRootCause, a.clone());
    let old = s.history_links(ADMIN).unwrap();
    assert!(
        link(
            &s,
            111,
            LinkChange::Correct {
                old: risk.clone(),
                new: invalid
            }
        )
        .is_err()
    );
    assert_eq!(s.history_links(ADMIN).unwrap(), old);
    link(
        &s,
        112,
        LinkChange::Correct {
            old: risk.clone(),
            new: other.clone(),
        },
    )
    .unwrap();
    let duplicate = edge(b.clone(), Relation::DuplicateOf, a.clone());
    link(&s, 113, LinkChange::Add(duplicate.clone())).unwrap();
    assert_eq!(s.history_links(ADMIN).unwrap().canonical(TWO), Ok(ONE));
    assert_eq!(
        run(
            &s,
            ADMIN,
            114,
            Command::Revise {
                at: before.at(),
                change: Change::Observed(test_observation("wrong"))
            }
        ),
        Err(Error::History(Refusal::DuplicateAlias))
    );
    link(&s, 115, LinkChange::Retract(duplicate)).unwrap();
    link(&s, 116, LinkChange::Retract(other)).unwrap();
    let graph = s.history_links(ADMIN).unwrap();
    assert_eq!(graph.history_of(&req).count(), 3);
    // 更正的旧端和新端都能查到同一更正，哪怕活动关系已撤销。
    for target in [&a, &b, &req] {
        assert_eq!(
            graph
                .history_of(target)
                .filter(|e| matches!(e.edit, LinkChange::Correct { .. }))
                .count(),
            1
        );
    }
    assert_eq!(graph.canonical(TWO), Ok(TWO));
    assert!(graph.active.is_empty());
    assert_eq!(get(&s), first);
    assert_eq!(s.dossier(ADMIN, TWO).unwrap(), before);
    for (n, relation, t) in [
        (120, Relation::ProtectedBy, Target::Test("companion".into())),
        (121, Relation::FixedBy, Target::Fix("fix".into())),
        (122, Relation::CausedBy, Target::Decision("choice".into())),
    ] {
        link(&s, n, LinkChange::Add(edge(a.clone(), relation, t))).unwrap();
    }
}

#[test]
fn m4_only_a_fresh_matching_post_fix_failure_allows_reopening() {
    let s = Service::new(MemoryLedger::default());
    archived(&s, 1);
    for (i, why) in [
        Refusal::OldBuild,
        Refusal::UnprovenFix,
        Refusal::DifferentCause,
        Refusal::UnknownCause,
        Refusal::DifferentSignal,
        Refusal::NotReproduced,
    ]
    .into_iter()
    .enumerate()
    {
        let mut observed = test_observation(&format!("case{i}"));
        match i {
            0 => observed.coverage = Coverage::Absent,
            1 => observed.coverage = Coverage::Unknown,
            2 => observed.cause = Some("另一根因".into()),
            3 => observed.cause = None,
            4 => observed.signal.assertion = "changed".into(),
            _ => observed.reproduced = false,
        }
        let n = 100 + 2 * i as u64;
        change(&s, ADMIN, n, Change::Observed(observed.clone())).unwrap();
        assert_eq!(get(&s).check_regression(&observed.source), Err(why));
        assert_eq!(
            change(&s, CHECK, n + 1, reopen(&observed)),
            Err(Error::History(why))
        );
        assert_eq!(get(&s).status, Status::Closed);
    }
    let observed = test_observation("valid");
    run(&s, ADMIN, 200, report(observed.clone())).unwrap();
    assert_eq!(get(&s).status, Status::Closed);
    let self_review = Caller {
        role: Role::Acceptor,
        ..ADMIN
    };
    assert_eq!(
        change(&s, self_review, 201, reopen(&observed)),
        Err(Error::History(Refusal::SelfReview))
    );
    change(&s, CHECK, 202, reopen(&observed)).unwrap();
    assert_eq!(get(&s).cycle, 2);
    assert_eq!(get(&s).status, Status::Open);
}

#[test]
fn m5_new_cycle_requires_new_fix_guard_and_counterexample() {
    let s = Service::new(MemoryLedger::default());
    archived(&s, 1);
    let old = get(&s);
    let failure = test_observation("new");
    run(&s, ADMIN, 21, report(failure.clone())).unwrap();
    change(&s, CHECK, 22, reopen(&failure)).unwrap();
    let mut fix = CASES[0].fix();
    assert_eq!(
        change(&s, ADMIN, 23, Change::Proposed(fix.clone())),
        Err(Error::History(Refusal::WrongFix))
    );
    fix.reference = "replacement".into();
    fix.build = "s2-simulation-2".into();
    change(&s, ADMIN, 24, Change::Proposed(fix.clone())).unwrap();
    change(
        &s,
        ADMIN,
        25,
        Change::Failed {
            approach: "先写指针".into(),
            reason: "事务未提交".into(),
        },
    )
    .unwrap();
    assert_eq!(
        change(&s, CHECK, 26, verified(&fix)),
        Err(Error::History(Refusal::WrongStage))
    );
    fix.reference = "next-fix".into();
    change(&s, ADMIN, 27, Change::Proposed(fix.clone())).unwrap();
    run(&s, ADMIN, 28, report(test_observation("newer"))).unwrap();
    assert_eq!(
        change(&s, CHECK, 29, verified(&fix)),
        Err(Error::History(Refusal::WrongStage))
    );
    fix.reference = "accepted".into();
    change(&s, ADMIN, 30, Change::Proposed(fix.clone())).unwrap();
    assert_eq!(
        change(
            &s,
            Caller {
                role: Role::Acceptor,
                ..ADMIN
            },
            31,
            verified(&fix)
        ),
        Err(Error::History(Refusal::SelfReview))
    );
    let mut wrong = fix.clone();
    wrong.guard = "different".into();
    assert_eq!(
        change(&s, CHECK, 32, verified(&wrong)),
        Err(Error::History(Refusal::WrongFix))
    );
    change(&s, CHECK, 33, verified(&fix)).unwrap();
    assert_eq!(
        change(&s, CHECK, 34, reopen(&failure)),
        Err(Error::History(Refusal::NoNewObservation))
    );
    let mut stale = test_observation("previous-fix");
    run(&s, ADMIN, 35, report(stale.clone())).unwrap();
    assert_eq!(
        change(&s, CHECK, 36, reopen(&stale)),
        Err(Error::History(Refusal::UnprovenFix))
    );
    stale.source = "simulation/latest".into();
    stale.coverage = Coverage::Contains(fix.reference);
    run(&s, ADMIN, 37, report(stale.clone())).unwrap();
    change(&s, CHECK, 38, reopen(&stale)).unwrap();
    let current = get(&s);
    assert_eq!(current.cycle, 3);
    assert!(current.timeline().starts_with(old.timeline()));
    assert_eq!(
        current
            .timeline()
            .iter()
            .filter(|e| matches!(e.change, Change::Verified { .. }))
            .count(),
        2
    );
}
fn register(s: &Service<impl Ledger>, slot: &str) {
    s.execute(
        ADMIN,
        CommandId(1),
        Action::Register(Intake {
            source: "regression-coverage".into(),
            slot: slot.into(),
            priority: Default::default(),
            operation_required: false,
        }),
    )
    .unwrap();
}
#[test]
fn m6_rights_and_stop_checks_cover_both_ends() {
    let s = Service::new(MemoryLedger::default());
    archived(&s, 3);
    register(&s, "other");
    let edit = LinkChange::Add(edge(
        Target::Defect(ONE),
        Relation::CausedBy,
        Target::Defect(DefectId(3)),
    ));
    let cmd = Command::Link {
        version: 0,
        edit,
        reason: "test".into(),
    };
    let req = RequestId(99);
    let proof = s
        .seal_history(ADMIN, req, &cmd, b"check both endpoints")
        .unwrap();
    use workflow_adapters::port::{
        AdapterId, Artifact, Description, Origin, QueueSummary, bind_summary,
    };
    let component = Artifact {
        source: "test",
        id: "summary",
        version: "1",
        digest: [42; 32],
    };
    for origin in [Origin::Plugin(component), Origin::Skill(component)] {
        let description = Description {
            adapter: AdapterId::new("demo.history").unwrap(),
            protocol: (1, 0),
            contract: 1,
            origin,
        };
        let port = bind_summary(&s, ADMIN, None, description).unwrap();
        let summary: &dyn QueueSummary = &port;
        let page = summary.query(None, 10).unwrap();
        assert_eq!(page.items.len(), 1);
        assert_eq!(page.items[0].task, TaskId(1));
        let rendered = format!("{page:?}");
        assert!(!rendered.contains("S2-01") && !rendered.contains(CASES[0].cause));
    }
    for role in [WORKER, BLIND] {
        assert_eq!(s.dossier(role, ONE), Err(Error::NotAuthorized));
        assert_eq!(
            s.search_history(role, &Search::default(), 10),
            Err(Error::NotAuthorized)
        );
        assert_eq!(s.history_links(role), Err(Error::NotAuthorized));
        assert_eq!(
            s.submit_history(role, req, cmd.clone(), proof),
            Err(Error::NotAuthorized)
        );
    }
    for scope in [
        StopScope::Global,
        StopScope::Slot("workflow-store".into()),
        StopScope::Slot("workflow-application".into()),
    ] {
        let token = s.stop(scope).unwrap();
        let snap = s.inspect().unwrap();
        assert_eq!(
            s.submit_history(ADMIN, req, cmd.clone(), proof),
            Err(Error::Stopped)
        );
        assert_eq!(s.history_receipt(ADMIN, req), Ok(None));
        assert_eq!(s.inspect().unwrap(), snap);
        s.release_stop(&token).unwrap();
    }
    let task = edge(
        Target::Defect(ONE),
        Relation::FixedBy,
        Target::Task(TaskId(1)),
    );
    s.begin_effect(ADMIN, 1, Intent::Send).unwrap();
    assert_eq!(link(&s, 101, LinkChange::Add(task)), Err(Error::Pending));
    let result = s.submit_history(ADMIN, req, cmd.clone(), proof).unwrap();
    assert_eq!(result.result, Ok(Applied::Relations { version: 1 }));
    s.restrict_writes(ADMIN.actor).unwrap();
    assert_eq!(s.submit_history(ADMIN, req, cmd.clone(), proof), Ok(result));
    assert_eq!(run(&s, ADMIN, 102, cmd), Err(Error::NotAuthorized));
    s.revoke(ADMIN.actor).unwrap();
    assert_eq!(s.history_receipt(ADMIN, req), Err(Error::NotAuthorized));
    assert_eq!(s.history_links(ADMIN), Err(Error::NotAuthorized));
}

#[test]
fn m7_two_competing_confirmations_one_cycle_and_replay_after_restore() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history");
    let db = SqliteLedger::init(&path, "history").unwrap();
    let s = Service::new(&db);
    archived(&s, 2);
    let prefix = db.backup(None).unwrap();
    let start = db.head().unwrap();
    let f = test_observation("concurrent");
    run(&s, ADMIN, 31, report(f.clone())).unwrap();
    let cmd = Command::Revise {
        at: get(&s).at(),
        change: reopen(&f),
    };
    let proof_a = s
        .seal_history(CHECK, RequestId(32), &cmd, b"review A")
        .unwrap();
    let proof_b = s
        .seal_history(CHECK, RequestId(33), &cmd, b"review B")
        .unwrap();
    let barrier = Barrier::new(2);
    let op = |id, proof| {
        barrier.wait();
        s.submit_history(CHECK, RequestId(id), cmd.clone(), proof)
            .unwrap()
    };
    let (a, b) = thread::scope(|scope| {
        let left = scope.spawn(|| op(32, proof_a));
        let right = op(33, proof_b);
        (left.join().unwrap(), right)
    });
    assert_eq!([a, b].iter().filter(|r| r.result.is_ok()).count(), 1);
    assert!([a, b].iter().any(|r| r.result == Err(Error::StaleVersion)));
    assert_eq!(get(&s).cycle, 2);
    let edge = edge(
        Target::Defect(ONE),
        Relation::RelatedTo,
        Target::Defect(TWO),
    );
    link(&s, 34, LinkChange::Add(edge)).unwrap();
    let original = s.inspect().unwrap();
    let tip = db.head().unwrap();
    let tail = db.backup(Some(start)).unwrap();
    drop(db);
    let cold = SqliteLedger::open(&path, "history").unwrap();
    assert_eq!(cold.snapshot().unwrap(), original);
    drop(cold);
    assert!(matches!(
        SqliteLedger::restore(&path, "history", tip, &[&prefix]),
        Err(Fault::Gap)
    ));
    let restored = SqliteLedger::restore(&path, "history", tip, &[&prefix, &tail]).unwrap();
    let s = Service::new(&restored);
    for (request, proof, expected) in [(RequestId(32), proof_a, a), (RequestId(33), proof_b, b)] {
        assert_eq!(s.history_receipt(CHECK, request), Ok(Some(expected)));
        assert_eq!(
            s.submit_history(CHECK, request, cmd.clone(), proof),
            Ok(expected)
        );
        assert_eq!(
            s.submit_history(
                CHECK,
                request,
                Command::Revise {
                    at: get(&s).at(),
                    change: reopen(&f)
                },
                proof
            ),
            Err(Error::CommandConflict)
        );
        let stranger = Caller {
            actor: ActorId(10),
            ..CHECK
        };
        assert_eq!(s.history_receipt(stranger, request), Ok(None));
        assert_eq!(
            s.submit_history(stranger, request, cmd.clone(), proof),
            Err(Error::CommandConflict)
        );
    }
    assert_eq!(restored.head(), Ok(tip));
    assert_eq!(s.inspect().unwrap(), original);
}

fn deliver(s: &Service<impl Ledger>) {
    register(s, "workflow-store");
    let held = s.execute(WORKER, CommandId(2), Action::ClaimNext).unwrap();
    let digest = s.seal(b"frozen output").unwrap();
    let updated = s
        .execute(
            WORKER,
            CommandId(3),
            Action::Update {
                task: held.task,
                expected_version: held.version,
                change: TaskChange::Submit {
                    ticket: held.ticket.unwrap(),
                    digest,
                },
            },
        )
        .unwrap();
    let context = Some(ContextId(9));
    let take = Action::TakeReview {
        task: held.task,
        revision: updated.revision,
        digest,
    };
    let packet = s
        .issue_bound(BLIND, context, CommandId(4), take)
        .unwrap()
        .result
        .unwrap();
    let binding = s
        .packet(BLIND, context, held.task, packet.branch.unwrap())
        .unwrap();
    let evidence = Evidence {
        kind: Seat::Blind,
        digest: s.seal(b"blind review").unwrap(),
    };
    let response = Action::Respond {
        binding,
        evidence,
        verdict: Verdict::Pass,
    };
    let reviewed = s
        .issue_bound(BLIND, context, CommandId(5), response)
        .unwrap()
        .result
        .unwrap();
    let accepted = s
        .execute(
            CHECK,
            CommandId(6),
            Action::Update {
                task: held.task,
                expected_version: reviewed.version,
                change: TaskChange::Accept,
            },
        )
        .unwrap();
    assert_eq!(accepted.stage, Stage::Delivered);
}

#[test]
fn m8_risk_lookup_and_reopening_never_change_the_delivered_work() {
    let s = Service::new(MemoryLedger::default());
    deliver(&s);
    let before = s.inspect().unwrap();
    archived(&s, 1);
    let requirement = Target::Requirement("热重启".into());
    let risk = edge(
        requirement.clone(),
        Relation::MayReintroduce,
        Target::Defect(ONE),
    );
    link(&s, 20, LinkChange::Add(risk)).unwrap();
    let task = edge(
        Target::Defect(ONE),
        Relation::FixedBy,
        Target::Task(TaskId(1)),
    );
    link(&s, 21, LinkChange::Add(task)).unwrap();
    let f = test_observation("risk");
    run(&s, ADMIN, 22, report(f.clone())).unwrap();
    change(&s, CHECK, 23, reopen(&f)).unwrap();
    change(
        &s,
        ADMIN,
        24,
        Change::Failed {
            approach: "只读末尾".into(),
            reason: "可能漏掉撤权".into(),
        },
    )
    .unwrap();
    let baseline = s.inspect().unwrap();
    let query = Search {
        target: Some(requirement),
        ..Default::default()
    };
    let found = s.search_history(ADMIN, &query, 10).unwrap();
    let task_query = Search {
        target: Some(Target::Task(TaskId(1))),
        ..Default::default()
    };
    assert_eq!(s.search_history(ADMIN, &task_query, 10).unwrap(), found);
    assert_eq!(found.len(), 1);
    assert!(found[0].reasons.contains(&Match::Linked));
    assert!(found[0].guards.contains(CASES[0].guard));
    assert_eq!(found[0].failed[0].0, "只读末尾");
    assert_eq!(baseline, s.inspect().unwrap());
    assert_eq!(baseline.get(TaskId(1)), before.get(TaskId(1)));
    assert_eq!(baseline.events(), before.events());
    assert_eq!(baseline.commitments(), before.commitments());
    assert_eq!(s.cursor(ADMIN, "effects"), Ok(0));
    assert_eq!(
        s.execute(WORKER, CommandId(8), Action::ClaimNext),
        Err(Error::NoReadyItem)
    );
}

#[test]
fn m1_exact_source_precedes_case_insensitive_text_and_names_the_matched_occurrence() {
    let s = Service::new(MemoryLedger::default());
    for (i, name) in ["SRC", "src", "third"].into_iter().enumerate() {
        let mut f = CASES[if i == 0 { 0 } else { 1 }].finding();
        f.source = name.into();
        run(&s, ADMIN, i as u64, report(f)).unwrap();
    }
    for name in ["src", "third"] {
        let q = Search {
            text: name.into(),
            ..Default::default()
        };
        let hits = s.search_history(ADMIN, &q, 1).unwrap();
        assert_eq!((hits[0].primary, hits[0].source.as_str()), (TWO, name));
        assert!(hits[0].reasons.contains(&Match::Source));
    }
}

#[test]
fn m3_keep_known_identity_searchable_and_allow_correct_merge_direction() {
    let s = Service::new(MemoryLedger::default());
    let mut first = CASES[0].finding();
    first.cause = None;
    first.source = "unknown".into();
    run(&s, ADMIN, 1, report(first)).unwrap();
    run(&s, ADMIN, 2, report(CASES[0].finding())).unwrap();
    let dup = |x, y| {
        LinkChange::Add(edge(
            Target::Defect(x),
            Relation::DuplicateOf,
            Target::Defect(y),
        ))
    };
    assert_eq!(
        link(&s, 3, dup(TWO, ONE)),
        Err(Error::History(Refusal::Conflict))
    );
    link(&s, 4, dup(ONE, TWO)).unwrap();
    run(&s, ADMIN, 5, report(test_observation("third"))).unwrap();
    assert_eq!(s.dossier(ADMIN, TWO).unwrap().timeline().len(), 2);
    assert_eq!(s.history_links(ADMIN).unwrap().canonical(ONE), Ok(TWO));
}

#[test]
fn m6_canonical_changes_must_respect_all_indirectly_affected_stops() {
    let s = Service::new(MemoryLedger::default());
    for (n, c) in CASES[..3].iter().enumerate() {
        run(
            &s,
            ADMIN,
            n as u64 + 1,
            Command::Report {
                slot: c.id.into(),
                finding: c.finding(),
            },
        )
        .unwrap();
    }
    let dup = |x, y| {
        LinkChange::Add(edge(
            Target::Defect(x),
            Relation::DuplicateOf,
            Target::Defect(y),
        ))
    };
    link(&s, 10, dup(ONE, TWO)).unwrap();
    let next = Command::Link {
        version: 1,
        edit: dup(TWO, DefectId(3)),
        reason: "合并链".into(),
    };
    let id = RequestId(11);
    let proof = s.seal_history(ADMIN, id, &next, b"chain test").unwrap();
    let stop = s.stop(StopScope::Slot(CASES[0].id.into())).unwrap();
    let old = s.inspect().unwrap();
    assert_eq!(
        s.submit_history(ADMIN, id, next.clone(), proof),
        Err(Error::Stopped)
    );
    assert_eq!(s.inspect().unwrap(), old);
    assert_eq!(s.history_receipt(ADMIN, id), Ok(None));
    s.release_stop(&stop).unwrap();
    assert!(
        s.submit_history(ADMIN, id, next, proof)
            .unwrap()
            .result
            .is_ok()
    );
    assert_eq!(
        s.history_links(ADMIN).unwrap().canonical(ONE),
        Ok(DefectId(3))
    );
}

// 本轮独立复核发现的新问题与 S2 的全局停令同属一个主题，但触发点与根因不同。
#[test]
fn m8_link_the_new_transitive_stop_incident_without_reopening_s2() {
    let s = Service::new(MemoryLedger::default());
    archived(&s, 5);
    let old = DefectId(4);
    let before = s.dossier(ADMIN, old).unwrap();
    let fresh = Finding {
        source: "S2.1-01".into(),
        observed_at: "2026-12-26".into(),
        build: "S2.1 开发副本".into(),
        environment: "Windows / 内存账本".into(),
        signal: Signal {
            component: "workflow-application".into(),
            action: "DuplicateOf".into(),
            assertion: "停令应覆盖间接受影响的主单".into(),
            deviation: "间接归并改变了暂停单的主单".into(),
            code: Some("Stopped".into()),
        },
        affected: ["history.rs".into()].into(),
        cause: Some("只核对直接端点".into()),
        coverage: Coverage::Unknown,
        reproduced: true,
    };
    let q = Search {
        text: "停令".into(),
        ..Default::default()
    };
    let hits = s.search_history(ADMIN, &q, 10).unwrap();
    assert_eq!(hits[0].at.id, old);
    let created = submit(
        &s,
        ADMIN,
        60,
        report(fresh),
        "S2.1-01 / A 指向 B，暂停 A 后更改 B 的主单导致 A 间接变化",
    )
    .unwrap();
    let Applied::Case { at, .. } = created else {
        panic!()
    };
    assert_ne!(at.id, old);
    let relation = edge(
        Target::Defect(at.id),
        Relation::RelatedTo,
        Target::Defect(old),
    );
    link(&s, 61, LinkChange::Add(relation)).unwrap();
    let links = s.history_links(CHECK).unwrap();
    assert_eq!(links.for_target(&Target::Defect(old)).count(), 1);
    assert_eq!(links.canonical(at.id).unwrap(), at.id);
    assert_eq!(s.dossier(ADMIN, old).unwrap(), before);
    let fix = Fix {
        reference: "S2.1-01-fix".into(),
        build: "S2.1".into(),
        guard: "m6_canonical_changes_must_respect_all_indirectly_affected_stops".into(),
        cause: "只核对直接端点".into(),
        description: "比较归并前后受影响的主单集合".into(),
    };
    submit(
        &s,
        ADMIN,
        62,
        Command::Revise {
            at,
            change: Change::Proposed(fix.clone()),
        },
        "S2.1-01 / check_masters",
    )
    .unwrap();
    let at = s.dossier(ADMIN, at.id).unwrap().at();
    submit(
        &s,
        CHECK,
        63,
        Command::Revise {
            at,
            change: verified(&fix),
        },
        &fix.guard,
    )
    .unwrap();
    assert_eq!(s.dossier(CHECK, at.id).unwrap().status, Status::Closed);
    assert_eq!(s.dossier(CHECK, old).unwrap(), before);
}
