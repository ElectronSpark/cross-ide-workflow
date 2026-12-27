use super::*;

// The live host uses a single seat. Inject a two-holder snapshot here,
// keeping the ordinary admission and queue machinery untouched.
fn pair() -> (Office, Value) {
    let mut office = Office {
        items: (1..=2)
            .map(|id| Job {
                id,
                group: id,
                phase: "work".into(),
                state: "queued".into(),
                ..Job::default()
            })
            .collect(),
        ..Office::default()
    };
    let grant = json!({"op":"codex_budget","version":0,"groups":[1,2],"limit":4,"until":now()+600,"evidence":"isolated"});
    office.native.apply(&grant, "e", now(), &[1, 2]).unwrap();
    let mut center =
        json!({"pools":[],"queue":[],"leases":[],"grants":[],"dependencies":{"current":[]}});
    for (job, pool) in [(1, "first"), (2, "second")] {
        let holder = 3 - job;
        center["queue"]
            .as_array_mut()
            .unwrap()
            .push(json!({"job":job,"after":[],"reason":"容量不足"}));
        center["pools"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":pool,"capacity":3,"free":1,"available":true,"generation":1}));
        center["leases"].as_array_mut().unwrap().push(
            json!({"job":holder,"pool":pool,"run":holder,"state":"held","units":2,"generation":1}),
        );
        center["grants"].as_array_mut().unwrap().push(json!({"valid":true,"remaining":2,
            "scope":{"jobs":[job],"pool":pool,"phases":["work"],"actions":["use"],"generation":1}}));
        center["dependencies"]["current"].as_array_mut().unwrap().push(json!({"job":job,"phase":"work","mode":"forecast",
            "parts":[{"kind":"any","required":1,"picked":0,"candidates":[{"pool":pool,"status":"busy","units":2,"action":"use","generation":1}]}]}));
    }
    (office, center)
}

fn view(s: &Office, center: &Value) -> Value {
    build(
        &[json!({"id":1})],
        "job",
        Some(&json!(1)),
        s,
        center,
        &json!({}),
        "e",
    )
    .unwrap()
}

#[test]
fn closure_requires_no_free_alternative_no_missing_grant_and_no_external_progress() {
    let (mut s, center) = pair();
    assert_eq!(view(&s, &center)["closed"], json!([1, 2]));
    let mut shared = center.clone();
    shared["pools"][0]["free"] = json!(2);
    assert_eq!(view(&s, &shared)["closed"], json!([]));
    let mut expired = center.clone();
    expired["grants"][0]["valid"] = json!(false);
    let denied = view(&s, &expired);
    assert_eq!(denied["closed"], json!([]));
    assert_eq!(denied["jobs"][0]["permission_missing"], true);
    let mut alt = center.clone();
    let need = &mut alt["dependencies"]["current"][0]["parts"][0];
    need["candidates"]
        .as_array_mut()
        .unwrap()
        .push(json!({"pool":"spare","status":"ready","units":2}));
    need["picked"] = json!(1);
    let free = view(&s, &alt);
    assert_eq!(free["closed"], json!([]));
    assert_eq!(free["upstream"], json!([]));
    s.paused = true;
    assert_eq!(view(&s, &center)["closed"], json!([]));
    s.paused = false;
    s.items[1].state = "running".into();
    assert_eq!(view(&s, &center)["closed"], json!([]));
}

#[test]
fn unrelated_nodes_and_paths_with_an_exit_are_not_closed() {
    let blocked = vec![
        (9, vec![4]),
        (4, vec![9]),
        (1, vec![]),
        (8, vec![9, 1]),
        (3, vec![8]),
    ];
    assert_eq!(closed_wait(&blocked, &[9, 4, 3, 1, 8, 7, 4]), [4, 9]);
    assert!(closed_wait(&blocked, &[9, 3, 8, 1]).is_empty());
}
