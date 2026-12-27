use super::*;
use crate::bootstrap::Job;

fn jobs() -> Office {
    let mut s = Office::default();
    for id in 1..=3 {
        s.items.push(Job {
            id,
            group: id,
            phase: "work".into(),
            state: "queued".into(),
            ..Job::default()
        });
    }
    s
}

fn snapshot() -> Value {
    json!({"scheduler":{"state":"approval","item":1},
        "team":{"resource_center":{"queue":[]},"command_center":{
            "audit":{"ok":true,"operations":[]},
            "requests":[
                {"id":1,"job":1,"group":1,"key":"exact","active":true,"approval":"activate"},
                {"id":2,"job":1,"group":1,"key":"old","active":false}],
            "answers":[
                {"id":1,"request":1,"key":"exact","group":1,"choice":"approve"},
                {"id":2,"request":1,"key":"exact","group":1,"choice":"explain"}],
            "next":{
                "1":{"kind":"activate","request":1},
                "2":{"kind":"waiting","queue_barrier":1},
                "3":{"kind":"resource","reason":"pool unavailable"}},
            "notices":[
                {"id":1,"kind":"request","source":1,"job":1,"event":"request:1:","read":false},
                {"id":2,"kind":"request","source":2,"job":1,"event":"request:2:","read":false},
                {"id":3,"kind":"answer","source":1,"group":1,"event":"answer:1:","read":false},
                {"id":4,"kind":"answer","source":2,"group":1,"event":"answer:2:","read":false}],
            "unread":4
        }}
    })
}

#[test]
fn latest_keeps_exact_reasons_and_unidentified_history() {
    let input = [
        (3, 1, "Pool".into()),
        (9, 1, "Pool".into()),
        (5, 1, "pool".into()),
        (9, 1, "Pool".into()),
        (8, 2, "Pool".into()),
        (9, 0, "Pool".into()),
        (7, 0, "Pool".into()),
        (6, 2, " ".into()),
        (4, 2, " ".into()),
    ];
    assert_eq!(
        super::super::latest_notices(&input),
        vec![1, 5, 4, 6, 7, 2, 8]
    );
}

#[test]
fn latest_answer_replaces_request_but_read_does_not_resolve_work() {
    let s = jobs();
    let mut status = snapshot();
    project_notices(&s, &mut status);
    let center = &mut status["team"]["command_center"];
    let summary = &center["notice_summary"];
    assert_eq!(
        summary["counts"],
        json!({"todo":1,"blocked":1,"escalated":0,
        "info":1,"history":2,"recovered":0})
    );
    assert_eq!(summary["open"][0]["waiting"], json!([2]));
    assert_eq!(summary["open"][0]["notice"], 3);
    assert_eq!(center["notices"][2]["job"], 1);
    assert_eq!(center["notices"][2]["lane"], "todo");
    assert_eq!(center["notices"][3]["lane"], "info");
    let open = summary["open"].clone();
    for notice in center["notices"].as_array_mut().unwrap() {
        notice["read"] = json!(true);
    }
    center["unread"] = json!(0);
    project_notices(&s, &mut status);
    let c = &status["team"]["command_center"];
    assert_eq!(c["notice_summary"]["open"], open);
    assert_eq!(c["notice_summary"]["counts"]["history"], 3);
    assert_eq!(c["unread"], 0);
}

#[test]
fn expired_answer_is_history_and_current_request_is_still_actionable() {
    let mut status = snapshot();
    let center = &mut status["team"]["command_center"];
    center["requests"][0]["approval"] = json!("approval");
    center["next"]["1"]["kind"] = json!("approval");
    // A still older defer answer must not take the place of the expired approval either.
    center["answers"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":3,"request":1,"key":"exact","group":1,"choice":"defer"}));
    center["notices"][1] = json!({"id":2,"kind":"answer","source":3,"group":1,"read":false});
    project_notices(&jobs(), &mut status);
    let center = &status["team"]["command_center"];
    assert_eq!(center["notice_summary"]["open"][0]["notice"], 1);
    assert_eq!(center["notices"][0]["lane"], "todo");
    assert_eq!(center["notices"][1]["lane"], "history");
    assert_eq!(center["notices"][2]["lane"], "history");
    assert_eq!(center["unread"], 4);
}

#[test]
fn escalation_distinguishes_the_watch_window_and_nonfatal_resource_waits() {
    let mut s = jobs();
    let mut status = snapshot();
    let job = &mut s.items[0];
    job.state = "uncertain".into();
    job.run = 8;
    status["team"]["command_center"]["next"]["1"] = json!({"kind":"uncertain"});
    status["scheduler"] =
        json!({"item":1,"run":8,"state":"uncertain","watch_until":200,"alarm":true});
    assert_eq!(work(&status, &s)[0]["level"], "watch");
    status["scheduler"]["watch_until"] = Value::Null;
    assert_eq!(work(&status, &s)[0]["level"], "escalated");
    s.items[0].state = "running".into();
    status["team"]["command_center"]["next"]["1"] = json!({"kind":"running"});
    status["scheduler"]["state"] = json!("running");
    assert_eq!(work(&status, &s)[0]["level"], "escalated");
    status["scheduler"] = json!({"item":3,"state":"resource","alarm":true});
    assert!(work(&status, &s).iter().all(|r| r["level"] != "escalated"));
}

#[test]
fn automatic_recovery_requires_one_valid_late_original() {
    let mut ops = Vec::new();
    let initial =
        json!({"id":1,"job":3,"group":3,"attempt":1,"phase":"review","run":8,"event":"uncertain"});
    let mut late = initial.clone();
    late["id"] = json!(2);
    late["event"] = json!("receipt");
    late["facts"] = json!({"source":"late","valid":true});
    for wrong in ["attempt", "group", "phase", "job", "run"] {
        let mut altered = late.clone();
        altered[wrong] = json!(99);
        assert!(recoveries(&json!({"audit":{"operations":[initial,altered]}})).is_empty());
    }
    for replacement in ["quarantined", "sealed", "replacement", "receipt"] {
        let mut mark = initial.clone();
        mark["event"] = json!(replacement);
        mark["facts"] = json!({"source":"manual","valid":true});
        assert!(recoveries(&json!({"audit":{"operations":[initial,mark,late]}})).is_empty());
    }
    ops.extend([initial, late.clone(), late]);
    let c = json!({"audit":{"operations":ops}});
    assert_eq!(
        recoveries(&c),
        vec![json!({"job":3,"group":3,"run":8,"operation":2})]
    );
}

#[test]
fn priority_permission_and_scope_conflicts_use_current_evidence() {
    let s = jobs();
    let mut status = snapshot();
    status["team"]["resource_center"]["queue"] = json!([
        {"job":1,"priority_blocked":true,"rank_reason":"expired"}
    ]);
    let hint = &mut status["team"]["command_center"]["next"]["3"];
    hint["resource_actions"] = json!([{"job":3,"kind":"permission","key":"proof"}]);
    let open = work(&status, &s);
    assert_eq!(open[0]["reason"], "expired");
    assert_eq!(open[1]["lane"], "todo");
    assert_eq!(open[1]["permissions"], json!(["proof"]));
    status["team"]["command_center"]["next"]["3"]["scope_conflict"] = json!({"barrier":2});
    assert_eq!(work(&status, &s)[1]["lane"], "blocked");
    status["team"]["command_center"]["audit"]["ok"] = json!(false);
    assert_eq!(work(&status, &s).len(), 1);
    assert_eq!(work(&status, &s)[0]["level"], "escalated");
}
