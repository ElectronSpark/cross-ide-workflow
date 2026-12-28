//! Trusted offline harness. S4 collaboration records are stored in the same
//! fenced ledger. They never authorize S3 work or replace an independent review.
use super::*;
use serde::{Deserialize, Serialize};
use workflow_application::team::{decisions::Decisions, inbox::Inbox};

#[derive(Default, Serialize, Deserialize)]
struct Records {
    inbox: Inbox,
    decisions: Decisions,
}
fn change<T>(port: &impl Ledger, act: impl FnOnce(&mut Records) -> T) -> T {
    port.transact(|tx| {
        let old = tx.get("drill_team", "records")?;
        let mut data: Records = old
            .as_deref()
            .map(|b| serde_json::from_slice(b).unwrap())
            .unwrap_or_default();
        let result = act(&mut data);
        let bytes = serde_json::to_vec(&data).unwrap();
        if old.as_ref() != Some(&bytes) {
            tx.put("drill_team", "records", bytes)?;
        }
        Ok(result)
    })
    .unwrap()
}
pub fn race(port: &(impl Ledger + Sync), task: TaskId, first: Option<u64>) -> u64 {
    let id = change(port, |r| {
        for actor in [3, 4, 5, 6, 7, 8, 9, 10, 11] {
            let groups = if actor <= 4 { vec!["priority"] } else { vec![] };
            r.inbox
                .apply(
                    1,
                    &json!({"op":"inbox_role","role":actor,"active":true,"groups":groups}),
                    2,
                )
                .unwrap();
        }
        let msg = r
            .inbox
            .apply(
                1,
                &json!({"op":"inbox_send","mode":"race","groups":["priority"],
            "task":task.0,"summary":format!("goal={GOAL} P1"),"until":25}),
                2,
            )
            .unwrap();
        assert_eq!(msg["required"], 1);
        let id = msg["id"].as_u64().unwrap();
        for actor in [3, 4] {
            r.inbox
                .apply(actor, &json!({"op":"inbox_take","id":id}), 2)
                .unwrap();
        }
        id
    });
    // The first run races freely. In the second run, schedule the other
    // contender into the single-writer transaction first, never inject an outcome.
    let (done, second) = std::sync::mpsc::channel();
    let second = std::sync::Mutex::new(second);
    let barrier = std::sync::Barrier::new(2);
    let results = std::thread::scope(|scope| {
        [3, 4]
            .map(|actor| {
                scope.spawn({
                    let barrier = &barrier;
                    let (done, second) = (&done, &second);
                    move || {
                        barrier.wait();
                        if first.is_some_and(|n| n != actor) {
                            second
                                .lock()
                                .unwrap()
                                .recv_timeout(std::time::Duration::from_secs(10))
                                .unwrap();
                        }
                        let result = change(port, |r| {
                            r.inbox
                                .apply(actor, &json!({"op":"inbox_claim","id":id,"round":1}), 3)
                        });
                        if first == Some(actor) {
                            done.send(()).unwrap();
                        }
                        result
                    }
                })
            })
            .map(|handle| handle.join().unwrap())
    });
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    let winner = change(port, |r| {
        let m = &r.inbox.view(1, 3)["messages"][0];
        assert_eq!(m["task"], task.0);
        assert_eq!(m["reservations"].as_array().unwrap().len(), 1);
        let winner = m["winner"].as_u64().unwrap();
        assert!(
            r.inbox
                .clone()
                .apply(winner, &json!({"op":"inbox_start","id":id,"round":1}), 25)
                .is_err()
        );
        winner
    });
    if let Some(first) = first {
        assert_eq!(winner, first);
    }
    assert!(results[(winner - 3) as usize].is_ok());
    println!(
        "02 race task={} inbox={id} winner={winner} deadline=25 results={results:?}",
        task.0
    );
    winner
}
pub fn start(port: &impl Ledger, winner: u64, lease: res::Ticket) {
    change(port, |r| {
        let m = &r.inbox.view(1, 4)["messages"][0];
        assert_eq!(m["task"], lease.job);
        assert_eq!(m["winner"], winner);
        let id = &m["id"];
        r.inbox
            .apply(
                1,
                &json!({"op":"inbox_allocate","id":id,"round":1,"success":true,
            "evidence":format!("job={} fence={}",lease.job,lease.fence)}),
                4,
            )
            .unwrap();
        let start = json!({"op":"inbox_start","id":id,"round":1});
        assert!(r.inbox.clone().apply(winner, &start, 25).is_err());
        assert!(r.inbox.apply(7 - winner, &start, 4).is_err());
        assert_eq!(
            r.inbox.apply(winner, &start, 4).unwrap()["phase"],
            "started"
        );
    });
}
fn decide(port: &impl Ledger, actor: u64, now: u64, rev: u64, mut body: Value) -> Value {
    change(port, |r| {
        if body["op"] != "decision_open" {
            body["id"] = r.decisions.view(1, now)["decisions"][0]["id"].clone();
            body["revision"] = json!(rev);
        }
        r.decisions
            .apply_with_roster(actor, &body, now, Some(&r.inbox))
            .unwrap()
    })
}
pub fn view(port: &impl Ledger, now: u64) -> Value {
    change(port, |r| r.decisions.view(1, now)["decisions"][0].clone())
}

pub fn consult(port: &impl Ledger, pair: [ReviewBinding; 2]) {
    let [b, o] = pair;
    assert_eq!(
        (b.task, b.revision, b.digest),
        (o.task, o.revision, o.digest)
    );
    let rev = b.revision;
    let candidate = hex(b.digest);
    let blind = b.reviewer.0;
    let operator = o.reviewer.0;
    let open = if rev == 1 {
        json!({"op":"decision_open","question":format!("goal={GOAL} task={}",b.task.0),
            "candidate":candidate,"voters":[9,10,11],"required":[9],"threshold":2,
            "options":["keep","replace"],"blind":blind,"operator":operator,
            "consult_until":12,"deadline":30,"depth":2,"budget":4})
    } else {
        json!({"op":"decision_revise","candidate":candidate,"blind":blind,"operator":operator})
    };
    let now = 4 + rev;
    assert_eq!(decide(port, 1, now, 1, open)["revision"], rev);
    let packet = |actor| {
        change(port, |r| {
            r.decisions.view(actor, now)["decisions"][0].clone()
        })
    };
    for actor in [blind, operator] {
        assert!(packet(actor).get("candidate").is_none());
        decide(
            port,
            actor,
            now,
            rev,
            json!({"op":"decision_check","clean":true}),
        );
    }
    for actor in [blind, operator] {
        assert_eq!(packet(actor)["candidate"], candidate);
        assert!(packet(actor).get("votes").is_none());
    }
    assert!(packet(9).get("candidate").is_none());
    let vote = |id| json!({"op":"decision_vote","choice":"keep","evidence":format!("{candidate} source {id}")});
    for _ in 0..2 {
        decide(port, 9, now, rev, vote(9));
    }
    assert_eq!(view(port, now)["votes"].as_object().unwrap().len(), 1);
    // The third consultant remains offline. Two independent sources are required.
    decide(port, 10, now, rev, vote(10));
    let snapshot = view(port, now);
    assert_eq!(snapshot["votes"].as_object().unwrap().len(), 2);
    assert!(packet(blind).get("votes").is_none());
    assert_eq!(snapshot["advice"], "pending");
    assert!(snapshot["votes"].get("11").is_none());
    let branch = decide(
        port,
        1,
        now,
        rev,
        json!({"op":"decision_delegate","parent":0,"to":9,
        "options":["keep"],"budget":1,"deadline":24}),
    )["branch"]
        .clone();
    for _ in 0..2 {
        decide(
            port,
            9,
            now,
            rev,
            json!({"op":"decision_escalate","branch":branch,"evidence":"offline scope"}),
        );
    }
    let issues = view(port, now)["issues"].clone();
    assert_eq!(issues.as_array().unwrap().len(), 1);
    decide(
        port,
        1,
        now,
        rev,
        json!({"op":"decision_answer","issue":issues[0]["id"],
        "choice":"keep","evidence":"simulated owner confirms scope"}),
    );
    assert_eq!(
        decide(
            port,
            9,
            now,
            rev,
            json!({"op":"decision_reply","branch":branch,
        "choice":"keep","evidence":"same scope"})
        )["applied"],
        true
    );
    println!(
        "03 revision={rev} candidate={candidate} offline=11 votes=2 escalation={branch} user_answer=keep"
    );
}
pub fn review(port: &impl Ledger, action: &Action, now: u64) {
    let Action::Respond {
        binding,
        evidence,
        verdict,
    } = action
    else {
        panic!()
    };
    let rev = binding.revision;
    assert_eq!(view(port, now)["candidate"], hex(binding.digest));
    let result = match verdict {
        Verdict::Pass => "pass",
        Verdict::Return(_) => "return",
    };
    decide(
        port,
        binding.reviewer.0,
        now,
        rev,
        json!({"op":"decision_review","result":result,"evidence":hex(evidence.digest)}),
    );
}
pub fn accept(port: &impl Ledger) {
    let d = view(port, 15);
    assert_eq!(d["history"][0]["revision"], 1);
    assert_eq!(d["gate"], "passed");
    assert_eq!(
        decide(port, 1, 15, 2, json!({"op":"decision_accept"}))["gate"],
        "accepted"
    );
}
