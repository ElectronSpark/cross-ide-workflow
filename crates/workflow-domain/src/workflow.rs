//! Pure workflow rules. Nodes declare host operations, never executable code.
//! A layout has no place in a published definition or a frozen plan.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

pub type Facts = BTreeMap<String, bool>;
const FACTS: [&str; 4] = ["has_brief", "has_scope", "split", "requires_review"];
const STAGES: [&str; 5] = ["approve", "work", "check", "review", "accept"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowDefinition {
    pub schema: u8,
    pub name: String,
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Node {
    pub id: String,
    pub kind: String,
    pub label: String,
    pub input: String,
    pub output: String,
    pub role: String,
    pub capability: String,
    pub resources: Vec<String>,
    pub timeout_secs: u32,
    pub on_failure: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempts: Option<u8>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub when: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Issue {
    pub code: String,
    pub node: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolvedPlan {
    /// Stable topological order of selected nodes, including each join once.
    pub nodes: Vec<String>,
    pub edges: Vec<Edge>,
    pub stages: BTreeMap<String, String>,
    /// Upper bound on additional attempts. Never grants a retry or budget.
    pub retry_limit: u8,
}

fn issue(code: &str, at: Option<&Node>, message: &str) -> Issue {
    Issue {
        code: code.into(),
        node: at.map(|n| n.id.clone()),
        message: message.into(),
    }
}

/// Operation contracts are fixed by the host. In particular a blind check
/// cannot be reconfigured to consume the candidate's contents.
pub fn node(kind: &str, id: &str) -> Node {
    let (label, role, input, output) = match kind {
        "approve" => ("核准", "controller", "request", "approval"),
        "work" => ("制作", "worker", "approval", "candidate"),
        "check" => ("无材料自检", "checker", "scope", "check"),
        "review" => ("独立复核", "reviewer", "check", "verdict"),
        "accept" => ("签收", "controller", "verdict", "receipt"),
        "condition" => ("条件分支", "system", "facts", "selected"),
        "parallel" => ("并行分支", "system", "scope", "branches"),
        "join" => ("汇合", "system", "branches", "joined"),
        "verify" => ("核对独验绑定要求", "system", "binding", "verified"),
        "retry" => ("退修上限", "system", "verdict", "limit"),
        "dynamic" => ("动态建议", "system", "scope", "proposal"),
        _ => ("未登记", "system", "", ""),
    };
    let remote = matches!(kind, "work" | "check" | "review");
    Node {
        id: id.into(),
        kind: kind.into(),
        label: label.into(),
        role: role.into(),
        input: input.into(),
        output: output.into(),
        capability: kind.into(),
        resources: if remote {
            vec!["office-codex".into()]
        } else {
            vec![]
        },
        timeout_secs: if remote { 250 } else { 120 },
        on_failure: "stop".into(),
        fact: matches!(kind, "condition" | "verify").then(|| "requires_review".into()),
        max_attempts: (kind == "retry").then_some(2),
    }
}

fn edge(from: &str, to: &str, when: &str) -> Edge {
    Edge {
        from: from.into(),
        to: to.into(),
        when: when.into(),
    }
}

pub fn example() -> WorkflowDefinition {
    WorkflowDefinition {
        schema: 1,
        name: "标准交付".into(),
        nodes: STAGES.iter().map(|id| node(id, id)).collect(),
        edges: STAGES
            .windows(2)
            .map(|ids| edge(ids[0], ids[1], "always"))
            .collect(),
    }
}

pub fn dynamic_example() -> WorkflowDefinition {
    let mut d = example();
    d.name = "受控验证与追加核对".into();
    d.nodes.insert(4, node("dynamic", "dynamic"));
    d.edges[3].to = "dynamic".into();
    d.edges.push(edge("dynamic", "accept", "always"));
    d
}

pub fn branch_example() -> WorkflowDefinition {
    let mut d = example();
    d.name = "条件核对".into();
    d.nodes.splice(
        2..2,
        [
            node("condition", "gate"),
            node("verify", "verify"),
            node("join", "join"),
        ],
    );
    d.edges.splice(
        1..2,
        [
            edge("work", "gate", "always"),
            edge("gate", "verify", "true"),
            edge("gate", "join", "default"),
            edge("verify", "join", "always"),
            edge("join", "check", "always"),
        ],
    );
    d
}

pub fn parallel_example() -> WorkflowDefinition {
    let mut d = branch_example();
    d.name = "并行核对".into();
    d.nodes[2] = node("parallel", "gate");
    d.nodes.insert(4, node("verify", "second"));
    d.nodes[4].label = "第二路独验绑定核对".into();
    d.edges.splice(
        2..4,
        [
            edge("gate", "verify", "always"),
            edge("gate", "second", "always"),
            edge("second", "join", "always"),
        ],
    );
    d
}

fn title(s: &str) -> bool {
    !s.is_empty() && s.trim() == s && s.chars().count() <= 80 && !s.chars().any(char::is_control)
}

fn identifier(id: &str) -> bool {
    id.len() <= 32
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

fn resource(name: &str) -> bool {
    name.len() <= 48
        && name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn validate_node(n: &Node, issues: &mut Vec<Issue>) {
    let mut fail = |code, msg| issues.push(issue(code, Some(n), msg));
    if !identifier(&n.id) || !title(&n.label) {
        fail(
            "invalid_node",
            "节点编号须以英文字母起始，限 32 位字母、数字、横杠和下划线。标题须为 1 至 80 字。",
        );
    }
    let contract = node(&n.kind, &n.id);
    if contract.input.is_empty() || (n.kind == "dynamic" && STAGES.contains(&n.id.as_str())) {
        fail(
            "unregistered",
            "未登记的工具不可执行，追加核对不可替换固有节点。",
        );
        return;
    }
    if n.role != contract.role
        || n.capability != contract.capability
        || n.input != contract.input
        || n.output != contract.output
    {
        fail("contract", "岗位、能力或输入输出与宿主登记不符。");
    }
    if n.on_failure != "stop" || !(1..=86400).contains(&n.timeout_secs) {
        fail(
            "failure",
            "超时须为 1 至 86400 秒，失败后须停止并核对原操作。",
        );
    }
    let mut seen = BTreeSet::new();
    if n.resources.len() > 16
        || n.resources.iter().any(|r| !resource(r) || !seen.insert(r))
        || (!n.resources.is_empty() && contract.resources.is_empty())
    {
        fail("resource", "只能为制作、自检和独验声明不重复的规范资源名。");
    }
    let valid_fact = match n.kind.as_str() {
        "condition" => n.fact.as_deref().is_some_and(|f| FACTS.contains(&f)),
        "verify" => n.fact.as_deref() == Some("requires_review"),
        _ => n.fact.is_none(),
    };
    if !valid_fact {
        fail(
            "fact",
            "条件只能读取已声明的事实，核验节点只核对独验绑定要求。",
        );
    }
    if !matches!((n.kind.as_str(), n.max_attempts), ("retry", Some(1..=5)))
        && (n.kind == "retry" || n.max_attempts.is_some())
    {
        fail("retry", "只有退修节点可设置总尝试次数，须在 1 至 5 之间。");
    }
}

fn reachable(start: u64, nodes: &[u64], edges: &[(u64, u64)]) -> bool {
    use std::collections::{HashMap, HashSet};
    let mut graph = HashMap::with_capacity(nodes.len());
    for &node in nodes {
        if node == 0 || graph.insert(node, Vec::new()).is_some() {
            return false;
        }
    }
    if !graph.contains_key(&start) {
        return false;
    }
    for &(from, to) in edges {
        if !graph.contains_key(&to) {
            return false;
        }
        let Some(next) = graph.get_mut(&from) else {
            return false;
        };
        next.push(to);
    }
    let mut visited = HashSet::with_capacity(nodes.len());
    let mut stack = vec![start];
    visited.insert(start);
    while let Some(node) = stack.pop() {
        for &next in &graph[&node] {
            if visited.insert(next) {
                stack.push(next);
            }
        }
    }
    visited.len() == nodes.len()
}

struct Graph<'a> {
    incoming: Vec<Vec<usize>>,
    outgoing: Vec<Vec<(usize, &'a Edge)>>,
    order: Vec<usize>,
}

impl<'a> Graph<'a> {
    fn checked(d: &'a WorkflowDefinition) -> Result<Self, Vec<Issue>> {
        let count = d.nodes.len();
        if d.schema != 1 || !title(&d.name) || !(5..=64).contains(&count) || d.edges.len() > 128 {
            return Err(vec![issue(
                "definition",
                None,
                "请使用版本 1、1 至 80 字名称、5 至 64 个节点及至多 128 条边。",
            )]);
        }
        let mut errors = Vec::new();
        let mut names = BTreeMap::new();
        for (i, n) in d.nodes.iter().enumerate() {
            validate_node(n, &mut errors);
            if names.insert(n.id.as_str(), i).is_some() {
                errors.push(issue("duplicate_node", Some(n), "节点编号重复。"));
            }
        }
        for stage in STAGES {
            if d.nodes.iter().filter(|n| n.kind == stage).count() != 1 {
                errors.push(issue(
                    "required_stage",
                    None,
                    &format!("{}节点必须且只能有一个。", node(stage, stage).label),
                ));
            }
        }
        if d.nodes.iter().filter(|n| n.kind == "retry").count() > 1 {
            errors.push(issue("retry", None, "只能有一条退修次数规则。"));
        }
        if d.nodes.iter().filter(|n| n.kind == "dynamic").count() > 1 {
            errors.push(issue("dynamic", None, "仅允许一个追加核对节点。"));
        }
        let mut seen = BTreeSet::new();
        let mut graph = Self {
            incoming: vec![vec![]; count],
            outgoing: vec![vec![]; count],
            order: vec![],
        };
        for e in &d.edges {
            let (Some(&a), Some(&b)) = (names.get(e.from.as_str()), names.get(e.to.as_str()))
            else {
                errors.push(issue("dangling", None, "边指向不存在的节点。"));
                continue;
            };
            if a == b || !seen.insert((a, b)) {
                errors.push(issue(
                    "invalid_edge",
                    Some(&d.nodes[a]),
                    "普通依赖禁止自环和重复接边。",
                ));
                continue;
            }
            graph.outgoing[a].push((b, e));
            graph.incoming[b].push(a);
        }
        for (i, n) in d.nodes.iter().enumerate() {
            let incoming = graph.incoming[i].len();
            let out = &graph.outgoing[i];
            let valid_in = match n.kind.as_str() {
                "approve" => incoming == 0,
                "join" => incoming >= 2,
                _ => incoming == 1,
            };
            if !valid_in {
                errors.push(issue(
                    "predecessor",
                    Some(n),
                    "核准是唯一入口，汇合须有多个前置，其他节点须有一个前置。",
                ));
            }
            if n.kind == "condition" {
                if out.len() != 2
                    || out.iter().filter(|(_, e)| e.when == "default").count() != 1
                    || out
                        .iter()
                        .filter(|(_, e)| matches!(e.when.as_str(), "true" | "false"))
                        .count()
                        != 1
                {
                    errors.push(issue(
                        "default",
                        Some(n),
                        "条件须包含一个布尔分支和一个显式默认分支。",
                    ));
                }
            } else {
                let valid_count = match n.kind.as_str() {
                    "accept" => out.is_empty(),
                    "parallel" => out.len() >= 2,
                    _ => out.len() == 1,
                };
                if !valid_count || out.iter().any(|(_, e)| e.when != "always") {
                    errors.push(issue(
                        "successor",
                        Some(n),
                        "签收是唯一出口，并行须有多个后继，普通转移须无条件。",
                    ));
                }
            }
        }
        // Local ordinals never replace the stable IDs of the frozen definition.
        let mut entries = d
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| n.kind == "approve");
        if let Some((start, _)) = entries.next()
            && entries.next().is_none()
        {
            let ids: Vec<_> = (1..=count as u64).collect();
            let edges: Vec<_> = seen.into_iter().map(|(a, b)| (ids[a], ids[b])).collect();
            if !reachable(ids[start], &ids, &edges) {
                errors.push(issue("unreachable", None, "存在从核准入口无法到达的节点。"));
            }
        }
        // Stable Kahn traversal. An edge is a dependency, not display order.
        let mut remaining: Vec<_> = graph.incoming.iter().map(Vec::len).collect();
        let mut ready: BTreeSet<_> = (0..count).filter(|&i| remaining[i] == 0).collect();
        while let Some(i) = ready.pop_first() {
            graph.order.push(i);
            for &(next, _) in &graph.outgoing[i] {
                remaining[next] -= 1;
                if remaining[next] == 0 {
                    ready.insert(next);
                }
            }
        }
        if graph.order.len() != count {
            errors.push(issue("cycle", None, "普通依赖存在环路。"));
        }
        if !errors.is_empty() {
            return Err(errors);
        }
        graph.check_paths(d).map_err(|e| vec![e])?;
        Ok(graph)
    }

    // Every fork records the exact outgoing arm on a path-local stack. A join
    // closes one whole fork. Crossed joins and branches skipping controls fail
    // even on paths that would not be selected by today's facts.
    fn check_paths(&self, d: &WorkflowDefinition) -> Result<(), Issue> {
        let mut paths = vec![Vec::<(usize, usize)>::new(); d.nodes.len()];
        let mut stage = 0;
        for &i in &self.order {
            let n = &d.nodes[i];
            let mut stack = Vec::new();
            let mut arms = BTreeSet::new();
            let mut source = None;
            for &from in &self.incoming[i] {
                let mut route = paths[from].clone();
                if self.outgoing[from].len() > 1 {
                    route.push((from, i));
                }
                if n.kind == "join" {
                    let invalid = || {
                        issue(
                            "join",
                            Some(n),
                            "汇合须完整收齐同一分支点的各条路径，不能交叉或遗漏。",
                        )
                    };
                    let (fork, arm) = route.pop().ok_or_else(invalid)?;
                    if self.outgoing[fork].len() != self.incoming[i].len()
                        || !arms.insert(arm)
                        || source.is_some_and(|s| s != fork || route != stack)
                    {
                        return Err(invalid());
                    }
                    source = Some(fork);
                }
                stack = route;
            }
            if STAGES.contains(&n.kind.as_str()) {
                if !stack.is_empty() || STAGES.get(stage) != Some(&n.kind.as_str()) {
                    return Err(issue(
                        "stage_order",
                        Some(n),
                        "每条路径须依次通过核准、制作、无材料自检、独验和签收。",
                    ));
                }
                stage += 1;
            }
            if n.kind == "dynamic" && (!stack.is_empty() || stage != 4) {
                return Err(issue(
                    "dynamic",
                    Some(n),
                    "追加核对只能位于独验后、签收前的共同路径。",
                ));
            }
            if n.kind == "retry" && (!stack.is_empty() || stage != 4) {
                return Err(issue(
                    "retry",
                    Some(n),
                    "退修规则只能置于独验后、签收前的共同路径。",
                ));
            }
            paths[i] = stack;
        }
        Ok(())
    }
}

pub fn validate(definition: &WorkflowDefinition) -> Vec<Issue> {
    Graph::checked(definition).err().unwrap_or_default()
}

/// Resolve only from frozen host facts. Missing facts never choose the default.
pub fn resolve(d: &WorkflowDefinition, facts: &Facts) -> Result<ResolvedPlan, Vec<Issue>> {
    let graph = Graph::checked(d)?;
    if facts.keys().any(|k| !FACTS.contains(&k.as_str()))
        || facts.get("requires_review") == Some(&false)
    {
        return Err(vec![issue(
            "fact",
            None,
            "存在未声明的事实，或试图取消必需独验。",
        )]);
    }
    let mut active = BTreeSet::from([graph.order[0]]);
    let mut plan = ResolvedPlan {
        nodes: vec![],
        edges: vec![],
        stages: BTreeMap::new(),
        retry_limit: 1,
    };
    for i in graph.order {
        if !active.contains(&i) {
            continue;
        }
        let n = &d.nodes[i];
        let mut selection = "always";
        if let Some(key) = &n.fact {
            let Some(value) = facts.get(key) else {
                return Err(vec![issue(
                    "missing_fact",
                    Some(n),
                    &format!("缺少绑定事实 {key}，须先核对。"),
                )]);
            };
            if n.kind == "condition" {
                let test = if *value { "true" } else { "false" };
                selection = if graph.outgoing[i].iter().any(|(_, e)| e.when == test) {
                    test
                } else {
                    "default"
                };
            }
        }
        plan.nodes.push(n.id.clone());
        if STAGES.contains(&n.kind.as_str()) {
            plan.stages.insert(n.kind.clone(), n.id.clone());
        }
        if let Some(limit) = n.max_attempts {
            plan.retry_limit = limit - 1;
        }
        for &(next, e) in &graph.outgoing[i] {
            if e.when == selection {
                active.insert(next);
                plan.edges.push(e.clone());
            }
        }
    }
    Ok(plan)
}

#[cfg(test)]
mod tests;
