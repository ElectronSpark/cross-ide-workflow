//! Synthetic desktop state interrupts a real, offline Playwright context. The caller replays
//! the frozen page between checkpoints. Quotas and ticks are fixtures, not release limits.
use super::{Matrix, browser, digest, hash};
use serde_json::Value;
use std::time::Instant;
use workflow_application::{
    maintenance::{
        Action, Authority, Desktop, Grant, Mode, Notice, Observation, Origin, Queue as Checks,
        Scope,
    },
    resources::{
        Arbiter, Budget, Checkpoint, Cost, Demand, Gate, Limit, Mode as Pool, Phase, Priority,
        Request, Ticket,
    },
};

const POOL: &str = "desktop";
const STEP: Cost = Cost {
    calls: 1,
    tokens: 0,
    fee: 0,
};

fn shared() -> Arbiter {
    let mut a = Arbiter::default();
    a.pool(POOL, &[], 1, Pool::Controlled).unwrap();
    a.attest(POOL, 20).unwrap();
    for (budget, calls) in [
        (Budget::Account, 6),
        (Budget::Project(1), 6),
        (Budget::Line(1, 1), 3),
        (Budget::Line(1, 2), 3),
        (Budget::Job(1), 1),
        (Budget::Job(2), 1),
        (Budget::Job(3), 1),
        (Budget::Job(100), 2),
        (Budget::Job(101), 1),
    ] {
        a.limit(
            budget,
            Limit {
                concurrent: 1,
                total: Cost { calls, ..STEP },
            },
        )
        .unwrap();
    }
    a
}

fn claim(a: &mut Arbiter, job: u64) -> Ticket {
    let t = a.reserve().unwrap().expect("no desktop");
    assert_eq!(t.job, job);
    assert!(!a.writable(t));
    assert_eq!(a.confirm(t, POOL, true).unwrap(), Phase::Running);
    a.gate(t, Gate::Safe).unwrap();
    assert!(a.writable(t));
    assert!(a.reserve_call(t, t.fence, STEP).unwrap());
    assert!(!a.reserve_call(t, t.fence, STEP).unwrap());
    t
}

fn complete(a: &mut Arbiter, t: Ticket) {
    assert!(a.settle(t, t.fence, STEP).unwrap());
    a.finish(t, true).unwrap();
    assert_eq!(a.released(t, POOL).unwrap(), Phase::Done);
    assert!(!a.writable(t));
}

fn business(a: &mut Arbiter, id: u64) -> Instant {
    let start = Instant::now();
    a.submit(
        Request::new(id, 1, Priority::P1, vec![Demand::exclusive(POOL)]),
        None,
    )
    .unwrap();
    start
}

fn run_business(a: &mut Arbiter, id: u64, since: Instant, stage: &str) -> u128 {
    let t = claim(a, id);
    let wait = since.elapsed();
    complete(a, t);
    println!(
        "#100 {stage} P1={} fence={} wait_ns={} elapsed_ns={} budget={:?}",
        id,
        t.fence,
        wait.as_nanos(),
        since.elapsed().as_nanos(),
        a.balance(Budget::Account).unwrap()
    );
    wait.as_nanos()
}

fn eligible(g: Grant, now: u64) -> Authority {
    let auth = Authority::new(vec![g]);
    assert!(auth.allows(g.scope, g.rule, now, Action::Reproduce));
    for denied in [Action::Patch, Action::Publish] {
        assert!(!auth.allows(g.scope, g.rule, now, denied));
    }
    assert!(!auth.allows(g.scope, g.rule, g.expires, Action::Reproduce));
    auth
}

fn trigger(g: Grant) -> (Checks, u64) {
    let mut checks = Checks::default();
    let save = Notice {
        sequence: 1,
        rule: g.rule,
        scope: g.scope,
        cause: None,
        origin: Origin::Save,
    };
    assert!(checks.consume(&Authority::default(), save, 0).is_err());
    let observe = Authority::new(vec![Grant {
        requested: Mode::Observe,
        ..g
    }]);
    assert!(!observe.allows(g.scope, g.rule, 1, Action::Reproduce));
    for sequence in 1..=3 {
        let notice = Notice { sequence, ..save };
        assert!(!checks.consume(&observe, notice, sequence).unwrap());
        let before = serde_json::to_vec(&checks).unwrap();
        assert!(!checks.consume(&observe, notice, sequence).unwrap());
        assert_eq!(serde_json::to_vec(&checks).unwrap(), before);
        assert!(checks.take(&observe, sequence).unwrap().is_none());
    }
    // Observation stores source events but never creates a runnable check.
    let auth = eligible(g, 4);
    assert!(checks.take(&auth, 4).unwrap().is_none());
    let mut queued = 0;
    for sequence in 4..=6 {
        let notice = Notice { sequence, ..save };
        queued += u32::from(checks.consume(&auth, notice, sequence).unwrap());
        assert!(!checks.consume(&auth, notice, sequence).unwrap());
    }
    assert_eq!(queued, 1);
    assert!(checks.take(&observe, 8).is_err());
    assert_eq!(checks.take(&auth, 7).unwrap(), None);
    let run = checks.take(&auth, 8).unwrap().unwrap();
    assert_eq!(run, 4);
    assert_eq!(checks.take(&auth, 8).unwrap(), None);
    println!(
        "#100 same-scope observe saves=3 runnable=0; diagnostic saves=3 queued={queued} run={run}"
    );
    (checks, run)
}

fn window(id: u64) -> Observation {
    Observation {
        foreground: Some(id),
        idle: true,
        unlocked: true,
        isolated: true,
        authorized: true,
    }
}

fn interrupt(
    a: &mut Arbiter,
    d: &mut Desktop,
    grant: Grant,
    run: u64,
) -> (Ticket, u128, usize, Value) {
    let ok = window(run);
    d.register(a, 100, run).unwrap();
    let first = claim(a, 100);
    assert!(d.recheck(a, first, ok) && d.permit_step(a, first, ok));
    let binding = digest(serde_json::to_vec(&(grant, run, first)).unwrap());
    let ((start, blocked), stopped) = browser::stop_after_first(&binding, || {
        let start = business(a, 2);
        let blocked = [Observation { idle: false, ..ok }, ok]
            .into_iter()
            .filter(|input| !d.permit_step(a, first, *input))
            .count();
        assert_eq!(blocked, 2);
        assert!(a.request_yield(2).is_err());
        (start, blocked)
    });
    assert!(a.settle(first, first.fence, STEP).unwrap());
    a.gate(first, Gate::PendingEffect).unwrap();
    assert!(a.request_yield(2).is_err());
    a.gate(first, Gate::Safe).unwrap();
    let yields = a.request_yield(2).unwrap();
    assert_eq!(yields, [first]);
    let point = Checkpoint {
        ticket: first,
        digest: hash((grant, run, first, &stopped, STEP)),
        next: "reset and replay".into(),
    };
    a.answer_yield(first, 2, Some(point.clone())).unwrap();
    assert_eq!(a.checkpoint(100), Some(&point));
    assert!(a.reserve().unwrap().is_none() && a.resume(&point).is_err());
    assert_eq!(a.released(first, POOL).unwrap(), Phase::Parked);
    println!(
        "#100 blocked_steps={blocked} yield_ns={}",
        start.elapsed().as_nanos()
    );
    let wait = run_business(a, 2, start, "yield");
    assert!(
        a.resume(&Checkpoint {
            digest: hash("wrong input"),
            ..point.clone()
        })
        .is_err()
    );
    a.resume(&point).unwrap();
    let resumed = claim(a, 100);
    assert!(resumed.fence > first.fence && resumed.attempt > first.attempt);
    assert!(!d.recheck(a, first, ok));
    assert!(!d.permit_step(a, resumed, ok));
    assert!(!d.recheck(a, resumed, window(run + 1)));
    assert!(d.recheck(a, resumed, ok) && d.permit_step(a, resumed, ok));
    println!(
        "#100 checkpoint={} fences={}->{} desktop rechecked",
        serde_json::to_string(&point.digest).unwrap(),
        first.fence,
        resumed.fence
    );
    (resumed, wait, yields.len(), stopped)
}

pub struct Queue {
    a: Arbiter,
    desktop: Desktop,
    checks: Checks,
    grant: Grant,
    run: u64,
    active: Ticket,
    began: Instant,
    waits: [u128; 2],
    yields: usize,
    stopped: Value,
    replay: Option<(u64, [u8; 32])>,
}

pub fn start(original_digest: &str) -> Queue {
    assert_eq!(original_digest, digest(browser::page("injected")));
    let began = Instant::now();
    let mut a = shared();
    let grant = Grant {
        scope: Scope {
            project: 1,
            object: 100,
            baseline: 1,
            environment: hash(("isolated", original_digest)),
            plan: hash(("feedback-topic-vote-note", original_digest)),
        },
        requested: Mode::Diagnose,
        rule: 1,
        expires: 20,
        read: true,
        isolated: true,
        patch: false,
        merge: None,
    };
    assert_eq!(
        Authority::default()
            .evaluate(grant.scope, grant.rule, 0)
            .effective,
        Mode::Off
    );
    let baseline = business(&mut a, 1);
    let off = run_business(&mut a, 1, baseline, "off");
    let (checks, run) = trigger(grant);
    a.advance(8).unwrap();
    let mut desktop = Desktop::default();
    let (active, on, yields, stopped) = interrupt(&mut a, &mut desktop, grant, run);
    Queue {
        a,
        desktop,
        checks,
        grant,
        run,
        active,
        began,
        waits: [off, on],
        yields,
        stopped,
        replay: None,
    }
}

impl Queue {
    fn proof(&self, m: &Matrix, commit: &str, mode: &str) -> [u8; 32] {
        assert!(self.a.writable(self.active));
        assert_eq!(self.stopped["environment_digest"], m.environment);
        assert_eq!(self.stopped["test_plan_digest"], m.plan);
        assert_eq!(self.stopped["input_digest"], m.input);
        let receipt = m.last_receipt(commit, mode);
        let proof = hash((self.grant, self.run, self.active, &self.stopped, receipt));
        println!(
            "#100 run={} fence={} commit={commit} mode={mode} proof={proof:02x?}",
            self.run, self.active.fence
        );
        proof
    }
    pub fn resumed(&mut self, m: &Matrix, commit: &str) {
        let replay = self.proof(m, commit, "injected");
        self.checks.record(self.run, replay).unwrap();
        self.replay = Some((self.run, replay));
        complete(&mut self.a, self.active);
        let start = business(&mut self.a, 3);
        let rollback = run_business(&mut self.a, 3, start, "rollback");
        let [off, on] = self.waits;
        println!(
            "#100 synthetic P1 wait_ns off=[{off}] on=[{on}] after_rollback=[{rollback}] yields={} samples_per_case=1 threshold=unset",
            self.yields
        );
        assert_eq!(
            self.a.balance(Budget::Line(1, 1)).unwrap().remaining.calls,
            0
        );
        assert_eq!(
            self.a.balance(Budget::Line(1, 2)).unwrap().remaining.calls,
            1
        );
        // A fresh baseline makes plain saves eligible, so dedup of the original
        // baseline cannot mask an accidental trigger from a report or screenshot.
        let next = Grant {
            scope: Scope {
                baseline: 2,
                ..self.grant.scope
            },
            ..self.grant
        };
        let auth = eligible(next, 9);
        let mut save = Notice {
            sequence: 7,
            origin: Origin::Save,
            cause: None,
            scope: next.scope,
            rule: next.rule,
        };
        for origin in [Origin::Report, Origin::Screenshot, Origin::Fix] {
            let artifact = Notice {
                origin,
                cause: Some(self.run),
                ..save
            };
            assert!(!self.checks.consume(&auth, artifact, 9).unwrap());
            save.sequence += 1;
            let derived = Notice {
                cause: Some(artifact.sequence),
                ..save
            };
            assert!(!self.checks.consume(&auth, derived, 9).unwrap());
            save.sequence += 1;
        }
        assert!(self.checks.take(&auth, 11).is_err());
        assert_eq!(
            self.checks.take(&eligible(self.grant, 11), 11).unwrap(),
            None
        );
        assert_eq!(self.checks.current_result(), Some(replay));
        assert!(self.checks.consume(&auth, save, 11).unwrap());
        let next_run = self.checks.take(&auth, 13).unwrap().unwrap();
        assert_eq!(next_run, save.sequence);
        self.a.advance(13).unwrap();
        self.desktop.register(&mut self.a, 101, next_run).unwrap();
        self.active = claim(&mut self.a, 101);
        let ok = window(next_run);
        assert!(self.desktop.recheck(&self.a, self.active, ok));
        assert!(self.desktop.permit_step(&self.a, self.active, ok));
        println!(
            "#100 rollback run={} red={} next={} elapsed_ms={}",
            self.run,
            m.red,
            next_run,
            self.began.elapsed().as_millis()
        );
        self.grant = next;
        self.run = next_run;
    }

    pub fn observed(&mut self, m: &Matrix, commit: &str) {
        let (prior_run, replay) = self.replay.unwrap();
        let report = self.proof(m, commit, "second");
        self.checks.record(self.run, report).unwrap();
        assert!(self.checks.record(self.run, replay).is_err());
        self.checks.record(prior_run, replay).unwrap();
        assert_eq!(self.checks.current_result(), Some(report));
        assert_eq!(
            self.checks.take(&eligible(self.grant, 14), 14).unwrap(),
            None
        );
        complete(&mut self.a, self.active);
        let budget = self.a.balance(Budget::Account).unwrap();
        assert_eq!(
            (budget.spent.calls, budget.active, budget.remaining.calls),
            (6, 0, 0)
        );
        assert!(self.a.reserve().unwrap().is_none());
        println!(
            "#100 observed run={} green={} fence={} budget={budget:?} elapsed_ms={}",
            self.run,
            m.green,
            self.active.fence,
            self.began.elapsed().as_millis()
        );
    }
}
