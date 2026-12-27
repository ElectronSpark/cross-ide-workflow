use super::*;

#[test]
fn scoped_brief_binds_once_only_on_release() {
    let mut s = Office::default();
    s.items.push(Job {
        id: 1,
        group: 1,
        state: "queued".into(),
        ..Job::default()
    });
    s.items.push(Job {
        id: 2,
        group: 2,
        state: "queued".into(),
        ..Job::default()
    });
    s.items[1].plan.held = true;
    let mut b = json!({"op":"move","id":2,"version":1,"column":"todo","brief":"检查回退"});
    assert!(board(&mut s, &b).is_err());
    s.test_order(vec![2, 1]);
    board(&mut s, &b).unwrap();
    assert_eq!(s.items[1].plan.brief, "检查回退");
    assert!(!s.items[1].plan.held);
    board(
        &mut s,
        &json!({"op":"move","id":2,"version":2,"column":"hold"}),
    )
    .unwrap();
    b["version"] = json!(3);
    assert!(board(&mut s, &b).is_err());
    assert!(s.items[1].plan.held);
}

fn project_db() -> (tempfile::TempDir, Config, SqliteLedger) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("project");
    let home = tmp.path().join("office");
    fs::create_dir(&root).unwrap();
    init(
        &home,
        "pilot",
        root.to_str().unwrap(),
        &"b".repeat(40),
        13999,
        std::env::current_exe().unwrap().to_str().unwrap(),
    )
    .unwrap();
    let cfg = Config::load(&home).unwrap();
    let db = open(&home).unwrap();
    for (num, op) in [(1, "pause"), (2, "new")] {
        let cmd = json!({"op":op,"request":format!("{num:036}"),"title":"验收","detail":"- 甲\n- 甲\n- 乙"});
        engine::command(&home, &cfg, &db, &serde_json::to_vec(&cmd).unwrap()).unwrap();
    }
    (tmp, cfg, db)
}
fn send(db: &SqliteLedger, actor: u64, area: &str, i: u64, v: u64, body: &Value) -> R<Value> {
    command(
        db,
        actor,
        &serde_json::to_vec(
            &json!({"area":area,"request":format!("{i:036}"),"expected":v,"body":body}),
        )
        .unwrap(),
    )
}

#[test]
fn a2_single_winner_and_old_request_cannot_move_again() {
    let (_t, _c, db) = project_db();
    let v = Office::snapshot(&db).unwrap().revision;
    let a = json!({"op":"move","id":1,"version":1,"column":"hold"});
    let b = json!({"op":"cancel","id":1,"version":1});
    let (x, y) = std::thread::scope(|w| {
        let one = w.spawn(|| send(&db, 1, "board", 4, v, &a));
        let two = w.spawn(|| send(&db, 1, "board", 5, v, &b));
        (one.join().unwrap(), two.join().unwrap())
    });
    assert_ne!(x.is_ok(), y.is_ok());
    let before = Office::snapshot(&db).unwrap();
    for (i, cmd, won) in [(4, &a, x.is_ok()), (5, &b, y.is_ok())] {
        assert_eq!(send(&db, 1, "board", i, v, cmd).is_ok(), won);
    }
    assert!(
        send(
            &db,
            1,
            "board",
            6,
            before.revision,
            &json!({"op":"move","id":1,"version":2,"column":"done"})
        )
        .is_err()
    );
    assert_eq!(before, Office::snapshot(&db).unwrap());
}
#[test]
fn d1_cancel_carry_and_correction_preserve_history() {
    let (t, c, db) = project_db();
    let home = t.path().join("office");
    let s = Office::snapshot(&db).unwrap();
    assert_eq!(s.items.len(), 2);
    let v = s.revision;
    for (i, cmd) in [
        json!({"op":"carry","id":1,"version":1,"iteration":2}),
        json!({"op":"cancel","id":1,"version":2}),
        json!({"op":"link","from":1,"to":2,"kind":"regression","reason":"出现相同断言"}),
        json!({"op":"correct","link":1,"reason":"成因不同"}),
    ]
    .iter()
    .enumerate()
    {
        send(&db, 1, "board", 10 + i as u64, v + i as u64, cmd).unwrap();
    }
    assert!(send(&db, 1, "board", 14, v + 4, &json!({"op":"close","group":1})).is_err());
    drop(db);
    let db = open(&home).unwrap();
    let state = db.transact(|tx| board_view(tx, &Office::get(tx)?)).unwrap();
    assert_eq!(state["goals"][0]["missing"], json!([1, 2]));
    assert_eq!(state["links"][0]["reason"], "出现相同断言");
    assert_eq!(state["links"][0]["correction"], "成因不同");
    engine::command(
        &home,
        &c,
        &db,
        &serde_json::to_vec(&json!({"request":"a".repeat(36),"op":"resume"})).unwrap(),
    )
    .unwrap();
    engine::pump(&home, &c, &db).unwrap();
    assert_eq!(Office::snapshot(&db).unwrap().serial, 0);
}
#[test]
fn seat_rotation_revokes_old_access_and_hides_board() {
    let (_tmp, _, db) = project_db();
    let mut seats = Seats::default();
    let issue = br#"{"op":"issue","actor":2}"#;
    let k = seats.issue(issue).unwrap();
    let digest = Some(format!(
        "{:x}",
        Sha256::digest(k["seat"].as_str().unwrap().as_bytes())
    ));
    assert_eq!(seats.identity(&digest), Some(2));
    let view = command(&db, 2, br#"{"area":"view"}"#).unwrap();
    assert!(view.get("board").is_none());
    assert!(
        send(
            &db,
            2,
            "board",
            1,
            view["version"].as_u64().unwrap(),
            &json!({"op":"cancel","id":1,"version":1})
        )
        .is_err()
    );
    seats.issue(issue).unwrap();
    assert_eq!(seats.identity(&digest), None);
}

#[test]
fn roster_loss_returns_unsigned_decisions_and_keeps_signed_originals() {
    let (_tmp, _, db) = project_db();
    let mut serial = 100;
    let mut act = |actor, body: Value| {
        serial += 1;
        let area = if body["op"] == "inbox_role" {
            "inbox"
        } else {
            "decisions"
        };
        send(
            &db,
            actor,
            area,
            serial,
            Office::snapshot(&db).unwrap().revision,
            &body,
        )
    };
    let role = |role: u64, active: bool| json!({"op":"inbox_role","role":role,"active":active});
    for actor in 2..=6 {
        act(1, role(actor, true)).unwrap();
    }
    let plan = json!({"op":"decision_open","question":"咨询","candidate":"原稿","options":["甲"],
        "voters":[2],"required":[2],"threshold":1,"blind":3,"operator":4,
        "deadline":now()+600,"budget":1,"depth":1});
    let accept = |id: u64| json!({"op":"decision_accept","id":id,"revision":1});
    for id in [1, 2] {
        act(1, plan.clone()).unwrap();
        act(
            2,
            json!({"op":"decision_vote","id":id,"revision":1,"choice":"甲","evidence":"原件"}),
        )
        .unwrap();
        for actor in [3, 4] {
            act(
                actor,
                json!({"op":"decision_check","id":id,"revision":1,"clean":true}),
            )
            .unwrap();
            act(actor, json!({"op":"decision_review","id":id,"revision":1,"result":"pass","evidence":format!("复核{actor}")})).unwrap();
        }
    }
    act(1, accept(1)).unwrap();
    let rows = || command(&db, 1, br#"{"area":"view"}"#).unwrap()["decisions"]["decisions"].clone();
    let original = rows();
    assert_eq!(original[1]["gate"], "passed");
    let floor = || {
        db.transact(|tx| tx.get("office", "resource_schema"))
            .unwrap()
    };
    assert_ne!(floor().as_deref(), Some(ROSTER_FLOOR));
    act(1, role(3, false)).unwrap();
    assert_eq!(floor().as_deref(), Some(ROSTER_FLOOR));
    assert!(act(1, plan).is_err());
    assert!(act(1, accept(2)).is_err());
    assert_eq!(
        command(&db, 3, br#"{"area":"view"}"#).unwrap()["decisions"]["decisions"],
        json!([])
    );
    act(1, role(3, true)).unwrap();
    assert!(act(1, accept(2)).is_err());
    let lost = rows();
    assert_eq!(lost[0], original[0]);
    assert_eq!(lost[1]["gate"], "returned");
    assert_eq!(lost[1]["lost_roles"], json!([3]));
    assert_eq!(lost[1]["reviews"], original[1]["reviews"]);
    act(1, json!({"op":"decision_revise","id":2,"revision":1,"candidate":"新稿","blind":5,"operator":6})).unwrap();
    let revised = rows();
    assert_eq!(revised[1]["gate"], "pending");
    assert_eq!(revised[1]["votes"], json!({}));
    assert_eq!(revised[1]["history"][0]["votes"], original[1]["votes"]);
    assert_eq!(floor().as_deref(), Some(ROSTER_FLOOR));
}
