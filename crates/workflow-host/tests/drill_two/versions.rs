//! 合成宿主把工作线知识、路由、模型选择和受管工单按原号与摘要关联。
//! 这些 API 不共享授权。结论限各自的拦截结果，不推定生产通道会自动撤权。
use super::*;
use workflow_application::{model_policy as policy, routes::Routes, team::decisions::Decisions};
const CAP: u64 = 10;
#[derive(serde::Serialize)]
struct Part {
    ticket: Ticket,
    units: u64,
    revision: u64,
}
impl Part {
    fn submit(&self, s: &App, n: u64) -> [u8; 32] {
        let ticket = self.ticket;
        let task = ticket.task;
        let digest = seal(s, self);
        let response = s
            .issue_bound(
                who(ticket.owner.0, Role::Worker),
                Some(ctx(ticket.owner.0)),
                CommandId(n),
                Action::Update {
                    task,
                    expected_version: s.inspect().unwrap().get(task).unwrap().version(),
                    change: Change::Submit { ticket, digest },
                },
            )
            .unwrap()
            .result
            .unwrap();
        assert_eq!(
            (response.stage, response.revision),
            (Stage::Reviewing, self.revision)
        );
        digest
    }
    fn review(&self, s: &App, n: u64, handoff: Option<Digest>) -> Receipt {
        let task = self.ticket.task;
        let digest = seal(s, self);
        let seat = Seat::Blind;
        let reviewer = who(500 + n, Role::Reviewer(seat));
        let context = ctx(reviewer.actor.0);
        assert_eq!(
            s.preflight(ADMIN, task, reviewer, context, Preflight::Clean, digest),
            Ok(Preflight::Clean)
        );
        let port = Endpoint::bind_checked(s, Ide::Codex, reviewer, context);
        let r = port
            .send(
                CommandId(n),
                Action::TakeReview {
                    task,
                    revision: self.revision,
                    digest,
                },
            )
            .unwrap();
        let binding = port.packet(task, r.branch.unwrap()).unwrap();
        assert_eq!(binding.digest, digest);
        let evidence = Evidence {
            kind: seat,
            digest: seal(s, &(binding, self.units, CAP, handoff)),
        };
        let verdict = if self.units <= CAP {
            Verdict::Pass
        } else {
            Verdict::Return(format!("LIMIT-10|{} exceeds {CAP}", self.units))
        };
        let action = Action::Respond {
            binding,
            evidence,
            verdict,
        };
        let answer = port.send(CommandId(n + 1), action.clone()).unwrap();
        let before = s.inspect().unwrap();
        assert_eq!(port.send(CommandId(n + 1), action), Ok(answer));
        assert_eq!(before, s.inspect().unwrap());
        answer
    }
}

fn escalating(s: &App, mut t: Ticket) {
    use sup::Step::*;
    let mut steps = vec![];
    for (i, expected) in [Repair, Change, Diagnose, Replan, Escalate]
        .into_iter()
        .enumerate()
    {
        let n = i as u64 + 1;
        let part = Part {
            ticket: t,
            units: CAP + 6 - n,
            revision: n,
        };
        part.submit(s, 10 * n);
        let receipt = part.review(s, 10 * n + 1, None);
        assert_eq!(receipt.stage, Stage::Returned);
        let response = s.observe_task(ADMIN, t.task).unwrap().response.unwrap();
        assert_eq!(
            (response.count, response.step, response.first),
            (n, expected, true)
        );
        steps.push(response.step);
        let roster = [lane(4, "counterexample")];
        if (2..=4).contains(&n) {
            assert!(s.advance(ADMIN, n + 1, &roster).unwrap().claimed.is_empty());
            assert_eq!(
                s.progress(ADMIN).unwrap().rows[0].wait,
                Waiting::Correct(receipt.sequence, expected)
            );
            let proof = seal(s, &(receipt, expected, part.units, CAP));
            let reviewer = if expected == Diagnose { ACCEPT } else { ADMIN };
            s.correction(reviewer, t.task, receipt.sequence, proof)
                .unwrap();
        }
        let retry = s.advance(ADMIN, n + 1, &roster).unwrap();
        if expected != Escalate {
            let next = only(&retry.claimed);
            assert_eq!(next.task, t.task);
            assert_ne!(next.attempt, t.attempt);
            t = next;
        } else {
            assert!(retry.claimed.is_empty());
            assert!(s.advance(ADMIN, n + 2, &roster).unwrap().claimed.is_empty());
            assert_eq!(s.progress(ADMIN).unwrap().rows[0].wait, Waiting::Escalated);
        }
    }
    assert_eq!(s.inspect().unwrap().get(t.task).unwrap().history().len(), 5);
    eprintln!(
        "D2_FAILURE B={} counterexample=LIMIT-10 steps={steps:?} awaiting=Escalated",
        t.task.0
    );
}

// 受信测试宿主的取包前置条件。执行岗只从自身读视图取当前版本的派生条目，
// 不把来源讨论发给盲审。模拟路由独立撤权，重新授予路由不能令旧引用复活。
#[derive(serde::Serialize, serde::Deserialize)]
struct Handoff {
    ticket: Ticket,
    revision: u64,
    digest: Digest,
    knowledge: Decisions,
    now: u64,
    source: u64,
    packet: u64,
    rejected: Option<Digest>,
    routing: Option<Digest>,
}
impl Handoff {
    fn fetch(&self, ticket: Ticket, revision: u64, digest: Digest) -> Result<(), Error> {
        if (ticket, revision, digest) != (self.ticket, self.revision, self.digest) {
            return Err(Error::StaleVersion);
        }
        let scope = format!("A-{}-v{revision}", ticket.task.0);
        let visible = self.knowledge.view(ticket.owner.0, self.now);
        let notes = visible["knowledge"].as_array().unwrap();
        let read = |id: u64, layer: &str| {
            notes
                .iter()
                .find(|x| {
                    x["id"] == id
                        && x["valid"] == true
                        && x["scope"] == scope
                        && x["layer"] == layer
                })
                .ok_or(Error::NotAuthorized)
        };
        read(self.source, "line")?;
        let package = read(self.packet, "task")?;
        if package["refs"] != json!([self.source])
            || package["summary"] != format!("task-{scope}-{digest:02x?}")
        {
            return Err(Error::NotAuthorized);
        }
        Ok(())
    }
}
fn guarded_review(
    db: &SqliteLedger,
    left: &Part,
    proof: Digest,
    knowledge: &Decisions,
    now: u64,
) -> Result<Receipt, Error> {
    let s = Service::new(db);
    let mut handoff: Handoff = evidence(db, proof);
    let state = s.inspect()?;
    let current = state
        .get(left.ticket.task)
        .unwrap()
        .history()
        .last()
        .unwrap();
    if current.revision != left.revision || current.digest != seal(&s, left) {
        return Err(Error::StaleVersion);
    }
    // 原票与冻结包必须匹配，还要在领取时用宿主当前视图再核，不能靠缓存的历史授权。
    handoff.fetch(left.ticket, current.revision, current.digest)?;
    handoff.knowledge = knowledge.clone();
    handoff.now = now;
    handoff.fetch(left.ticket, current.revision, current.digest)?;
    Ok(left.review(&s, 12, Some(proof)))
}

// 从独验回件反查本次交接与旧件，无需保留运行中的知识对象。
pub(super) fn verify(db: &SqliteLedger, t: Ticket) {
    let state = db.snapshot().unwrap();
    let candidate = state.get(t.task).unwrap().history().last().unwrap();
    let review = &candidate.reviews[0];
    let reply = review.decision.as_ref().unwrap();
    let (binding, units, cap, proof): (
        workflow_application::domain::review::ReviewBinding,
        u64,
        u64,
        Option<Digest>,
    ) = evidence(db, reply.evidence.digest);
    assert_eq!(binding, review.binding);
    assert_eq!(binding.digest, candidate.digest);
    assert!(units <= cap && cap == CAP && reply.verdict == Verdict::Pass);
    let fresh: Handoff = evidence(db, proof.unwrap());
    let revoked: Handoff = evidence(db, fresh.rejected.unwrap());
    let (id, notes, route, denied, facts): (
        String,
        Decisions,
        Routes,
        policy::Effective,
        policy::Conditions,
    ) = evidence(db, fresh.routing.unwrap());
    assert_eq!(
        id,
        format!("A-{}-v{}-handoff", t.task.0, candidate.revision)
    );
    assert_eq!(notes.view(1, fresh.now), fresh.knowledge.view(1, fresh.now));
    let audit = route.view(fresh.now);
    assert_eq!(audit["sent"], 0);
    assert!(audit["orders"].get(&id).is_some());
    assert!(policy::select(&denied, facts).is_err());
    assert_eq!(
        revoked.fetch(t, candidate.revision, candidate.digest),
        Err(Error::NotAuthorized)
    );
    fresh
        .fetch(t, candidate.revision, candidate.digest)
        .unwrap();
    assert_ne!(fresh.packet, revoked.packet);
    assert_eq!(
        fresh.fetch(t, candidate.revision + 1, candidate.digest),
        Err(Error::StaleVersion)
    );
    eprintln!(
        "D2_HANDOFF A={} v={} rejected={} released={} review_branch={} restored_at={}",
        t.task.0,
        binding.revision,
        revoked.packet,
        fresh.packet,
        binding.branch.0,
        db.head().unwrap().revision
    );
}

fn revoke_and_review(db: &SqliteLedger, left: &Part) -> (Part, Receipt, Receipt) {
    let s = &Service::new(db);
    let task = left.ticket.task;
    let digest = left.submit(s, 10);
    let mut knowledge = Decisions::default();
    let scope = format!("A-{}-v{}", task.0, left.revision);
    let note = |layer: &str, scope: &str, refs: &[u64]| {
        json!({
        "op":"knowledge_add","layer":layer,"refs":refs,"scope":scope,"readers":[2,3],
        "summary":if layer=="task" {format!("{layer}-{scope}-{digest:02x?}")}else{format!("{layer}-{scope}")},"expires":80})
    };
    knowledge.apply(1, &note("line", &scope, &[]), 10).unwrap();
    let packet = note("task", &scope, &[1]);
    knowledge.apply(1, &packet, 10).unwrap();
    let right_task = s.progress(ADMIN).unwrap().rows[1].task.unwrap();
    let right_id = format!("A-{}-v1", right_task.0);
    knowledge
        .apply(1, &note("line", &right_id, &[]), 10)
        .unwrap();
    assert_eq!(
        knowledge.view(2, 10)["knowledge"].as_array().unwrap().len(),
        3
    );
    let mut handoff = Handoff {
        ticket: left.ticket,
        revision: left.revision,
        digest,
        knowledge: knowledge.clone(),
        now: 10,
        source: 1,
        packet: 2,
        rejected: None,
        routing: None,
    };
    handoff.fetch(left.ticket, left.revision, digest).unwrap();
    let cache = seal(s, &handoff);
    let mut route = Routes::default();
    let id = format!("{scope}-handoff");
    let command = |mut body: Value| {
        body["epoch"] = json!("local");
        body
    };
    let grant = |name: &str| {
        command(json!({"op":"grant","path":"native","level":"synthetic",
        "evidence":name,"until":80,"quota":1,"capable":true,"probe":false}))
    };
    route.apply(1, &grant(&scope), 10, "local", false).unwrap();
    let sample = digest
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect::<String>();
    route
        .apply(
            1,
            &command(json!({"op":"queue","id":id,"path":"native",
        "sample":sample,"level":"synthetic"})),
            10,
            "local",
            false,
        )
        .unwrap();
    knowledge
        .apply(1, &json!({"op":"knowledge_revoke","id":1}), 11)
        .unwrap();
    assert_eq!(knowledge.view(1, 11)["knowledge"][1]["valid"], false);
    assert!(knowledge.apply(1, &packet, 11).is_err());
    let visible = knowledge.view(2, 11);
    let visible = visible["knowledge"].as_array().unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0]["scope"], right_id);
    route
        .apply(1, &command(json!({"op":"revoke"})), 11, "local", false)
        .unwrap();
    let send = |path: &str| command(json!({"op":"send","id":id,"path":path}));
    assert!(route.apply(1, &send("native"), 11, "local", false).is_err());
    let denied = policy::resolve(&[policy::Layer {
        allow_deepseek: Some(false),
        prefer: Some(policy::Preference::Deepseek),
        ..Default::default()
    }])
    .unwrap();
    let facts = policy::Conditions {
        role: policy::Role::Make,
        complexity: policy::Complexity::Simple,
        paid_left: 1,
        deepseek_ready: true,
        codex_ready: true,
        allow_failover: false,
        uncertain: false,
    };
    assert_eq!(
        policy::select(&denied, facts),
        Err("策略或授权不允许 DeepSeek 付费制作")
    );
    handoff.knowledge = knowledge.clone();
    handoff.now = 11;
    let old = seal(s, &handoff);
    let before = db.head().unwrap();
    assert_eq!(
        guarded_review(db, left, cache, &knowledge, 11),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        guarded_review(db, left, old, &knowledge, 11),
        Err(Error::NotAuthorized)
    );
    assert_eq!(db.head().unwrap(), before);
    let bad = who(12, Role::Reviewer(Seat::Blind));
    assert_eq!(
        s.preflight(ADMIN, task, bad, ctx(12), Preflight::AuthorHistory, digest),
        Ok(Preflight::AuthorHistory)
    );
    assert_eq!(
        s.issue_bound(
            bad,
            Some(ctx(12)),
            CommandId(11),
            Action::TakeReview {
                task,
                revision: left.revision,
                digest
            }
        ),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        s.progress(ADMIN).unwrap().rows[0].wait,
        Waiting::NoIndependentSeat
    );
    let right = Part {
        ticket: claim(s, 5, 3, "right"),
        units: 6,
        revision: 1,
    };
    assert_eq!(right.ticket.task, right_task);
    right.submit(s, 20);
    let passed = right.review(s, 21, None);
    assert_eq!(passed.stage, Stage::AwaitingAcceptance);
    assert_eq!(
        s.progress(ADMIN).unwrap().rows[0].wait,
        Waiting::NoIndependentSeat
    );
    knowledge.apply(1, &note("line", &scope, &[]), 12).unwrap();
    knowledge.apply(1, &note("task", &scope, &[4]), 12).unwrap();
    assert_eq!(knowledge.view(1, 12)["knowledge"][4]["valid"], true);
    route
        .apply(1, &grant("fresh-native"), 12, "local", false)
        .unwrap();
    for path in ["acp", "native"] {
        assert!(route.apply(1, &send(path), 12, "local", false).is_err());
    }
    let audit = route.view(12);
    assert_eq!(audit["sent"], 0);
    assert_eq!(audit["effects"], 0);
    let proof = seal(s, &(&id, &knowledge, &route, &denied, &facts));
    assert!(s.verify_object(proof).unwrap() > 0);
    handoff.knowledge = knowledge.clone();
    handoff.routing = Some(proof);
    handoff.now = 12;
    handoff.rejected = Some(old);
    // 重新授予路由后，再用当前视图取旧件仍被拒。
    let stale = seal(s, &handoff);
    assert_eq!(
        guarded_review(db, left, stale, &knowledge, 12),
        Err(Error::NotAuthorized)
    );
    assert_eq!(
        guarded_review(db, left, cache, &knowledge, 12),
        Err(Error::NotAuthorized)
    );
    handoff.source = 4;
    handoff.packet = 5;
    let fresh = seal(s, &handoff);
    let fixed = guarded_review(db, left, fresh, &knowledge, 12).unwrap();
    verify(db, left.ticket);
    assert_eq!(fixed.stage, Stage::AwaitingAcceptance);
    eprintln!(
        "D2_ROUTE id={id} cached_before_revoke=blocked invalid_note=1 valid_replacement=4 sent={} independent={} continued={}",
        audit["sent"], fixed.sequence, passed.sequence
    );
    (right, fixed, passed)
}

fn update(s: &App, r: Receipt, id: u64, change: Change) -> Receipt {
    s.execute(
        ACCEPT,
        CommandId(id),
        Action::Update {
            task: r.task,
            expected_version: r.version,
            change,
        },
    )
    .unwrap()
}

fn combined(s: &App, parts: [&Part; 2]) -> (u64, [u8; 32]) {
    let state = s.inspect().unwrap();
    let digests = parts.map(|p| {
        let frozen = state.get(p.ticket.task).unwrap().history().last().unwrap();
        assert_eq!(frozen.digest, seal(s, p));
        assert_eq!(frozen.revision, p.revision);
        assert_eq!(
            frozen.reviews[0].decision.as_ref().unwrap().verdict,
            Verdict::Pass
        );
        frozen.digest
    });
    let sum = parts.iter().map(|p| p.units).sum::<u64>();
    (sum, seal(s, &(digests, sum, CAP)))
}

pub(super) fn exercise(db: &SqliteLedger, b: &App, left: Ticket, other: Ticket) -> [u8; 32] {
    let a = &Service::new(db);
    let left = Part {
        ticket: left,
        units: 6,
        revision: 1,
    };
    let (right, l, r) = revoke_and_review(db, &left);
    escalating(b, other);
    // S5b 的合成约束由受信宿主对冻结原件执行，Service 本身不解析候选。
    let (bad, conflict) = combined(a, [&left, &right]);
    assert!(bad > CAP);
    let returned = update(
        a,
        r,
        23,
        Change::RequestChanges {
            reason: format!("LIMIT-10 {bad}>{CAP} evidence={conflict:x?}"),
        },
    );
    assert_eq!(returned.stage, Stage::Returned);
    let stale = [(l.task, l.version), (r.task, r.version)];
    assert_eq!(
        a.integrate(ACCEPT, 1, &stale, conflict),
        Err(Error::Pending)
    );
    assert!(!a.progress(ADMIN).unwrap().complete);
    let revised = Part {
        ticket: claim(a, 6, 3, "right"),
        units: 4,
        revision: 2,
    };
    assert_eq!(revised.ticket.task, r.task);
    revised.submit(a, 30);
    let fresh = revised.review(a, 31, None);
    assert_eq!(fresh.stage, Stage::AwaitingAcceptance);
    let (good, review) = combined(a, [&left, &revised]);
    assert!(good <= CAP);
    assert_ne!(review, conflict);
    let signed = [
        update(a, l, 40, Change::Accept),
        update(a, fresh, 41, Change::Accept),
    ];
    assert!(signed.iter().all(|v| v.stage == Stage::Delivered));
    let basis = signed.map(|r| (r.task, r.version));
    a.advance(ADMIN, 7, &[]).unwrap();
    let report = seal(a, &(basis, review));
    assert_eq!(
        a.integrate(ACCEPT, 1, &stale, report),
        Err(Error::StaleVersion)
    );
    assert!(a.integrate(ACCEPT, 1, &basis, report).unwrap());
    assert!(!a.integrate(ACCEPT, 1, &basis, report).unwrap());
    assert_eq!(a.progress(ADMIN).unwrap().covered.len(), 2);
    eprintln!(
        "D2_INTEGRATION A conflict={bad}>{CAP} returned={} revised={} combined={good} signed={basis:?} proof={report:02x?}",
        returned.sequence, fresh.revision
    );
    report
}
