use super::*;

fn facts() -> Facts {
    Facts::from([("requires_review".into(), true)])
}

fn rejects(d: &WorkflowDefinition, code: &str) {
    let errors = validate(d);
    assert!(errors.iter().any(|e| e.code == code), "{errors:?}");
    assert_eq!(resolve(d, &facts()).unwrap_err(), errors);
}

#[test]
fn minimal_definition_keeps_the_same_stages_after_a_display_reorder() {
    let mut d = example();
    let original = resolve(&d, &Facts::new()).unwrap();
    assert_eq!(original.nodes, STAGES);
    assert_eq!(original.edges, d.edges);
    assert_eq!(original.retry_limit, 1);
    d.nodes.reverse();
    d.edges.reverse();
    assert_eq!(resolve(&d, &Facts::new()).unwrap(), original);
    for stage in STAGES {
        let mut changed = d.clone();
        let item = changed.nodes.iter_mut().find(|n| n.id == stage).unwrap();
        item.id = format!("new-{stage}");
        for e in &mut changed.edges {
            if e.from == stage {
                e.from = item.id.clone();
            }
            if e.to == stage {
                e.to = item.id.clone();
            }
        }
        let plan = resolve(&changed, &Facts::new()).unwrap();
        assert_eq!(plan.stages[stage], format!("new-{stage}"));
        assert_eq!(original.stages[stage], stage);
    }
}

#[test]
fn choose_exactly_one_explicit_or_default_arm_without_guessing_missing_facts() {
    let mut d = branch_example();
    assert_eq!(
        resolve(&d, &Facts::new()).unwrap_err()[0].code,
        "missing_fact"
    );
    assert_eq!(
        resolve(&d, &facts()).unwrap().nodes,
        [
            "approve", "work", "gate", "verify", "join", "check", "review", "accept"
        ]
    );
    for key in ["has_brief", "has_scope", "split"] {
        d.nodes[2].fact = Some(key.into());
        for test in [true, false] {
            d.edges[2].when = test.to_string();
            for value in [true, false] {
                let mut data = Facts::from([(key.to_string(), value)]);
                if value == test {
                    assert_eq!(
                        resolve(&d, &data).unwrap_err()[0].node.as_deref(),
                        Some("verify")
                    );
                    data.extend(facts());
                }
                let plan = resolve(&d, &data).unwrap();
                assert_eq!(plan.nodes.iter().any(|n| n == "verify"), value == test);
                assert_eq!(plan.edges.iter().filter(|e| e.to == "join").count(), 1);
                assert!(
                    plan.edges
                        .iter()
                        .all(|e| plan.nodes.contains(&e.from) && plan.nodes.contains(&e.to))
                );
            }
        }
    }
    for (key, v) in [("requires_review", false), ("can_skip_review", true)] {
        assert_eq!(
            resolve(&example(), &Facts::from([(key.into(), v)])).unwrap_err()[0].code,
            "fact"
        );
    }
}

#[test]
fn parallel_forks_collect_each_selected_input_once_and_reject_crossed_joins() {
    let mut d = parallel_example();
    let plan = resolve(&d, &facts()).unwrap();
    assert_eq!(plan.nodes.iter().filter(|&n| n == "join").count(), 1);
    assert_eq!(plan.edges.iter().filter(|e| e.to == "join").count(), 2);
    d.nodes.extend([
        node("parallel", "inner"),
        node("verify", "extra"),
        node("join", "merge"),
    ]);
    d.edges.retain(|e| e.from != "verify" && e.to != "verify");
    d.edges.extend([
        edge("gate", "inner", "always"),
        edge("inner", "verify", "always"),
        edge("inner", "extra", "always"),
        edge("verify", "merge", "always"),
        edge("extra", "merge", "always"),
        edge("merge", "join", "always"),
    ]);
    assert!(resolve(&d, &facts()).is_ok());
    for e in &mut d.edges {
        if e.from == "extra" {
            e.to = "join".into();
        }
        if e.from == "second" {
            e.to = "merge".into();
        }
    }
    rejects(&d, "join");
}

#[test]
fn only_the_declared_entry_can_reach_the_entire_graph() {
    assert!(reachable(2, &[1, 2, 3], &[(2, 3), (3, 1)]));
    assert!(!reachable(1, &[1, 2, 3], &[(2, 3), (3, 1)]));
    assert!(!reachable(1, &[1, 0], &[(1, 0)]));
    assert!(!reachable(1, &[1, 1], &[]));
    assert!(!reachable(1, &[1], &[(1, 2)]));
    assert!(!reachable(1, &[1], &[(2, 1)]));
    assert!(!reachable(3, &[1], &[]));
    assert!(!reachable(1, &[], &[]));
    let mut d = example();
    d.nodes.push(node("verify", "detached"));
    rejects(&d, "unreachable");
    assert!(validate(&d).iter().all(|e| e.code != "cycle"));
    let mut d = example();
    d.nodes.extend([
        node("join", "merge"),
        node("parallel", "out"),
        node("verify", "back"),
    ]);
    d.edges[1].to = "merge".into();
    d.edges.extend([
        edge("merge", "out", "always"),
        edge("out", "check", "always"),
        edge("out", "back", "always"),
        edge("back", "merge", "always"),
    ]);
    rejects(&d, "cycle");
    assert!(validate(&d).iter().all(|e| e.code != "unreachable"));
}

#[test]
fn unreachable_cycles_dangling_edges_duplicate_nodes_and_incomplete_branches_fail() {
    let mut d = example();
    d.nodes.extend([node("verify", "v1"), node("verify", "v2")]);
    d.edges
        .extend([edge("v1", "v2", "always"), edge("v2", "v1", "always")]);
    rejects(&d, "cycle");
    rejects(&d, "unreachable");
    let mut d = branch_example();
    d.edges[3].when = "false".into();
    rejects(&d, "default");
    d.edges[3].to = "missing".into();
    rejects(&d, "dangling");
    let mut d = branch_example();
    d.edges.remove(3);
    rejects(&d, "predecessor");
    let mut d = example();
    d.edges.push(d.edges[0].clone());
    rejects(&d, "invalid_edge");
    d.nodes[2].id = "work".into();
    rejects(&d, "duplicate_node");
}

#[test]
fn mandatory_controls_cannot_be_bypassed_even_on_the_unselected_branch() {
    for kind in STAGES {
        let mut d = branch_example();
        let index = d.nodes.iter().position(|n| n.kind == kind).unwrap();
        let original = d.nodes[index].id.clone();
        d.nodes[index] = node("verify", &original);
        rejects(&d, "required_stage");
    }
    // One gate branch skips the only independent review. Even a fact that
    // always selects the other branch cannot make the definition publishable.
    let mut d = branch_example();
    d.nodes[3] = node("review", "verify");
    d.nodes[6] = node("verify", "review");
    rejects(&d, "stage_order");
    let mut d = example();
    d.nodes[2] = node("review", "check");
    d.nodes[3] = node("check", "review");
    rejects(&d, "stage_order");
}

#[test]
fn a_bounded_attempt_rule_is_separate_from_a_graph_cycle() {
    let mut d = example();
    d.nodes.push(node("retry", "limit"));
    d.edges[3].to = "limit".into();
    d.edges.push(edge("limit", "accept", "always"));
    for attempts in 1..=5 {
        d.nodes[5].max_attempts = Some(attempts);
        assert_eq!(resolve(&d, &facts()).unwrap().retry_limit, attempts - 1);
    }
    for invalid in [None, Some(0), Some(6)] {
        d.nodes[5].max_attempts = invalid;
        rejects(&d, "retry");
    }
    d.nodes[5].max_attempts = Some(2);
    d.edges[3].to = "accept".into();
    d.edges[0].to = "limit".into();
    d.edges[4].to = "work".into();
    rejects(&d, "retry");
}

#[test]
fn extra_checks_are_local_and_never_substitute_for_review() {
    let mut d = dynamic_example();
    let p = resolve(&d, &facts()).unwrap();
    assert_eq!(
        p.nodes,
        ["approve", "work", "check", "review", "dynamic", "accept"]
    );
    d.edges[3].to = "accept".into();
    d.edges[0].to = "dynamic".into();
    d.edges[4].to = "work".into();
    rejects(&d, "dynamic");
    let mut d = dynamic_example();
    d.nodes[4].role = "worker".into();
    rejects(&d, "contract");
}

#[test]
fn reject_contract_changes_unregistered_capabilities_and_executable_inputs() {
    let mut d = example();
    for kind in ["dynamic", "tool", "shell", "approve;run"] {
        d.nodes[2] = node(kind, "check");
        rejects(&d, "unregistered");
    }
    for mutation in [
        (|n: &mut Node| n.input = "candidate".into()) as fn(&mut Node),
        |n| n.output = "approval".into(),
        |n| n.role = "controller".into(),
        |n| n.capability = "exec".into(),
    ] {
        d.nodes[2] = node("check", "check");
        mutation(&mut d.nodes[2]);
        rejects(&d, "contract");
    }
    let mut d = branch_example();
    d.nodes[2].fact = Some("request.shell".into());
    rejects(&d, "fact");
    let mut d = example();
    d.nodes[1].on_failure = "restart".into();
    rejects(&d, "failure");
    d.nodes[1].timeout_secs = 0;
    d.nodes[1].on_failure = "stop".into();
    rejects(&d, "failure");
    for names in [vec!["bad path".into()], vec!["cpu".into(), "cpu".into()]] {
        d.nodes[1] = node("work", "work");
        d.nodes[1].resources = names;
        rejects(&d, "resource");
    }
}

#[test]
fn bounded_names_and_graph_sizes_are_checked_before_traversal() {
    for id in [
        "",
        "0abc",
        "带空格 id",
        "x/y",
        "abcdefghijklmnopqrstuvwxyz0123456789",
    ] {
        let mut d = example();
        d.nodes[0].id = id.into();
        rejects(&d, "invalid_node");
    }
    let mut d = example();
    d.schema = 2;
    rejects(&d, "definition");
    d.schema = 1;
    d.edges.resize(129, edge("work", "review", "always"));
    rejects(&d, "definition");
    let mut d = example();
    d.nodes.resize(65, node("verify", "extra"));
    rejects(&d, "definition");
}
