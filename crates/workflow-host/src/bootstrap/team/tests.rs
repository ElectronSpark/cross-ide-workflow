use super::*;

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
    let state = project(&Office::snapshot(&db).unwrap());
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
